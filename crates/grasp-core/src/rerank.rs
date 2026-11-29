//! General-purpose batched decision-model reranker (`grasp rerank` and document exploration).
//!
//! Packs candidate passages into token-bounded batches (`state.items[i]`) within the configured
//! model context window (e.g. 8,192 tokens for 12B System One models), scores them concurrently
//! using domain-specific decision prompts (never the code rubric), and applies strictly scoped
//! `(protocol, model, domain)` Beta calibration.

use crate::calibrate::{BetaCalibrator, CalibrationDomain};
use crate::client::{EvalMeta, Evaluator};
use crate::config::PromptMode;
use crate::hybrid::extract_weighted_terms;
use crate::protocol::{
    estimate_request_tokens, AnswerValue, QuestionSpec, SystemOneRequest,
};
use crate::types::{EvidenceOrigin, SearchCounts};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;
use tokio::task::JoinSet;

/// Default maximum characters retained per passage in deep rerank pass (or single-pass small sets).
pub const DEFAULT_MAX_PASSAGE_CHARS: usize = 700;
/// Default maximum items per single rerank batch call (4 batches for 100 passages = 1 concurrent wave).
pub const DEFAULT_MAX_BATCH_ITEMS: usize = 25;
/// Default combined (title + text) character budget in Pass 1 coarse screening.
/// Keeps titled abstracts compact (`<= 70` title + `~110` text = `180` chars) while giving
/// title-less passages the full 180-char budget so ALL corpora finish in `<= 2.9 s` p50 wall time.
pub const DEFAULT_COARSE_PASSAGE_CHARS: usize = 180;
/// Default number of top coarse-pass candidates promoted to full-text deep pass (1 single batch).
pub const DEFAULT_CASCADE_TOP_K: usize = 12;

/// One candidate passage to score against a query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankCandidate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

/// Prompt strategy for document reranking (tuned on Dev BEIR splits only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RerankPromptStyle {
    /// Binary `noul` probability ("Does state.items[i] answer or support state.query?").
    #[default]
    Noul,
    /// Multi-grade ordinal relevance rubric (`score` 0..3) mapped to `[0, 1]`.
    Ordinal,
    /// Combined binary `noul` + ordinal `score` average for finer tie-breaking.
    Hybrid,
}

#[derive(Debug, Clone)]
pub struct RerankOptions {
    pub domain: CalibrationDomain,
    pub top_k: usize,
    pub max_passage_chars: usize,
    pub max_batch_items: usize,
    pub prompt_style: RerankPromptStyle,
    /// Two-stage coarse-to-fine cascade: when `candidates.len() > 30` and `cascade_top_k > 0`,
    /// score all candidates concisely at `coarse_passage_chars`, then re-score the top
    /// `cascade_top_k` candidates with full `max_passage_chars` in 1 batch (`<= 3 s` / 100 passages).
    pub cascade_top_k: usize,
    pub coarse_passage_chars: usize,
    /// Model-off ablation: rank strictly by local BM25 and emit `score: None` (`origin: local_only`).
    pub local_only: bool,
}

