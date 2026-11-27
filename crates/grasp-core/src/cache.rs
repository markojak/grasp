use crate::protocol::{AnswerValue, SystemOneRequest, SystemOneUsage};
use crate::types::IssueCount;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CACHE_SCHEMA: u32 = 1;
const DEFAULT_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const DEFAULT_MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 1024 * 1024;
const MAINTENANCE_INTERVAL_MS: u64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize)]
pub struct CacheNamespace {
    pub protocol: String,
    pub scoring_mode: String,
    pub endpoint: String,
    pub model: String,
    pub policy_version: String,
    pub prompt_version: String,
    pub parser_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedEntry {
    pub schema: u32,
    pub created_at_ms: u64,
    pub answers: IndexMap<String, AnswerValue>,
    #[serde(default)]
    pub usage: Option<SystemOneUsage>,
}

#[derive(Debug, Clone)]
pub struct CacheOptions {
    pub directory: PathBuf,
    pub enabled: bool,
    pub ttl_ms: u64,
    pub max_bytes: u64,
}

impl CacheOptions {
    pub fn new(directory: PathBuf, enabled: bool) -> Self {
        Self {
            directory,
            enabled,
            ttl_ms: DEFAULT_TTL_MS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

#[derive(Default)]
struct CacheStatsInner {
    hits: usize,
    misses: usize,
    issues: BTreeMap<String, usize>,
    estimated_bytes: u64,
    checked_maintenance: bool,
}

/// Answer-only, content-addressed SHA-256 disk cache.
/// Only the SHA-256 digest of the request reaches disk — source text is never written to cache files.
pub struct EvaluationCache {
    directory: PathBuf,
    entries_dir: PathBuf,
    enabled: bool,
    ttl_ms: u64,
    max_bytes: u64,
    inner: Mutex<CacheStatsInner>,
}

impl EvaluationCache {
    pub fn new(options: CacheOptions) -> Self {
        let entries_dir = options.directory.join("entries");
        Self {
            directory: options.directory,
            entries_dir,
            enabled: options.enabled,
            ttl_ms: options.ttl_ms,
            max_bytes: options.max_bytes,
            inner: Mutex::new(CacheStatsInner::default()),
        }
    }

    pub fn request_hash(namespace: &CacheNamespace, request: &SystemOneRequest) -> String {
        let mut hasher = Sha256::new();
        hasher.update(CACHE_SCHEMA.to_le_bytes());
        if let Ok(ns) = serde_json::to_vec(namespace) {
            hasher.update(&ns);
        }
        hasher.update(b"\0");
        if let Ok(req) = serde_json::to_vec(request) {
            hasher.update(&req);
        }
        hex::encode(hasher.finalize())
    }

    pub fn get(&self, key: &str) -> Option<CachedEntry> {
        if !self.enabled {
            if let Ok(mut guard) = self.inner.lock() {
                guard.misses += 1;
            }
            return None;
        }
        let path = self.entries_dir.join(format!("{key}.json"));
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    self.record_issue("cache_unavailable");
                }
                self.record_miss();
                return None;
            }
        };
        if !meta.is_file() || meta.len() > MAX_ENTRY_BYTES {
            self.record_issue("cache_corrupt");
            self.record_miss();
            return None;
        }
        let raw = match fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                self.record_issue("cache_unavailable");
                self.record_miss();
                return None;
            }
        };
        let entry: CachedEntry = match serde_json::from_slice(&raw) {
            Ok(e) => e,
            Err(_) => {
                self.record_issue("cache_corrupt");
                self.record_miss();
                return None;
            }
        };
        if entry.schema != CACHE_SCHEMA || !entry.answers.values().all(AnswerValue::validate) {
            self.record_issue("cache_corrupt");
            self.record_miss();
            return None;
        }
        let now = now_ms();
        if now < entry.created_at_ms || now - entry.created_at_ms >= self.ttl_ms {
            self.record_miss();
            return None;
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.hits += 1;
        }
        Some(entry)
    }

    pub fn put(
        &self,
        key: &str,
        answers: &IndexMap<String, AnswerValue>,
        usage: Option<&SystemOneUsage>,
    ) {
        if !self.enabled || !answers.values().all(AnswerValue::validate) {
            return;
        }
        let entry = CachedEntry {
            schema: CACHE_SCHEMA,
            created_at_ms: now_ms(),
            answers: answers.clone(),
            usage: usage.cloned(),
        };
        let Ok(payload) = serde_json::to_vec(&entry) else {
            self.record_issue("cache_corrupt");
            return;
        };
        let size = payload.len() as u64;
        if size > MAX_ENTRY_BYTES || allocated_bytes(size) > self.max_bytes {
            self.record_issue("cache_limit");
            return;
        }
        if ensure_private_dir(&self.directory).is_err()
            || ensure_private_dir(&self.entries_dir).is_err()
        {
            self.record_issue("cache_unavailable");
            return;
        }
        let nonce = now_ms() ^ (std::process::id() as u64);
        let key_prefix: String = key.chars().take(12).collect();
        let tmp = self
            .entries_dir
            .join(format!(".pending-{nonce}-{key_prefix}.tmp"));
        let dest = self.entries_dir.join(format!("{key}.json"));
        let replace = write_private_file(&tmp, &payload).and_then(|()| {
            #[cfg(windows)]
            if dest.exists() {
                let _ = fs::remove_file(&dest);
            }
            fs::rename(&tmp, &dest)
        });
        if replace.is_err() {
            let _ = fs::remove_file(&tmp);
            self.record_issue("cache_unavailable");
            return;
        }
        let need_sweep = if let Ok(mut guard) = self.inner.lock() {
            guard.estimated_bytes = guard.estimated_bytes.saturating_add(allocated_bytes(size));
            if !guard.checked_maintenance {
                guard.checked_maintenance = true;
                self.maintenance_due()
            } else {
                guard.estimated_bytes > self.max_bytes
            }
        } else {
            false
        };
        if need_sweep {
            self.maintain();
        }
    }

    pub fn clear(&self) -> Result<(), std::io::Error> {
        if !self.directory.exists() {
            return Ok(());
        }
        if self.entries_dir.exists() {
            let detached = self
                .directory
                .join(format!(".cleared-{}-{}", std::process::id(), now_ms()));
            fs::rename(&self.entries_dir, &detached)?;
            let _ = fs::remove_dir_all(&detached);
        }
        let _ = fs::remove_file(self.directory.join("maintained"));
        if let Ok(mut guard) = self.inner.lock() {
            guard.estimated_bytes = 0;
        }
        Ok(())
    }

    pub fn stats(&self) -> (usize, usize, Vec<IssueCount>) {
        if let Ok(guard) = self.inner.lock() {
            let issues = guard
                .issues
                .iter()
                .map(|(k, v)| IssueCount {
                    kind: k.clone(),
                    count: *v,
                })
                .collect();
            (guard.hits, guard.misses, issues)
        } else {
            (0, 0, Vec::new())
        }
    }

    fn maintenance_due(&self) -> bool {
        let stamp = self.directory.join("maintained");
        let Ok(meta) = fs::symlink_metadata(&stamp) else {
            return true;
        };
        let Ok(mtime) = meta.modified() else {
            return true;
        };
        let age = SystemTime::now()
            .duration_since(mtime)
            .unwrap_or(Duration::from_secs(0));
        age.as_millis() as u64 >= MAINTENANCE_INTERVAL_MS
    }

    fn maintain(&self) {
        let Ok(read_dir) = fs::read_dir(&self.entries_dir) else {
            return;
        };
        let now = SystemTime::now();
        let mut retained: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
        let mut total = 0u64;
        for item in read_dir.flatten() {
            let path = item.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let name = item.file_name();
            let name_str = name.to_string_lossy();
            let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
            let age_ms = now
                .duration_since(mtime)
                .unwrap_or(Duration::ZERO)
                .as_millis() as u64;
            if name_str.starts_with(".pending-") {
                if age_ms > MAINTENANCE_INTERVAL_MS {
                    let _ = fs::remove_file(&path);
                }
            } else if age_ms >= self.ttl_ms {
                let _ = fs::remove_file(&path);
            } else {
                let bytes = allocated_bytes(meta.len());
                total = total.saturating_add(bytes);
                retained.push((path, mtime, bytes));
            }
        }
        if total > self.max_bytes {
            let target = self.max_bytes - (self.max_bytes / 8);
            retained.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            for (path, _, bytes) in retained {
                if total <= target {
                    break;
                }
                if fs::remove_file(&path).is_ok() {
                    total = total.saturating_sub(bytes);
                }
            }
        }
        if let Ok(mut guard) = self.inner.lock() {
            guard.estimated_bytes = total;
        }
        let _ = write_private_file(&self.directory.join("maintained"), b"ok\n");
    }

    fn record_miss(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.misses += 1;
        }
    }

    fn record_issue(&self, kind: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard.issues.entry(kind.to_string()).or_insert(0) += 1;
        }
    }
}

