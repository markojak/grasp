use crate::client::{
    EvalError, EvalMeta, Evaluator, PHASE_ASSESSING, PHASE_DISCOVERING, PHASE_FINALIZING,
    PHASE_SELECTING,
};
use crate::config::{PromptMode, RetrievalStrategy};
use crate::file_types::{classify_file, FileType};
use crate::fs::{FilesystemPolicy, RepoFilesystem, Snapshot, SnapshotOutcome, MAX_ENTRIES};
use crate::hybrid::{
    build_hybrid_plan, extract_weighted_terms, find_discovered_symbol_peers, find_package_siblings,
    find_ranked_outgoing_imports, find_reverse_importers, package_prefix, query_mentions_tests,
};
use crate::prompts::{
    build_batched_assessment_request, build_navigation_request, decl_summaries_from_ranges,
    parse_batched_assessment, DirContentSample, DirEntrySummary, DirectoryPreview, DonorEvidence,
    FilePreview, NavigationItem, NavigationPayload, RelationAnchor,
};
use crate::protocol::{estimate_request_tokens, estimate_state_tokens};
use crate::selection::{
    select_file, select_files_batched, SelectionOutcome, SOURCE_BATCH_LIMIT,
    WHOLE_FILE_CONTEXT_BYTES,
};
use crate::syntax::{build_file_preview, inspect_source, DEFAULT_MAX_UNIT_BYTES};
use crate::types::{
    EvidenceOrigin, FileEvidence, IssueCount, ProgressSnapshot, RepositoryContext, RetrievalResult,
    RetrievalStatus, SearchCounts,
};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::task::JoinSet;

pub const NAVIGATION_BYTE_BUDGET: usize = 8_000_000;
const MINIMUM_POSITIVE_FLOOD: usize = 32;
// Cap Stage-1 navigation batches at 4 items with 2,400-byte previews: keeps 12B attention
// sharp on every file (preventing score collapse on compact manifests/configs) while compact
// JSON payloads still cut Stage-1 tokens ~30% vs verbose schemas.
const MAX_NAV_BATCH_ITEMS: usize = 4;
const FILE_PREVIEW_BUDGET_BYTES: usize = 2_400;
const DIR_CONTENT_BUDGET_BYTES: usize = 1_800;
const MAX_DONOR_EVIDENCE_TOKENS: usize = 1_800;

// Hybrid discovery & deep-selection bounds calibrated on the Pareto frontier of recall & latency.
const HYBRID_FILE_SEEDS: usize = 44;
const HYBRID_CONCEPTUAL_DIRS: usize = 10;
const HYBRID_REV_CALLER_CAP: usize = 6;
const HYBRID_OUTGOING_IMPORT_CAP: usize = 12;
const HYBRID_PKG_SIBLING_CAP: usize = 12;
const MAX_ASSESS_FILES: usize = 12;
const MAX_DEEP_SELECT_FILES: usize = 8;
const MAX_FOLLOWUP_FILES: usize = 1;
const MAX_PRE_RANK_CANDIDATES: usize = 24;
const MAX_RETURNED_FILES: usize = 20;
const ASSESS_BATCH_SIZE: usize = 12;
const MAX_FILES_PRIMARY_PKG: usize = 10;
const MAX_FILES_SECONDARY_PKG: usize = 4;

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub root: std::path::PathBuf,
    pub query: String,
    pub policy: FilesystemPolicy,
    /// Optional explicit symbols for 100%-exhaustive AST/comment-filtered caller sweeps.
    pub callers: Vec<String>,
    /// When true, also run exhaustive caller sweeps for the primary symbols discovered in top results.
    pub exhaustive: bool,
    /// Optional cap on returned files (`--max-files N`).
    pub max_files: Option<usize>,
    /// Fast low-latency semantic mode (~5-8s cold: 16 seeds, single Stage-1 wave, top-4 Stage 3).
    pub fast: bool,
}

#[derive(Debug, Clone)]
struct Candidate {
    path: String,
    content_hash: String,
    score: f64,
    lexical_score: f64,
}