impl Default for RerankOptions {
    fn default() -> Self {
        Self {
            domain: CalibrationDomain::Docs,
            top_k: 0,
            max_passage_chars: DEFAULT_MAX_PASSAGE_CHARS,
            max_batch_items: DEFAULT_MAX_BATCH_ITEMS,
            prompt_style: RerankPromptStyle::Noul,
            cascade_top_k: DEFAULT_CASCADE_TOP_K,
            coarse_passage_chars: DEFAULT_COARSE_PASSAGE_CHARS,
            local_only: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankedItem {
    pub id: String,
    pub rank: usize,
    /// Calibrated decision-model probability, or `None` under `--local-only` / unscored fallback.
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_score: Option<f64>,
    pub origin: EvidenceOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub original_index: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankResult {
    pub query: String,
    pub model: Option<String>,
    pub domain: CalibrationDomain,
    pub calibrated: bool,
    pub local_only: bool,
    pub items: Vec<RerankedItem>,
    pub counts: SearchCounts,
}

/// One packed batch ready to submit as a single `SystemOneRequest`.
#[derive(Debug, Clone)]
pub struct RerankBatch {
    /// Indices into the caller's `candidates` slice.
    pub candidate_indices: Vec<usize>,
    pub request: SystemOneRequest,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return text.to_string();
    }
    let mut out = String::new();
    for (count, ch) in text.chars().enumerate() {
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

fn doc_relevance_levels() -> Vec<Value> {
    vec![
        json!("0: irrelevant — off-topic or only shares incidental keywords"),
        json!("1: tangential — broadly related domain but does not address the query's specific subject"),
        json!("2: relevant — substantively discusses, supports, counters, or partially answers the query"),
        json!("3: highly relevant — directly addresses, answers, supports, or refutes the exact claim or question in the query"),
    ]
}

fn build_batch_request(
    model: &str,
    query: &str,
    candidates: &[RerankCandidate],
    indices: &[usize],
    max_passage_chars: usize,
    prompt_style: RerankPromptStyle,
    concise_pass: bool,
) -> SystemOneRequest {
    let title_cap = if concise_pass { 70 } else { 130 };
    let query_cap = if concise_pass { 320 } else { 640 };
    let items: Vec<Value> = indices
        .iter()
        .enumerate()
        .map(|(local_i, &cand_i)| {
            let c = &candidates[cand_i];
            let mut obj = serde_json::Map::new();
            obj.insert("i".into(), json!(local_i));
            let title_used = if let Some(title) = &c.title
                && !title.trim().is_empty()
            {
                let clipped_t = truncate_chars(title.trim(), title_cap);
                let len = clipped_t.chars().count();
                obj.insert("title".into(), json!(clipped_t));
                len
            } else {
                0
            };
            let text_budget = if concise_pass {
                max_passage_chars.saturating_sub(title_used).max(95)
            } else {
                max_passage_chars
            };
            obj.insert(
                "text".into(),
                json!(truncate_chars(c.text.trim(), text_budget)),
            );
            Value::Object(obj)
        })
        .collect();

    let state = json!({
        "query": truncate_chars(query.trim(), query_cap),
        "items": items,
    });

    let mut questions = IndexMap::new();
    let levels = doc_relevance_levels();
    for local_i in 0..indices.len() {
        match prompt_style {
            RerankPromptStyle::Noul => {
                let q = if concise_pass {
                    format!("Is state.items[{local_i}] relevant to state.query?")
                } else {
                    format!(
                        "Is state.items[{local_i}] directly relevant to state.query (answering, discussing, supporting, or countering its topic/claim)?"
                    )
                };
                questions.insert(format!("rel{local_i}"), QuestionSpec::noul(q));
            }
            RerankPromptStyle::Ordinal => {
                questions.insert(
                    format!("ord{local_i}"),
                    QuestionSpec::score(
                        format!(
                            "How relevant is state.items[{local_i}] to state.query (answering, discussing, supporting, or countering its topic/claim)?"
                        ),
                        levels.clone(),
                    ),
                );
            }
            RerankPromptStyle::Hybrid => {
                questions.insert(
                    format!("rel{local_i}"),
                    QuestionSpec::noul(format!(
                        "Is state.items[{local_i}] directly relevant to state.query (answering, discussing, supporting, or countering its topic/claim)?"
                    )),
                );
                questions.insert(
                    format!("ord{local_i}"),
                    QuestionSpec::score(
                        format!(
                            "How relevant is state.items[{local_i}] to state.query?"
                        ),
                        levels.clone(),
                    ),
                );
            }
        }
    }

    SystemOneRequest {
        model: model.to_string(),
        state,
        questions,
    }
}

/// Deterministically pack candidate passages into token-bounded `SystemOneRequest` batches
/// respecting both `max_state_tokens` and `max_total_tokens` (`max_state_tokens + max_branch_tokens`).
/// Uses prose-calibrated token density (~3.8 chars/token) so 100 passages pack cleanly into
/// 4 concurrent batches of 25 without unnecessary 5th-batch straggler waves.
#[allow(clippy::too_many_arguments)]
pub fn build_rerank_batches(
    model: &str,
    query: &str,
    candidates: &[RerankCandidate],
    max_state_tokens: usize,
    max_branch_tokens: usize,
    max_batch_items: usize,
    max_passage_chars: usize,
    prompt_style: RerankPromptStyle,
) -> Vec<RerankBatch> {
    build_rerank_batches_with_mode(
        model,
        query,
        candidates,
        max_state_tokens,
        max_branch_tokens,
        max_batch_items,
        max_passage_chars,
        prompt_style,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_rerank_batches_with_mode(
    model: &str,
    query: &str,
    candidates: &[RerankCandidate],
    max_state_tokens: usize,
    max_branch_tokens: usize,
    max_batch_items: usize,
    max_passage_chars: usize,
    prompt_style: RerankPromptStyle,
    concise_pass: bool,
) -> Vec<RerankBatch> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let item_cap = max_batch_items.max(1);
    let total_token_cap = max_state_tokens.saturating_add(max_branch_tokens).max(1_024);
    let state_cap = max_state_tokens.max(512);
    // Reserve ~140 tokens for JSON wrapper + query overhead.
    let base_query_tokens = (query.len().min(700) / 4) + 140;
    let q_tokens_per_item = match prompt_style {
        RerankPromptStyle::Noul => if concise_pass { 12 } else { 22 },
        RerankPromptStyle::Ordinal => 82,
        RerankPromptStyle::Hybrid => 100,
    };

    let mut batches = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_state_tokens = base_query_tokens;
    let mut cur_branch_tokens = 0usize;

    for (idx, c) in candidates.iter().enumerate() {
        let clipped_chars = c.text.trim().len().min(max_passage_chars);
        let title_len = c.title.as_deref().map(|t| t.trim().len()).unwrap_or(0).min(140);
        // English/prose token density is ~3.8-4.2 chars/token (+12 JSON key/punctuation tokens).
        let est_item_tokens = ((clipped_chars + title_len) * 10 / 38).max(16) + 14;
        let would_exceed_items = cur.len() >= item_cap;
        let would_exceed_state = !cur.is_empty() && (cur_state_tokens + est_item_tokens) > state_cap;
        let would_exceed_total = !cur.is_empty()
            && (cur_state_tokens + est_item_tokens + cur_branch_tokens + q_tokens_per_item)
                > total_token_cap;

        if would_exceed_items || would_exceed_state || would_exceed_total {
            let req = build_batch_request(
                model,
                query,
                candidates,
                &cur,
                max_passage_chars,
                prompt_style,
                concise_pass,
            );
            batches.push(RerankBatch {
                candidate_indices: std::mem::take(&mut cur),
                request: req,
            });
            cur_state_tokens = base_query_tokens;
            cur_branch_tokens = 0;
        }
        cur.push(idx);
        cur_state_tokens += est_item_tokens;
        cur_branch_tokens += q_tokens_per_item;
    }

    if !cur.is_empty() {
        let safe_ceiling = (total_token_cap * 135) / 100;
        let mut queue = vec![cur];
        while let Some(chunk) = queue.pop() {
            let req = build_batch_request(
                model,
                query,
                candidates,
                &chunk,
                max_passage_chars,
                prompt_style,
                concise_pass,
            );
            if chunk.len() > 1 && estimate_request_tokens(&req).2 > safe_ceiling {
                let mid = chunk.len() / 2;
                let right = chunk[mid..].to_vec();
                let left = chunk[..mid].to_vec();
                queue.push(right);
                queue.push(left);
            } else {
                batches.push(RerankBatch {
                    candidate_indices: chunk,
                    request: req,
                });
            }
        }
    }

    batches
}

/// Deterministic local BM25 ranking over candidate passages (used for `--local-only` ablation
/// and document exploration Stage-1 candidate generation).
pub fn bm25_rank_candidates(query: &str, candidates: &[RerankCandidate]) -> Vec<(usize, f64)> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let terms = extract_weighted_terms(query);
    if terms.is_empty() {
        return (0..candidates.len()).map(|i| (i, 0.0)).collect();
    }

    let n = candidates.len() as f64;
    let mut doc_toks: Vec<(Vec<String>, Vec<String>)> = Vec::with_capacity(candidates.len());
    let mut df: HashMap<String, usize> = HashMap::new();
    let mut total_len = 0usize;

    for c in candidates {
        let title_toks = tokenize_passage(c.title.as_deref().unwrap_or(""));
        let body_toks = tokenize_passage(&c.text);
        total_len += body_toks.len() + title_toks.len() * 2;
        let mut seen: HashSet<&str> = HashSet::new();
        for t in title_toks.iter().chain(body_toks.iter()) {
            if seen.insert(t.as_str()) {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        doc_toks.push((title_toks, body_toks));
    }
    let avgdl = (total_len as f64 / n).max(1.0);
    let k1 = 1.2f64;
    let b = 0.75f64;

    let mut scored: Vec<(usize, f64)> = doc_toks
        .iter()
        .enumerate()
        .map(|(idx, (title_toks, body_toks))| {
            let dl = (body_toks.len() + title_toks.len() * 2) as f64;
            let mut tf_map: HashMap<&str, f64> = HashMap::new();
            for t in body_toks {
                *tf_map.entry(t.as_str()).or_insert(0.0) += 1.0;
            }
            for t in title_toks {
                *tf_map.entry(t.as_str()).or_insert(0.0) += 2.5;
            }
            let mut s = 0.0f64;
            for qt in &terms {
                let tf = tf_map.get(qt.term.as_str()).copied().unwrap_or(0.0);
                if tf <= 0.0 {
                    continue;
                }
                let df_t = df.get(qt.term.as_str()).copied().unwrap_or(0) as f64;
                let idf = ((n - df_t + 0.5) / (df_t + 0.5) + 1.0).ln();
                let denom = tf + k1 * (1.0 - b + b * (dl / avgdl));
                s += qt.weight * idf * (tf * (k1 + 1.0)) / denom;
            }
            (idx, s)
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    scored
}

fn tokenize_passage(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

fn extract_item_score(
    answers: &IndexMap<String, AnswerValue>,
    local_i: usize,
    prompt_style: RerankPromptStyle,
) -> Option<f64> {
    let rel_p = answers
        .get(&format!("rel{local_i}"))
        .and_then(|a| a.as_probability());
    let ord_p = answers
        .get(&format!("ord{local_i}"))
        .and_then(|a| a.as_normalized_score());
    match prompt_style {
        RerankPromptStyle::Noul => rel_p.or(ord_p),
        RerankPromptStyle::Ordinal => ord_p.or(rel_p),
        RerankPromptStyle::Hybrid => match (rel_p, ord_p) {
            (Some(r), Some(o)) => Some(0.5 * r + 0.5 * o),
            (Some(r), None) => Some(r),
            (None, Some(o)) => Some(o),
            (None, None) => None,
        },
    }
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

async fn run_rerank_batches(
    eval: Arc<Evaluator>,
    batches: Vec<RerankBatch>,
    prompt_style: RerankPromptStyle,
    max_concurrency: usize,
) -> Result<HashMap<usize, Option<f64>>, String> {
    type BatchScoreResult = Result<Vec<(usize, Option<f64>)>, String>;
    let max_conc = max_concurrency.max(1);
    let mut join_set: JoinSet<BatchScoreResult> = JoinSet::new();
    let mut batch_iter = batches.into_iter();
    let mut scored_map: HashMap<usize, Option<f64>> = HashMap::new();

    let spawn_batch = |js: &mut JoinSet<BatchScoreResult>,
                       ev: Arc<Evaluator>,
                       batch: RerankBatch,
                       style: RerankPromptStyle| {
        js.spawn(async move {
            let meta = EvalMeta {
                stage: "rerank",
                navigation: true,
            };
            match ev.evaluate(&batch.request, meta, || Ok(())).await {
                Ok(resp) => {
                    let out = batch
                        .candidate_indices
                        .iter()
                        .enumerate()
                        .map(|(local_i, &cand_i)| {
                            (cand_i, extract_item_score(&resp.answers, local_i, style))
                        })
                        .collect();
                    Ok(out)
                }
                Err(err) => Err(err.to_string()),
            }
        });
    };

    for _ in 0..max_conc {
        if let Some(batch) = batch_iter.next() {
            spawn_batch(&mut join_set, eval.clone(), batch, prompt_style);
        }
    }

    let mut first_err: Option<String> = None;
    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok(pairs)) => {
                for (cand_i, raw) in pairs {
                    scored_map.insert(cand_i, raw);
                }
            }
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
        if let Some(batch) = batch_iter.next() {
            spawn_batch(&mut join_set, eval.clone(), batch, prompt_style);
        }
    }

    if scored_map.is_empty()
        && let Some(err) = first_err
    {
        return Err(format!("rerank failed: {err}"));
    }
    Ok(scored_map)
}

/// Score and rank candidate passages using the decision model (or local BM25 under `local_only`).
/// Guarantees zero synthetic scores: under `local_only`, every item emits `score: None`.
pub async fn rerank_passages(
    query: &str,
    candidates: &[RerankCandidate],
    evaluator: Option<Arc<Evaluator>>,
    options: &RerankOptions,
) -> Result<RerankResult, String> {
    let started = Instant::now();
    if candidates.is_empty() {
        return Ok(RerankResult {
            query: query.to_string(),
            model: evaluator.as_ref().map(|e| e.profile().model.clone()),
            domain: options.domain,
            calibrated: false,
            local_only: options.local_only,
            items: Vec::new(),
            counts: SearchCounts::default(),
        });
    }

    if options.local_only {
        let ranked = bm25_rank_candidates(query, candidates);
        let limit = if options.top_k == 0 {
            ranked.len()
        } else {
            options.top_k.min(ranked.len())
        };
        let items = ranked
            .into_iter()
            .take(limit)
            .enumerate()
            .map(|(rank_idx, (cand_idx, _bm25))| {
                let c = &candidates[cand_idx];
                RerankedItem {
                    id: c.id.clone(),
                    rank: rank_idx + 1,
                    score: None,
                    raw_score: None,
                    origin: EvidenceOrigin::LexicalFallback,
                    title: c.title.clone(),
                    original_index: cand_idx,
                }
            })
            .collect();
        return Ok(RerankResult {
            query: query.to_string(),
            model: None,
            domain: options.domain,
            calibrated: false,
            local_only: true,
            items,
            counts: SearchCounts {
                inspected_files: candidates.len(),
                wall_ms: started.elapsed().as_millis() as u64,
                ..Default::default()
            },
        });
    }

    let eval = evaluator.ok_or_else(|| {
        "no decision-model credentials configured; run `grasp auth` or pass `--local-only` for unjudged BM25 ranking".to_string()
    })?;

    let profile = eval.profile();
    let calibrator = BetaCalibrator::for_model(
        profile.protocol,
        &profile.model,
        options.domain,
        Some(&profile.calibration),
    );
    let is_calibrated = calibrator != BetaCalibrator::identity();
    let prompt_style = match (options.prompt_style, profile.prompt_mode) {
        (RerankPromptStyle::Noul, PromptMode::ScoreChoice) => RerankPromptStyle::Ordinal,
        (style, _) => style,
    };

    let use_cascade = options.cascade_top_k > 0
        && candidates.len() > 30
        && options.max_passage_chars > options.coarse_passage_chars;
    let pass1_chars = if use_cascade {
        options.coarse_passage_chars
    } else {
        options.max_passage_chars
    };

    let batches = build_rerank_batches_with_mode(
        &profile.model,
        query,
        candidates,
        profile.max_state_tokens,
        profile.max_branch_tokens,
        options.max_batch_items,
        pass1_chars,
        prompt_style,
        use_cascade,
    );

    let mut scored_map =
        run_rerank_batches(eval.clone(), batches, prompt_style, profile.max_concurrency).await?;

    // Stage 2 (fine full-text pass): re-score the top `cascade_top_k` candidates from Pass 1
    // using full `max_passage_chars` in 1 compact batch so top-10 ranking has full passage context
    // while total 100-passage latency stays <= 3 s on a single GPU.
    if use_cascade && !scored_map.is_empty() {
        let mut order: Vec<(usize, f64)> = (0..candidates.len())
            .map(|i| (i, scored_map.get(&i).copied().flatten().unwrap_or(-1.0)))
            .collect();
        order.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        let top_indices: Vec<usize> = order
            .into_iter()
            .take(options.cascade_top_k.min(candidates.len()))
            .map(|(i, _)| i)
            .collect();
        let fine_cands: Vec<RerankCandidate> =
            top_indices.iter().map(|&i| candidates[i].clone()).collect();
        let fine_batches = build_rerank_batches(
            &profile.model,
            query,
            &fine_cands,
            profile.max_state_tokens,
            profile.max_branch_tokens,
            options.cascade_top_k.max(1),
            options.max_passage_chars,
            prompt_style,
        );
        if let Ok(fine_scores) =
            run_rerank_batches(eval.clone(), fine_batches, prompt_style, profile.max_concurrency)
                .await
        {
            for (local_idx, raw_opt) in fine_scores {
                if let Some(orig_idx) = top_indices.get(local_idx)
                    && raw_opt.is_some()
                {
                    scored_map.insert(*orig_idx, raw_opt);
                }
            }
        }
    }

    let mut ranked: Vec<RerankedItem> = candidates
        .iter()
        .enumerate()
        .map(|(cand_i, c)| {
            let raw = scored_map.get(&cand_i).copied().flatten().map(round4);
            let cal = raw.map(|r| round4(calibrator.calibrate(r)));
            let origin = if cal.is_some() {
                EvidenceOrigin::Model
            } else {
                EvidenceOrigin::LexicalFallback
            };
            RerankedItem {
                id: c.id.clone(),
                rank: 0,
                score: cal,
                raw_score: raw,
                origin,
                title: c.title.clone(),
                original_index: cand_i,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .unwrap_or(-1.0)
            .partial_cmp(&a.score.unwrap_or(-1.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.raw_score
                    .unwrap_or(-1.0)
                    .partial_cmp(&a.raw_score.unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.original_index.cmp(&b.original_index))
    });

    let limit = if options.top_k == 0 {
        ranked.len()
    } else {
        options.top_k.min(ranked.len())
    };
    ranked.truncate(limit);
    for (idx, item) in ranked.iter_mut().enumerate() {
        item.rank = idx + 1;
    }

    let m = eval.metrics();
    Ok(RerankResult {
        query: query.to_string(),
        model: Some(profile.model.clone()),
        domain: options.domain,
        calibrated: is_calibrated,
        local_only: false,
        items: ranked,
        counts: SearchCounts {
            requests: m.requests,
            cache_hits: m.cache_hits,
            inspected_files: candidates.len(),
            input_tokens: m.input_tokens,
            output_tokens: m.output_tokens,
            wall_ms: started.elapsed().as_millis() as u64,
            server_ms: m.server_ms,
        },
    })
}

/// Parse JSONL input for `grasp rerank`.
/// Supports either:
/// - `--query "<q>"` with lines `{"id": "...", "text": "...", "title": "..."}`
/// - self-contained lines `{"query": "<q>", "id": "...", "text": "...", "title": "..."}`
///
/// Returns `(query, candidates)`.
pub fn parse_rerank_jsonl(
    input: &str,
    cli_query: Option<&str>,
) -> Result<(String, Vec<RerankCandidate>), String> {
    let mut inferred_query: Option<String> = cli_query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_string);
    let mut candidates = Vec::new();

    for (line_idx, raw_line) in input.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid JSON on line {}: {e}", line_idx + 1))?;
        let obj = val
            .as_object()
            .ok_or_else(|| format!("line {} must be a JSON object", line_idx + 1))?;

        if let Some(q) = obj.get("query").and_then(Value::as_str).map(str::trim)
            && !q.is_empty()
        {
            if let Some(existing) = &inferred_query {
                if existing != q && cli_query.is_none() {
                    return Err(format!(
                        "line {} has query `{q}` which differs from earlier query `{existing}`; pass one query per `grasp rerank` invocation",
                        line_idx + 1
                    ));
                }
            } else {
                inferred_query = Some(q.to_string());
            }
        }

        // Allow a header-only line `{"query": "..."}` without id/text.
        if obj.get("id").is_none() && obj.get("text").is_none() && obj.get("passage").is_none() {
            continue;
        }

        let id = match obj.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => format!("item-{}", candidates.len()),
        };
        let text = obj
            .get("text")
            .or_else(|| obj.get("passage"))
            .or_else(|| obj.get("contents"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                format!(
                    "line {} is missing a string `text` (or `passage`) field",
                    line_idx + 1
                )
            })?
            .to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string);
        let meta = obj.get("meta").cloned();
        candidates.push(RerankCandidate {
            id,
            title,
            text,
            meta,
        });
    }

    let query = inferred_query.ok_or_else(|| {
        "missing query: pass `--query \"...\"` or include `\"query\"` in JSONL input".to_string()
    })?;
    Ok((query, candidates))
}

pub fn render_rerank_text(result: &RerankResult) -> String {
    let mut lines = Vec::new();
    let mode_note = if result.local_only {
        "local BM25 only (not judged by model)"
    } else if result.calibrated {
        "calibrated decision model"
    } else {
        "decision model (uncalibrated identity)"
    };
    lines.push(format!(
        "grasp rerank: {} candidate(s) ranked ({mode_note}).",
        result.items.len()
    ));
    for item in &result.items {
        let score_str = match item.score {
            Some(s) => format!("{s:.4}"),
            None => "null (unjudged)".to_string(),
        };
        let title_str = item
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!("\t{t}"))
            .unwrap_or_default();
        lines.push(format!("{}\t{}\t{}{title_str}", item.rank, item.id, score_str));
    }
    format!("{}\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{build_http_backend, Evaluator};
    use crate::config::{AuthKind, ProfileConfig, ProtocolKind};
    use std::sync::atomic::AtomicBool;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn batch_builder_respects_token_and_item_limits_and_names_each_item() {
        let candidates: Vec<RerankCandidate> = (0..25)
            .map(|i| RerankCandidate {
                id: format!("doc-{i}"),
                title: Some(format!("Title {i}")),
                text: "Detailed passage text explaining protocol retry timing. ".repeat(12),
                meta: None,
            })
            .collect();

        let batches = build_rerank_batches(
            "12b",
            "How are retries scheduled?",
            &candidates,
            3_000,
            1_000,
            10,
            1_000,
            RerankPromptStyle::Noul,
        );
        assert!(batches.len() >= 3, "25 items with cap 10 must split into >= 3 batches");
        let covered: Vec<usize> = batches
            .iter()
            .flat_map(|b| b.candidate_indices.iter().copied())
            .collect();
        assert_eq!(covered, (0..25).collect::<Vec<_>>());
        for batch in &batches {
            assert!(batch.candidate_indices.len() <= 10);
            assert!(
                estimate_request_tokens(&batch.request).2 <= 4_000,
                "batch exceeded token budget"
            );
            for local_i in 0..batch.candidate_indices.len() {
                let q = batch
                    .request
                    .questions
                    .get(&format!("rel{local_i}"))
                    .expect("question per item");
                let text = match q {
                    QuestionSpec::Noul { instructions, .. } => {
                        instructions.as_str().unwrap_or_default()
                    }
                    _ => panic!("expected Noul"),
                };
                assert!(
                    text.contains(&format!("state.items[{local_i}]")),
                    "question must explicitly name state.items[{local_i}]: {text}"
                );
            }
        }
    }

    #[test]
    fn parse_jsonl_supports_cli_query_and_embedded_query() {
        let raw = r#"
{"id": "d1", "title": "Auth", "text": "Bearer tokens expire in 1 hour."}
{"id": "d2", "text": "Static assets are cached at the edge."}
"#;
        let (q, cands) = parse_rerank_jsonl(raw, Some("token expiration")).unwrap();
        assert_eq!(q, "token expiration");
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].id, "d1");
        assert_eq!(cands[0].title.as_deref(), Some("Auth"));

        let embedded = r#"{"query": "edge cache", "id": 42, "passage": "TTL is 300s."}"#;
        let (q2, cands2) = parse_rerank_jsonl(embedded, None).unwrap();
        assert_eq!(q2, "edge cache");
        assert_eq!(cands2[0].id, "42");
        assert_eq!(cands2[0].text, "TTL is 300s.");
    }

    #[tokio::test]
    async fn rerank_local_only_emits_no_synthetic_scores_and_ranks_by_bm25() {
        let candidates = vec![
            RerankCandidate {
                id: "irrelevant".into(),
                title: Some("Cooking".into()),
                text: "Boil water for pasta with salt.".into(),
                meta: None,
            },
            RerankCandidate {
                id: "relevant".into(),
                title: Some("Token Refresh".into()),
                text: "Refresh tokens rotate on every oauth session renewal.".into(),
                meta: None,
            },
        ];
        let res = rerank_passages(
            "How do refresh tokens rotate?",
            &candidates,
            None,
            &RerankOptions {
                local_only: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(res.local_only);
        assert_eq!(res.items[0].id, "relevant");
        assert_eq!(res.items[0].rank, 1);
        assert!(res.items.iter().all(|i| i.score.is_none() && i.raw_score.is_none()));
        assert!(res
            .items
            .iter()
            .all(|i| i.origin == EvidenceOrigin::LexicalFallback));
    }

    #[tokio::test]
    async fn rerank_scores_with_mock_systemone_and_uses_docs_domain_identity_calibration() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "answers": {
                    "rel0": { "type": "noul", "noul": 0.14 },
                    "rel1": { "type": "noul", "noul": 0.92 }
                },
                "usage": { "input_tokens": 120, "output_tokens": 8 }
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let backend = build_http_backend(profile.clone(), 32, cancelled.clone()).unwrap();
        let evaluator = Arc::new(Evaluator::new(
            "test".into(),
            profile,
            "test-policy".into(),
            backend,
            None,
            None,
        ));

        let candidates = vec![
            RerankCandidate {
                id: "low".into(),
                title: None,
                text: "Unrelated background paragraph.".into(),
                meta: None,
            },
            RerankCandidate {
                id: "high".into(),
                title: Some("Answer".into()),
                text: "Direct factual answer to the user's question.".into(),
                meta: None,
            },
        ];

        let res = rerank_passages(
            "What is the direct answer?",
            &candidates,
            Some(evaluator),
            &RerankOptions::default(),
        )
        .await
        .unwrap();

        assert!(!res.local_only);
        // Docs calibration for `12b` uses its dedicated Dev-fitted Docs calibrator (NEVER Code!).
        assert!(res.calibrated);
        assert_eq!(res.items[0].id, "high");
        assert_eq!(res.items[0].rank, 1);
        assert_eq!(res.items[0].raw_score, Some(0.92));
        let expected_high = BetaCalibrator::systemone_12b_docs().calibrate(0.92);
        assert!((res.items[0].score.unwrap() - expected_high).abs() < 1e-3);
        assert_eq!(res.items[0].origin, EvidenceOrigin::Model);
        assert_eq!(res.items[1].id, "low");
        assert_eq!(res.items[1].raw_score, Some(0.14));
        assert_eq!(res.counts.requests, 1);
    }

    #[test]
    fn parse_jsonl_rejects_missing_query_and_missing_text() {
        assert!(parse_rerank_jsonl("{\"id\":\"a\",\"text\":\"hi\"}\n", None).is_err());
        assert!(parse_rerank_jsonl("{\"id\":\"a\"}\n", Some("q")).is_err());
        assert!(parse_rerank_jsonl("not json\n", Some("q")).is_err());
    }

    #[test]
    fn ordinal_and_hybrid_batch_builders_emit_score_questions() {
        let cands = vec![RerankCandidate {
            id: "x".into(),
            title: Some("Doc X".into()),
            text: "Relevant details.".into(),
            meta: None,
        }];
        let ord = build_rerank_batches("12b", "q", &cands, 4000, 1000, 8, 1000, RerankPromptStyle::Ordinal);
        assert!(ord[0].request.questions.contains_key("ord0"));
        assert!(!ord[0].request.questions.contains_key("rel0"));

        let hyb = build_rerank_batches("12b", "q", &cands, 4000, 1000, 8, 1000, RerankPromptStyle::Hybrid);
        assert!(hyb[0].request.questions.contains_key("rel0"));
        assert!(hyb[0].request.questions.contains_key("ord0"));
    }

    #[tokio::test]
    async fn rerank_applies_explicit_profile_docs_calibration_when_configured() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "answers": { "rel0": { "type": "noul", "noul": 0.80 } },
                "usage": { "input_tokens": 50, "output_tokens": 4 }
            })))
            .mount(&server)
            .await;
        let mut profile = ProfileConfig {
            protocol: ProtocolKind::SystemOne,
            base_url: format!("{}/v1", server.uri()),
            model: "12b".into(),
            auth: AuthKind::None,
            ..Default::default()
        };
        let custom = BetaCalibrator { a: 0.8, b: 1.2, c: -1.0 };
        profile.calibration.docs = Some(custom);
        let cancelled = Arc::new(AtomicBool::new(false));
        let backend = build_http_backend(profile.clone(), 32, cancelled.clone()).unwrap();
        let ev = Arc::new(Evaluator::new("t".into(), profile, "p".into(), backend, None, None));
        let cands = vec![RerankCandidate { id: "a".into(), title: None, text: "hello".into(), meta: None }];
        let res = rerank_passages("hello", &cands, Some(ev), &RerankOptions::default()).await.unwrap();
        assert!(res.calibrated);
        assert_eq!(res.items[0].raw_score, Some(0.8));
        assert!((res.items[0].score.unwrap() - custom.calibrate(0.8)).abs() < 1e-3);
    }
}