fn allocated_bytes(size: u64) -> u64 {
    size.div_ceil(4096).max(1) * 4096
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis() as u64
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::QuestionSpec;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn roundtrips_and_clears_answers_without_storing_source() {
        let dir = tempdir().unwrap();
        let cache = EvaluationCache::new(CacheOptions::new(dir.path().to_path_buf(), true));
        let ns = CacheNamespace {
            protocol: "systemone".into(),
            scoring_mode: "json".into(),
            endpoint: "https://example.com".into(),
            model: "jev-latest".into(),
            policy_version: "1".into(),
            prompt_version: "v1".into(),
            parser_version: "ts-0.25".into(),
        };
        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("relevant?"));
        let req = SystemOneRequest {
            model: "12b".into(),
            state: json!({ "source": "SUPER_UNIQUE_SECRET_CODE_STRING" }),
            questions: qs,
        };
        let key = EvaluationCache::request_hash(&ns, &req);
        assert!(cache.get(&key).is_none());

        let mut answers = IndexMap::new();
        answers.insert("q0".into(), AnswerValue::Noul { noul: 0.88 });
        cache.put(&key, &answers, None);

        let raw = fs::read_to_string(dir.path().join("entries").join(format!("{key}.json"))).unwrap();
        assert!(!raw.contains("SUPER_UNIQUE_SECRET_CODE_STRING"));

        let hit = cache.get(&key).unwrap();
        assert_eq!(hit.answers["q0"].as_probability(), Some(0.88));

        cache.clear().unwrap();
        assert!(cache.get(&key).is_none());
    }
}