pub async fn retrieve<P>(
    options: SearchOptions,
    evaluator: Arc<Evaluator>,
    cancelled: Arc<AtomicBool>,
    mut on_progress: P,
) -> Result<RetrievalResult, EvalError>
where
    P: FnMut(ProgressSnapshot),
{
    let started = Instant::now();
    let repo = Arc::new(
        RepoFilesystem::new(&options.root, options.policy.clone(), cancelled.clone()).map_err(
            |e| EvalError::InvalidRoot {
                path: options.root.display().to_string(),
                message: e.to_string(),
            },
        )?,
    );

    // Pure document exploration (`--only docs`): route to heading-aware document chunker +
    // document-specific decision prompts (never the code rubric!).
    if options.policy.only.len() == 1 && options.policy.only[0] == FileType::Docs {
        return crate::docs::retrieve_documents(
            &repo,
            &options.query,
            Some(evaluator),
            options.fast,
            false,
            options.max_files.unwrap_or(0),
        )
        .await
        .map_err(|message| EvalError::Provider {
            status: None,
            message,
            split_eligible: false,
        });
    }

    let profile = evaluator.profile().clone();
    let thresholds = profile.thresholds;
    let max_state_tokens = profile.max_state_tokens;
    let prompt_mode = profile.prompt_mode;
    let strategy = profile.strategy;
    let model = profile.model.clone();
    let fanout = profile
        .max_concurrency
        .clamp(1, 16)
        .min(evaluator.max_requests().max(1));

    let mut issues: BTreeMap<String, usize> = BTreeMap::new();
    let mut provider_failure: Option<String> = None;
    let mut inspected_files: HashSet<String> = HashSet::new();
    let mut progress_bytes: u64 = 0;
    let mut stop = false;

    let mut candidates: HashMap<String, Candidate> = HashMap::new();
    let mut previews: HashMap<String, FilePreview> = HashMap::new();
    let mut first_selections: HashMap<String, (String, SelectionOutcome)> = HashMap::new();
    let mut nav_bytes: usize = 0;
    let mut positive_scores_seen: usize = 0;
    let mut strong_score_seen = false;
    let mut confident_source_seen = false;

    fn record_issue(
        issues: &mut BTreeMap<String, usize>,
        provider_failure: &mut Option<String>,
        stop_flag: &mut bool,
        kind: &str,
        count: usize,
        msg: Option<String>,
    ) {
        if (kind == "provider" || kind == "payload-too-large") && provider_failure.is_none() {
            *provider_failure = msg;
        }
        *issues.entry(kind.to_string()).or_insert(0) += count;
        if matches!(
            kind,
            "authentication"
                | "endpoint_offline"
                | "request-limit"
                | "cancelled"
                | "interrupted"
                | "low_confidence_budget"
        ) {
            *stop_flag = true;
        }
    }

    struct NavScoreCtx<'a, P2> {
        query: &'a str,
        model: &'a str,
        prompt_mode: PromptMode,
        max_state_tokens: usize,
        fanout: usize,
        repo: &'a Arc<RepoFilesystem>,
        evaluator: &'a Arc<Evaluator>,
        cancelled: &'a Arc<AtomicBool>,
        nav_bytes: &'a mut usize,
        positive_scores_seen: &'a mut usize,
        strong_score_seen: &'a mut bool,
        confident_source_seen: &'a mut bool,
        thresholds: crate::config::Thresholds,
        stop: &'a mut bool,
        issues: &'a mut BTreeMap<String, usize>,
        provider_failure: &'a mut Option<String>,
        on_progress: &'a mut P2,
        inspected_count: usize,
        progress_bytes: u64,
    }

    /// Score NavigationItems in token-budgeted batches with bounded async fan-out,
    /// automatic batch halving on payload/transient failures, and single-item preview shrinking.
    async fn score_navigation_items<P2: FnMut(ProgressSnapshot)>(
        items: Vec<NavigationItem>,
        anchor: Option<&RelationAnchor>,
        ctx: &mut NavScoreCtx<'_, P2>,
    ) -> Vec<(NavigationItem, f64)> {
        let mut batches: VecDeque<(usize, Vec<NavigationItem>, bool)> = VecDeque::new();
        let mut current: Vec<NavigationItem> = Vec::new();
        let mut next_seq = 0usize;

        for mut item in items {
            let probe_single = build_navigation_request(
                ctx.model,
                ctx.prompt_mode,
                ctx.query,
                std::slice::from_ref(&item),
                anchor,
            );
            let (single_toks, _, _) = estimate_request_tokens(&probe_single);
            if single_toks > ctx.max_state_tokens {
                shrink_nav_item(&mut item, 1_600);
            }
            if !current.is_empty() {
                if current.len() >= MAX_NAV_BATCH_ITEMS {
                    batches.push_back((next_seq, std::mem::take(&mut current), false));
                    next_seq += 1;
                } else {
                    let mut candidate_batch = current.clone();
                    candidate_batch.push(item.clone());
                    let probe = build_navigation_request(
                        ctx.model,
                        ctx.prompt_mode,
                        ctx.query,
                        &candidate_batch,
                        anchor,
                    );
                    let (st, br, total) = estimate_request_tokens(&probe);
                    if st > ctx.max_state_tokens
                        || st + br > ctx.max_state_tokens + 1_100
                        || total > ctx.max_state_tokens + 2_200
                    {
                        batches.push_back((next_seq, std::mem::take(&mut current), false));
                        next_seq += 1;
                    }
                }
            }
            current.push(item);
        }
        if !current.is_empty() {
            batches.push_back((next_seq, current, false));
        }

        let mut ordered_results: Vec<(usize, Vec<(NavigationItem, f64)>)> = Vec::new();
        let stage = if anchor.is_some() { "anchor" } else { "discover" };

        while !batches.is_empty() && !*ctx.stop && !ctx.cancelled.load(Ordering::Relaxed) {
            let mut wave: Vec<(usize, Vec<NavigationItem>, bool)> = Vec::new();
            while wave.len() < ctx.fanout
                && let Some(entry) = batches.pop_front()
            {
                let req = build_navigation_request(
                    ctx.model,
                    ctx.prompt_mode,
                    ctx.query,
                    &entry.1,
                    anchor,
                );
                let req_bytes = serde_json::to_vec(&req).map(|v| v.len()).unwrap_or(0);
                let over_flood_budget = *ctx.positive_scores_seen >= MINIMUM_POSITIVE_FLOOD
                    && *ctx.nav_bytes + req_bytes > NAVIGATION_BYTE_BUDGET;
                let over_hard_nav_budget = *ctx.nav_bytes + req_bytes > NAVIGATION_BYTE_BUDGET * 2;
                if !*ctx.confident_source_seen && (over_flood_budget || over_hard_nav_budget) {
                    *ctx.issues.entry("low_confidence_budget".into()).or_insert(0) += 1;
                    *ctx.stop = true;
                    break;
                }
                *ctx.nav_bytes += req_bytes;
                wave.push(entry);
            }
            if wave.is_empty() {
                break;
            }

            let mut join_set = JoinSet::new();
            for (seq, batch, shrunk) in wave {
                let req =
                    build_navigation_request(ctx.model, ctx.prompt_mode, ctx.query, &batch, anchor);
                let eval = ctx.evaluator.clone();
                let repo = ctx.repo.clone();
                let donors: Vec<(String, String)> = batch
                    .iter()
                    .flat_map(|it| it.donor_hashes.iter().cloned())
                    .collect();
                join_set.spawn(async move {
                    let res = eval
                        .evaluate_scores(
                            &req,
                            EvalMeta {
                                stage,
                                navigation: true,
                            },
                            || {
                                for (p, h) in &donors {
                                    if repo.is_unchanged(p, h).is_none() {
                                        return Err(EvalError::SourceInvalid);
                                    }
                                }
                                Ok(())
                            },
                        )
                        .await;
                    (seq, batch, shrunk, res)
                });
            }

            let mut wave_outcomes = Vec::new();
            while let Some(joined) = join_set.join_next().await {
                if let Ok(item) = joined {
                    wave_outcomes.push(item);
                }
            }
            wave_outcomes.sort_by_key(|(seq, _, _, _)| *seq);

            for (seq, mut batch, shrunk, res) in wave_outcomes {
                match res {
                    Ok(scores) => {
                        (ctx.on_progress)(ProgressSnapshot {
                            files: ctx.inspected_count,
                            bytes: ctx.progress_bytes,
                            requests: ctx.evaluator.metrics().requests,
                        });
                        let mut group_scored = Vec::with_capacity(batch.len());
                        for (i, item) in batch.into_iter().enumerate() {
                            let s = scores.get(&format!("q{i}")).copied().unwrap_or(0.0);
                            if s >= ctx.thresholds.weak_ceiling {
                                *ctx.strong_score_seen = true;
                            }
                            if s > ctx.thresholds.admit {
                                *ctx.positive_scores_seen += 1;
                            }
                            group_scored.push((item, s));
                        }
                        ordered_results.push((seq, group_scored));
                    }
                    Err(err) if err.is_split_eligible() && batch.len() > 1 => {
                        let mid = batch.len().div_ceil(2);
                        let right = batch.split_off(mid);
                        batches.push_front((seq, right, shrunk));
                        batches.push_front((seq, batch, shrunk));
                    }
                    Err(EvalError::PayloadTooLarge { .. }) if !shrunk && batch.len() == 1 => {
                        shrink_nav_item(&mut batch[0], 1_200);
                        batches.push_front((seq, batch, true));
                    }
                    Err(EvalError::SourceInvalid) => {}
                    Err(err) => {
                        let kind = err.kind_str().to_string();
                        if matches!(
                            err,
                            EvalError::Provider { .. } | EvalError::PayloadTooLarge { .. }
                        ) && ctx.provider_failure.is_none()
                        {
                            *ctx.provider_failure = Some(err.to_string());
                        }
                        let is_provider = kind == "provider";
                        *ctx.issues.entry(kind).or_insert(0) += 1;
                        if err.is_terminal()
                            || (is_provider
                                && ctx.issues.get("provider").copied().unwrap_or(0) >= 3
                                && ctx.evaluator.metrics().input_tokens == 0)
                        {
                            *ctx.stop = true;
                        }
                    }
                }
            }
        }

        ordered_results.sort_by_key(|(seq, _)| *seq);
        ordered_results
            .into_iter()
            .flat_map(|(_, items)| items)
            .collect()
    }

    // -------------------------------------------------------------------------
    // Stage 1: Discovery (Hybrid BM25+Symbol+Import vs Hierarchical BFS)
    // -------------------------------------------------------------------------
    evaluator.set_phase(PHASE_DISCOVERING);
    let mut bm25_fallback_seeds: Vec<(String, String)> = Vec::new();
    let mut promoted_orchestrators: HashSet<String> = HashSet::new();
    let mut lexical_match_files = 0usize;
    let mut caller_sweeps: Vec<crate::callers::CallerSweep> = Vec::new();
    let mut all_discover_raw: HashMap<String, f64> = HashMap::new();
    let mut all_code_paths: Vec<String> = Vec::new();
    match strategy {
        RetrievalStrategy::Hybrid => {
            let seed_budget = if options.fast { 16 } else { HYBRID_FILE_SEEDS };
            let dir_budget = if options.fast { 4 } else { HYBRID_CONCEPTUAL_DIRS };
            let plan = build_hybrid_plan(
                &repo,
                &options.query,
                seed_budget,
                dir_budget,
            );
            lexical_match_files = plan.lexical_match_files;
            all_code_paths = plan
                .all_eligible_paths
                .iter()
                .filter(|p| crate::callers::is_code_scannable(p))
                .cloned()
                .collect();
            // Run 100%-exhaustive AST/comment-filtered caller sweeps when `--callers <SYM>` is
            // passed OR when the query explicitly asks for callers/references/impact of literal
            // identifiers (0 model calls, <400 ms even on 97k-file repos).
            let mut sweep_syms: Vec<String> = options.callers.clone();
            if sweep_syms.is_empty() && crate::callers::query_asks_exhaustive_callers(&options.query)
            {
                sweep_syms = crate::callers::extract_literal_identifiers(&options.query)
                    .into_iter()
                    .take(3)
                    .collect();
            }
            if !sweep_syms.is_empty() {
                let scanned_n = all_code_paths.len();
                for sym in sweep_syms {
                    let sw = crate::callers::find_callers_in_paths(
                        &repo, &all_code_paths, scanned_n, &sym, 0,
                    );
                    if sw.total_sites > 0 {
                        caller_sweeps.push(sw);
                    }
                }
            }
            let mut lexical_scores: HashMap<String, f64> = HashMap::new();
            let mut scored_file_paths: HashSet<String> = HashSet::new();

            let asks_tests_seed = query_mentions_tests(&options.query);
            for seed in &plan.file_seeds {
                let p_low = seed.snapshot.path.to_ascii_lowercase();
                let is_t = p_low.contains(".test.")
                    || p_low.contains(".spec.")
                    || p_low.contains("/__tests__/");
                if (asks_tests_seed || !is_t) && bm25_fallback_seeds.len() < 5 {
                    bm25_fallback_seeds
                        .push((seed.snapshot.path.clone(), seed.snapshot.content_hash.clone()));
                }
            }

            // 1a. Build previews in parallel for all lexical+symbol seed files.
            let seed_pairs: Vec<(Snapshot, f64, FilePreview)> = plan
                .file_seeds
                .into_par_iter()
                .map(|seed| {
                    let fp = build_nav_file_preview(&seed.snapshot, &options.query);
                    (seed.snapshot, seed.score, fp)
                })
                .collect();

            let mut seed_nav_items = Vec::with_capacity(seed_pairs.len());
            let mut file_hashes: HashMap<String, String> = HashMap::new();
            for (snap, lex_score, fp) in seed_pairs {
                if inspected_files.insert(snap.path.clone()) {
                    progress_bytes = progress_bytes.saturating_add(snap.source.len() as u64);
                }
                lexical_scores.insert(snap.path.clone(), lex_score);
                scored_file_paths.insert(snap.path.clone());
                file_hashes.insert(snap.path.clone(), snap.content_hash.clone());
                previews.insert(snap.path.clone(), fp.clone());
                seed_nav_items.push(NavigationItem {
                    path: snap.path.clone(),
                    payload: NavigationPayload::File { file_preview: fp },
                    donor_hashes: vec![(snap.path, snap.content_hash)],
                });
            }

            on_progress(ProgressSnapshot {
                files: inspected_files.len(),
                bytes: progress_bytes,
                requests: evaluator.metrics().requests,
            });

            if !seed_nav_items.is_empty() && !stop {
                let mut nav_ctx = NavScoreCtx {
                    query: &options.query,
                    model: &model,
                    prompt_mode,
                    max_state_tokens,
                    fanout,
                    repo: &repo,
                    evaluator: &evaluator,
                    cancelled: &cancelled,
                    nav_bytes: &mut nav_bytes,
                    positive_scores_seen: &mut positive_scores_seen,
                    strong_score_seen: &mut strong_score_seen,
                    confident_source_seen: &mut confident_source_seen,
                    thresholds,
                    stop: &mut stop,
                    issues: &mut issues,
                    provider_failure: &mut provider_failure,
                    on_progress: &mut on_progress,
                    inspected_count: inspected_files.len(),
                    progress_bytes,
                };
                let classified = score_navigation_items(seed_nav_items, None, &mut nav_ctx).await;

                for (item, score) in classified {
                    if let NavigationPayload::File { .. } = item.payload {
                        all_discover_raw
                            .entry(item.path.clone())
                            .and_modify(|s| *s = s.max(score))
                            .or_insert(score);
                    }
                    if let NavigationPayload::File { .. } = item.payload
                        && score > thresholds.admit
                        && let Some(hash) = file_hashes.get(&item.path)
                    {
                        candidates.insert(
                            item.path.clone(),
                            Candidate {
                                path: item.path.clone(),
                                content_hash: hash.clone(),
                                score,
                                lexical_score: lexical_scores
                                    .get(&item.path)
                                    .copied()
                                    .unwrap_or(0.0),
                            },
                        );
                    }
                }

                // 1b. Conceptual directory fallback ONLY when Seed 1 produced fewer than 3 strong hits.
                let strong_cutoff = (thresholds.source_display + 0.15).min(0.95);
                let strong_file_hits = candidates
                    .values()
                    .filter(|c| c.score >= strong_cutoff)
                    .count();
                let mut extra_dirs: Vec<String> = Vec::new();
                if strong_file_hits < 3 && !plan.conceptual_dirs.is_empty() && !stop {
                    let mut dir_items = Vec::new();
                    for dir in &plan.conceptual_dirs {
                        if let Some(dp) = preview_directory(&repo, dir) {
                            dir_items.push(NavigationItem {
                                path: dir.clone(),
                                payload: NavigationPayload::Directory { child_preview: dp },
                                donor_hashes: Vec::new(),
                            });
                        }
                    }
                    if !dir_items.is_empty() {
                        let mut nav_ctx = NavScoreCtx {
                            query: &options.query,
                            model: &model,
                            prompt_mode,
                            max_state_tokens,
                            fanout,
                            repo: &repo,
                            evaluator: &evaluator,
                            cancelled: &cancelled,
                            nav_bytes: &mut nav_bytes,
                            positive_scores_seen: &mut positive_scores_seen,
                            strong_score_seen: &mut strong_score_seen,
                            confident_source_seen: &mut confident_source_seen,
                            thresholds,
                            stop: &mut stop,
                            issues: &mut issues,
                            provider_failure: &mut provider_failure,
                            on_progress: &mut on_progress,
                            inspected_count: inspected_files.len(),
                            progress_bytes,
                        };
                        for (item, score) in
                            score_navigation_items(dir_items, None, &mut nav_ctx).await
                        {
                            if score >= thresholds.weak_ceiling {
                                extra_dirs.push(item.path);
                            }
                        }
                    }
                }

                // 1c. Bidirectional local + workspace import expansion from top admitted files
                // (outgoing imports AND reverse callers importing our top hits — zero model calls!).
                let mut extra_paths: Vec<String> = Vec::new();
                let mut top_admitted: Vec<&Candidate> = candidates.values().collect();
                top_admitted.sort_by(|a, b| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| {
                            b.lexical_score
                                .partial_cmp(&a.lexical_score)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .then_with(|| a.path.cmp(&b.path))
                });
                let top_target_set: HashSet<String> = top_admitted
                    .iter()
                    .take(8)
                    .map(|c| c.path.clone())
                    .collect();

                // Prioritize direct ranked outgoing imports (with 1-hop barrel unwrapping) AND
                // round-robin co-located siblings in the top confirmed packages first.
                let top_source_pairs: Vec<(String, String)> = top_admitted
                    .iter()
                    .take(8)
                    .map(|c| (c.path.clone(), c.content_hash.clone()))
                    .collect();
                let out_imports = find_ranked_outgoing_imports(
                    &repo,
                    &top_source_pairs,
                    &scored_file_paths,
                    &plan.all_eligible_paths,
                    &options.query,
                    HYBRID_OUTGOING_IMPORT_CAP,
                );
                for imported in out_imports {
                    if scored_file_paths.insert(imported.clone()) {
                        extra_paths.push(imported);
                    }
                }

                let confirmed_paths: Vec<String> = top_admitted
                    .iter()
                    .take(8)
                    .filter(|c| c.score >= thresholds.weak_ceiling)
                    .map(|c| c.path.clone())
                    .collect();
                let pkg_siblings = find_package_siblings(
                    &repo,
                    &confirmed_paths,
                    &scored_file_paths,
                    &plan.all_eligible_paths,
                    &options.query,
                    HYBRID_PKG_SIBLING_CAP,
                );
                for sib in pkg_siblings {
                    if scored_file_paths.insert(sib.clone()) {
                        extra_paths.push(sib);
                    }
                }

                let rev_callers = find_reverse_importers(
                    &repo,
                    &top_target_set,
                    &scored_file_paths,
                    &plan.all_eligible_paths,
                    &options.query,
                    HYBRID_REV_CALLER_CAP,
                );
                for caller in rev_callers {
                    if scored_file_paths.insert(caller.clone()) {
                        extra_paths.push(caller);
                    }
                }

                // Pseudo-relevance discovered-symbol peers (finds cross-package files
                // implementing the same rare hook/protocol discovered inside top admitted files).
                let sym_peers = find_discovered_symbol_peers(
                    &repo,
                    &top_source_pairs,
                    &scored_file_paths,
                    &plan.all_eligible_paths,
                    &options.query,
                    6,
                );
                for peer in sym_peers {
                    if scored_file_paths.insert(peer.clone()) {
                        extra_paths.push(peer);
                    }
                }

                // Also pull up to 4 top-level files from any strongly-scored conceptual directory.
                for dir in extra_dirs.into_iter().take(2) {
                    let listing = repo.list_dir(&dir);
                    let mut added = 0;
                    for entry in listing.entries {
                        if !entry.is_dir && scored_file_paths.insert(entry.path.clone()) {
                            extra_paths.push(entry.path);
                            added += 1;
                            if added >= 4 {
                                break;
                            }
                        }
                    }
                }

                // Score newly discovered sibling/import/caller/peer neighbor files (skipped in --fast mode).
                if options.fast {
                    extra_paths.clear();
                } else {
                    extra_paths.truncate(36);
                }
                if !extra_paths.is_empty() && !stop && !cancelled.load(Ordering::Relaxed) {
                    let neighbor_snaps: Vec<Snapshot> = extra_paths
                        .into_par_iter()
                        .filter_map(|p| match repo.read_snapshot(&p, true) {
                            SnapshotOutcome::Ok(s) if s.source.len() <= 1_000_000 => Some(s),
                            _ => None,
                        })
                        .collect();
                    let neighbor_built: Vec<(Snapshot, FilePreview)> = neighbor_snaps
                        .into_par_iter()
                        .map(|snap| {
                            let fp = build_nav_file_preview(&snap, &options.query);
                            (snap, fp)
                        })
                        .collect();
                    let mut neighbor_items = Vec::with_capacity(neighbor_built.len());
                    for (snap, fp) in neighbor_built {
                        if inspected_files.insert(snap.path.clone()) {
                            progress_bytes =
                                progress_bytes.saturating_add(snap.source.len() as u64);
                        }
                        file_hashes.insert(snap.path.clone(), snap.content_hash.clone());
                        previews.insert(snap.path.clone(), fp.clone());
                        neighbor_items.push(NavigationItem {
                            path: snap.path.clone(),
                            payload: NavigationPayload::File { file_preview: fp },
                            donor_hashes: vec![(snap.path, snap.content_hash)],
                        });
                    }
                    if !neighbor_items.is_empty() {
                        let mut nav_ctx = NavScoreCtx {
                            query: &options.query,
                            model: &model,
                            prompt_mode,
                            max_state_tokens,
                            fanout,
                            repo: &repo,
                            evaluator: &evaluator,
                            cancelled: &cancelled,
                            nav_bytes: &mut nav_bytes,
                            positive_scores_seen: &mut positive_scores_seen,
                            strong_score_seen: &mut strong_score_seen,
                            confident_source_seen: &mut confident_source_seen,
                            thresholds,
                            stop: &mut stop,
                            issues: &mut issues,
                            provider_failure: &mut provider_failure,
                            on_progress: &mut on_progress,
                            inspected_count: inspected_files.len(),
                            progress_bytes,
                        };
                        let n_classified =
                            score_navigation_items(neighbor_items, None, &mut nav_ctx).await;
                        for (item, score) in n_classified {
                            if let NavigationPayload::File { .. } = item.payload {
                                all_discover_raw
                                    .entry(item.path.clone())
                                    .and_modify(|s| *s = s.max(score))
                                    .or_insert(score);
                            }
                            if score > thresholds.admit
                                && let Some(hash) = file_hashes.get(&item.path)
                            {
                                candidates.insert(
                                    item.path.clone(),
                                    Candidate {
                                        path: item.path.clone(),
                                        content_hash: hash.clone(),
                                        score,
                                        lexical_score: 0.5,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            // 1c. Promote 1-hop imported modules that are either (a) topic-stem matched OR
            // (b) compact shared dependencies imported by >= 2 admitted files, so key shared
            // connecting modules (e.g. secret scanners, compile-time define builders, composition
            // roots) are never silently dropped below the Stage 1 admit threshold.
            if !stop && !candidates.is_empty() {
                let mut top_sources: Vec<(String, String)> = Vec::new();
                for c in candidates.values().filter(|c| c.score >= thresholds.admit) {
                    if let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&c.path, true) {
                        top_sources.push((snap.path.clone(), (*snap.source).clone()));
                    }
                }
                let q_terms = extract_weighted_terms(&options.query);
                let mut import_counts: HashMap<String, usize> = HashMap::new();
                let mut topic_promoted: Vec<String> = Vec::new();
                for (src_path, src_text) in &top_sources {
                    for imp in crate::hybrid::resolve_local_imports(
                        src_path,
                        src_text,
                        &plan.all_eligible_paths,
                    ) {
                        if candidates.contains_key(&imp) {
                            continue;
                        }
                        *import_counts.entry(imp.clone()).or_insert(0) += 1;
                        let stem = Path::new(&imp)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_lowercase();
                        if stem.len() < 4 {
                            continue;
                        }
                        let sp = if stem.is_ascii() && stem.len() >= 5 {
                            &stem[..5]
                        } else {
                            stem.as_str()
                        };
                        let matches_topic = q_terms.iter().any(|qt| {
                            qt.term.len() >= 4
                                && (stem.contains(&qt.term)
                                    || qt.term.contains(&stem)
                                    || (qt.term.is_ascii()
                                        && qt.term.len() >= 5
                                        && sp.len() >= 5
                                        && qt.term.starts_with(sp)))
                        });
                        if matches_topic {
                            topic_promoted.push(imp);
                        }
                    }
                }
                // Also include up to 2 compact shared modules imported by >= 2 admitted files
                // that contain at least 2 query-term hits (skipping tiny index barrels).
                let mut shared_imports: Vec<(usize, String)> = import_counts
                    .into_iter()
                    .filter(|(p, cnt)| {
                        *cnt >= 2 && !p.ends_with("/index.ts") && !p.ends_with("/mod.rs")
                    })
                    .map(|(p, cnt)| (cnt, p))
                    .collect();
                shared_imports.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                for (_, imp) in shared_imports {
                    if topic_promoted.len() >= 6 {
                        break;
                    }
                    if topic_promoted.contains(&imp) {
                        continue;
                    }
                    if let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&imp, true) {
                        let low = snap.source.to_lowercase();
                        let q_hits = q_terms
                            .iter()
                            .filter(|qt| qt.term.len() >= 4 && low.contains(&qt.term))
                            .count();
                        if snap.source.len() <= 12_000 && q_hits >= 2 {
                            topic_promoted.push(imp);
                        }
                    }
                }
                // 1d. Promote cross-file orchestrators (non-test, non-barrel code files that
                // directly import >= 2 already-admitted files — e.g. an evaluator importing both
                // cache + trace, or a composition root / worker / deploy script importing multiple
                // core modules). Always runs even on small repos where Seed 1 already saw all files.
                let admitted_set: HashSet<String> = candidates
                    .values()
                    .filter(|c| c.score >= thresholds.admit)
                    .map(|c| c.path.clone())
                    .collect();
                let mut orchestrator_promoted: HashSet<String> = HashSet::new();
                if admitted_set.len() >= 2 {
                    let asks_tests_orch = query_mentions_tests(&options.query);
                    let empty_scored: HashSet<String> = HashSet::new();
                    let rev_callers = find_reverse_importers(
                        &repo,
                        &admitted_set,
                        &empty_scored,
                        &plan.all_eligible_paths,
                        &options.query,
                        16,
                    );
                    let mut orch_hits: Vec<(usize, usize, String)> = Vec::new();
                    for caller in rev_callers {
                        if candidates.contains_key(&caller)
                            || caller.ends_with("/index.ts")
                            || caller.ends_with("/mod.rs")
                            || caller.ends_with("/lib.rs")
                        {
                            continue;
                        }
                        let low_p = caller.to_ascii_lowercase();
                        if !asks_tests_orch
                            && (low_p.contains(".test.")
                                || low_p.contains(".spec.")
                                || low_p.contains("/__tests__/")
                                || low_p.contains("/tests/"))
                        {
                            continue;
                        }
                        if let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&caller, true) {
                            let imps = crate::hybrid::resolve_local_imports(
                                &caller,
                                &snap.source,
                                &plan.all_eligible_paths,
                            );
                            let edge_cnt = imps.iter().filter(|i| admitted_set.contains(*i)).count();
                            let body_low = snap.source.to_lowercase();
                            let q_hits = q_terms
                                .iter()
                                .filter(|qt| qt.term.len() >= 4 && body_low.contains(&qt.term))
                                .count();
                            if edge_cnt >= 2 && q_hits >= 2 {
                                orch_hits.push((edge_cnt, q_hits, caller));
                            }
                        }
                    }
                    orch_hits.sort_by(|a, b| {
                        b.0.cmp(&a.0)
                            .then_with(|| b.1.cmp(&a.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                    for (_, _, caller) in orch_hits.into_iter().take(2) {
                        orchestrator_promoted.insert(caller.clone());
                        promoted_orchestrators.insert(caller.clone());
                        if !topic_promoted.contains(&caller) {
                            topic_promoted.push(caller);
                        }
                    }
                }
                topic_promoted.sort();
                topic_promoted.dedup();
                if !caller_sweeps.is_empty() {
                    // Guarantee that every defining file discovered by an exhaustive caller sweep
                    // enters `candidates` (so literal-symbol definitions are never missed!).
                    for sw in &caller_sweeps {
                        for def in sw.definitions.iter().take(4) {
                            if !candidates.contains_key(&def.path)
                                && let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&def.path, true)
                            {
                                let preview = build_nav_file_preview(&snap, &options.query);
                                previews.insert(def.path.clone(), preview);
                                candidates.insert(
                                    def.path.clone(),
                                    Candidate {
                                        path: def.path.clone(),
                                        content_hash: snap.content_hash,
                                        score: 0.94,
                                        lexical_score: 2.0,
                                    },
                                );
                            }
                        }
                    }
                }
                for imp in topic_promoted.into_iter().take(5) {
                    if let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&imp, true) {
                        let preview = build_nav_file_preview(&snap, &options.query);
                        previews.insert(imp.clone(), preview);
                        let synth_score = if orchestrator_promoted.contains(&imp) {
                            (thresholds.admit + 0.36).min(0.88)
                        } else {
                            (thresholds.admit + 0.24).min(0.82)
                        };
                        candidates.insert(
                            imp.clone(),
                            Candidate {
                                path: imp,
                                content_hash: snap.content_hash,
                                score: synth_score,
                                lexical_score: 1.0,
                            },
                        );
                    }
                }
            }
        }
        RetrievalStrategy::Hierarchical => {
            let mut dir_seeds: Vec<String> = vec![String::new()];
            let mut pruned_dirs: HashMap<String, NavigationItem> = HashMap::new();
            let mut visited_dirs: HashSet<String> = HashSet::new();
            let mut source_probes: HashSet<String> = HashSet::new();
            let mut entries_seen: usize = 0;
            let mut current_anchor: Option<RelationAnchor> = None;
            let mut did_anchor_pass = false;

            loop {
                while !dir_seeds.is_empty() && !stop && entries_seen < MAX_ENTRIES {
                    let mut level: VecDeque<(String, usize)> =
                        dir_seeds.drain(..).map(|d| (d, 0usize)).collect();
                    let mut nav_items: Vec<NavigationItem> = Vec::new();
                    let mut level_snaps: Vec<Snapshot> = Vec::new();
                    let mut file_hashes: HashMap<String, String> = HashMap::new();

                    while let Some((dir_path, depth)) = level.pop_front() {
                        if stop || cancelled.load(Ordering::Relaxed) {
                            break;
                        }
                        if entries_seen >= MAX_ENTRIES {
                            record_issue(
                                &mut issues,
                                &mut provider_failure,
                                &mut stop,
                                "resource_limit",
                                1,
                                None,
                            );
                            break;
                        }
                        if !visited_dirs.insert(dir_path.clone()) {
                            continue;
                        }
                        let listing = repo.list_dir(&dir_path);
                        for kind in listing.issues {
                            record_issue(
                                &mut issues,
                                &mut provider_failure,
                                &mut stop,
                                &kind,
                                1,
                                None,
                            );
                        }
                        for entry in listing.entries {
                            if stop || cancelled.load(Ordering::Relaxed) {
                                break;
                            }
                            entries_seen += 1;
                            if entries_seen > MAX_ENTRIES {
                                record_issue(
                                    &mut issues,
                                    &mut provider_failure,
                                    &mut stop,
                                    "resource_limit",
                                    1,
                                    None,
                                );
                                break;
                            }
                            if entry.is_dir {
                                if depth == 0 {
                                    level.push_back((entry.path, 1));
                                } else if let Some(dir_preview) =
                                    preview_directory(&repo, &entry.path)
                                {
                                    let mut item = NavigationItem {
                                        path: entry.path,
                                        payload: NavigationPayload::Directory {
                                            child_preview: dir_preview,
                                        },
                                        donor_hashes: Vec::new(),
                                    };
                                    if current_anchor.is_some() {
                                        attach_directory_samples(
                                            &repo,
                                            &mut item,
                                            &mut inspected_files,
                                            &mut progress_bytes,
                                        );
                                    }
                                    nav_items.push(item);
                                }
                            } else {
                                match repo.read_snapshot(&entry.path, true) {
                                    SnapshotOutcome::Ok(snap) => {
                                        if inspected_files.insert(snap.path.clone()) {
                                            progress_bytes = progress_bytes
                                                .saturating_add(snap.source.len() as u64);
                                        }
                                        file_hashes.insert(
                                            entry.path.clone(),
                                            snap.content_hash.clone(),
                                        );
                                        level_snaps.push(snap);
                                    }
                                    SnapshotOutcome::Excluded(_) => {}
                                    SnapshotOutcome::Issue(kind) => {
                                        *issues.entry(kind.to_string()).or_insert(0) += 1;
                                    }
                                }
                            }
                        }
                    }

                    let built_previews: Vec<(Snapshot, FilePreview)> = level_snaps
                        .into_par_iter()
                        .map(|snap| {
                            let fp = build_nav_file_preview(&snap, &options.query);
                            (snap, fp)
                        })
                        .collect();
                    for (snap, fp) in built_previews {
                        previews.insert(snap.path.clone(), fp.clone());
                        nav_items.push(NavigationItem {
                            path: snap.path.clone(),
                            payload: NavigationPayload::File { file_preview: fp },
                            donor_hashes: vec![(snap.path, snap.content_hash)],
                        });
                    }
                    nav_items.sort_by(|a, b| a.path.cmp(&b.path));

                    if nav_items.is_empty() || stop {
                        continue;
                    }

                    let mut nav_ctx = NavScoreCtx {
                        query: &options.query,
                        model: &model,
                        prompt_mode,
                        max_state_tokens,
                        fanout,
                        repo: &repo,
                        evaluator: &evaluator,
                        cancelled: &cancelled,
                        nav_bytes: &mut nav_bytes,
                        positive_scores_seen: &mut positive_scores_seen,
                        strong_score_seen: &mut strong_score_seen,
                        confident_source_seen: &mut confident_source_seen,
                        thresholds,
                        stop: &mut stop,
                        issues: &mut issues,
                        provider_failure: &mut provider_failure,
                        on_progress: &mut on_progress,
                        inspected_count: inspected_files.len(),
                        progress_bytes,
                    };
                    let classified =
                        score_navigation_items(nav_items, current_anchor.as_ref(), &mut nav_ctx)
                            .await;

                    let weak_count = classified
                        .iter()
                        .filter(|(_, s)| *s > thresholds.admit && *s < thresholds.weak_ceiling)
                        .count();
                    let suppress_weak =
                        !strong_score_seen && weak_count >= MINIMUM_POSITIVE_FLOOD;

                    for (item, score) in classified {
                        let admitted = score >= thresholds.weak_ceiling
                            || (!suppress_weak && score > thresholds.admit);
                        match item.payload {
                            NavigationPayload::Directory { .. } => {
                                if admitted {
                                    dir_seeds.push(item.path);
                                } else if current_anchor.is_none() {
                                    pruned_dirs.insert(item.path.clone(), item);
                                }
                            }
                            NavigationPayload::File { .. } => {
                                if admitted
                                    && let Some(hash) = file_hashes.get(&item.path)
                                {
                                    let replace = candidates
                                        .get(&item.path)
                                        .is_none_or(|prev| score > prev.score);
                                    if replace {
                                        candidates.insert(
                                            item.path.clone(),
                                            Candidate {
                                                path: item.path.clone(),
                                                content_hash: hash.clone(),
                                                score,
                                                lexical_score: 0.0,
                                            },
                                        );
                                    }
                                    if !confident_source_seen
                                        && source_probes.len() < 4
                                        && score >= thresholds.weak_ceiling
                                        && !source_probes.contains(&item.path)
                                        && let Some(snap) = repo.is_unchanged(&item.path, hash)
                                        && snap.source.len() <= WHOLE_FILE_CONTEXT_BYTES
                                    {
                                        let insp = inspect_source(
                                            &snap.path,
                                            &snap.source,
                                            DEFAULT_MAX_UNIT_BYTES,
                                        );
                                        if insp.units.len() <= SOURCE_BATCH_LIMIT {
                                            source_probes.insert(item.path.clone());
                                            let p_clone = snap.path.clone();
                                            let h_clone = snap.content_hash.clone();
                                            let repo_ref = repo.clone();
                                            let sel = select_file(
                                                &snap,
                                                &options.query,
                                                score,
                                                &evaluator,
                                                None,
                                                None,
                                                None,
                                                || {
                                                    if repo_ref
                                                        .is_unchanged(&p_clone, &h_clone)
                                                        .is_some()
                                                    {
                                                        Ok(())
                                                    } else {
                                                        Err(EvalError::SourceInvalid)
                                                    }
                                                },
                                            )
                                            .await;
                                            if sel.issues.is_empty()
                                                && !sel.file.source_omitted
                                                && sel
                                                    .file
                                                    .source_decisions
                                                    .iter()
                                                    .any(|d| d.score > thresholds.source_display)
                                            {
                                                confident_source_seen = true;
                                            }
                                            first_selections
                                                .insert(item.path.clone(), (hash.clone(), sel));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if did_anchor_pass || stop || pruned_dirs.is_empty() {
                    break;
                }
                did_anchor_pass = true;
                let anchor = find_relation_anchor(&repo, &candidates, thresholds.admit);
                let Some(anchor) = anchor else {
                    break;
                };
                let mut rel_items: Vec<NavigationItem> =
                    pruned_dirs.drain().map(|(_, v)| v).collect();
                rel_items.sort_by(|a, b| a.path.cmp(&b.path));
                for item in &mut rel_items {
                    attach_directory_samples(
                        &repo,
                        item,
                        &mut inspected_files,
                        &mut progress_bytes,
                    );
                }
                let mut rel_ctx = NavScoreCtx {
                    query: &options.query,
                    model: &model,
                    prompt_mode,
                    max_state_tokens,
                    fanout,
                    repo: &repo,
                    evaluator: &evaluator,
                    cancelled: &cancelled,
                    nav_bytes: &mut nav_bytes,
                    positive_scores_seen: &mut positive_scores_seen,
                    strong_score_seen: &mut strong_score_seen,
                    confident_source_seen: &mut confident_source_seen,
                    thresholds,
                    stop: &mut stop,
                    issues: &mut issues,
                    provider_failure: &mut provider_failure,
                    on_progress: &mut on_progress,
                    inspected_count: inspected_files.len(),
                    progress_bytes,
                };
                let rel_classified =
                    score_navigation_items(rel_items, Some(&anchor), &mut rel_ctx).await;
                for (item, score) in rel_classified {
                    if score > thresholds.admit {
                        dir_seeds.push(item.path);
                    }
                }
                if dir_seeds.is_empty() {
                    break;
                }
                current_anchor = Some(anchor);
            }

            if !dir_seeds.is_empty() {
                record_issue(
                    &mut issues,
                    &mut provider_failure,
                    &mut stop,
                    "resource_limit",
                    1,
                    None,
                );
            }
        }
    }

    // Order admitted candidates by model nav score (with a gentle preference for primary non-test
    // code files on close scores so core implementations make the Stage 3 selection window).
    let pre_rank_score = |c: &Candidate| -> f64 {
        let lower = c.path.to_ascii_lowercase();
        let is_test = lower.contains(".test.") || lower.contains(".spec.");
        let is_doc_or_data = lower.ends_with(".md") || lower.ends_with(".json");
        let adj = if is_doc_or_data {
            -0.05
        } else if is_test {
            -0.03
        } else {
            0.0
        };
        c.score + adj
    };
    // If Stage 1 admitted zero files despite strong BM25 seeds (e.g. in `--fast` mode or on
    // unfamiliar vocabulary), surface up to 5 top lexical seeds rather than an opaque empty result.
    if candidates.is_empty() && !bm25_fallback_seeds.is_empty() {
        for (p, h) in bm25_fallback_seeds.iter().take(5) {
            candidates.insert(
                p.clone(),
                Candidate {
                    path: p.clone(),
                    content_hash: h.clone(),
                    score: thresholds.admit,
                    lexical_score: 1.0,
                },
            );
        }
    }

    let mut ordered: Vec<Candidate> = candidates.values().cloned().collect();
    ordered.sort_by(|a, b| {
        pre_rank_score(b)
            .partial_cmp(&pre_rank_score(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.lexical_score
                    .partial_cmp(&a.lexical_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.path.cmp(&b.path))
    });
    // Preserve primary-package admitted files ahead of truncation so secondary packages
    // never push a lower-scoring primary-package sibling out of `MAX_PRE_RANK_CANDIDATES`.
    if strategy == RetrievalStrategy::Hybrid && ordered.len() > MAX_PRE_RANK_CANDIDATES {
        let primary_pkg_pre = ordered
            .first()
            .map(|c| package_prefix(&c.path))
            .unwrap_or_default();
        let mut kept: Vec<Candidate> = Vec::with_capacity(MAX_PRE_RANK_CANDIDATES + 4);
        let mut rest: Vec<Candidate> = Vec::new();
        for (i, c) in ordered.into_iter().enumerate() {
            if i < MAX_PRE_RANK_CANDIDATES
                || (!primary_pkg_pre.is_empty()
                    && package_prefix(&c.path) == primary_pkg_pre
                    && c.score >= thresholds.admit + 0.04)
            {
                kept.push(c);
            } else {
                rest.push(c);
            }
        }
        ordered = kept;
        let _ = rest;
    }

    let mut files: HashMap<String, FileEvidence> = HashMap::new();
    let mut group_counts: HashMap<String, usize> = HashMap::new();
    for c in &ordered {
        if let Some((hash, sel)) = first_selections.remove(&c.path)
            && hash == c.content_hash
        {
            let mut f = sel.file;
            f.score = Some(c.score);
            f.origin = EvidenceOrigin::Model;
            group_counts.insert(c.path.clone(), sel.groups);
            files.insert(c.path.clone(), f);
            continue;
        }
        files.insert(
            c.path.clone(),
            FileEvidence {
                path: c.path.clone(),
                content_hash: c.content_hash.clone(),
                score: Some(c.score),
                raw_score: None,
                origin: EvidenceOrigin::Model,
                priority: None,
                roles: Vec::new(),
                selected: Vec::new(),
                excerpts: Vec::new(),
                all_excerpts: Vec::new(),
                selected_presentation_excerpts: Vec::new(),
                source_decisions: Vec::new(),
                leads: Vec::new(),
                source_omitted: false,
            },
        );
    }

    // -------------------------------------------------------------------------
    // Stage 2: Fast Batched Role & Priority Assessment (1 compact call for up to 10 files)
    // Skipped in Hybrid when all candidates (<= MAX_DEEP_SELECT_FILES) will already undergo
    // full Stage-3 declaration selection, saving an entire sequential round trip.
    // -------------------------------------------------------------------------
    let assess_limit = if strategy == RetrievalStrategy::Hybrid {
        ordered.len().min(MAX_ASSESS_FILES)
    } else {
        ordered.len().min(MAX_ASSESS_FILES * 2)
    };
    let max_deep = if options.fast { 2 } else { MAX_DEEP_SELECT_FILES };
    let mut assessed_map: HashMap<String, (Vec<String>, Option<f64>)> = HashMap::new();
    let run_stage2 = !stop
        && !options.fast
        && !cancelled.load(Ordering::Relaxed)
        && assess_limit > 0
        && (strategy != RetrievalStrategy::Hybrid || ordered.len() > max_deep);

    if run_stage2 {
        evaluator.set_phase(PHASE_ASSESSING);
        type FileAssessment = (String, Vec<String>, Option<f64>);
        type AssessOutput = (Vec<String>, Result<Vec<FileAssessment>, EvalError>);
        type AssessFuture = std::pin::Pin<Box<dyn std::future::Future<Output = AssessOutput> + Send>>;

        let assess_candidates: Vec<(Candidate, FilePreview)> = ordered
            .iter()
            .take(assess_limit)
            .filter_map(|c| previews.get(&c.path).cloned().map(|p| (c.clone(), p)))
            .collect();

        let mut assess_tasks: VecDeque<AssessFuture> = VecDeque::new();

        for chunk in assess_candidates.chunks(ASSESS_BATCH_SIZE) {
            let batch_items: Vec<(String, String, FilePreview)> = chunk
                .iter()
                .map(|(c, p)| (c.path.clone(), c.content_hash.clone(), p.clone()))
                .collect();
            let paths: Vec<String> = batch_items.iter().map(|(p, _, _)| p.clone()).collect();
            let query = options.query.clone();
            let eval = evaluator.clone();
            let repo_ref = repo.clone();
            let model_clone = model.clone();
            let admit = thresholds.admit;
            assess_tasks.push_back(Box::pin(async move {
                let borrowed: Vec<(&str, &FilePreview)> = batch_items
                    .iter()
                    .map(|(p, _, prev)| (p.as_str(), prev))
                    .collect();
                let req =
                    build_batched_assessment_request(&model_clone, prompt_mode, &query, &borrowed);
                let donors: Vec<(String, String)> = batch_items
                    .iter()
                    .map(|(p, h, _)| (p.clone(), h.clone()))
                    .collect();
                let r2 = repo_ref.clone();
                let res = eval
                    .evaluate(
                        &req,
                        EvalMeta {
                            stage: "assess",
                            navigation: false,
                        },
                        || {
                            for (p, h) in &donors {
                                if r2.is_unchanged(p, h).is_none() {
                                    return Err(EvalError::SourceInvalid);
                                }
                            }
                            Ok(())
                        },
                    )
                    .await
                    .map(|resp| {
                        let parsed = parse_batched_assessment(
                            prompt_mode,
                            batch_items.len(),
                            &resp.answers,
                            admit,
                        );
                        batch_items
                            .iter()
                            .zip(parsed)
                            .map(|((path, _, _), (roles, prio))| (path.clone(), roles, prio))
                            .collect()
                    });
                (paths, res)
            }));
        }

        let mut join_set = JoinSet::new();
        loop {
            while join_set.len() < fanout && !stop && !cancelled.load(Ordering::Relaxed) {
                let Some(fut) = assess_tasks.pop_front() else {
                    break;
                };
                join_set.spawn(fut);
            }
            let Some(joined) = join_set.join_next().await else {
                break;
            };
            let Ok((paths, res)) = joined else {
                continue;
            };
            match res {
                Ok(items) => {
                    for (path, roles, prio) in items {
                        assessed_map.insert(path, (roles, prio));
                    }
                }
                Err(EvalError::SourceInvalid) => {
                    for p in paths {
                        mark_omitted(&mut files, &p);
                    }
                }
                Err(err) => {
                    let kind = err.kind_str().to_string();
                    let msg = err.to_string();
                    record_issue(
                        &mut issues,
                        &mut provider_failure,
                        &mut stop,
                        &kind,
                        1,
                        Some(msg),
                    );
                }
            }
        }

        for (path, (roles, priority)) in &assessed_map {
            if let Some(fe) = files.get_mut(path)
                && !fe.source_omitted
            {
                let mut normalized_roles = roles.clone();
                if classify_file(path, None) == FileType::Docs {
                    normalized_roles.retain(|r| r != "implementation");
                    if !normalized_roles.iter().any(|r| r == "docs") {
                        normalized_roles.push("docs".to_string());
                    }
                }
                fe.roles = normalized_roles;
                fe.priority = *priority;
            }
        }

        // Re-order candidates using Stage 1 nav score + Stage 2 assessment priority before
        // picking the top `deep_count` files for Stage 3 declaration selection!
        let asks_tests = query_mentions_tests(&options.query);
        let q_lower_s2 = options.query.to_ascii_lowercase();
        let asks_docs_s2 = q_lower_s2.contains("doc")
            || q_lower_s2.contains("readme")
            || q_lower_s2.contains("changelog")
            || q_lower_s2.contains("agents.md");
        let asks_evals_s2 = q_lower_s2.contains("eval")
            || q_lower_s2.contains("atlas")
            || q_lower_s2.contains("benchmark")
            || q_lower_s2.contains("harness")
            || q_lower_s2.contains("mock");
        let stage2_rank = |c: &Candidate| -> f64 {
            let lower = c.path.to_ascii_lowercase();
            let is_doc = classify_file(&c.path, None) == FileType::Docs;
            let is_eval = lower.contains("/atlas/")
                || lower.contains("/evals/")
                || lower.contains("/benchmarks/")
                || lower.contains("/mocks/");
            let is_test = lower.contains(".test.")
                || lower.contains(".spec.")
                || assessed_map
                    .get(&c.path)
                    .is_some_and(|(roles, _)| roles.iter().any(|r| r == "test") && !roles.iter().any(|r| r == "implementation"));
            let is_impl = !is_doc
                && assessed_map
                    .get(&c.path)
                    .is_some_and(|(roles, _)| roles.iter().any(|r| r == "implementation"));
            let base = if promoted_orchestrators.contains(&c.path) {
                assessed_map
                    .get(&c.path)
                    .and_then(|(_, p)| *p)
                    .map(|p| 0.65 * c.score + 0.35 * p.max(0.55))
                    .unwrap_or(c.score * 0.90)
            } else {
                assessed_map
                    .get(&c.path)
                    .and_then(|(_, p)| *p)
                    .map(|p| 0.50 * c.score + 0.50 * p)
                    .unwrap_or(c.score * 0.82)
            };
            let mut role_adj = if is_doc && !asks_docs_s2 {
                -0.24
            } else if is_impl {
                0.05
            } else if is_test && !asks_tests {
                -0.08
            } else {
                0.0
            };
            if is_eval && !asks_evals_s2 {
                role_adj -= 0.09;
            }
            base + role_adj
        };
        ordered.sort_by(|a, b| {
            stage2_rank(b)
                .partial_cmp(&stage2_rank(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.path.cmp(&b.path))
        });

        // Adaptive cross-package diversity pass before Stage 3: allow up to 5 files from the
        // #1 primary domain package and at most 3 from any secondary package so every layer
        // (core package, API, web, router, CI workflows) gets deep-selection representation.
        let distinct_pkgs: HashSet<String> = ordered.iter().map(|c| package_prefix(&c.path)).collect();
        if strategy == RetrievalStrategy::Hybrid && distinct_pkgs.len() >= 3 {
            let primary_pkg = ordered
                .first()
                .map(|c| package_prefix(&c.path))
                .unwrap_or_default();
            let mut pkg_counts: HashMap<String, usize> = HashMap::new();
            let mut primary = Vec::with_capacity(ordered.len());
            let mut deferred = Vec::new();
            for c in ordered.into_iter() {
                let pkg = package_prefix(&c.path);
                let cap = if pkg == primary_pkg {
                    MAX_FILES_PRIMARY_PKG
                } else {
                    MAX_FILES_SECONDARY_PKG
                };
                let cnt = pkg_counts.entry(pkg).or_insert(0);
                // Never evict a high-confidence (`>= 0.88`) primary-package file behind weak
                // peripheral files purely to satisfy the diversity cap.
                if *cnt < cap || c.score >= 0.88 {
                    *cnt += 1;
                    primary.push(c);
                } else {
                    deferred.push(c);
                }
            }
            primary.extend(deferred);
            ordered = primary;
        }
    }

    // Recompute adaptive Stage 3 deep-selection window on the priority-ordered candidates.
    // Skip low-priority Stage-2-rejected files (< 0.30) once at least 3 high-priority files exist
    // so focused queries don't burn 10+ Stage-3 model calls on peripheral files.
    let best_nav = ordered.first().map(|c| c.score).unwrap_or(0.0);
    let adaptive_floor = (best_nav - 0.30).max(thresholds.admit + 0.08);
    let deep_count = if strategy == RetrievalStrategy::Hybrid {
        let qualified = ordered
            .iter()
            .take(max_deep)
            .filter(|c| {
                let stage2_ok = c.score >= 0.85
                    || promoted_orchestrators.contains(&c.path)
                    || files
                        .get(&c.path)
                        .and_then(|fe| fe.priority)
                        .is_none_or(|p| p >= 0.30);
                c.score >= adaptive_floor && stage2_ok
            })
            .count();
        qualified.max(ordered.len().min(3)).min(max_deep)
    } else {
        ordered.len().min(MAX_DEEP_SELECT_FILES * 2)
    };

    // -------------------------------------------------------------------------
    // Stage 3 (Concurrent Fan-Out): Declaration Selection on Priority-Ranked Top-K
    // Compact files (<= 8.5 KB) pack into multi-file KV-cached Stage-3 batches while
    // larger files run concurrently via single-file `select_file`.
    // -------------------------------------------------------------------------
    evaluator.set_phase(PHASE_SELECTING);
    if !stop && !cancelled.load(Ordering::Relaxed) {
        type SelectItem = (String, Option<Box<SelectionOutcome>>, Option<&'static str>);
        enum SelectTask {
            SelectedBatch(Vec<SelectItem>),
        }

        let mut pending_tasks: VecDeque<
            std::pin::Pin<Box<dyn std::future::Future<Output = SelectTask> + Send>>,
        > = VecDeque::new();

        let mut compact_queue: Vec<(Candidate, Snapshot, usize)> = Vec::new();
        let mut standalone_queue: Vec<(usize, Candidate)> = Vec::new();

        for (rank, c) in ordered.iter().take(deep_count).enumerate() {
            if group_counts.contains_key(&c.path) {
                continue;
            }
            if strategy == RetrievalStrategy::Hybrid
                && let Some(snap) = repo.is_unchanged(&c.path, &c.content_hash)
                && snap.source.len() <= 8_500
                && !snap.source.split('\n').any(|l| l.len() > 4_000)
            {
                let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
                let decl_cnt = insp.units.len().max(1);
                if decl_cnt <= 18 {
                    compact_queue.push((c.clone(), snap, decl_cnt));
                    continue;
                }
            }
            standalone_queue.push((rank, c.clone()));
        }

        let mut cur_batch: Vec<(Candidate, Snapshot)> = Vec::new();
        let mut cur_bytes = 0usize;
        let mut cur_decls = 0usize;
        let flush_batch = |batch: Vec<(Candidate, Snapshot)>,
                           tasks: &mut VecDeque<
            std::pin::Pin<Box<dyn std::future::Future<Output = SelectTask> + Send>>,
        >| {
            if batch.is_empty() {
                return;
            }
            let query = options.query.clone();
            let eval = evaluator.clone();
            let repo_ref = repo.clone();
            tasks.push_back(Box::pin(async move {
                let donors: Vec<(String, String)> = batch
                    .iter()
                    .map(|(c, _)| (c.path.clone(), c.content_hash.clone()))
                    .collect();
                let borrowed: Vec<(&Snapshot, f64)> =
                    batch.iter().map(|(c, s)| (s, c.score)).collect();
                let r2 = repo_ref.clone();
                let outcomes = select_files_batched(&borrowed, &query, &eval, || {
                    for (p, h) in &donors {
                        if r2.is_unchanged(p, h).is_none() {
                            return Err(EvalError::SourceInvalid);
                        }
                    }
                    Ok(())
                })
                .await;
                let items = batch
                    .into_iter()
                    .zip(outcomes)
                    .map(|((c, _), sel)| (c.path, Some(Box::new(sel)), None))
                    .collect();
                SelectTask::SelectedBatch(items)
            }));
        };
        for (c, snap, decl_cnt) in compact_queue {
            let sz = snap.source.len();
            // Keep combined raw source <= 11,500 B (~5,400 estimated tokens) so multi-file
            // Stage-3 batches pack 2-4 compact files cleanly into one KV-cached call.
            if !cur_batch.is_empty()
                && (cur_bytes + sz > 11_500 || cur_decls + decl_cnt > 24 || cur_batch.len() >= 4)
            {
                flush_batch(std::mem::take(&mut cur_batch), &mut pending_tasks);
                cur_bytes = 0;
                cur_decls = 0;
            }
            cur_bytes += sz;
            cur_decls += decl_cnt;
            cur_batch.push((c, snap));
        }
        flush_batch(cur_batch, &mut pending_tasks);

        for (rank, c_clone) in standalone_queue {
            let query = options.query.clone();
            let eval = evaluator.clone();
            let repo_ref = repo.clone();
            pending_tasks.push_back(Box::pin(async move {
                let Some(snap) = repo_ref.is_unchanged(&c_clone.path, &c_clone.content_hash)
                else {
                    return SelectTask::SelectedBatch(vec![(c_clone.path, None, Some("changed"))]);
                };
                if snap.source.len() > 1_000_000 {
                    return SelectTask::SelectedBatch(vec![(
                        c_clone.path,
                        None,
                        Some("source_inspection_limit"),
                    )]);
                }
                let max_groups = if options.fast {
                    Some(1)
                } else if strategy == RetrievalStrategy::Hybrid {
                    Some(if rank < 4 { 4 } else { 2 })
                } else {
                    None
                };
                let p = c_clone.path.clone();
                let h = c_clone.content_hash.clone();
                let r2 = repo_ref.clone();
                let sel = select_file(
                    &snap,
                    &query,
                    c_clone.score,
                    &eval,
                    None,
                    None,
                    max_groups,
                    || {
                        if r2.is_unchanged(&p, &h).is_some() {
                            Ok(())
                        } else {
                            Err(EvalError::SourceInvalid)
                        }
                    },
                )
                .await;
                SelectTask::SelectedBatch(vec![(c_clone.path, Some(Box::new(sel)), None)])
            }));
        }

        let mut join_set = JoinSet::new();
        loop {
            while join_set.len() < fanout && !stop && !cancelled.load(Ordering::Relaxed) {
                let Some(fut) = pending_tasks.pop_front() else {
                    break;
                };
                join_set.spawn(fut);
            }
            let Some(joined) = join_set.join_next().await else {
                break;
            };
            let Ok(SelectTask::SelectedBatch(batch_items)) = joined else {
                continue;
            };
            for (path, outcome, issue) in batch_items {
                match (outcome, issue) {
                    (Some(sel), _) => {
                        for ic in sel.issues {
                            if ic.kind != "source-invalid" {
                                record_issue(
                                    &mut issues,
                                    &mut provider_failure,
                                    &mut stop,
                                    &ic.kind,
                                    ic.count,
                                    sel.provider_failure.clone(),
                                );
                            }
                        }
                        let mut fe = sel.file;
                        if let Some((roles, priority)) = assessed_map.get(&path) {
                            fe.roles = roles.clone();
                            fe.priority = *priority;
                            if fe.roles.iter().any(|r| r == "test")
                                && !fe.selected_presentation_excerpts.is_empty()
                            {
                                fe.excerpts = fe.selected_presentation_excerpts.clone();
                            }
                        }
                        group_counts.insert(path.clone(), sel.groups);
                        files.insert(path, fe);
                    }
                    (None, Some(kind)) => {
                        if kind == "changed" {
                            mark_omitted(&mut files, &path);
                        }
                        record_issue(&mut issues, &mut provider_failure, &mut stop, kind, 1, None);
                    }
                    (None, None) => {}
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Stage 4: Contextual follow-up pass on top-K files with deterministic donors
    // (Skip in Hybrid when >= 2 files already produced strong verbatim excerpts,
    // avoiding serial tail latency on already well-covered queries.)
    // -------------------------------------------------------------------------
    let strong_stage3_files = files.values().filter(|f| !f.excerpts.is_empty()).count();
    let skip_followup = strategy == RetrievalStrategy::Hybrid && strong_stage3_files >= 2;
    if !stop && !skip_followup && !cancelled.load(Ordering::Relaxed) && deep_count > 1 {
        let mut donor_paths: Vec<String> = group_counts.keys().cloned().collect();
        donor_paths.sort_by(|a, b| {
            group_counts
                .get(a)
                .cmp(&group_counts.get(b))
                .then_with(|| a.cmp(b))
        });

        let mut donors: Vec<DonorEvidence> = Vec::new();
        let mut donor_tokens = 0usize;
        for path in donor_paths {
            let Some(c) = candidates.get(&path) else {
                continue;
            };
            let Some(fe) = files.get(&path) else {
                continue;
            };
            if fe.all_excerpts.is_empty() || repo.is_unchanged(&path, &c.content_hash).is_none() {
                continue;
            }
            for ex in &fe.all_excerpts {
                let candidate_donor = DonorEvidence {
                    path: path.clone(),
                    start_line: ex.start_line,
                    end_line: ex.end_line,
                    source: ex.source.clone(),
                };
                let toks = estimate_state_tokens(
                    &serde_json::to_value(&candidate_donor).unwrap_or_default(),
                );
                if donor_tokens + toks > MAX_DONOR_EVIDENCE_TOKENS {
                    continue;
                }
                donor_tokens += toks;
                donors.push(candidate_donor);
            }
        }

        if !donors.is_empty() {
            // Only run contextual follow-up on high-ranked files that yielded ZERO displayed
            // excerpts in Stage 3 (avoids re-scoring files that already produced strong spans).
            let followup_targets: Vec<&Candidate> = ordered
                .iter()
                .take(deep_count)
                .filter(|c| {
                    files
                        .get(&c.path)
                        .is_some_and(|fe| !fe.source_omitted && fe.excerpts.is_empty())
                })
                .take(MAX_FOLLOWUP_FILES)
                .collect();

            for c in followup_targets {
                if stop || cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let Some(snap) = repo.is_unchanged(&c.path, &c.content_hash) else {
                    mark_omitted(&mut files, &c.path);
                    record_issue(
                        &mut issues,
                        &mut provider_failure,
                        &mut stop,
                        "changed",
                        1,
                        None,
                    );
                    continue;
                };
                let prev = files.get(&c.path).cloned();
                let p = c.path.clone();
                let h = c.content_hash.clone();
                let repo_ref = repo.clone();
                let sel = select_file(
                    &snap,
                    &options.query,
                    c.score,
                    &evaluator,
                    Some(&donors),
                    prev.as_ref(),
                    Some(2),
                    || {
                        if repo_ref.is_unchanged(&p, &h).is_some() {
                            Ok(())
                        } else {
                            Err(EvalError::SourceInvalid)
                        }
                    },
                )
                .await;
                for ic in sel.issues {
                    if ic.kind != "source-invalid" {
                        record_issue(
                            &mut issues,
                            &mut provider_failure,
                            &mut stop,
                            &ic.kind,
                            ic.count,
                            sel.provider_failure.clone(),
                        );
                    }
                }
                let mut updated = sel.file;
                if let Some(old) = prev {
                    updated.roles = old.roles;
                    updated.priority = old.priority;
                    if updated.roles.iter().any(|r| r == "test")
                        && !updated.selected_presentation_excerpts.is_empty()
                    {
                        updated.excerpts = updated.selected_presentation_excerpts.clone();
                    }
                }
                files.insert(c.path.clone(), updated);
            }
        }
    }

    // Final freshness check (skip when cancelled/timed out because read_snapshot rejects all
    // reads under cancellation, which would falsely flag files as "changed" and strip excerpts).
    evaluator.set_phase(PHASE_FINALIZING);
    if !cancelled.load(Ordering::Relaxed) {
        for c in &ordered {
            if repo.is_unchanged(&c.path, &c.content_hash).is_none() {
                mark_omitted(&mut files, &c.path);
                *issues.entry("changed".into()).or_insert(0) += 1;
            }
        }
    }

    if issues.contains_key("authentication") && files.is_empty() {
        return Err(EvalError::Authentication {
            status: 401,
            message: provider_failure.unwrap_or_else(|| "authentication failed".into()),
        });
    }
    if issues.contains_key("endpoint_offline") && files.is_empty() {
        return Err(EvalError::EndpointOffline(
            provider_failure.unwrap_or_else(|| "inference endpoint is offline".into()),
        ));
    }

    let mut final_files: Vec<FileEvidence> = ordered
        .iter()
        .filter_map(|c| files.remove(&c.path))
        .collect();

    let asks_tests_final = query_mentions_tests(&options.query);
    let q_lower_final = options.query.to_ascii_lowercase();
    let asks_docs_final = q_lower_final.contains("doc")
        || q_lower_final.contains("readme")
        || q_lower_final.contains("changelog")
        || q_lower_final.contains("agents.md");
    let asks_evals_final = q_lower_final.contains("eval")
        || q_lower_final.contains("atlas")
        || q_lower_final.contains("benchmark")
        || q_lower_final.contains("harness")
        || q_lower_final.contains("mock");
    let rank_key = |f: &FileEvidence| -> f64 {
        let max_decl = f
            .source_decisions
            .iter()
            .map(|d| d.score)
            .fold(0.0_f64, f64::max);
        let is_doc = classify_file(&f.path, None) == FileType::Docs;
        let lower = f.path.to_ascii_lowercase();
        let is_eval = lower.contains("/atlas/")
            || lower.contains("/evals/")
            || lower.contains("/benchmarks/")
            || lower.contains("/mocks/");
        let excerpt_boost = if !f.excerpts.is_empty() && !is_doc {
            0.06
        } else {
            0.0
        };
        let is_impl = !is_doc && f.roles.iter().any(|r| r == "implementation");
        let is_test = lower.contains(".test.")
            || lower.contains(".spec.")
            || (f.roles.iter().any(|r| r == "test") && !is_impl);
        let mut role_adj = if is_doc && !asks_docs_final {
            -0.24
        } else if is_impl {
            0.05
        } else if is_test && !asks_tests_final {
            -0.08
        } else {
            0.0
        };
        if is_eval && !asks_evals_final {
            role_adj -= 0.09;
        }
        // Gently demote tiny constant-only / error-stub files (<= 25 lines, no substantive functions)
        // so real domain implementations outrank single-constant or error-subclass files.
        let is_tiny_stub_file = f.excerpts.is_empty()
            && f.leads.len() <= 2
            && f.leads
                .iter()
                .all(|l| l.end_line.saturating_sub(l.start_line) <= 12);
        if is_tiny_stub_file && !is_doc {
            role_adj -= 0.14;
        }
        let fs = f.score_or_zero();
        let base = match f.priority {
            Some(p) if max_decl > 0.0 => 0.38 * fs + 0.32 * p + 0.30 * max_decl,
            Some(p) => 0.50 * fs + 0.50 * p,
            None => fs * 0.80,
        };
        base + excerpt_boost + role_adj
    };

    final_files.sort_by(|a, b| {
        rank_key(b)
            .partial_cmp(&rank_key(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.score_or_zero()
                    .partial_cmp(&a.score_or_zero())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.path.cmp(&b.path))
    });

    // Adaptive cross-package diversity pass on final top-K selection (up to 10 files from the
    // #1 primary domain package, up to 4 from any secondary package).
    let final_pkgs: HashSet<String> = final_files
        .iter()
        .map(|f| package_prefix(&f.path))
        .collect();
    if strategy == RetrievalStrategy::Hybrid && final_pkgs.len() >= 3 {
        let primary_pkg = final_files
            .first()
            .map(|f| package_prefix(&f.path))
            .unwrap_or_default();
        let mut pkg_counts: HashMap<String, usize> = HashMap::new();
        let mut primary = Vec::with_capacity(final_files.len());
        let mut deferred = Vec::new();
        for f in final_files {
            let pkg = package_prefix(&f.path);
            let cap = if pkg == primary_pkg {
                MAX_FILES_PRIMARY_PKG
            } else {
                MAX_FILES_SECONDARY_PKG
            };
            let cnt = pkg_counts.entry(pkg).or_insert(0);
            if *cnt < cap || f.score_or_zero() >= 0.88 {
                *cnt += 1;
                primary.push(f);
            } else {
                deferred.push(f);
            }
        }
        primary.extend(deferred);
        final_files = primary;
    }

    // Prune weak tail files with zero excerpts when strong evidence already exists,
    // never pruning files whose filename stem directly matches a query term (e.g. secrets.rs),
    // and cap total returned files to keep parent-agent context focused.
    let tail_terms = extract_weighted_terms(&options.query);
    let stem_matches_query = |path: &str| -> bool {
        let stem = Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        if stem.len() < 4 {
            return false;
        }
        let stem_prefix = if stem.is_ascii() && stem.len() >= 5 {
            &stem[..5]
        } else {
            stem.as_str()
        };
        tail_terms.iter().any(|qt| {
            qt.term.len() >= 4
                && (stem.contains(&qt.term)
                    || qt.term.contains(&stem)
                    || (qt.term.is_ascii()
                        && qt.term.len() >= 5
                        && stem_prefix.len() >= 5
                        && qt.term.starts_with(stem_prefix)))
        })
    };
    // Prune weak tail files with zero excerpts OR Stage-2-rejected low priority (< 0.30) when
    // strong evidence already exists, never pruning files whose filename stem directly matches
    // a query term, and cap total returned files to keep parent-agent context focused.
    let tail_keep_threshold = (thresholds.source_display + 0.02).min(0.95);
    let primary_pkg_final = final_files
        .first()
        .map(|f| package_prefix(&f.path))
        .unwrap_or_default();
    let strong_excerpt_files = final_files.iter().filter(|f| !f.excerpts.is_empty()).count();
    if strategy == RetrievalStrategy::Hybrid && strong_excerpt_files >= 3 {
        let mut kept = Vec::with_capacity(final_files.len());
        for (idx, f) in final_files.into_iter().enumerate() {
            let f_sc = f.score_or_zero();
            let in_primary_pkg = !primary_pkg_final.is_empty()
                && package_prefix(&f.path) == primary_pkg_final
                && f_sc >= thresholds.admit + 0.05;
            if f.priority.is_some_and(|p| p < 0.30)
                && f_sc < 0.85
                && !in_primary_pkg
                && f.excerpts.is_empty()
                && !stem_matches_query(&f.path)
                && !promoted_orchestrators.contains(&f.path)
            {
                continue;
            }
            if idx < 4
                || !f.excerpts.is_empty()
                || f_sc >= tail_keep_threshold
                || in_primary_pkg
                || stem_matches_query(&f.path)
            {
                kept.push(f);
            }
        }
        final_files = kept;
    }
    if strategy == RetrievalStrategy::Hybrid && final_files.len() > MAX_RETURNED_FILES {
        final_files.truncate(MAX_RETURNED_FILES);
    }

    // Populate zero-cost Tree-sitter symbol leads for non-deep-selected files (so `locations only`
    // files always provide real symbols when declarations exist) and collapse repeated split-chunk
    // leads sharing the same symbol name BEFORE truncating so giant functions keep their true span.
    if final_files.is_empty()
        && !bm25_fallback_seeds.is_empty()
        && (issues.contains_key("request-limit") || cancelled.load(Ordering::Relaxed))
    {
        for (path, content_hash) in bm25_fallback_seeds {
            final_files.push(FileEvidence {
                path,
                content_hash,
                score: None,
                raw_score: None,
                origin: EvidenceOrigin::LexicalFallback,
                priority: None,
                roles: Vec::new(),
                selected: Vec::new(),
                excerpts: Vec::new(),
                all_excerpts: Vec::new(),
                selected_presentation_excerpts: Vec::new(),
                source_decisions: Vec::new(),
                leads: Vec::new(),
                source_omitted: false,
            });
        }
    }

    let query_terms = extract_weighted_terms(&options.query);
    for fe in &mut final_files {
        let lower_path = fe.path.to_ascii_lowercase();
        let is_test_path = lower_path.contains(".test.")
            || lower_path.contains(".spec.")
            || lower_path.contains("/__tests__/")
            || lower_path.contains(".test-support.")
            || lower_path.contains("test-support.")
            || lower_path.contains("test_support")
            || lower_path.ends_with("_test.go")
            || lower_path.contains("/tests/");
        if !is_test_path
            && !fe.roles.is_empty()
            && classify_file(&fe.path, None) == FileType::Code
        {
            if !asks_tests_final && fe.roles.iter().any(|r| r == "implementation") {
                // Production files whose inline `#[cfg(test)]` modules are intentionally excluded
                // on non-test queries should not advertise a misleading `test` role.
                fe.roles.retain(|r| r != "test");
            } else if fe.roles.iter().all(|r| r == "test") {
                fe.roles = vec!["implementation".to_string()];
            }
        }
        if fe.roles.is_empty() {
            let fallback_role = if is_test_path {
                "test"
            } else {
                match classify_file(&fe.path, None) {
                    FileType::Config => "config",
                    FileType::Docs => "docs",
                    FileType::Code => "implementation",
                    _ => "data",
                }
            };
            fe.roles.push(fallback_role.to_string());
        }
        if fe.leads.is_empty()
            && fe.excerpts.is_empty()
            && let SnapshotOutcome::Ok(snap) = repo.read_snapshot_for_leads(&fe.path)
        {
            let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
            let local_leads: Vec<crate::types::ReadingLead> = insp
                .units
                .into_iter()
                .filter(|u| {
                    let is_inline_test = u.name == "tests"
                        || u.name.starts_with("tests.")
                        || u.name.starts_with("tests::");
                    !u.class_context
                        && u.name != "source"
                        && u.name != "imports"
                        && !u.name.ends_with(".imports")
                        && (asks_tests_final || !is_inline_test)
                })
                .map(|u| {
                    let u_lower = u.name.to_lowercase();
                    let bonus: f64 = query_terms
                        .iter()
                        .filter(|qt| {
                            if qt.term.chars().count() < 3 {
                                return false;
                            }
                            if u_lower.contains(&qt.term) {
                                return true;
                            }
                            qt.term.is_ascii()
                                && qt.term.len() >= 5
                                && u_lower.contains(&qt.term[..5])
                        })
                        .map(|qt| qt.weight * 0.14)
                        .sum();
                    let is_all_caps = u.name.chars().any(|c| c.is_ascii_alphabetic())
                        && u.name
                            .chars()
                            .all(|c| !c.is_ascii_alphabetic() || c.is_ascii_uppercase());
                    let u_src = snap
                        .source
                        .get(u.source_byte_start..u.source_byte_end)
                        .unwrap_or("");
                    let is_fn = u_src.contains("fn ")
                        || u_src.contains("function ")
                        || u_src.contains("async ")
                        || u_src.contains("def ")
                        || u_src.contains("func ")
                        || u_src.contains("=>");
                    let body_hits: usize = query_terms
                        .iter()
                        .filter(|qt| qt.term.chars().count() >= 3 && u_src.to_lowercase().contains(&qt.term))
                        .count();
                    let body_adj = (body_hits.min(4) as f64) * 0.015;
                    let is_trivial_ctor = u.name.ends_with(".default")
                        || u.name.ends_with(".from")
                        || u.name.ends_with(".new")
                        || u.name.ends_with(".parse");
                    let is_exported = u_src.contains("pub fn ")
                        || u_src.contains("pub async fn ")
                        || u_src.contains("pub(crate) fn ")
                        || u_src.contains("export function ")
                        || u_src.contains("export async function ");
                    let kind_adj = if is_all_caps && bonus == 0.0 {
                        -0.25
                    } else if is_trivial_ctor {
                        -0.12
                    } else if is_exported {
                        0.24
                    } else if is_fn {
                        0.12
                    } else {
                        -0.08
                    };
                    crate::types::ReadingLead {
                        name: u.name,
                        start_line: u.range.start_line,
                        end_line: u.range.end_line,
                        source_byte_start: u.partial.then_some(u.source_byte_start),
                        source_byte_end: u.partial.then_some(u.source_byte_end),
                        score: round4(
                            (fe.score_or_zero() * 0.7 + bonus + body_adj + kind_adj).clamp(0.05, 0.99),
                        ),
                    }
                })
                .collect();
            // Collapse split chunks FIRST so giant functions keep their true full span before truncating.
            let mut merged = collapse_and_rank_leads(local_leads);
            merged.truncate(12);
            fe.leads = merged;
        }
        fe.leads.retain(|l| l.name != "imports" && !l.name.ends_with(".imports"));
        fe.leads = collapse_and_rank_leads(std::mem::take(&mut fe.leads));
    }

    // Collect top exported symbols across returned files for cross-file call-graph linkage.
    let cross_file_syms: Vec<(String, String)> = final_files
        .iter()
        .flat_map(|f| {
            f.leads.iter().take(4).filter_map(move |l| {
                let sn = l.name.rsplit(['.', ':']).next().unwrap_or(&l.name);
                if sn.len() >= 6
                    && !matches!(
                        sn,
                        "default" | "constructor" | "parse" | "format" | "render" | "handle"
                    )
                {
                    Some((f.path.clone(), sn.to_string()))
                } else {
                    None
                }
            })
        })
        .collect();

    // Collect all kept excerpts across returned files so cross-file callee promotion can see
    // helper functions in file A that are called by excerpts in sibling files B, C, D.
    let all_peer_excerpts: Vec<(String, String)> = final_files
        .iter()
        .map(|f| {
            let txt = f
                .excerpts
                .iter()
                .map(|ex| ex.source.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (f.path.clone(), txt)
        })
        .collect();

    let calibrator = crate::calibrate::BetaCalibrator::for_model(
        evaluator.profile().protocol,
        &evaluator.profile().model,
        crate::calibrate::CalibrationDomain::Code,
        Some(&evaluator.profile().calibration),
    );

    for fe in &mut final_files {
        // Zero-cost intra- & cross-file call-graph closure on files with Stage 3 excerpts.
        if !fe.excerpts.is_empty() && !fe.source_omitted {
            let peer_syms: Vec<&str> = cross_file_syms
                .iter()
                .filter(|(p, _)| p != &fe.path)
                .map(|(_, s)| s.as_str())
                .collect();
            let peer_excerpt_text: String = all_peer_excerpts
                .iter()
                .filter(|(p, _)| p != &fe.path)
                .map(|(_, t)| t.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            promote_intra_file_call_graph(
                &repo,
                fe,
                asks_tests_final,
                &peer_syms,
                &peer_excerpt_text,
                &query_terms,
            );
        }
        if let Some(raw_val) = fe.score {
            let raw_s = round4(raw_val);
            fe.raw_score = Some(raw_s);
            fe.score = Some(round4(calibrator.calibrate(raw_s)));
        }
        fe.priority = fe.priority.map(round4);
        for l in &mut fe.leads {
            l.score = round4(l.score);
        }
    }

    // Zero-cost cross-file definition closure: if top returned excerpts call a query-relevant
    // helper whose defining file isn't in `final_files` yet, attach its defining block explicitly
    // labeled `origin: AstClosure` with `score: None` (never fabricating a model probability!).
    if strategy == RetrievalStrategy::Hybrid && !all_code_paths.is_empty() && !final_files.is_empty()
    {
        let existing_paths: HashSet<String> = final_files.iter().map(|f| f.path.clone()).collect();
        let defined_in_returned: HashSet<String> = final_files
            .iter()
            .flat_map(|f| f.leads.iter().map(|l| {
                l.name.rsplit(['.', ':']).next().unwrap_or(&l.name).to_string()
            }))
            .collect();
        let top_excerpt_src: String = final_files
            .iter()
            .take(10)
            .flat_map(|f| f.excerpts.iter().map(|e| e.source.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        let q_terms_def = extract_weighted_terms(&options.query);
        let called_syms: Vec<String> = crate::callers::extract_called_identifiers(&top_excerpt_src)
            .into_iter()
            .filter(|sym| !defined_in_returned.contains(sym))
            .filter(|sym| {
                let sym_low = sym.to_ascii_lowercase();
                q_terms_def.iter().any(|qt| {
                    qt.term.len() >= 4
                        && (sym_low.contains(&qt.term)
                            || (qt.term.is_ascii()
                                && qt.term.len() >= 5
                                && sym_low.contains(&qt.term[..5])))
                })
            })
            .take(3)
            .collect();
        let mut added_defs = 0usize;
        let scanned_n = all_code_paths.len();
        for sym in called_syms {
            if added_defs >= 2 {
                break;
            }
            let sw = crate::callers::find_callers_in_paths(
                &repo, &all_code_paths, scanned_n, &sym, 32,
            );
            if let Some(def) = sw.definitions.first()
                && !existing_paths.contains(&def.path)
                && !final_files.iter().any(|f| f.path == def.path)
                && let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&def.path, true)
            {
                let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
                let all_lines: Vec<&str> = snap.source.split('\n').collect();
                let (s, e, decl_name) = insp
                    .units
                    .iter()
                    .filter(|u| {
                        !u.class_context
                            && u.name != "source"
                            && u.range.start_line <= def.line
                            && u.range.end_line >= def.line
                    })
                    .min_by_key(|u| u.range.end_line.saturating_sub(u.range.start_line))
                    .map(|u| (u.range.start_line, u.range.end_line.min(u.range.start_line + 80), u.name.clone()))
                    .unwrap_or_else(|| (def.line, (def.line + 30).min(all_lines.len()), sym.clone()));
                let src = all_lines[s.saturating_sub(1)..e.min(all_lines.len())].join("\n");
                final_files.push(FileEvidence {
                    path: snap.path.clone(),
                    content_hash: snap.content_hash.clone(),
                    score: None,
                    raw_score: None,
                    origin: EvidenceOrigin::AstClosure,
                    priority: None,
                    roles: vec!["implementation".into()],
                    selected: vec![crate::types::EvidenceRange {
                        start_line: s,
                        end_line: e.min(all_lines.len()),
                        source_byte_start: None,
                        source_byte_end: None,
                    }],
                    excerpts: vec![crate::types::Excerpt {
                        start_line: s,
                        end_line: e.min(all_lines.len()),
                        source: src,
                        source_byte_start: None,
                        source_byte_end: None,
                        partial: false,
                    }],
                    all_excerpts: vec![],
                    selected_presentation_excerpts: vec![],
                    source_decisions: vec![],
                    leads: vec![crate::types::ReadingLead {
                        name: decl_name,
                        start_line: s,
                        end_line: e.min(all_lines.len()),
                        source_byte_start: None,
                        source_byte_end: None,
                        score: 0.91,
                    }],
                    source_omitted: false,
                });
                added_defs += 1;
            }
        }
    }

    // `--exhaustive`: attach 100%-exhaustive AST/comment-filtered caller sweeps for up to 2
    // primary discovered symbols in the top results, ranked by query-term overlap so actionable
    // functions/contracts (`createRequestLogger`, `CreateLoggerOptions`) beat generic wrappers.
    if options.exhaustive && caller_sweeps.is_empty() && !all_code_paths.is_empty() {
        let q_terms_ex = extract_weighted_terms(&options.query);
        let mut sym_candidates: Vec<(usize, String)> = Vec::new();
        let mut seen_syms: HashSet<String> = HashSet::new();
        for f in final_files.iter().take(4) {
            for l in &f.leads {
                let short = l.name.rsplit(['.', ':']).next().unwrap_or(&l.name);
                if short.len() >= 6
                    && (short.contains('_')
                        || short
                            .as_bytes()
                            .windows(2)
                            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase()))
                    && seen_syms.insert(short.to_string())
                {
                    let low = short.to_ascii_lowercase();
                    let q_overlap = q_terms_ex
                        .iter()
                        .filter(|qt| {
                            qt.term.len() >= 4
                                && (low.contains(&qt.term)
                                    || (qt.term.is_ascii()
                                        && qt.term.len() >= 5
                                        && low.contains(&qt.term[..5])))
                        })
                        .count();
                    sym_candidates.push((q_overlap, short.to_string()));
                }
            }
        }
        sym_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let scanned_n = all_code_paths.len();
        for (_, sym) in sym_candidates.into_iter().take(2) {
            let sw = crate::callers::find_callers_in_paths(
                &repo, &all_code_paths, scanned_n, &sym, 120,
            );
            if sw.total_sites > 0 {
                caller_sweeps.push(sw);
            }
        }
    }

    if let Some(cap) = options.max_files
        && cap > 0
        && final_files.len() > cap
    {
        final_files.truncate(cap);
    }

    let mut calibrated_discover_scores: Vec<(String, f64)> = all_discover_raw
        .into_iter()
        .map(|(p, r)| (p, round4(calibrator.calibrate(r))))
        .collect();
    calibrated_discover_scores.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    // Attach compact zero-cost excerpts around the highest query- & cross-file-symbol-matching
    // window inside the top declaration (or YAML/config file) for files without Stage 3 excerpts:
    // - On interrupted/bounded runs: top 5 files (up to 55 lines each)
    // - On complete runs: files ranked #1..#10 that didn't undergo Stage 3 (up to 36 lines each)
    let had_any_excerpts = final_files.iter().any(|f| !f.excerpts.is_empty());
    let bounded_run = !had_any_excerpts
        && (cancelled.load(Ordering::Relaxed) || issues.contains_key("request-limit"));
    let fallback_cap = if bounded_run { 5 } else { 10 };
    let max_snippet_lines = if bounded_run { 54 } else { 36 };
    for fe in final_files.iter_mut().take(fallback_cap) {
        if !fe.excerpts.is_empty() || fe.source_omitted {
            continue;
        }
        let SnapshotOutcome::Ok(snap) = repo.read_snapshot_for_leads(&fe.path) else {
            continue;
        };
        let file_lines: Vec<&str> = snap.source.split('\n').collect();
        if file_lines.is_empty() {
            continue;
        }
        let peer_syms: Vec<&str> = cross_file_syms
            .iter()
            .filter(|(p, _)| p != &fe.path)
            .map(|(_, s)| s.as_str())
            .collect();

        if let Some(top_lead) = fe.leads.first().cloned() {
            let decl_s = top_lead.start_line.clamp(1, file_lines.len());
            let decl_e = top_lead.end_line.clamp(decl_s, file_lines.len());
            let decl_len = decl_e.saturating_sub(decl_s) + 1;
            let (s, e) = if decl_len <= max_snippet_lines + 4 {
                (decl_s, decl_e)
            } else {
                // Giant function (e.g. 1,200-line handler or 2,000-line orchestrator): slide a
                // window INSIDE [decl_s, decl_e] scoring both query terms and cross-file symbol
                // calls so we land on the exact connecting lines instead of opening boilerplate!
                let win_len = max_snippet_lines.min(decl_len);
                let slice_lower: Vec<String> = file_lines[decl_s - 1..decl_e]
                    .iter()
                    .map(|l| l.to_lowercase())
                    .collect();
                let mut best_off = 0usize;
                let mut best_sc = 0.0f64;
                for cand in 0..=decl_len.saturating_sub(win_len) {
                    let end = cand + win_len;
                    let mut sc = 0.0f64;
                    let mut distinct = 0usize;
                    for qt in &query_terms {
                        if qt.term.len() >= 3
                            && slice_lower[cand..end]
                                .iter()
                                .any(|l| l.contains(&qt.term))
                        {
                            sc += qt.weight;
                            distinct += 1;
                        }
                    }
                    for &ps in &peer_syms {
                        let ps_low = ps.to_lowercase();
                        if slice_lower[cand..end].iter().any(|l| l.contains(&ps_low)) {
                            sc += 3.5;
                            distinct += 1;
                        }
                    }
                    let total = sc * (1.0 + 0.25 * distinct.saturating_sub(1) as f64);
                    if total > best_sc {
                        best_sc = total;
                        best_off = cand;
                    }
                }
                let s = decl_s + best_off;
                let e = (s + win_len - 1).min(decl_e);
                (s, e)
            };
            let snippet = file_lines[s - 1..e].join("\n");
            if !snippet.trim().is_empty() {
                fe.excerpts.push(crate::types::Excerpt {
                    start_line: s,
                    end_line: e,
                    source: snippet,
                    source_byte_start: None,
                    source_byte_end: None,
                    partial: s > decl_s || e < decl_e,
                });
            }
        } else if !query_terms.is_empty() {
            // Non-AST config/YAML files (e.g. `.github/workflows/*.yml`, JSON/TOML configs):
            // extract the highest query-matching window.
            let win_len = max_snippet_lines.min(file_lines.len());
            let lower_lines: Vec<String> = file_lines.iter().map(|l| l.to_lowercase()).collect();
            let mut best_s = 0usize;
            let mut best_sc = 0.0f64;
            for cand in 0..=file_lines.len().saturating_sub(win_len) {
                let end = cand + win_len;
                let mut sc = 0.0f64;
                for qt in &query_terms {
                    if qt.term.len() >= 3
                        && lower_lines[cand..end]
                            .iter()
                            .any(|l| l.contains(&qt.term))
                    {
                        sc += qt.weight;
                    }
                }
                if sc > best_sc {
                    best_sc = sc;
                    best_s = cand;
                }
            }
            let s = best_s + 1;
            let e = (best_s + win_len).min(file_lines.len());
            let snippet = file_lines[s - 1..e].join("\n");
            if !snippet.trim().is_empty() {
                fe.excerpts.push(crate::types::Excerpt {
                    start_line: s,
                    end_line: e,
                    source: snippet,
                    source_byte_start: None,
                    source_byte_end: None,
                    partial: s > 1 || e < file_lines.len(),
                });
            }
        }
    }

    // Surface high-confidence overflow paths (`score >= admit + 0.25`) PLUS any admitted
    // candidate containing a symbol whose name directly matches >= 2 query terms/stems
    // (e.g. a dedicated E2E test verifying the exact behavior), keeping `omitted_candidates` 1:1.
    let returned_paths: HashSet<&str> = final_files.iter().map(|f| f.path.as_str()).collect();
    let has_strong_sym_match = |path: &str| -> bool {
        let SnapshotOutcome::Ok(snap) = repo.read_snapshot_for_leads(path) else {
            return false;
        };
        let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
        insp.units.into_iter().any(|u| {
            if u.class_context || u.name == "source" || u.name == "imports" {
                return false;
            }
            let u_low = u.name.to_lowercase();
            let hits = query_terms
                .iter()
                .filter(|qt| {
                    qt.term.len() >= 4
                        && (u_low.contains(&qt.term)
                            || (qt.term.is_ascii()
                                && qt.term.len() >= 5
                                && u_low.contains(&qt.term[..5])))
                })
                .count();
            hits >= 2
        })
    };
    let mut overflow_all: Vec<&Candidate> = candidates
        .values()
        .filter(|c| {
            !returned_paths.contains(c.path.as_str())
                && (c.score >= thresholds.admit + 0.25 || has_strong_sym_match(&c.path))
        })
        .collect();
    overflow_all.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });
    let omitted_candidates = overflow_all.len();
    let additional_leads: Vec<String> = overflow_all
        .into_iter()
        .take(20)
        .map(|c| c.path.clone())
        .collect();

    // Populate zero-cost top 2 Tree-sitter symbol hints (`name@start-end`) for each overflow
    // path, rewarding symbols referenced directly by returned excerpts (e.g. `SystemOneRequest`).
    let returned_excerpt_text: String = final_files
        .iter()
        .flat_map(|f| f.excerpts.iter().map(|ex| ex.source.as_str()))
        .collect::<Vec<_>>()
        .join("\n");
    let mut additional_lead_symbols: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in &additional_leads {
        if let SnapshotOutcome::Ok(snap) = repo.read_snapshot_for_leads(path) {
            let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
            let mut syms: Vec<(f64, usize, String)> = insp
                .units
                .into_iter()
                .filter(|u| {
                    !u.class_context
                        && u.name != "source"
                        && u.name != "imports"
                        && !u.name.ends_with(".imports")
                        && u.range.end_line > u.range.start_line
                })
                .map(|u| {
                    let u_low = u.name.to_lowercase();
                    let short = u.name.rsplit(['.', ':']).next().unwrap_or(&u.name);
                    let ref_bonus = if short.len() >= 5 && returned_excerpt_text.contains(short) {
                        6.0
                    } else {
                        0.0
                    };
                    let hits: f64 = query_terms
                        .iter()
                        .filter(|qt| {
                            qt.term.len() >= 3
                                && (u_low.contains(&qt.term)
                                    || (qt.term.is_ascii()
                                        && qt.term.len() >= 5
                                        && u_low.contains(&qt.term[..5])))
                        })
                        .map(|qt| qt.weight)
                        .sum::<f64>()
                        + ref_bonus;
                    (
                        hits,
                        u.range.start_line,
                        format!("{}@{}-{}", u.name, u.range.start_line, u.range.end_line),
                    )
                })
                .collect();
            syms.sort_by(|a, b| {
                b.0.partial_cmp(&a.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.cmp(&b.1))
            });
            let mut deduped = Vec::new();
            for (_, _, s) in syms {
                let base = s.split('@').next().unwrap_or(&s);
                if !deduped.iter().any(|x: &String| x.split('@').next() == Some(base)) {
                    deduped.push(s);
                    if deduped.len() >= 2 {
                        break;
                    }
                }
            }
            if !deduped.is_empty() {
                additional_lead_symbols.insert(path.clone(), deduped);
            }
        }
    }

    if let Some(rl) = issues.get_mut("request-limit") {
        *rl = (*rl).min(1);
    }

    let repo_ctx = find_repository_context(&repo, &final_files);
    let metrics = evaluator.metrics();
    let issue_list: Vec<IssueCount> = issues
        .into_iter()
        .map(|(kind, count)| IssueCount { kind, count })
        .collect();

    let status = if cancelled.load(Ordering::Relaxed) {
        RetrievalStatus::Interrupted
    } else if !issue_list.is_empty() {
        RetrievalStatus::Incomplete
    } else {
        RetrievalStatus::Complete
    };

    let hint = if issue_list.iter().any(|i| i.kind == "request-limit") {
        Some("Search stopped at --max-requests; raise --max-requests for fuller coverage.".into())
    } else if issue_list.iter().any(|i| i.kind == "timeout") {
        Some("Search reached --timeout; increase --timeout for fuller coverage.".into())
    } else {
        None
    };

    Ok(RetrievalResult {
        schema_version: 1,
        root: repo.root().display().to_string(),
        query: options.query,
        status,
        files: final_files,
        additional_leads,
        additional_lead_symbols,
        omitted_candidates,
        lexical_match_files,
        caller_sweeps,
        calibrated_discover_scores,
        repository_context: repo_ctx,
        issues: issue_list,
        warnings: metrics.cache_issues,
        hint,
        provider_failure,
        counts: SearchCounts {
            requests: metrics.requests,
            cache_hits: metrics.cache_hits,
            inspected_files: inspected_files.len(),
            input_tokens: metrics.input_tokens,
            output_tokens: metrics.output_tokens,
            wall_ms: started.elapsed().as_millis() as u64,
            server_ms: metrics.server_ms,
        },
    })
}

/// Zero-cost intra- & cross-file call-graph closure: promotes directly-called helper functions
/// (1- and 2-hop callees), same-file callers of top selected symbols, and functions that call
/// exported symbols defined in other returned files so end-to-end call chains stay intact.
fn promote_intra_file_call_graph(
    repo: &RepoFilesystem,
    fe: &mut FileEvidence,
    asks_tests: bool,
    peer_syms: &[&str],
    peer_excerpt_text: &str,
    query_terms: &[crate::hybrid::QueryTerm],
) {
    let SnapshotOutcome::Ok(snap) = repo.read_snapshot_for_leads(&fe.path) else {
        return;
    };
    let file_lines: Vec<&str> = snap.source.split('\n').collect();
    if file_lines.is_empty() {
        return;
    }
    let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
    // Merge split chunks per symbol name to get each declaration's true full span.
    let mut decls: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for u in insp.units {
        if u.class_context
            || u.name == "source"
            || u.name == "imports"
            || u.name.ends_with(".imports")
        {
            continue;
        }
        if !asks_tests
            && (u.name == "tests"
                || u.name.starts_with("tests.")
                || u.name.starts_with("tests::"))
        {
            continue;
        }
        let e = decls
            .entry(u.name)
            .or_insert((u.range.start_line, u.range.end_line));
        e.0 = e.0.min(u.range.start_line);
        e.1 = e.1.max(u.range.end_line);
    }

    // Any overlap with an already-kept excerpt disqualifies promotion so we never emit duplicate lines.
    let overlaps_existing = |excerpts: &[crate::types::Excerpt], s: usize, e: usize| -> bool {
        excerpts
            .iter()
            .any(|ex| ex.start_line <= e && ex.end_line >= s)
    };
    let is_executable = |s: usize, e: usize| -> bool {
        let lo = s.saturating_sub(1).min(file_lines.len());
        let hi = e.min(file_lines.len());
        let body = file_lines[lo..hi].join("\n");
        body.contains("fn ")
            || body.contains("function ")
            || body.contains("async ")
            || body.contains("def ")
            || body.contains("func ")
            || body.contains("=>")
    };
    let short_name = |name: &str| -> String {
        name.rsplit(['.', ':'])
            .next()
            .unwrap_or(name)
            .to_string()
    };

    let top_existing = fe
        .leads
        .iter()
        .map(|l| l.score)
        .fold(0.88f64, f64::max);
    let callee_score = (top_existing - 0.02).clamp(0.75, 0.89);

    let mut promoted: Vec<(String, usize, usize, f64)> = Vec::new();
    let mut active_text: String = fe
        .excerpts
        .iter()
        .map(|ex| ex.source.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    // Pass A (up to 2 hops): promote substantive directly-called helper functions (>= 8 lines)
    // inside kept excerpts without outranking the file's primary entry points.
    for hop in 0..2 {
        let mut hop_hits: Vec<(String, usize, usize, bool, usize)> = Vec::new();
        for (name, &(s, e)) in &decls {
            if overlaps_existing(&fe.excerpts, s, e)
                || promoted.iter().any(|p| p.0 == *name || (p.1 <= e && p.2 >= s))
            {
                continue;
            }
            let span_lines = e.saturating_sub(s) + 1;
            if !(8..=260).contains(&span_lines) || !is_executable(s, e) {
                continue;
            }
            let sn = short_name(name);
            if sn.len() < 4 || matches!(sn.as_str(), "new" | "default" | "from" | "clone" | "parse") {
                continue;
            }
            let call_pat = format!("{sn}(");
            let intra_cnt = active_text.matches(&call_pat).count();
            let peer_cnt = if hop == 0 {
                peer_excerpt_text.matches(&call_pat).count()
            } else {
                0
            };
            let count = intra_cnt + peer_cnt;
            if count > 0 {
                // On hop 1 or single-call helpers, require at least one query-term/stem match
                // so unrelated utility helpers aren't dragged in; prioritize helpers matching
                // query terms ahead of generic plumbing when choosing top callees.
                let lo = s.saturating_sub(1).min(file_lines.len());
                let hi = e.min(file_lines.len());
                let body_low = file_lines[lo..hi].join("\n").to_lowercase();
                let matches_q = query_terms.iter().any(|qt| {
                    if qt.term.len() < 4 {
                        return false;
                    }
                    let stem = if qt.term.is_ascii() && qt.term.len() >= 5 {
                        &qt.term[..5]
                    } else {
                        qt.term.as_str()
                    };
                    body_low.contains(&qt.term) || (stem.len() >= 5 && body_low.contains(stem))
                });
                if count >= 2 || (hop == 0 && matches_q) {
                    hop_hits.push((name.clone(), s, e, matches_q, count));
                }
            }
        }
        hop_hits.sort_by(|a, b| {
            b.3.cmp(&a.3)
                .then_with(|| b.4.cmp(&a.4))
                .then_with(|| a.1.cmp(&b.1))
        });
        let cap = if hop == 0 { 4 } else { 1 };
        for (name, s, e, _, _) in hop_hits.into_iter().take(cap) {
            let lo = s.saturating_sub(1).min(file_lines.len());
            let hi = e.min(file_lines.len());
            active_text.push('\n');
            active_text.push_str(&file_lines[lo..hi].join("\n"));
            promoted.push((name, s, e, callee_score));
        }
    }

    // Pass A2: promote (or boost lead priority of) up to 3 compact (<= 24-line) domain schema
    // types and any contiguous referenced top-level constant block referenced in kept excerpts.
    let mut schema_hits: Vec<(String, usize, usize, usize, bool)> = Vec::new();
    let mut ref_consts: Vec<(usize, usize, String)> = Vec::new();
    for (name, &(s, e)) in &decls {
        if promoted.iter().any(|p| p.0 == *name || (p.1 <= e && p.2 >= s)) {
            continue;
        }
        let span_lines = e.saturating_sub(s) + 1;
        if span_lines > 24 {
            continue;
        }
        let lo = s.saturating_sub(1).min(file_lines.len());
        let hi = e.min(file_lines.len());
        let body = file_lines[lo..hi].join("\n");
        let sn = short_name(name);
        if sn.len() < 5 {
            continue;
        }
        let refs = active_text.matches(sn.as_str()).count();
        if refs == 0 {
            continue;
        }
        if span_lines <= 3 && (body.contains("const ") || body.contains("pub const ")) {
            if !overlaps_existing(&fe.excerpts, s, e) {
                ref_consts.push((s, e, name.clone()));
            }
            continue;
        }
        if span_lines < 3 {
            continue;
        }
        let is_schema = body.contains("pub struct ")
            || body.contains("export interface ")
            || body.contains("export type ");
        if !is_schema || body.contains("#[arg(") {
            continue;
        }
        let already_ex = overlaps_existing(&fe.excerpts, s, e);
        schema_hits.push((name.clone(), s, e, refs, already_ex));
    }
    if !ref_consts.is_empty() {
        ref_consts.sort_by_key(|(s, e, _)| (*s, *e));
        // Keep each referenced constant's exact span in `fe.leads`, while rendering contiguous
        // referenced constants as one compact source block without misreporting any constant's span.
        let (cs, mut ce, _) = ref_consts[0].clone();
        let mut grouped = vec![ref_consts[0].clone()];
        for item in &ref_consts[1..] {
            if item.0 <= ce + 3 && item.1.saturating_sub(cs) < 12 {
                ce = ce.max(item.1);
                grouped.push(item.clone());
            }
        }
        if !overlaps_existing(&fe.excerpts, cs, ce) {
            let lo = cs.saturating_sub(1).min(file_lines.len());
            let hi = ce.min(file_lines.len());
            let snippet = file_lines[lo..hi].join("\n");
            if !snippet.trim().is_empty() {
                fe.excerpts.push(crate::types::Excerpt {
                    start_line: cs,
                    end_line: ce,
                    source: snippet,
                    source_byte_start: None,
                    source_byte_end: None,
                    partial: false,
                });
                for (s, e, cname) in grouped {
                    if !fe.leads.iter().any(|l| l.name == cname) {
                        fe.leads.push(crate::types::ReadingLead {
                            name: cname,
                            start_line: s,
                            end_line: e,
                            source_byte_start: None,
                            source_byte_end: None,
                            score: 0.91,
                        });
                    }
                }
            }
        }
    }
    schema_hits.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
    for (name, s, e, _, already_ex) in schema_hits.into_iter().take(3) {
        if already_ex {
            if let Some(existing) = fe.leads.iter_mut().find(|l| l.name == name) {
                existing.score = existing.score.max(0.92);
            } else {
                fe.leads.push(crate::types::ReadingLead {
                    name,
                    start_line: s,
                    end_line: e,
                    source_byte_start: None,
                    source_byte_end: None,
                    score: 0.92,
                });
            }
        } else {
            promoted.push((name, s, e, 0.92));
        }
    }

    // Pass A3: promote a substantive constructor (> 13 lines) when its body constructs a
    // referenced peer schema type or directly matches multiple query terms.
    for (name, &(s, e)) in &decls {
        if !name.ends_with(".new")
            || overlaps_existing(&fe.excerpts, s, e)
            || promoted.iter().any(|p| p.0 == *name || (p.1 <= e && p.2 >= s))
        {
            continue;
        }
        let span_lines = e.saturating_sub(s) + 1;
        if !(14..=65).contains(&span_lines) {
            continue;
        }
        let lo = s.saturating_sub(1).min(file_lines.len());
        let hi = e.min(file_lines.len());
        let body = file_lines[lo..hi].join("\n");
        let refs_peer = peer_syms
            .iter()
            .any(|ps| body.contains(&format!("{ps} {{")) || body.contains(&format!("{ps}::")));
        let body_low = body.to_lowercase();
        let q_hits = query_terms
            .iter()
            .filter(|qt| qt.term.len() >= 4 && body_low.contains(&qt.term))
            .count();
        if refs_peer || q_hits >= 2 {
            promoted.push((name.clone(), s, e, 0.92));
            break;
        }
    }

    // Pass B: promote same-file callers of selected symbols AND functions calling exported
    // symbols from other returned files (including giant orchestrator functions > 200 lines,
    // extracted as a tight 65-line window around their peer-symbol call sites!).
    let selected_short_names: Vec<String> = fe
        .leads
        .iter()
        .filter(|l| {
            fe.excerpts
                .iter()
                .any(|ex| l.start_line <= ex.end_line && l.end_line >= ex.start_line)
        })
        .map(|l| short_name(&l.name))
        .filter(|sn| sn.len() >= 5)
        .collect();
    let mut caller_hits: Vec<(String, usize, usize, usize, bool)> = Vec::new();
    for (name, &(s, e)) in &decls {
        if overlaps_existing(&fe.excerpts, s, e)
            || promoted.iter().any(|p| p.0 == *name || (p.1 <= e && p.2 >= s))
            || !is_executable(s, e)
        {
            continue;
        }
        let lo = s.saturating_sub(1).min(file_lines.len());
        let hi = e.min(file_lines.len());
        let body = file_lines[lo..hi].join("\n");
        let intra_calls = selected_short_names
            .iter()
            .filter(|sn| body.contains(&format!("{sn}(")))
            .count();
        let peer_calls = peer_syms
            .iter()
            .filter(|ps| body.contains(&format!("{ps}(")) || body.contains(&format!("{ps}::")))
            .count();
        let total_calls = intra_calls + peer_calls * 2;
        let span_len = e.saturating_sub(s);
        if span_len <= 200 {
            if intra_calls >= 2 || peer_calls >= 1 || (intra_calls == 1 && span_len <= 45) {
                caller_hits.push((name.clone(), s, e, total_calls, false));
            }
        } else if peer_calls >= 2 {
            // Giant orchestrator (e.g. `main::run`, `streamChat`): extract a 65-line window
            // centered on the highest concentration of peer-symbol call sites!
            let decl_lines = &file_lines[lo..hi];
            let win_len = 65usize.min(decl_lines.len());
            let mut best_off = 0usize;
            let mut best_hits = 0usize;
            for cand in 0..=decl_lines.len().saturating_sub(win_len) {
                let win_text = decl_lines[cand..cand + win_len].join("\n");
                let hits = peer_syms
                    .iter()
                    .filter(|ps| {
                        win_text.contains(&format!("{ps}("))
                            || win_text.contains(&format!("{ps}::"))
                    })
                    .count();
                if hits > best_hits {
                    best_hits = hits;
                    best_off = cand;
                }
            }
            if best_hits >= 2 {
                let mut ws = s + best_off;
                // Determine the enclosing function body's top-level statement indentation
                // (shallowest non-empty code line inside [s+1, e-1]) and walk `ws` backwards
                // up to 24 lines so partial windows ALWAYS begin on a true top-level statement
                // rather than mid-closure or mid-`else`.
                let body_indent = file_lines[lo.saturating_add(1).min(hi)..hi]
                    .iter()
                    .filter_map(|l| {
                        let t = l.trim();
                        if t.is_empty() || t.starts_with('}') || t.starts_with("//") {
                            None
                        } else {
                            Some(l.len() - l.trim_start().len())
                        }
                    })
                    .min()
                    .unwrap_or(4);
                let min_ws = ws.saturating_sub(24).max(s);
                while ws > min_ws {
                    let cur_line = file_lines.get(ws.saturating_sub(1)).copied().unwrap_or("");
                    let cur_trimmed = cur_line.trim();
                    let cur_indent = cur_line.len() - cur_line.trim_start().len();
                    let prev_trimmed = file_lines
                        .get(ws.saturating_sub(2))
                        .map(|l| l.trim())
                        .unwrap_or("");
                    let clean_start = cur_indent <= body_indent
                        && !cur_trimmed.is_empty()
                        && !cur_trimmed.starts_with('}')
                        && !cur_trimmed.starts_with("else")
                        && !cur_trimmed.starts_with('.')
                        && (prev_trimmed.is_empty()
                            || prev_trimmed.ends_with(';')
                            || prev_trimmed.ends_with('}')
                            || prev_trimmed.starts_with("//"));
                    if clean_start {
                        break;
                    }
                    ws -= 1;
                }
                let mut we = (ws + win_len - 1).min(e);
                let max_we = (ws + 95).min(e);
                // Advance past the current statement and absorb any immediately following
                // connected peer-symbol call within a 14-line lookahead (capped at 95 lines).
                let finish_stmt = |mut end_l: usize| -> usize {
                    let cap = (end_l + 24).min(max_we);
                    while end_l < cap {
                        let cur_line = file_lines.get(end_l.saturating_sub(1)).copied().unwrap_or("");
                        let cur_indent = cur_line.len() - cur_line.trim_start().len();
                        let cur = cur_line.trim();
                        if cur_indent <= body_indent && (cur.ends_with(';') || cur.ends_with('}')) {
                            break;
                        }
                        end_l += 1;
                    }
                    end_l
                };
                we = finish_stmt(we);
                for _ in 0..2 {
                    let look_hi = (we + 14).min(max_we);
                    if look_hi <= we {
                        break;
                    }
                    let next_chunk = file_lines[we..look_hi].join("\n");
                    let has_peer = peer_syms.iter().any(|ps| {
                        next_chunk.contains(&format!("{ps}("))
                            || next_chunk.contains(&format!("{ps}::"))
                    });
                    if has_peer {
                        we = finish_stmt(look_hi);
                    } else {
                        break;
                    }
                }
                caller_hits.push((name.clone(), ws, we, total_calls, true));
            }
        }
    }
    caller_hits.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
    let mut added_partial = false;
    for (name, s, e, _, is_partial) in caller_hits.into_iter().take(2) {
        if is_partial {
            let lo = s.saturating_sub(1).min(file_lines.len());
            let hi = e.min(file_lines.len());
            let snippet = file_lines[lo..hi].join("\n");
            if !snippet.trim().is_empty() {
                added_partial = true;
                fe.excerpts.push(crate::types::Excerpt {
                    start_line: s,
                    end_line: e,
                    source: snippet,
                    source_byte_start: None,
                    source_byte_end: None,
                    partial: true,
                });
                let (full_s, full_e) = decls.get(&name).copied().unwrap_or((s, e));
                if let Some(existing) = fe.leads.iter_mut().find(|l| l.name == name) {
                    existing.score = existing.score.max(0.94);
                } else {
                    fe.leads.push(crate::types::ReadingLead {
                        name,
                        start_line: full_s,
                        end_line: full_e,
                        source_byte_start: None,
                        source_byte_end: None,
                        score: 0.94,
                    });
                }
            }
        } else {
            promoted.push((name, s, e, 0.94));
        }
    }

    // Pass C: surface up to 1 high-signal inline test function (`tests.*`) as a 1-line
    // declaration location lead (NOT a source excerpt) when its name directly matches >= 2
    // query terms/stems, giving agents a direct jump target to the strongest verification test.
    if !asks_tests {
        let mut best_test: Option<(usize, String, usize, usize)> = None;
        let insp_tests = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
        for u in insp_tests.units {
            if u.class_context
                || !(u.name.starts_with("tests.") || u.name.starts_with("tests::"))
                || u.name.ends_with(".imports")
            {
                continue;
            }
            let u_low = u.name.to_lowercase();
            let q_matches = query_terms
                .iter()
                .filter(|qt| {
                    if qt.term.len() < 4 {
                        return false;
                    }
                    let stem = if qt.term.is_ascii() && qt.term.len() >= 5 {
                        &qt.term[..5]
                    } else {
                        qt.term.as_str()
                    };
                    u_low.contains(&qt.term) || (stem.len() >= 5 && u_low.contains(stem))
                })
                .count();
            if q_matches >= 2
                && best_test
                    .as_ref()
                    .is_none_or(|b| q_matches > b.0)
            {
                best_test = Some((q_matches, u.name, u.range.start_line, u.range.end_line));
            }
        }
        if let Some((q_matches, name, s, e)) = best_test
            && !fe.leads.iter().any(|l| l.name == name)
        {
            // When a compact (<= 45-line) unit test's name directly matches >= 3 query terms,
            // surface it as a direct evidence excerpt in addition to a declaration location lead.
            if q_matches >= 3 && e.saturating_sub(s) <= 45 && !overlaps_existing(&fe.excerpts, s, e)
            {
                promoted.push((name, s, e, 0.90));
            } else {
                fe.leads.push(crate::types::ReadingLead {
                    name,
                    start_line: s,
                    end_line: e,
                    source_byte_start: None,
                    source_byte_end: None,
                    score: 0.72,
                });
                added_partial = true;
            }
        }
    }

    if promoted.is_empty() && !added_partial {
        return;
    }
    for (name, s, e, sc) in promoted {
        let lo = s.saturating_sub(1).min(file_lines.len());
        let hi = e.min(file_lines.len());
        let snippet = file_lines[lo..hi].join("\n");
        if snippet.trim().is_empty() {
            continue;
        }
        fe.excerpts.push(crate::types::Excerpt {
            start_line: s,
            end_line: e,
            source: snippet,
            source_byte_start: None,
            source_byte_end: None,
            partial: false,
        });
        if !fe.leads.iter().any(|l| l.name == name) {
            fe.leads.push(crate::types::ReadingLead {
                name,
                start_line: s,
                end_line: e,
                source_byte_start: None,
                source_byte_end: None,
                score: sc,
            });
        } else if let Some(existing) = fe.leads.iter_mut().find(|l| l.name == name) {
            existing.score = existing.score.max(sc);
        }
    }
    fe.excerpts.sort_by_key(|ex| (ex.start_line, ex.end_line));
    fe.leads = collapse_and_rank_leads(std::mem::take(&mut fe.leads));
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn shrink_nav_item(item: &mut NavigationItem, max_bytes: usize) {
    match &mut item.payload {
        NavigationPayload::File { file_preview } => {
            if file_preview.text.len() > max_bytes {
                let mut cut = max_bytes;
                while cut > 0 && !file_preview.text.is_char_boundary(cut) {
                    cut -= 1;
                }
                file_preview.text.truncate(cut);
                file_preview.preview_bytes = file_preview.text.len();
                file_preview.truncated = true;
            }
            if file_preview.declarations.len() > 16 {
                file_preview.declarations.truncate(16);
                file_preview.declaration_index_truncated = true;
            }
        }
        NavigationPayload::Directory { child_preview } => {
            if child_preview.entries.len() > 24 {
                child_preview.entries.truncate(24);
                child_preview.truncated = true;
            }
            for s in &mut child_preview.content_samples {
                if s.source.len() > 160 {
                    let mut cut = 160;
                    while cut > 0 && !s.source.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    s.source.truncate(cut);
                    s.truncated = true;
                }
            }
        }
    }
}

fn mark_omitted(files: &mut HashMap<String, FileEvidence>, path: &str) {
    if let Some(f) = files.get_mut(path) {
        f.roles.clear();
        f.priority = None;
        f.selected.clear();
        f.excerpts.clear();
        f.all_excerpts.clear();
        f.selected_presentation_excerpts.clear();
        f.source_decisions.clear();
        f.leads.clear();
        f.source_omitted = true;
    }
}

fn preview_directory(repo: &RepoFilesystem, rel_dir: &str) -> Option<DirectoryPreview> {
    let listing = repo.list_dir(rel_dir);
    if !listing.issues.is_empty() && listing.entries.is_empty() {
        return None;
    }
    let mut entries = Vec::new();
    let mut sampled_files = 0usize;
    let mut sampled_directories = 0usize;
    let mut sampled_extensions: BTreeMap<String, usize> = BTreeMap::new();
    let mut truncated = false;
    let mut bytes = 0usize;

    for child in listing.entries {
        let entry = DirEntrySummary {
            name: child.name.clone(),
            kind: if child.is_dir { "directory" } else { "file" },
        };
        let sz = child.name.len() + 24;
        if entries.len() >= 40 || bytes + sz > 1_800 {
            truncated = true;
            break;
        }
        bytes += sz;
        if child.is_dir {
            sampled_directories += 1;
        } else {
            sampled_files += 1;
            let ext = Path::new(&child.name)
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| format!(".{s}"))
                .unwrap_or_else(|| "[no extension]".to_string());
            *sampled_extensions.entry(ext).or_insert(0) += 1;
        }
        entries.push(entry);
    }

    Some(DirectoryPreview {
        entries,
        truncated,
        sampled_files,
        sampled_directories,
        sampled_extensions,
        content_samples: Vec::new(),
    })
}

fn attach_directory_samples(
    repo: &RepoFilesystem,
    item: &mut NavigationItem,
    inspected: &mut HashSet<String>,
    progress_bytes: &mut u64,
) {
    let NavigationPayload::Directory {
        ref mut child_preview,
    } = item.payload
    else {
        return;
    };
    let file_names: Vec<String> = child_preview
        .entries
        .iter()
        .filter(|e| e.kind == "file")
        .map(|e| e.name.clone())
        .collect();
    if file_names.is_empty() {
        return;
    }
    let per_file = (DIR_CONTENT_BUDGET_BYTES / file_names.len().max(1)).clamp(80, 640);
    let mut total_bytes = 0usize;
    for name in file_names {
        if total_bytes >= DIR_CONTENT_BUDGET_BYTES {
            break;
        }
        let rel = if item.path.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", item.path)
        };
        if let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&rel, true) {
            if snap.source.len() > 1_000_000 {
                continue;
            }
            if inspected.insert(snap.path.clone()) {
                *progress_bytes = progress_bytes.saturating_add(snap.source.len() as u64);
            }
            item.donor_hashes.push((snap.path, snap.content_hash));
            let sample = sample_head_mid_tail(&snap.source, per_file);
            total_bytes += sample.len();
            child_preview.content_samples.push(DirContentSample {
                name,
                truncated: snap.source.len() > per_file,
                source: sample,
            });
        }
    }
}

fn sample_head_mid_tail(src: &str, budget: usize) -> String {
    if src.len() <= budget {
        return src.to_string();
    }
    let part = (budget / 3).max(24);
    let slice_utf8 = |start: usize, max_len: usize| -> &str {
        let mut s = start.min(src.len());
        while s < src.len() && !src.is_char_boundary(s) {
            s += 1;
        }
        let mut e = (s + max_len).min(src.len());
        while e > s && !src.is_char_boundary(e) {
            e -= 1;
        }
        &src[s..e]
    };
    let mid_start = (src.len() / 2).saturating_sub(part / 2);
    let tail_start = src.len().saturating_sub(part);
    format!(
        "{}\n...\n{}\n...\n{}",
        slice_utf8(0, part),
        slice_utf8(mid_start, part),
        slice_utf8(tail_start, part)
    )
}

fn build_nav_file_preview(snap: &Snapshot, query: &str) -> FilePreview {
    let qp = build_file_preview(&snap.path, &snap.source, query, FILE_PREVIEW_BUDGET_BYTES);
    let ext = Path::new(&snap.path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_default();
    FilePreview {
        size_bytes: snap.source.len(),
        extension: ext,
        text: qp.text,
        preview_bytes: qp.preview_bytes,
        truncated: qp.truncated,
        range: qp.range_label,
        declarations: decl_summaries_from_ranges(&qp.declarations),
        declaration_index_truncated: qp.declaration_index_truncated,
    }
}

fn find_relation_anchor(
    repo: &RepoFilesystem,
    candidates: &HashMap<String, Candidate>,
    admit_threshold: f64,
) -> Option<RelationAnchor> {
    let mut sorted: Vec<&Candidate> = candidates.values().collect();
    sorted.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });
    for c in sorted {
        if c.score <= admit_threshold {
            break;
        }
        let Some(snap) = repo.is_unchanged(&c.path, &c.content_hash) else {
            continue;
        };
        let insp = inspect_source(
            &snap.path,
            &snap.source,
            snap.source.len().max(DEFAULT_MAX_UNIT_BYTES),
        );
        let mut syms: BTreeSet<String> = BTreeSet::new();
        for u in &insp.units {
            if u.class_context
                && let Some(owner) = u.name.split('.').next()
                && !owner.is_empty()
            {
                syms.insert(owner.to_string());
            }
        }
        if !syms.is_empty() && syms.len() <= 24 {
            return Some(RelationAnchor {
                path: c.path.clone(),
                symbols: syms.into_iter().collect(),
            });
        }
    }
    None
}

fn collapse_and_rank_leads(leads: Vec<crate::types::ReadingLead>) -> Vec<crate::types::ReadingLead> {
    if leads.is_empty() {
        return leads;
    }
    let mut merged: HashMap<String, crate::types::ReadingLead> = HashMap::new();
    for lead in leads {
        merged
            .entry(lead.name.clone())
            .and_modify(|e| {
                e.start_line = e.start_line.min(lead.start_line);
                e.end_line = e.end_line.max(lead.end_line);
                e.score = e.score.max(lead.score);
                if e.source_byte_start.is_some() || lead.source_byte_start.is_some() {
                    e.source_byte_start = None;
                    e.source_byte_end = None;
                }
            })
            .or_insert(lead);
    }
    let mut out: Vec<crate::types::ReadingLead> = merged.into_values().collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.name.cmp(&b.name))
    });
    out.truncate(20);
    out
}

fn find_repository_context(repo: &RepoFilesystem, files: &[FileEvidence]) -> RepositoryContext {
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    dirs.insert(String::new());
    for f in files {
        let mut cur = Path::new(&f.path).parent();
        while let Some(p) = cur {
            let s = p.to_string_lossy().to_string();
            if s.is_empty() || s == "." {
                break;
            }
            dirs.insert(s);
            cur = p.parent();
        }
    }
    let mut instruction_files = Vec::new();
    let mut incomplete = false;
    for dir in dirs {
        let rel = if dir.is_empty() {
            "AGENTS.md".to_string()
        } else {
            format!("{dir}/AGENTS.md")
        };
        match repo.lookup_instruction_file(&rel) {
            Ok(true) => instruction_files.push(rel),
            Ok(false) => {}
            Err(_) => incomplete = true,
        }
    }
    RepositoryContext {
        instruction_files,
        instruction_lookup_incomplete: incomplete,
    }
}
