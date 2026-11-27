use crate::protocol::{SystemOneRequest, SystemOneResponse};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceEntry {
    pub seq: usize,
    pub timestamp_ms: u64,
    pub stage: String,
    pub profile: String,
    pub model: String,
    pub cache_hit: bool,
    pub request_hash: String,
    pub request: SystemOneRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<SystemOneResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub wall_ms: u64,
}

/// Appends structured JSONL records of every evaluation request and response (never credentials)
/// so benchmark scoring and zero-cost `--replay` runs work deterministically.
pub struct TraceRecorder {
    path: PathBuf,
    seq: AtomicUsize,
    write_errors: AtomicUsize,
    file: Mutex<File>,
}

pub struct TraceRecord<'a> {
    pub stage: &'a str,
    pub profile: &'a str,
    pub model: &'a str,
    pub cache_hit: bool,
    pub request_hash: String,
    pub request: &'a SystemOneRequest,
    pub response: Option<&'a SystemOneResponse>,
    pub http_status: Option<u16>,
    pub error: Option<String>,
    pub wall_ms: u64,
}

impl TraceRecorder {
    pub fn open(dir: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        let path = dir.join("trace.jsonl");
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self {
            path,
            seq: AtomicUsize::new(0),
            write_errors: AtomicUsize::new(0),
            file: Mutex::new(file),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write_errors(&self) -> usize {
        self.write_errors.load(Ordering::Relaxed)
    }

    pub fn record(&self, rec: TraceRecord<'_>) {
        let entry = TraceEntry {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or(Duration::ZERO)
                .as_millis() as u64,
            stage: rec.stage.to_string(),
            profile: rec.profile.to_string(),
            model: rec.model.to_string(),
            cache_hit: rec.cache_hit,
            request_hash: rec.request_hash,
            request: rec.request.clone(),
            response: rec.response.cloned(),
            http_status: rec.http_status,
            error: rec.error,
            wall_ms: rec.wall_ms,
        };
        let Ok(line) = serde_json::to_string(&entry) else {
            self.write_errors.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if let Ok(mut file) = self.file.lock() {
            if let Err(err) = writeln!(file, "{line}").and_then(|()| file.flush()) {
                self.write_errors.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(path = %self.path.display(), error = %err, "failed to write trace entry");
            }
        } else {
            self.write_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Deterministic offline lookup table built from a previously recorded `trace.jsonl`.
#[derive(Debug, Clone)]
pub struct ReplayStore {
    by_hash: HashMap<String, SystemOneResponse>,
    by_body: HashMap<(String, String), SystemOneResponse>,
}

impl ReplayStore {
    pub fn load(dir: &Path) -> std::io::Result<Self> {
        let path = if dir.is_file() {
            dir.to_path_buf()
        } else {
            dir.join("trace.jsonl")
        };
        let file = File::open(&path)?;
        let reader = BufReader::new(file);
        let mut by_hash = HashMap::new();
        let mut by_body = HashMap::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<TraceEntry>(&line)
                && let Some(resp) = entry.response
            {
                by_hash.insert(entry.request_hash, resp.clone());
                let body_model = if entry.request.model.is_empty() {
                    entry.model
                } else {
                    entry.request.model.clone()
                };
                if let Ok(body_key) = serde_json::to_string(&entry.request) {
                    by_body.insert((body_model, body_key), resp);
                }
            }
        }
        Ok(Self { by_hash, by_body })
    }

    pub fn lookup(&self, request_hash: &str, request: &SystemOneRequest) -> Option<SystemOneResponse> {
        if let Some(resp) = self.by_hash.get(request_hash) {
            return Some(resp.clone());
        }
        let body_key = serde_json::to_string(request).ok()?;
        self.by_body
            .get(&(request.model.clone(), body_key))
            .cloned()
    }

    pub fn len(&self) -> usize {
        self.by_hash.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_hash.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{AnswerValue, QuestionSpec};
    use indexmap::IndexMap;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn records_and_replays_trace_entries() {
        let dir = tempdir().unwrap();
        let rec = TraceRecorder::open(dir.path()).unwrap();
        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("relevant?"));
        let req = SystemOneRequest {
            model: "12b".into(),
            state: json!({"query": "test"}),
            questions: qs,
        };
        let mut answers = IndexMap::new();
        answers.insert("q0".into(), AnswerValue::Noul { noul: 0.91 });
        let resp = SystemOneResponse {
            model: Some("12b".into()),
            answers,
            usage: None,
            latency_ms: Some(120.0),
            prefix_cache_hit: None,
        };
        rec.record(TraceRecord {
            stage: "discover",
            profile: "default",
            model: "jev-latest",
            cache_hit: false,
            request_hash: "abc123".into(),
            request: &req,
            response: Some(&resp),
            http_status: Some(200),
            error: None,
            wall_ms: 130,
        });

        let store = ReplayStore::load(dir.path()).unwrap();
        assert_eq!(store.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(rec.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Body fallback must NOT cross-match a request for a different model,
        // and MUST match an identical request body with the same request model.
        let mut other_req = req.clone();
        other_req.model = "other-model".into();
        assert!(store.lookup("wrong-hash", &other_req).is_none());
        assert!(store.lookup("wrong-hash", &req).is_some());
        assert!(store.lookup("abc123", &req).is_some());
        assert_eq!(rec.write_errors(), 0);
        let found = store.lookup("abc123", &req).unwrap();
        assert_eq!(found.answers["q0"].as_probability(), Some(0.91));
    }
}
