//! Decision-model semantic precision layer for `grasp impact` and `grasp callers` (Track A).
//!
//! Takes the complete syntactic candidate sweep harvested by `callers.rs` (100% lexical/AST
//! recall) and batches candidate sites + surrounding source context to the decision model to
//! judge the fuzzy yes/no questions regexes get wrong:
//!   1. Site relevance: does this candidate truly belong to the target symbol and require review?
//!   2. Guard validity: does enclosing control flow actually gate this call behind the condition?
//!   3. Dynamic binding: is this string literal a live runtime contract/hook (vs log/copy/test)?
//!   4. Dead code: is a zero-caller wrapper genuinely dead vs dynamically/externally wired?

use crate::calibrate::{BetaCalibrator, CalibrationDomain};
use crate::callers::{CallSite, CallerSweep, SymbolImpact};
use crate::client::{EvalMeta, Evaluator};
use crate::fs::RepoFilesystem;
use crate::protocol::{estimate_request_tokens, QuestionSpec, SystemOneRequest};
use crate::types::SearchCounts;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::task::JoinSet;

const CONTEXT_BEFORE_LINES: usize = 12;
const CONTEXT_AFTER_LINES: usize = 4;
const MAX_JUDGE_BATCH_ITEMS: usize = 10;
const DEFAULT_RELEVANCE_THRESHOLD: f64 = 0.50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteJudgmentKind {
    /// Does this code site belong to the target symbol (vs shadow, unrelated property, mock)?
    CodeRelevance,
    /// Is this string literal a live runtime binding/contract (vs inert log/error/test copy)?
    DynamicStringBinding,
    /// Does enclosing control flow genuinely gate this site under the candidate guard?
    GuardValidity,
    /// Is this zero-caller wrapper genuinely unused dead code?
    DeadCode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteJudgment {
    pub path: String,
    pub line: usize,
    pub kind: SiteJudgmentKind,
    /// Calibrated probability that the positive judgment holds (e.g. truly relevant / truly live).
    pub score: f64,
    pub raw_score: f64,
    pub verdict: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JudgedImpactSummary {
    pub judged_by_model: bool,
    pub model: Option<String>,
    pub total_code_candidates: usize,
    pub relevant_code_sites: usize,
    pub filtered_code_sites: usize,
    pub total_string_candidates: usize,
    pub live_string_bindings: usize,
    pub filtered_string_sites: usize,
    pub guards_verified: usize,
    pub guards_rejected: usize,
    pub site_judgments: Vec<SiteJudgment>,
    pub counts: SearchCounts,
}

#[derive(Debug, Clone)]
struct JudgeItem {
    path: String,
    line: usize,
    site_kind: String,
    enclosing: Option<String>,
    enclosing_signature: String,
    candidate_guard: Option<String>,
    judge_kind: SiteJudgmentKind,
    imports_header: String,
    context_excerpt: String,
}

fn read_context_window(repo: &RepoFilesystem, rel: &str, line: usize) -> (String, String, String) {
    let Some(text) = repo.read_scan_text(rel, 512_000) else {
        return (String::new(), String::new(), String::new());
    };
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.is_empty() {
        return (String::new(), String::new(), String::new());
    }
    let imports: String = lines
        .iter()
        .take(50)
        .filter(|l| {
            let t = l.trim();
            t.starts_with("import ")
                || t.starts_with("use ")
                || t.starts_with("from ")
                || t.starts_with("package ")
                || t.starts_with("#include")
                || t.starts_with("export ")
                || (t.starts_with('"') && t.ends_with('"') && t.contains('/'))
        })
        .take(14)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");

    // Scan upward from `line` to recover BOTH the enclosing function signature (which declares
    // parameter & receiver types like `fn f(c: &Config)` or `func (c *Context) Foo()`) AND any
    // enclosing `impl`/`trait`/`class`/`struct` block header!
    let idx = line.saturating_sub(1).min(lines.len().saturating_sub(1));
    let mut fn_sig: Option<String> = None;
    let mut owner_sig: Option<String> = None;
    for back in (0..idx).rev().take(180) {
        let t = lines[back].trim();
        if fn_sig.is_none()
            && (t.starts_with("fn ")
                || t.starts_with("pub fn ")
                || t.starts_with("pub(crate) fn ")
                || t.starts_with("async fn ")
                || t.starts_with("pub async fn ")
                || t.starts_with("func ")
                || t.starts_with("function ")
                || t.starts_with("export function ")
                || t.starts_with("export async function ")
                || t.starts_with("def ")
                || t.starts_with("async def "))
        {
            let sig_end = (back + 3).min(idx + 1).min(lines.len());
            let joined = lines[back..sig_end]
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(" ");
            let clipped: String = joined.chars().take(220).collect();
            fn_sig = Some(format!("L{}: {clipped}", back + 1));
        }
        if owner_sig.is_none()
            && (t.starts_with("impl ")
                || t.starts_with("impl<")
                || t.starts_with("pub trait ")
                || t.starts_with("trait ")
                || t.starts_with("pub struct ")
                || t.starts_with("struct ")
                || t.starts_with("export class ")
                || t.starts_with("class ")
                || t.starts_with("type "))
        {
            let clipped: String = t.chars().take(160).collect();
            owner_sig = Some(format!("L{}: {clipped}", back + 1));
        }
        if fn_sig.is_some() && owner_sig.is_some() {
            break;
        }
    }
    let enclosing_signature = match (owner_sig, fn_sig) {
        (Some(o), Some(f)) => format!("{o} :: {f}"),
        (None, Some(f)) => f,
        (Some(o), None) => o,
        (None, None) => String::new(),
    };

    let lo = line.saturating_sub(1 + CONTEXT_BEFORE_LINES);
    let hi = (line + CONTEXT_AFTER_LINES).min(lines.len());
    let excerpt = lines[lo..hi]
        .iter()
        .enumerate()
        .map(|(off, l)| {
            let lno = lo + off + 1;
            let mark = if lno == line { ">>" } else { "  " };
            format!("{mark}{lno:>4} | {l}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    (imports, enclosing_signature, excerpt)
}

fn build_judge_request(
    model: &str,
    symbol: &str,
    target_def: &str,
    batch: &[JudgeItem],
) -> SystemOneRequest {
    let items: Vec<Value> = batch
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let mut obj = serde_json::Map::new();
            obj.insert("i".into(), json!(i));
            obj.insert("path".into(), json!(item.path));
            obj.insert("line".into(), json!(item.line));
            obj.insert("syntactic_kind".into(), json!(item.site_kind));
            if !item.enclosing_signature.is_empty() {
                obj.insert("enclosing_signature".into(), json!(item.enclosing_signature));
            }
            if let Some(enc) = &item.enclosing {
                obj.insert("enclosing".into(), json!(enc));
            }
            if let Some(g) = &item.candidate_guard {
                obj.insert("candidate_guard".into(), json!(g));
            }
            if !item.imports_header.is_empty() {
                obj.insert("imports".into(), json!(item.imports_header));
            }
            obj.insert("context".into(), json!(item.context_excerpt));
            Value::Object(obj)
        })
        .collect();

    let state = json!({
        "task": "Determine whether adding a required parameter to the exact function/method defined in state.target would break each candidate site in state.items at the marked line (`>>`). Multiple structs, traits, interfaces, or packages may share the same symbol name: answer YES ONLY when the marked line calls, passes, or implements THIS exact definition (matching its owner/receiver type, package/module, and arity). Answer NO for calls on different receiver types, struct/object fields, local variables, unrelated definitions of the same name, or inert strings.",
        "target": {
            "symbol": symbol,
            "definition": target_def,
        },
        "items": items,
    });

    let mut questions = IndexMap::new();
    for (i, item) in batch.iter().enumerate() {
        let q = match item.judge_kind {
            SiteJudgmentKind::CodeRelevance => format!(
                "Would adding a required parameter to the exact definition in state.target break the marked line (`>>`) in state.items[{i}] ({}:{}) — i.e., does the marked line directly invoke or implement state.target itself (matching its owner/receiver type and module, NOT a different type's method, field access, or unrelated same-named symbol)?",
                item.path, item.line
            ),
            SiteJudgmentKind::DynamicStringBinding => format!(
                "Is the string literal at the marked line (`>>`) in state.items[{i}] ({}:{}) an active runtime contract, hook, event, or dynamic lookup binding for state.target (NOT inert log text, error copy, documentation prose, or a test title)?",
                item.path, item.line
            ),
            SiteJudgmentKind::GuardValidity => format!(
                "Does the enclosing control flow in state.items[{i}] ({}:{}) genuinely gate execution of the marked line (`>>`) behind the condition `{}` (accounting for early returns, else branches, and negations)?",
                item.path,
                item.line,
                item.candidate_guard.as_deref().unwrap_or("")
            ),
            SiteJudgmentKind::DeadCode => format!(
                "Based on state.items[{i}] ({}:{}), is this symbol genuinely unused dead code (rather than exported, registered in a macro/table, invoked dynamically, or wired as a framework entry point)?",
                item.path, item.line
            ),
        };
        questions.insert(format!("j{i}"), QuestionSpec::noul(q));
    }

    SystemOneRequest {
        model: model.to_string(),
        state,
        questions,
    }
}

fn pack_judge_batches(
    model: &str,
    symbol: &str,
    target_def: &str,
    items: Vec<JudgeItem>,
    max_total_tokens: usize,
) -> Vec<Vec<JudgeItem>> {
    let mut batches = Vec::new();
    let mut cur = Vec::new();
    for item in items {
        cur.push(item);
        let req = build_judge_request(model, symbol, target_def, &cur);
        if cur.len() > 1
            && (cur.len() > MAX_JUDGE_BATCH_ITEMS
                || estimate_request_tokens(&req).2 > max_total_tokens)
        {
            let last = cur.pop().unwrap();
            batches.push(std::mem::take(&mut cur));
            cur.push(last);
        }
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

/// Apply decision-model semantic judgment to a harvested `CallerSweep`, annotating every site
/// with its calibrated `model_score` and `judged = true`, and filtering false-positive shadows,
/// inert strings, and misattributed guards!
pub async fn judge_caller_sweep(
    repo: &RepoFilesystem,
    sweep: &mut CallerSweep,
    target_def_preview: &str,
    evaluator: Arc<Evaluator>,
    threshold: Option<f64>,
) -> Result<JudgedImpactSummary, String> {
    let started = Instant::now();
    let thresh = threshold.unwrap_or(DEFAULT_RELEVANCE_THRESHOLD);
    let profile = evaluator.profile();
    let calibrator = BetaCalibrator::for_model(
        profile.protocol,
        &profile.model,
        CalibrationDomain::SiteJudge,
        Some(&profile.calibration),
    );

    let total_code_candidates = sweep.sites.len();
    let total_string_candidates = sweep.string_sites.len();
    let def_paths: std::collections::HashSet<(String, usize)> = sweep
        .definitions
        .iter()
        .map(|d| (d.path.clone(), d.line))
        .collect();

    let mut judge_items: Vec<JudgeItem> = Vec::new();

    // 1. Judge all non-definition code sites (definitions are canonical anchors).
    for s in &sweep.sites {
        if def_paths.contains(&(s.path.clone(), s.line)) && s.kind == "definition" {
            continue;
        }
        let (imports_header, enclosing_signature, context_excerpt) =
            read_context_window(repo, &s.path, s.line);
        judge_items.push(JudgeItem {
            path: s.path.clone(),
            line: s.line,
            site_kind: s.kind.clone(),
            enclosing: s.enclosing.clone(),
            enclosing_signature: enclosing_signature.clone(),
            candidate_guard: s.guard.clone(),
            judge_kind: SiteJudgmentKind::CodeRelevance,
            imports_header: imports_header.clone(),
            context_excerpt: context_excerpt.clone(),
        });
        if s.guard.is_some() {
            judge_items.push(JudgeItem {
                path: s.path.clone(),
                line: s.line,
                site_kind: s.kind.clone(),
                enclosing: s.enclosing.clone(),
                enclosing_signature,
                candidate_guard: s.guard.clone(),
                judge_kind: SiteJudgmentKind::GuardValidity,
                imports_header,
                context_excerpt,
            });
        }
    }

    // 2. Judge all string-literal candidates (live binding vs inert log/copy/test title).
    for s in &sweep.string_sites {
        let (imports_header, enclosing_signature, context_excerpt) =
            read_context_window(repo, &s.path, s.line);
        judge_items.push(JudgeItem {
            path: s.path.clone(),
            line: s.line,
            site_kind: s.kind.clone(),
            enclosing: s.enclosing.clone(),
            enclosing_signature,
            candidate_guard: None,
            judge_kind: SiteJudgmentKind::DynamicStringBinding,
            imports_header,
            context_excerpt,
        });
    }

    let max_total = profile
        .max_state_tokens
        .saturating_add(profile.max_branch_tokens)
        .max(2_048);
    let model_name = profile.model.clone();
    let batches = pack_judge_batches(&model_name, &sweep.symbol, target_def_preview, judge_items, max_total);

    let max_conc = profile.max_concurrency.max(1);
    let mut js: JoinSet<Result<Vec<SiteJudgment>, String>> = JoinSet::new();
    let mut batch_iter = batches.into_iter();

    let spawn_one = |set: &mut JoinSet<Result<Vec<SiteJudgment>, String>>,
                     ev: Arc<Evaluator>,
                     m_name: String,
                     sym: String,
                     def_prev: String,
                     batch: Vec<JudgeItem>,
                     cal: BetaCalibrator,
                     th: f64| {
        set.spawn(async move {
            let req = build_judge_request(&m_name, &sym, &def_prev, &batch);
            let meta = EvalMeta {
                stage: "site-judge",
                navigation: true,
            };
            let resp = ev
                .evaluate(&req, meta, || Ok(()))
                .await
                .map_err(|e| e.to_string())?;
            let mut out = Vec::with_capacity(batch.len());
            for (i, item) in batch.iter().enumerate() {
                if let Some(raw) = resp
                    .answers
                    .get(&format!("j{i}"))
                    .and_then(|a| a.as_probability())
                {
                    let raw_r = round4(raw);
                    let cal_r = round4(cal.calibrate(raw_r));
                    out.push(SiteJudgment {
                        path: item.path.clone(),
                        line: item.line,
                        kind: item.judge_kind,
                        score: cal_r,
                        raw_score: raw_r,
                        verdict: raw_r >= th,
                    });
                }
            }
            Ok(out)
        });
    };

    for _ in 0..max_conc {
        if let Some(batch) = batch_iter.next() {
            spawn_one(
                &mut js,
                evaluator.clone(),
                model_name.clone(),
                sweep.symbol.clone(),
                target_def_preview.to_string(),
                batch,
                calibrator,
                thresh,
            );
        }
    }

    let mut all_judgments: Vec<SiteJudgment> = Vec::new();
    while let Some(res) = js.join_next().await {
        if let Ok(Ok(items)) = res {
            all_judgments.extend(items);
        }
        if let Some(batch) = batch_iter.next() {
            spawn_one(
                &mut js,
                evaluator.clone(),
                model_name.clone(),
                sweep.symbol.clone(),
                target_def_preview.to_string(),
                batch,
                calibrator,
                thresh,
            );
        }
    }

    let mut rel_map: HashMap<(String, usize), &SiteJudgment> = HashMap::new();
    let mut str_map: HashMap<(String, usize), &SiteJudgment> = HashMap::new();
    let mut guard_map: HashMap<(String, usize), &SiteJudgment> = HashMap::new();
    for j in &all_judgments {
        match j.kind {
            SiteJudgmentKind::CodeRelevance => {
                rel_map.insert((j.path.clone(), j.line), j);
            }
            SiteJudgmentKind::DynamicStringBinding => {
                str_map.insert((j.path.clone(), j.line), j);
            }
            SiteJudgmentKind::GuardValidity => {
                guard_map.insert((j.path.clone(), j.line), j);
            }
            SiteJudgmentKind::DeadCode => {}
        }
    }

    let mut guards_verified = 0usize;
    let mut guards_rejected = 0usize;
    let mut kept_code: Vec<CallSite> = Vec::with_capacity(sweep.sites.len());
    for mut s in std::mem::take(&mut sweep.sites) {
        if let Some(gj) = guard_map.get(&(s.path.clone(), s.line)) {
            if gj.verdict {
                guards_verified += 1;
            } else {
                s.guard = None;
                guards_rejected += 1;
            }
        }
        if let Some(rj) = rel_map.get(&(s.path.clone(), s.line)) {
            s.judged = true;
            s.model_score = Some(rj.score);
            s.raw_model_score = Some(rj.raw_score);
            if rj.verdict {
                kept_code.push(s);
            }
        } else {
            // Canonical target definition anchor (kept intact).
            kept_code.push(s);
        }
    }
    sweep.sites = kept_code;
    sweep.total_sites = sweep.sites.len();
    sweep.files_matched = sweep
        .sites
        .iter()
        .map(|s| s.path.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len();
    sweep.judged_by_model = true;

    let mut kept_strings: Vec<CallSite> = Vec::with_capacity(sweep.string_sites.len());
    for mut s in std::mem::take(&mut sweep.string_sites) {
        if let Some(sj) = str_map.get(&(s.path.clone(), s.line)) {
            s.judged = true;
            s.model_score = Some(sj.score);
            s.raw_model_score = Some(sj.raw_score);
            if sj.verdict {
                kept_strings.push(s);
            }
        } else {
            kept_strings.push(s);
        }
    }
    sweep.string_sites = kept_strings;

    let m = evaluator.metrics();
    Ok(JudgedImpactSummary {
        judged_by_model: true,
        model: Some(profile.model.clone()),
        total_code_candidates,
        relevant_code_sites: sweep.sites.len(),
        filtered_code_sites: total_code_candidates.saturating_sub(sweep.sites.len()),
        total_string_candidates,
        live_string_bindings: sweep.string_sites.len(),
        filtered_string_sites: total_string_candidates.saturating_sub(sweep.string_sites.len()),
        guards_verified,
        guards_rejected,
        site_judgments: all_judgments,
        counts: SearchCounts {
            requests: m.requests,
            cache_hits: m.cache_hits,
            inspected_files: total_code_candidates + total_string_candidates,
            input_tokens: m.input_tokens,
            output_tokens: m.output_tokens,
            wall_ms: started.elapsed().as_millis() as u64,
            server_ms: m.server_ms,
        },
    })
}

/// Extract a rich target definition anchor at `target_loc` (`path:line`) including its enclosing
/// struct/impl/class/module header and up to 24 lines of definition body so the decision model
/// can disambiguate overloaded/same-named methods (`parse`, `validate`, `send`, etc.).
pub fn read_target_definition_anchor(
    repo: &RepoFilesystem,
    target_path: &str,
    target_line: usize,
) -> String {
    let Some(text) = repo.read_scan_text(target_path, 512_000) else {
        return format!("// {target_path}:{target_line}");
    };
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.is_empty() {
        return format!("// {target_path}:{target_line}");
    }
    let mut package_hdr: Option<String> = None;
    for l in lines.iter().take(25) {
        let t = l.trim();
        if t.starts_with("package ") || t.starts_with("mod ") {
            package_hdr = Some(t.to_string());
            break;
        }
    }
    let idx = target_line.saturating_sub(1).min(lines.len().saturating_sub(1));
    // Scan up for enclosing impl/trait/class/struct/type header.
    let mut owner_header: Option<String> = None;
    for back in (0..idx).rev().take(160) {
        let t = lines[back].trim();
        if t.starts_with("impl ")
            || t.starts_with("impl<")
            || t.starts_with("pub trait ")
            || t.starts_with("trait ")
            || t.starts_with("export class ")
            || t.starts_with("class ")
            || t.starts_with("type ")
        {
            owner_header = Some(format!("L{}: {t}", back + 1));
            break;
        }
    }
    let hi = (idx + 20).min(lines.len());
    let body = lines[idx..hi]
        .iter()
        .enumerate()
        .map(|(off, l)| format!("{:>4} | {l}", idx + off + 1))
        .collect::<Vec<_>>()
        .join("\n");
    let mut meta_parts = Vec::new();
    if let Some(pkg) = package_hdr {
        meta_parts.push(pkg);
    }
    if let Some(hdr) = owner_header {
        meta_parts.push(format!("enclosing: {hdr}"));
    }
    if meta_parts.is_empty() {
        format!("// {target_path}:{target_line}\n{body}")
    } else {
        format!("// {target_path}:{target_line} ({})\n{body}", meta_parts.join(" | "))
    }
}

/// Apply decision-model semantic judgment to a full `SymbolImpact` packet.
pub async fn judge_symbol_impact(
    repo: &RepoFilesystem,
    impact: &mut SymbolImpact,
    evaluator: Arc<Evaluator>,
    threshold: Option<f64>,
    target_anchor: Option<(&str, usize)>,
) -> Result<JudgedImpactSummary, String> {
    let target_def_preview: String = if let Some((tp, tl)) = target_anchor {
        // Ensure only the requested target definition is excluded as the canonical anchor.
        impact
            .sweep
            .definitions
            .retain(|d| d.path == tp && d.line == tl);
        read_target_definition_anchor(repo, tp, tl)
    } else {
        impact
            .definitions
            .iter()
            .take(2)
            .map(|d| format!("// {}:{}-{}\n{}", d.path, d.start_line, d.end_line, d.source))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let def_clipped: String = target_def_preview.chars().take(1_800).collect();
    let summary = judge_caller_sweep(repo, &mut impact.sweep, &def_clipped, evaluator, threshold).await?;
    impact.judged_by_model = true;
    impact.judgment_summary = Some(summary.clone());
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callers::find_callers;
    use crate::client::build_http_backend;
    use crate::config::{AuthKind, ProfileConfig, ProtocolKind};
    use crate::fs::FilesystemPolicy;
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn model_judge_filters_shadow_symbol_and_inert_string_while_preserving_real_caller() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("src/auth.ts"),
            "export function checkAccess(userId: string): boolean {\n  return userId.length > 0;\n}\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/route.ts"),
            "import { checkAccess } from './auth';\nexport function handle(u: string) {\n  return checkAccess(u);\n}\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/other.ts"),
            "const config = { checkAccess: true };\nconst note = 'checkAccess failed';\n",
        )
        .unwrap();

        let cancelled = Arc::new(AtomicBool::new(false));
        let repo = RepoFilesystem::new(dir.path(), FilesystemPolicy::default(), cancelled.clone())
            .unwrap();
        let mut sweep = find_callers(&repo, "checkAccess", 0);
        // Syntactic recall sees definition + import + real call + unrelated property + string.
        assert!(sweep.sites.len() >= 4);
        assert_eq!(sweep.string_sites.len(), 1);
        assert!(!sweep.judged_by_model);

        let server = MockServer::start().await;
        // Order of judged items: route.ts:1 (import -> 0.96), route.ts:3 (call -> 0.98),
        // other.ts:1 (property -> 0.04), other.ts:2 (string -> 0.06).
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "answers": {
                    "j0": { "type": "noul", "noul": 0.04 },
                    "j1": { "type": "noul", "noul": 0.96 },
                    "j2": { "type": "noul", "noul": 0.98 },
                    "j3": { "type": "noul", "noul": 0.06 }
                },
                "usage": { "input_tokens": 180, "output_tokens": 12 }
            })))
            .mount(&server)
            .await;

        let profile = ProfileConfig {
            protocol: ProtocolKind::SystemOne,
            base_url: format!("{}/v1", server.uri()),
            model: "12b".into(),
            auth: AuthKind::None,
            ..Default::default()
        };
        let backend = build_http_backend(profile.clone(), 32, cancelled.clone()).unwrap();
        let evaluator = Arc::new(Evaluator::new(
            "test".into(),
            profile,
            "test-policy".into(),
            backend,
            None,
            None,
        ));

        let summary = judge_caller_sweep(
            &repo,
            &mut sweep,
            "export function checkAccess(userId: string): boolean",
            evaluator,
            None,
        )
        .await
        .unwrap();

        assert!(summary.judged_by_model);
        assert!(sweep.judged_by_model);
        // Unrelated property in other.ts and inert string were filtered by the decision model!
        assert_eq!(summary.filtered_code_sites, 1);
        assert_eq!(summary.filtered_string_sites, 1);
        assert!(sweep.sites.iter().all(|s| s.path != "src/other.ts"));
        assert!(sweep.string_sites.is_empty());
        assert!(sweep
            .sites
            .iter()
            .any(|s| s.path == "src/route.ts" && s.line == 3 && s.judged && s.model_score == Some(0.98)));
    }

    #[tokio::test]
    async fn model_judge_rejects_invalid_guard_and_keeps_verified_guard() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/f.ts"), "export function runJob() {}\n").unwrap();
        fs::write(
            dir.path().join("src/use.ts"),
            "import { runJob } from './f';\nexport function go() {\n  if (__FLAG__.A >= 2) {\n    runJob();\n  }\n}\n",
        )
        .unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        let repo = RepoFilesystem::new(dir.path(), FilesystemPolicy::default(), cancelled.clone()).unwrap();
        let mut sweep = find_callers(&repo, "runJob", 0);
        assert!(sweep.sites.iter().any(|s| s.line == 4 && s.guard.is_some()));

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(|req: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                let mut answers = serde_json::Map::new();
                if let Some(qs) = body.get("questions").and_then(|v| v.as_object()) {
                    for (k, v) in qs {
                        let txt = v.get("instructions").and_then(|x| x.as_str()).unwrap_or("");
                        // Reject the guard question, accept code relevance!
                        let p = if txt.contains("genuinely gate execution") { 0.08 } else { 0.95 };
                        answers.insert(k.clone(), json!({ "type": "noul", "noul": p }));
                    }
                }
                ResponseTemplate::new(200).set_body_json(json!({
                    "answers": answers,
                    "usage": { "input_tokens": 100, "output_tokens": 6 }
                }))
            })
            .mount(&server)
            .await;

        let profile = ProfileConfig {
            protocol: ProtocolKind::SystemOne,
            base_url: format!("{}/v1", server.uri()),
            model: "12b".into(),
            auth: AuthKind::None,
            ..Default::default()
        };
        let backend = build_http_backend(profile.clone(), 32, cancelled.clone()).unwrap();
        let evaluator = Arc::new(Evaluator::new("t".into(), profile, "p".into(), backend, None, None));
        let summary = judge_caller_sweep(&repo, &mut sweep, "export function runJob()", evaluator, None).await.unwrap();
        assert_eq!(summary.guards_rejected, 1);
        assert_eq!(summary.guards_verified, 0);
        assert!(sweep.sites.iter().find(|s| s.line == 4).unwrap().guard.is_none());
    }
}
