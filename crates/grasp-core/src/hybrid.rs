use crate::file_types::{classify_file, FileType};
use crate::fs::{RepoFilesystem, Snapshot, SnapshotOutcome};
use crate::syntax::{inspect_source, DEFAULT_MAX_UNIT_BYTES};
use rayon::prelude::*;
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone)]
pub struct QueryTerm {
    pub term: String,
    pub weight: f64,
}

#[derive(Debug, Clone)]
pub struct HybridSeed {
    pub snapshot: Snapshot,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct HybridPlan {
    pub total_files: usize,
    pub lexical_match_files: usize,
    pub file_seeds: Vec<HybridSeed>,
    pub conceptual_dirs: Vec<String>,
    pub all_eligible_paths: HashSet<String>,
}

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "before", "between", "by", "can", "code", "do",
    "does", "each", "file", "files", "for", "from", "function", "get", "has", "have", "how", "if",
    "in", "into", "is", "it", "its", "like", "method", "new", "not", "of", "on", "one", "only",
    "or", "other", "out", "per", "set", "should", "so", "some", "such", "that", "the", "their",
    "them", "then", "there", "these", "they", "this", "to", "under", "up", "use", "used", "using",
    "via", "was", "what", "when", "where", "which", "while", "who", "why", "will", "with",
    "without",
];

/// Return true only when the query explicitly asks about tests/specs as whole words
/// (avoids false positives on substrings like "latest" or "inspect").
pub fn query_mentions_tests(query: &str) -> bool {
    static TEST_WORD_RE: OnceLock<Regex> = OnceLock::new();
    let re = TEST_WORD_RE
        .get_or_init(|| Regex::new(r"(?i)\b(?:tests?|specs?|testing|vitest|pytest|jest|unittest)\b").unwrap());
    re.is_match(query)
}

/// Extract weighted lowercase query terms, keeping both compound identifiers (`OAUTH_TOKEN`,
/// `API_V2`, `api-gateway`, `Retry-After`) at higher weight and split sub-tokens.
pub fn extract_weighted_terms(query: &str) -> Vec<QueryTerm> {
    static RAW_RE: OnceLock<Regex> = OnceLock::new();
    let raw_re = RAW_RE
        .get_or_init(|| Regex::new(r"[\p{L}\p{N}][\p{L}\p{N}_\-/]{1,}").unwrap());
    let norm: String = query.nfkc().collect();
    let stops: HashSet<&str> = STOPWORDS.iter().copied().collect();

    let mut weights: BTreeMap<String, f64> = BTreeMap::new();
    for m in raw_re.find_iter(&norm) {
        let raw = m.as_str();
        let lower = raw.to_lowercase();
        let has_special_shape = raw.contains('_')
            || raw.contains('-')
            || raw.contains('/')
            || (raw.chars().any(|c| c.is_ascii_uppercase())
                && raw.chars().skip(1).any(|c| c.is_ascii_uppercase()))
            || raw.chars().any(|c| c.is_ascii_digit());

        if lower.chars().count() >= 2 && !stops.contains(lower.as_str()) {
            let w = if has_special_shape { 2.4 } else { 1.0 };
            weights
                .entry(lower.clone())
                .and_modify(|e| *e = e.max(w))
                .or_insert(w);
        }

        // Split compound tokens on `_`, `-`, `/` and camelCase boundaries.
        for seg in raw.split(|c: char| !c.is_alphanumeric()) {
            if seg.is_empty() {
                continue;
            }
            let seg_lower = seg.to_lowercase();
            if seg_lower.chars().count() >= 2 && !stops.contains(seg_lower.as_str()) {
                weights.entry(seg_lower).or_insert(1.1);
            }
            let mut word = String::new();
            for ch in seg.chars() {
                if ch.is_uppercase() && !word.is_empty() {
                    let wl = word.to_lowercase();
                    if wl.chars().count() >= 3 && !stops.contains(wl.as_str()) {
                        weights.entry(wl).or_insert(1.0);
                    }
                    word.clear();
                }
                word.push(ch);
            }
            if word.chars().count() >= 3 {
                let wl = word.to_lowercase();
                if !stops.contains(wl.as_str()) {
                    weights.entry(wl).or_insert(1.0);
                }
            }
        }
    }

    weights
        .into_iter()
        .map(|(term, weight)| QueryTerm { term, weight })
        .collect()
}

/// Fast local parallel BM25 + path + Tree-sitter symbol scan over the repository.
/// Runs across thousands of files in ~50–150 ms with zero model calls and produces:
/// - `file_seeds`: top-ranked diverse files to score immediately with the decision model
/// - `conceptual_dirs`: package/top-level directories for conceptual fallback
pub fn build_hybrid_plan(
    repo: &RepoFilesystem,
    query: &str,
    max_file_seeds: usize,
    max_conceptual_dirs: usize,
) -> HybridPlan {
    let inv = repo.inventory(true, |_| {});
    let raw_paths = inv.paths.unwrap_or_default();
    let paths: Vec<String> = raw_paths
        .into_iter()
        .filter(|p| {
            if p.starts_with(".agents/") {
                return false;
            }
            let fname = Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            // Keep `.gitward.json` / `.env.example` / `.dev.vars.example` / `.agents/` for `grasp grep` & `impact`,
            // not as noisy semantic BM25 behavioral seeds.
            !matches!(
                fname.as_str(),
                ".gitward.json" | ".env.example" | ".env.sample" | ".env.template" | ".dev.vars.example"
            )
        })
        .collect();
    let total_files = paths.len();
    let all_eligible_paths: HashSet<String> = paths.iter().cloned().collect();
    let terms = extract_weighted_terms(query);

    // Tiny repo fast-path: score all files directly only when the repo has <= 10 files;
    // larger repos use BM25 + Tree-sitter symbol pruning so unrelated files don't waste calls.
    if total_files <= max_file_seeds.min(10) {
        let mut seeds: Vec<HybridSeed> = paths
            .par_iter()
            .filter_map(|p| match repo.read_snapshot(p, true) {
                SnapshotOutcome::Ok(snap) => Some(HybridSeed {
                    snapshot: snap,
                    score: 1.0,
                }),
                _ => None,
            })
            .collect();
        seeds.sort_by(|a, b| a.snapshot.path.cmp(&b.snapshot.path));
        return HybridPlan {
            total_files,
            lexical_match_files: seeds.len(),
            file_seeds: seeds,
            conceptual_dirs: Vec::new(),
            all_eligible_paths,
        };
    }

    // Pass 1 (parallel): ultra-fast zero-OOM lexical scan using `read_scan_text` (no SHA-256,
    // no secret regex, capped at 512 KiB). Automatically skips large Data/Logs/Unknown blobs
    // unless the query explicitly asks about data/logs/locales so giant 1+ GiB repos never OOM.
    struct DocStats {
        path: String,
        doc_len: usize,
        path_hits: Vec<usize>,
        body_tfs: Vec<usize>,
        literal_hits: usize,
        defines_literal: bool,
    }

    let q_low_p1 = query.to_ascii_lowercase();
    let asks_data_or_logs = q_low_p1.contains("locale")
        || q_low_p1.contains("translation")
        || q_low_p1.contains("dataset")
        || q_low_p1.contains("fixture")
        || q_low_p1.contains("json")
        || q_low_p1.contains("log");
    // Restrict Pass-1 literal-identifier boost strictly to true multi-word/compound code
    // identifiers (snake_case or camelCase >= 7 chars) so short acronyms (HEIC, DPoP, UUID)
    // don't drown out multi-clause lexical peers.
    let literal_ids: Vec<String> = crate::callers::extract_literal_identifiers(query)
        .into_iter()
        .filter(|tok| tok.contains('_') || (tok.len() >= 7 && tok.bytes().any(|b| b.is_ascii_lowercase())))
        .collect();

    let docs: Vec<DocStats> = if terms.is_empty() && literal_ids.is_empty() {
        Vec::new()
    } else {
        paths
            .par_iter()
            .filter_map(|p| {
                let ft = classify_file(p, None);
                if !asks_data_or_logs
                    && !matches!(ft, FileType::Code | FileType::Config | FileType::Docs)
                {
                    return None;
                }
                let text = repo.read_scan_text(p, 512_000)?;
                let path_lower = p.to_lowercase();
                let mut literal_hits = 0usize;
                let mut defines_literal = false;
                for lit in &literal_ids {
                    if text.contains(lit.as_str()) {
                        literal_hits += 1;
                        if text.contains(&format!("function {lit}("))
                            || text.contains(&format!("function {lit}<"))
                            || text.contains(&format!("const {lit} ="))
                            || text.contains(&format!("const {lit}:"))
                            || text.contains(&format!("fn {lit}("))
                            || text.contains(&format!("fn {lit}<"))
                            || text.contains(&format!("def {lit}("))
                            || text.contains(&format!("class {lit} "))
                            || text.contains(&format!("struct {lit} "))
                            || text.contains(&format!("interface {lit} "))
                            || text.contains(&format!("type {lit} ="))
                            || text.contains(&format!("#define {lit}"))
                            || ((p.ends_with(".c") || p.ends_with(".h"))
                                && text.contains(&format!("{lit}("))
                                && text.lines().any(|l| {
                                    let t = l.trim();
                                    !t.starts_with("//")
                                        && !t.starts_with('*')
                                        && t.contains(&format!("{lit}("))
                                        && !t.contains("return ")
                                        && !t.starts_with("if")
                                        && !t.contains('=')
                                        && !t.ends_with(';')
                                }))
                        {
                            defines_literal = true;
                        }
                    }
                }
                let body_lower = text.to_lowercase();
                let mut path_hits = vec![0usize; terms.len()];
                let mut body_tfs = vec![0usize; terms.len()];
                let mut any_hit = literal_hits > 0;
                for (i, qt) in terms.iter().enumerate() {
                    if path_lower.contains(&qt.term) {
                        path_hits[i] = 1;
                        any_hit = true;
                    }
                    let count = count_bounded(&body_lower, &qt.term, 32);
                    if count > 0 {
                        body_tfs[i] = count;
                        any_hit = true;
                    }
                }
                if !any_hit {
                    return None;
                }
                let doc_len = text.len().max(1);
                Some(DocStats {
                    path: p.clone(),
                    doc_len,
                    path_hits,
                    body_tfs,
                    literal_hits,
                    defines_literal,
                })
            })
            .collect()
    };
    let lexical_match_files = docs.len();

    let n_docs = total_files.max(1) as f64;
    let avg_dl = if docs.is_empty() {
        4_000.0
    } else {
        (docs.iter().map(|d| d.doc_len).sum::<usize>() as f64 / docs.len() as f64).max(256.0)
    };

    let mut df = vec![0usize; terms.len()];
    for doc in &docs {
        for i in 0..terms.len() {
            if doc.body_tfs[i] > 0 || doc.path_hits[i] > 0 {
                df[i] += 1;
            }
        }
    }

    let idf: Vec<f64> = df
        .iter()
        .map(|&d| ((n_docs - d as f64 + 0.5) / (d as f64 + 0.5) + 1.0).ln().max(0.1))
        .collect();

    // Multi-facet clause decomposition: split compound queries on natural clause boundaries
    // (`and`, `or`, `,`, `;`, `vs`, `including`, `plus`) so every clause gets guaranteed RRF
    // representation in Pass 1 instead of letting one high-frequency clause monopolize BM25.
    let clause_term_indices: Vec<Vec<usize>> = {
        let mut clauses: Vec<Vec<usize>> = Vec::new();
        let norm_q = query
            .replace(" and ", " | ")
            .replace(" or ", " | ")
            .replace(" vs ", " | ")
            .replace(" versus ", " | ")
            .replace(" including ", " | ")
            .replace(" plus ", " | ")
            .replace([',', ';'], " | ");
        for part in norm_q.split('|') {
            let p_terms = extract_weighted_terms(part);
            let idxs: Vec<usize> = p_terms
                .iter()
                .filter_map(|pt| terms.iter().position(|t| t.term == pt.term))
                .collect();
            if idxs.len() >= 2 {
                clauses.push(idxs);
            }
        }
        if clauses.len() >= 2 {
            clauses
        } else {
            Vec::new()
        }
    };

    // BM25 + path coverage score with gentler length normalization (`b = 0.35`) so real
    // 300-800 line orchestrator files (e.g. `worker.ts`, `deploy.ts`) aren't buried by tiny stubs.
    let k1 = 1.5;
    let b = 0.35;
    let mut clause_doc_scores: Vec<Vec<(f64, usize)>> =
        (0..clause_term_indices.len()).map(|_| Vec::new()).collect();
    let mut scored: Vec<(f64, String)> = docs
        .into_iter()
        .enumerate()
        .map(|(doc_idx, doc)| {
            let dl = (doc.doc_len as f64).min(avg_dl * 4.0);
            let mut bm25 = 0.0;
            let mut distinct_terms = 0usize;
            let mut term_contribs = vec![0.0f64; terms.len()];
            for i in 0..terms.len() {
                let tf = doc.body_tfs[i] as f64;
                let ph = doc.path_hits[i] as f64;
                if tf > 0.0 || ph > 0.0 {
                    distinct_terms += 1;
                }
                let mut contrib = 0.0;
                if tf > 0.0 {
                    let norm_tf = (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avg_dl));
                    contrib += terms[i].weight * idf[i] * norm_tf;
                }
                if ph > 0.0 {
                    contrib += terms[i].weight * idf[i] * 2.2;
                }
                term_contribs[i] = contrib;
                bm25 += contrib;
            }
            let role_factor = path_prior_factor(&doc.path, query);
            for (ci, c_idxs) in clause_term_indices.iter().enumerate() {
                let mut c_score = 0.0;
                let mut c_hits = 0usize;
                for &ti in c_idxs {
                    if term_contribs[ti] > 0.0 {
                        c_score += term_contribs[ti];
                        c_hits += 1;
                    }
                }
                if c_hits > 0 {
                    let c_cov = 1.0 + 0.35 * (c_hits.saturating_sub(1) as f64);
                    clause_doc_scores[ci].push((c_score * c_cov * role_factor, doc_idx));
                }
            }
            // Reward files covering multiple distinct query concepts and boost true literal
            // code-identifier definitions cleanly without drowning out multi-clause peers.
            let coverage_bonus = 1.0 + 0.22 * (distinct_terms.saturating_sub(1) as f64);
            let lit_mult = if doc.defines_literal {
                1.85
            } else if doc.literal_hits > 0 {
                1.0 + 0.22 * (doc.literal_hits as f64).min(2.0)
            } else {
                1.0
            };
            ((bm25.max(0.5) * coverage_bonus * lit_mult) * role_factor, doc.path)
        })
        .collect();

    // Multi-facet RRF boost: if the query has >= 2 distinct clauses, lift the top-10 files of
    // EVERY clause via Reciprocal Rank Fusion so files dedicated to clause B never fall past
    // the top-120 Pass-2 cutoff when clause A has more matches.
    if !clause_doc_scores.is_empty() && scored.len() > 16 {
        let mut top_global = scored
            .iter()
            .map(|(s, _)| *s)
            .fold(0.0f64, f64::max)
            .max(1.0);
        if top_global <= 0.0 {
            top_global = 1.0;
        }
        for c_list in &mut clause_doc_scores {
            c_list.sort_by(|a, b| {
                b.0.partial_cmp(&a.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.cmp(&b.1))
            });
            for (rank, &(_, doc_idx)) in c_list.iter().take(10).enumerate() {
                let rrf_lift = top_global * (0.45 / (4.0 + rank as f64));
                scored[doc_idx].0 += rrf_lift;
            }
        }
    }

    // Fallback for zero-term / purely conceptual / cross-script queries where lexical Pass 1
    // produced no hits: seed representative primary code files across distinct packages so the
    // decision model and conceptual directory fallback still have starting context.
    if scored.is_empty() {
        let mut per_pkg: HashMap<String, usize> = HashMap::new();
        for p in &paths {
            let ftype = classify_file(p, None);
            if !matches!(ftype, FileType::Code | FileType::Config) {
                continue;
            }
            let pkg = package_prefix(p);
            let cnt = per_pkg.entry(pkg).or_insert(0);
            if *cnt < 3 {
                *cnt += 1;
                scored.push((path_prior_factor(p, query), p.clone()));
            }
            if scored.len() >= max_file_seeds.max(24) {
                break;
            }
        }
    }

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });

    // Drop near-zero lexical noise tails (< 12% of the best BM25 score) on small/medium repos
    // (<= 120 files) so unrelated files don't waste Stage-1 calls; large monorepos keep full
    // candidate depth into Pass 2 Tree-sitter symbol reranking.
    let q_low_seeds = query.to_ascii_lowercase();
    let asks_deploy_ci = q_low_seeds.contains("deploy")
        || q_low_seeds.contains("staging")
        || q_low_seeds.contains("workflow")
        || q_low_seeds.contains("publish")
        || q_low_seeds.contains("branch")
        || q_low_seeds.contains("pipeline")
        || q_low_seeds.contains("wrangler");
    if total_files <= 120 && scored.len() > 8 {
        let best_bm25 = scored[0].0;
        if best_bm25 > 0.0 {
            let floor = best_bm25 * 0.12;
            let keep = scored
                .iter()
                .take_while(|(sc, _)| *sc >= floor)
                .count()
                .max(8);
            if keep < scored.len() {
                if asks_deploy_ci {
                    let tail = scored.split_off(keep);
                    for (sc, p) in tail {
                        let pl = p.to_ascii_lowercase();
                        if sc > 0.0
                            && (pl.starts_with(".github/workflows/")
                                || pl.ends_with("/wrangler.jsonc")
                                || pl.ends_with("/wrangler.toml"))
                        {
                            scored.push((sc, p));
                        }
                    }
                } else {
                    scored.truncate(keep);
                }
            }
        }
    }

    // Pass 2 (parallel Tree-sitter symbol bonus on top 120 lexical candidates; re-reads only top 120).
    // When the query asks about deployment/CI/staging/workflows, also carry up to 12 matching
    // workflow/wrangler files from beyond index 120 so YAML length never drops CI pipelines.

    let rerank_n = scored.len().min(120);
    let mut top_slice: Vec<(f64, String)> = scored.drain(..rerank_n).collect();
    if asks_deploy_ci {
        // Carry matching `.github/workflows/*` files separately from `wrangler.*` so dozens of
        // wrangler configs never crowd out the actual CI/deploy workflows past index 120.
        let mut extra_wf = 0usize;
        let mut extra_wrangler = 0usize;
        for (sc, path) in scored {
            if sc <= 0.0 || (extra_wf >= 12 && extra_wrangler >= 4) {
                break;
            }
            let p_low = path.to_ascii_lowercase();
            if p_low.starts_with(".github/workflows/") && extra_wf < 12 {
                top_slice.push((sc, path));
                extra_wf += 1;
            } else if (p_low.ends_with("/wrangler.jsonc") || p_low.ends_with("/wrangler.toml"))
                && extra_wrangler < 4
            {
                top_slice.push((sc, path));
                extra_wrangler += 1;
            }
        }
    }
    let mut reranked: Vec<HybridSeed> = top_slice
        .into_par_iter()
        .filter_map(|(base_score, path)| {
            let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&path, true) else {
                return None;
            };
            let insp = inspect_source(&snap.path, &snap.source, DEFAULT_MAX_UNIT_BYTES);
            let mut sym_bonus = 0.0f64;
            for u in &insp.units {
                if u.class_context {
                    continue;
                }
                let u_lower = u.name.to_lowercase();
                for (i, qt) in terms.iter().enumerate() {
                    if qt.term.chars().count() >= 3 && u_lower.contains(&qt.term) {
                        sym_bonus += qt.weight * idf[i] * 0.9;
                    }
                }
            }
            let total = base_score + sym_bonus.min(base_score * 0.75 + 8.0);
            Some(HybridSeed {
                snapshot: snap,
                score: total,
            })
        })
        .collect();

    reranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.snapshot.path.cmp(&b.snapshot.path))
    });

    // Apply per-directory diversity, reserve up to 4 slots for CI/deploy workflows when the
    // query asks about deployment/staging/CI, and reserve >= 85% of seed slots for code/config.
    let mut file_seeds: Vec<HybridSeed> = Vec::with_capacity(max_file_seeds);
    let mut overflow: Vec<HybridSeed> = Vec::new();
    let mut per_dir: HashMap<String, usize> = HashMap::new();
    let mut covered_packages: HashSet<String> = HashSet::new();
    let mut non_code_seeds = 0usize;
    let max_non_code_seeds = (max_file_seeds / 6).max(3);

    if asks_deploy_ci {
        // Reserve up to 3 `.github/workflows/*` slots + 1 `wrangler.*` slot ranked by distinct
        // query-term coverage so multi-facet deploy workflows beat single-word repetitions.
        let mut wf_cands: Vec<(usize, f64, HybridSeed)> = Vec::new();
        let mut wrangler_cands: Vec<(usize, f64, HybridSeed)> = Vec::new();
        let mut rest = Vec::with_capacity(reranked.len());
        for seed in reranked {
            let p_low = seed.snapshot.path.to_ascii_lowercase();
            let is_wf = p_low.starts_with(".github/workflows/");
            let is_wrangler =
                p_low.ends_with("/wrangler.jsonc") || p_low.ends_with("/wrangler.toml");
            if is_wf || is_wrangler {
                let body_low = seed.snapshot.source.to_ascii_lowercase();
                let distinct = terms
                    .iter()
                    .filter(|qt| {
                        qt.term.len() >= 3
                            && (p_low.contains(&qt.term) || body_low.contains(&qt.term))
                    })
                    .count();
                if is_wf {
                    wf_cands.push((distinct, seed.score, seed));
                } else {
                    wrangler_cands.push((distinct, seed.score, seed));
                }
            } else {
                rest.push(seed);
            }
        }
        let sort_deploy = |v: &mut Vec<(usize, f64, HybridSeed)>| {
            v.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
                    .then_with(|| a.2.snapshot.path.cmp(&b.2.snapshot.path))
            });
        };
        sort_deploy(&mut wf_cands);
        sort_deploy(&mut wrangler_cands);
        for (idx, (_, _, seed)) in wf_cands.into_iter().enumerate() {
            if idx < 3 && file_seeds.len() < max_file_seeds {
                *per_dir.entry(parent_dir(&seed.snapshot.path)).or_insert(0) += 1;
                covered_packages.insert(package_prefix(&seed.snapshot.path));
                file_seeds.push(seed);
            } else {
                rest.push(seed);
            }
        }
        for (idx, (_, _, seed)) in wrangler_cands.into_iter().enumerate() {
            if idx < 1 && file_seeds.len() < max_file_seeds {
                *per_dir.entry(parent_dir(&seed.snapshot.path)).or_insert(0) += 1;
                covered_packages.insert(package_prefix(&seed.snapshot.path));
                file_seeds.push(seed);
            } else {
                rest.push(seed);
            }
        }
        reranked = rest;
    }

    for seed in reranked {
        let dir = parent_dir(&seed.snapshot.path);
        let pkg = package_prefix(&seed.snapshot.path);
        let ftype = classify_file(&seed.snapshot.path, None);
        let is_non_code = !matches!(ftype, FileType::Code | FileType::Config);
        if is_non_code && non_code_seeds >= max_non_code_seeds {
            overflow.push(seed);
            continue;
        }
        let count = per_dir.entry(dir).or_insert(0);
        if *count < 8 && file_seeds.len() < max_file_seeds {
            *count += 1;
            if is_non_code {
                non_code_seeds += 1;
            }
            covered_packages.insert(pkg);
            file_seeds.push(seed);
        } else {
            overflow.push(seed);
        }
    }
    for seed in overflow {
        if file_seeds.len() >= max_file_seeds {
            break;
        }
        covered_packages.insert(package_prefix(&seed.snapshot.path));
        file_seeds.push(seed);
    }

    // Identify uncovered top/package directories for conceptual fallback scoring.
    let mut candidate_dirs: BTreeMap<String, usize> = BTreeMap::new();
    for p in &paths {
        let pkg = package_prefix(p);
        if !pkg.is_empty() && !covered_packages.contains(&pkg) {
            *candidate_dirs.entry(pkg).or_insert(0) += 1;
        }
    }
    let mut dir_list: Vec<(f64, String)> = candidate_dirs
        .into_iter()
        .map(|(dir, count)| {
            let dl = dir.to_ascii_lowercase();
            let mut s = (count as f64).ln_1p() * 0.1;
            for qt in &terms {
                if dl.contains(&qt.term) {
                    s += qt.weight * 3.0;
                }
            }
            (s, dir)
        })
        .collect();
    dir_list.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    let conceptual_dirs = dir_list
        .into_iter()
        .take(max_conceptual_dirs)
        .map(|(_, d)| d)
        .collect();

    HybridPlan {
        total_files,
        lexical_match_files,
        file_seeds,
        conceptual_dirs,
        all_eligible_paths,
    }
}

/// Extract local relative and monorepo-package import targets from a source file and resolve
/// them against the repository's eligible file set (zero model calls!).
pub fn resolve_local_imports(
    source_path: &str,
    source: &str,
    eligible_paths: &HashSet<String>,
) -> Vec<String> {
    static JS_IMPORT_RE: OnceLock<Regex> = OnceLock::new();
    static RUST_MOD_RE: OnceLock<Regex> = OnceLock::new();
    static PY_IMPORT_RE: OnceLock<Regex> = OnceLock::new();

    let js_re = JS_IMPORT_RE.get_or_init(|| {
        Regex::new(r#"(?:from|@?import|require\s*\()\s*["']([^"']+)["']"#).unwrap()
    });
    let rust_re = RUST_MOD_RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;").unwrap()
    });
    let py_re = PY_IMPORT_RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*from\s+(\.+[A-Za-z0-9_.]*)\s+import\b").unwrap()
    });

    let base_dir = Path::new(source_path).parent().unwrap_or(Path::new(""));
    let mut resolved = Vec::new();
    let mut seen = HashSet::new();

    let mut try_candidates = |rel_base: &str, exts: &[&str]| {
        let stripped = rel_base
            .trim_end_matches(".js")
            .trim_end_matches(".mjs")
            .trim_end_matches(".cjs")
            .trim_end_matches(".ts")
            .trim_end_matches(".tsx");
        let mut tries = vec![rel_base.to_string()];
        for ext in exts {
            tries.push(format!("{stripped}{ext}"));
            tries.push(format!("{stripped}/index{ext}"));
        }
        for cand in tries {
            let norm = normalize_rel_path(&cand);
            if norm != source_path && eligible_paths.contains(&norm) && seen.insert(norm.clone()) {
                resolved.push(norm);
                return;
            }
        }
    };

    let ts_exts = &[".ts", ".tsx", ".astro", ".js", ".jsx", ".mjs", ".mts", ".css", ".scss"];

    // 1. JS / TS / Astro relative & monorepo `@scope/pkg/...` imports
    for caps in js_re.captures_iter(source) {
        let spec = &caps[1];
        if spec.starts_with("./") || spec.starts_with("../") {
            let joined = base_dir.join(spec).to_string_lossy().replace('\\', "/");
            try_candidates(&joined, ts_exts);
        } else if let Some(rest) = spec.strip_prefix('@') {
            // Map monorepo `@scope/pkg/subpath` -> `packages/<pkg>/src/<subpath>` or `packages/<pkg>/<subpath>`
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() >= 2 {
                let pkg = parts[1];
                let sub = if parts.len() > 2 {
                    parts[2..].join("/")
                } else {
                    "index".to_string()
                };
                for prefix in [
                    format!("packages/{pkg}/src/{sub}"),
                    format!("packages/{pkg}/{sub}"),
                    format!("apps/{pkg}/src/{sub}"),
                ] {
                    try_candidates(&prefix, ts_exts);
                }
            }
        }
    }

    // 2. Rust `mod foo;` submodules and `use crate::foo` intra-crate imports.
    if source_path.ends_with(".rs") {
        static RUST_CRATE_USE_RE: OnceLock<Regex> = OnceLock::new();
        let crate_use_re = RUST_CRATE_USE_RE
            .get_or_init(|| Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+crate::([A-Za-z0-9_]+)").unwrap());

        let fname = Path::new(source_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let mod_root = if matches!(fname, "lib.rs" | "main.rs" | "mod.rs") {
            base_dir.to_path_buf()
        } else if let Some(stem) = Path::new(source_path).file_stem().and_then(|s| s.to_str()) {
            base_dir.join(stem)
        } else {
            base_dir.to_path_buf()
        };
        for caps in rust_re.captures_iter(source) {
            let m = &caps[1];
            let joined = mod_root.join(m).to_string_lossy().replace('\\', "/");
            try_candidates(&joined, &[".rs", "/mod.rs"]);
        }

        // Locate enclosing `.../src` directory so `use crate::secrets::...` resolves to `.../src/secrets.rs`,
        // AND resolve workspace cross-crate imports (`use my_core::cache::...` -> `crates/my-core/src/cache.rs`).
        static RUST_WS_USE_RE: OnceLock<Regex> = OnceLock::new();
        let ws_use_re = RUST_WS_USE_RE.get_or_init(|| {
            Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([a-z][a-z0-9_]+)::([a-z][a-z0-9_]+)")
                .unwrap()
        });
        let src_root = source_path
            .find("/src/")
            .map(|idx| format!("{}/src", &source_path[..idx]))
            .or_else(|| source_path.starts_with("src/").then(|| "src".to_string()));
        if let Some(root) = src_root {
            for caps in crate_use_re.captures_iter(source) {
                let m = &caps[1];
                try_candidates(&format!("{root}/{m}"), &[".rs", "/mod.rs"]);
            }
        }
        for caps in ws_use_re.captures_iter(source) {
            let crate_ident = &caps[1];
            let sub = &caps[2];
            if matches!(crate_ident, "std" | "core" | "alloc" | "crate" | "super" | "self") {
                continue;
            }
            let kebab = crate_ident.replace('_', "-");
            for base in [
                format!("crates/{kebab}/src/{sub}"),
                format!("crates/{crate_ident}/src/{sub}"),
                format!("{kebab}/src/{sub}"),
            ] {
                try_candidates(&base, &[".rs", "/mod.rs"]);
            }
        }
    }

    // 3. Python relative imports (`from .foo import ...`)
    if source_path.ends_with(".py") {
        for caps in py_re.captures_iter(source) {
            let spec = &caps[1];
            let dots = spec.bytes().take_while(|&b| b == b'.').count();
            let rest = &spec[dots..];
            let mut dir = base_dir.to_path_buf();
            for _ in 1..dots {
                if let Some(p) = dir.parent() {
                    dir = p.to_path_buf();
                }
            }
            if !rest.is_empty() {
                let sub = rest.replace('.', "/");
                let joined = dir.join(sub).to_string_lossy().replace('\\', "/");
                try_candidates(&joined, &[".py", "/__init__.py"]);
            }
        }
    }

    resolved
}

/// Rank outgoing local & workspace imports from `source_files` by query-term overlap and
/// same-package affinity (skipping tiny barrel re-exports), so core domain siblings like
/// `./oauth.ts` or `./model-routing.ts` beat generic utility imports like `@acme/env`.
pub fn find_ranked_outgoing_imports(
    repo: &RepoFilesystem,
    source_files: &[(String, String)],
    already_scored: &HashSet<String>,
    eligible_paths: &HashSet<String>,
    query: &str,
    limit: usize,
) -> Vec<String> {
    if source_files.is_empty() || limit == 0 {
        return Vec::new();
    }
    let terms = extract_weighted_terms(query);
    let mut raw_imports: HashMap<String, (usize, bool)> = HashMap::new();

    for (src_path, src_hash) in source_files {
        let Some(snap) = repo.is_unchanged(src_path, src_hash) else {
            continue;
        };
        let src_pkg = package_prefix(src_path);
        let src_dir = Path::new(src_path).parent().unwrap_or(Path::new(""));
        for imp in resolve_local_imports(src_path, &snap.source, eligible_paths) {
            // Unwrap 1-hop barrel re-exports (`index.ts`, `mod.rs`, `lib.rs`) so imports through
            // workspace barrels resolve to the actual implementation files behind them.
            let unwrapped: Vec<String> = if let Some(btxt) = repo.read_scan_text(&imp, 12_000)
                && is_small_barrel(&imp, btxt.len())
            {
                resolve_local_imports(&imp, &btxt, eligible_paths)
            } else {
                vec![imp]
            };
            for target in unwrapped {
                if already_scored.contains(&target) {
                    continue;
                }
                let same_pkg = package_prefix(&target) == src_pkg;
                let same_dir = Path::new(&target).parent().unwrap_or(Path::new("")) == src_dir;
                let entry = raw_imports.entry(target).or_insert((0, false));
                entry.0 += 1 + usize::from(same_dir);
                entry.1 |= same_pkg;
            }
        }
    }

    let candidates: Vec<(String, usize, bool)> = raw_imports
        .into_iter()
        .map(|(p, (cnt, sp))| (p, cnt, sp))
        .collect();

    let mut scored: Vec<(f64, String)> = candidates
        .into_par_iter()
        .filter_map(|(path, ref_count, same_pkg)| {
            let SnapshotOutcome::Ok(snap) = repo.read_snapshot(&path, true) else {
                return None;
            };
            if snap.source.len() > 512_000 || is_small_barrel(&path, snap.source.len()) {
                return None;
            }
            let path_lower = path.to_ascii_lowercase();
            let body_lower = snap.source.to_ascii_lowercase();
            let mut score = (ref_count as f64) * 2.0 + if same_pkg { 3.5 } else { 0.0 };
            for qt in &terms {
                if path_lower.contains(&qt.term) {
                    score += qt.weight * 2.5;
                }
                if body_lower.contains(&qt.term) {
                    score += qt.weight * 0.8;
                }
            }
            score *= path_prior_factor(&path, query);
            Some((score, path))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    scored.into_iter().take(limit).map(|(_, p)| p).collect()
}

/// Find reverse callers (files that import any of `target_paths`) in parallel using fast
/// stem pre-filtering + `resolve_local_imports`, ranked by number of distinct target imports
/// and query term overlap. Catches orchestrators/entry-points (e.g. `worker.ts`, `deploy.ts`)
/// that import already-admitted helper modules.
pub fn find_reverse_importers(
    repo: &RepoFilesystem,
    target_paths: &HashSet<String>,
    already_scored: &HashSet<String>,
    eligible_paths: &HashSet<String>,
    query: &str,
    limit: usize,
) -> Vec<String> {
    if target_paths.is_empty() || limit == 0 {
        return Vec::new();
    }
    let terms = extract_weighted_terms(query);
    let target_stems: Vec<String> = target_paths
        .iter()
        .filter_map(|p| {
            Path::new(p)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
        })
        .filter(|s| s.len() >= 3 && s != "index" && s != "mod")
        .collect();
    let target_pkgs: HashSet<String> = target_paths.iter().map(|p| package_prefix(p)).collect();

    let asks_tests = query_mentions_tests(query);
    let target_pkg_names: Vec<String> = target_pkgs
        .iter()
        .filter_map(|pkg| pkg.split('/').nth(1).map(|s| s.to_ascii_lowercase()))
        .filter(|s| s.len() >= 3)
        .collect();

    let candidates: Vec<&String> = eligible_paths
        .iter()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            let is_test = low.contains(".test.")
                || low.contains(".spec.")
                || low.contains("/__tests__/");
            !already_scored.contains(*p)
                && !target_paths.contains(*p)
                && is_code_like(p)
                && (asks_tests || !is_test)
        })
        .collect();

    let mut hits: Vec<(f64, String)> = candidates
        .par_iter()
        .filter_map(|p| {
            let source = repo.read_scan_text(p, 512_000)?;
            // Fast pre-check: file must mention a target stem or target package name.
            let lower = source.to_ascii_lowercase();
            let same_pkg = target_pkgs.contains(&package_prefix(p));
            let mentions_target = same_pkg
                || target_stems.iter().any(|stem| lower.contains(stem))
                || target_pkg_names
                    .iter()
                    .any(|pkg| lower.contains(&format!("/{pkg}")) || lower.contains(&format!("::{pkg}")));
            if !mentions_target {
                return None;
            }
            let imports = resolve_local_imports(p, &source, eligible_paths);
            let matched_targets = imports.iter().filter(|imp| target_paths.contains(*imp)).count();
            // Also count workspace barrel imports like `from "@scope/feat"` when target lives in `packages/feat`.
            let barrel_match = !same_pkg
                && target_pkg_names.iter().any(|pkg| {
                    lower.contains(&format!("/{pkg}\"")) || lower.contains(&format!("/{pkg}'"))
                });
            if matched_targets == 0 && !barrel_match {
                return None;
            }
            let edge_score = (matched_targets as f64) * 3.0
                + if barrel_match { 2.5 } else { 0.0 }
                + if same_pkg { 1.5 } else { 0.0 };
            let mut q_score = 0.0;
            let mut distinct = 0usize;
            for qt in &terms {
                if lower.contains(&qt.term) {
                    q_score += qt.weight * 0.8;
                    distinct += 1;
                }
            }
            let score = (edge_score + q_score * (1.0 + 0.25 * distinct.saturating_sub(1) as f64))
                * path_prior_factor(p, query);
            Some((score, (*p).clone()))
        })
        .collect();

    hits.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    hits.into_iter().take(limit).map(|(_, p)| p).collect()
}

/// Pseudo-relevance symbol expansion (PRF for code): extracts distinctive domain identifiers
/// (camelCase / snake_case / SCREAMING_CASE tokens >= 8 chars matching a query term/stem)
/// discovered inside the top Stage-1 admitted files, then sweeps unscored code files across
/// the repository (prioritizing uncovered packages) to surface sibling implementations of the
/// same protocol/hook/pattern (e.g. `toModelOutput`, `budgetConversation`,
/// `contains_likely_secret`) that the user's natural-language query did not name verbatim.
pub fn find_discovered_symbol_peers(
    repo: &RepoFilesystem,
    admitted_files: &[(String, String)],
    already_scored: &HashSet<String>,
    eligible_paths: &HashSet<String>,
    query: &str,
    limit: usize,
) -> Vec<String> {
    if admitted_files.is_empty() || limit == 0 {
        return Vec::new();
    }
    static IDENT_RE: OnceLock<Regex> = OnceLock::new();
    let ident_re = IDENT_RE
        .get_or_init(|| Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]{7,48}\b").unwrap());

    let terms = extract_weighted_terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    let asks_tests = query_mentions_tests(query);
    let admitted_pkgs: HashSet<String> = admitted_files
        .iter()
        .map(|(p, _)| package_prefix(p))
        .collect();

    // 1. Harvest candidate domain identifiers from the top admitted files that share at least
    //    one meaningful word/stem with the query; boost identifiers that appear across >= 2
    //    admitted files (strong cross-module protocol/hook signal).
    let mut ident_scores: HashMap<String, f64> = HashMap::new();
    let mut ident_file_cnt: HashMap<String, usize> = HashMap::new();
    for (path, hash) in admitted_files.iter().take(10) {
        let Some(snap) = repo.is_unchanged(path, hash) else {
            continue;
        };
        let mut seen_in_file: HashSet<String> = HashSet::new();
        for m in ident_re.find_iter(&snap.source) {
            let tok = m.as_str();
            let has_internal_case = tok.bytes().any(|b| b.is_ascii_uppercase())
                && tok.bytes().any(|b| b.is_ascii_lowercase());
            let is_snake_or_const = tok.contains('_');
            if !has_internal_case && !is_snake_or_const {
                continue;
            }
            let low = tok.to_ascii_lowercase();
            if seen_in_file.contains(&low) {
                continue;
            }
            let mut match_w = 0.0f64;
            let mut hits = 0usize;
            for qt in &terms {
                if qt.term.len() < 4 {
                    continue;
                }
                let stem = if qt.term.is_ascii() && qt.term.len() >= 5 {
                    &qt.term[..5]
                } else {
                    qt.term.as_str()
                };
                if low.contains(&qt.term) || (stem.len() >= 5 && low.contains(stem)) {
                    match_w += qt.weight;
                    hits += 1;
                }
            }
            if hits > 0 {
                seen_in_file.insert(low);
                let bonus = match_w * (1.0 + 0.75 * hits.saturating_sub(1) as f64);
                *ident_scores.entry(tok.to_string()).or_insert(0.0) += bonus;
                *ident_file_cnt.entry(tok.to_string()).or_insert(0) += 1;
            }
        }
    }

    if ident_scores.is_empty() {
        return Vec::new();
    }
    let mut top_idents: Vec<(String, f64)> = ident_scores
        .into_iter()
        .map(|(tok, sc)| {
            let fc = ident_file_cnt.get(&tok).copied().unwrap_or(1);
            let multi_mult = if fc >= 2 { 1.8 } else { 1.0 };
            (tok, sc * multi_mult)
        })
        .collect();
    top_idents.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    top_idents.truncate(20);

    let candidates: Vec<&String> = eligible_paths
        .iter()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            let is_test = low.contains(".test.")
                || low.contains(".spec.")
                || low.contains("/__tests__/")
                || low.contains(".test-support.")
                || low.contains("test-support.");
            !already_scored.contains(*p) && is_code_like(p) && (asks_tests || !is_test)
        })
        .collect();

    // 2. Sweep candidate files in parallel and record per-identifier document frequency so
    //    overly generic symbols (> 60 files) are filtered out in favor of rare domain hooks.
    let matches_per_file: Vec<(String, Vec<usize>, usize)> = candidates
        .par_iter()
        .filter_map(|p| {
            let source = repo.read_scan_text(p, 256_000)?;
            if is_small_barrel(p, source.len()) {
                return None;
            }
            let mut matched_ids = Vec::new();
            for (idx, (ident, _)) in top_idents.iter().enumerate() {
                if source.contains(ident.as_str()) {
                    matched_ids.push(idx);
                }
            }
            if matched_ids.is_empty() {
                return None;
            }
            let low = source.to_ascii_lowercase();
            let q_hits = terms
                .iter()
                .filter(|qt| qt.term.len() >= 4 && low.contains(&qt.term))
                .count();
            Some(((*p).clone(), matched_ids, q_hits))
        })
        .collect();

    let mut id_df = vec![0usize; top_idents.len()];
    for (_, ids, _) in &matches_per_file {
        for &idx in ids {
            id_df[idx] += 1;
        }
    }

    let mut scored: Vec<(f64, String)> = matches_per_file
        .into_iter()
        .filter_map(|(path, ids, q_hits)| {
            let mut sc = 0.0f64;
            for idx in ids {
                let df = id_df[idx];
                if df == 0 || df > 60 {
                    continue;
                }
                let rarity = (65.0 / (df as f64 + 3.0)).ln().max(0.4);
                sc += top_idents[idx].1 * rarity;
            }
            if sc <= 0.0 {
                return None;
            }
            let new_pkg_boost = if !admitted_pkgs.contains(&package_prefix(&path)) {
                1.45
            } else {
                1.0
            };
            let total = (sc + (q_hits as f64) * 1.2)
                * new_pkg_boost
                * path_prior_factor(&path, query);
            Some((total, path))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });

    // Diversify across packages (max 2 peers per package) so multiple domain packages benefit.
    let mut pkg_cnt: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(limit);
    for (_, path) in scored {
        if out.len() >= limit {
            break;
        }
        let cnt = pkg_cnt.entry(package_prefix(&path)).or_insert(0);
        if *cnt < 2 {
            *cnt += 1;
            out.push(path);
        }
    }
    out
}

/// Find top unscored co-located code files inside the highest-scoring model-confirmed packages
/// (ranked by query-term hits in path and body). Captures sibling modules in the same package
/// that aren't directly connected by a 1-hop import edge.
pub fn find_package_siblings(
    repo: &RepoFilesystem,
    confirmed_paths: &[String],
    already_scored: &HashSet<String>,
    eligible_paths: &HashSet<String>,
    query: &str,
    limit: usize,
) -> Vec<String> {
    if confirmed_paths.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut pkg_counts: HashMap<String, usize> = HashMap::new();
    for p in confirmed_paths {
        let pkg = package_prefix(p);
        if !pkg.is_empty() {
            *pkg_counts.entry(pkg).or_insert(0) += 1;
        }
    }
    let mut ranked_pkgs: Vec<(usize, String)> = pkg_counts
        .into_iter()
        .map(|(pkg, cnt)| (cnt, pkg))
        .collect();
    ranked_pkgs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let top_pkgs: HashSet<String> = ranked_pkgs
        .iter()
        .take(3)
        .map(|(_, pkg)| pkg.clone())
        .collect();
    if top_pkgs.is_empty() {
        return Vec::new();
    }

    let terms = extract_weighted_terms(query);
    let asks_tests = query_mentions_tests(query);
    let candidates: Vec<&String> = eligible_paths
        .iter()
        .filter(|p| {
            let low = p.to_ascii_lowercase();
            let is_test = low.contains(".test.")
                || low.contains(".spec.")
                || low.contains("/__tests__/");
            !already_scored.contains(*p)
                && is_code_like(p)
                && (asks_tests || !is_test)
                && top_pkgs.contains(&package_prefix(p))
        })
        .collect();
    let mut pkg_cand_counts: HashMap<String, usize> = HashMap::new();
    for p in &candidates {
        *pkg_cand_counts.entry(package_prefix(p)).or_insert(0) += 1;
    }

    let mut scored: Vec<(f64, String)> = candidates
        .par_iter()
        .filter_map(|p| {
            let source = repo.read_scan_text(p, 512_000)?;
            if is_small_barrel(p, source.len()) {
                return None;
            }
            let path_lower = p.to_ascii_lowercase();
            let body_lower = source.to_ascii_lowercase();
            let mut score = 0.0f64;
            let mut distinct = 0usize;
            for qt in &terms {
                let ph = path_lower.contains(&qt.term);
                let bh = count_bounded(&body_lower, &qt.term, 12);
                if ph || bh > 0 {
                    distinct += 1;
                }
                if ph {
                    score += qt.weight * 3.0;
                }
                if bh > 0 {
                    score += qt.weight * (bh as f64).ln_1p();
                }
            }
            let is_compact_pkg = pkg_cand_counts
                .get(&package_prefix(p))
                .copied()
                .unwrap_or(0)
                <= 24;
            if distinct == 0 && !is_compact_pkg {
                return None;
            }
            let cov = 1.0 + 0.25 * (distinct.saturating_sub(1) as f64);
            Some((score.max(0.25) * cov * path_prior_factor(p, query), (*p).clone()))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });

    // Allocate sibling slots round-robin across the top confirmed packages so a large
    // app package (`apps/api`) never starves compact domain libraries (`packages/*`).
    let mut by_pkg: HashMap<String, Vec<String>> = HashMap::new();
    for (_, path) in scored {
        by_pkg.entry(package_prefix(&path)).or_default().push(path);
    }
    let ordered_pkgs: Vec<String> = ranked_pkgs
        .into_iter()
        .take(3)
        .map(|(_, pkg)| pkg)
        .collect();
    let mut out = Vec::with_capacity(limit);
    let mut round = 0usize;
    while out.len() < limit {
        let mut added_any = false;
        for pkg in &ordered_pkgs {
            if out.len() >= limit {
                break;
            }
            if let Some(list) = by_pkg.get(pkg)
                && let Some(p) = list.get(round)
            {
                out.push(p.clone());
                added_any = true;
            }
        }
        if !added_any {
            break;
        }
        round += 1;
    }
    out
}

pub fn is_small_barrel(path: &str, byte_len: usize) -> bool {
    if byte_len > 1_200 {
        return false;
    }
    let name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        "index.ts" | "index.tsx" | "index.js" | "index.mjs" | "mod.rs" | "__init__.py"
    )
}

fn is_code_like(path: &str) -> bool {
    classify_file(path, None) == FileType::Code
}

fn count_bounded(haystack: &str, needle: &str, cap: usize) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut start = 0usize;
    while count < cap {
        let Some(pos) = haystack[start..].find(needle) else {
            break;
        };
        count += 1;
        start += pos + needle.len();
    }
    count
}

fn path_prior_factor(path: &str, query: &str) -> f64 {
    let lower = path.to_ascii_lowercase();
    let q_lower = query.to_ascii_lowercase();
    let asks_about_tests = query_mentions_tests(query);
    let asks_about_docs =
        q_lower.contains("doc") || q_lower.contains("readme") || q_lower.contains("changelog");
    let asks_about_data = q_lower.contains("locale")
        || q_lower.contains("translation")
        || q_lower.contains("dataset")
        || q_lower.contains("vocab")
        || q_lower.contains("fixture");

    if lower.ends_with("lock.json") || lower.ends_with(".lock") || lower.ends_with(".snap") {
        return 0.10;
    }
    // Demote auto-generated Cloudflare typegen blobs (`worker-configuration.d.ts`, `cloudflare-env.d.ts`,
    // `*.generated.ts`) and instruction files (`AGENTS.md`/`CLAUDE.md`, already auto-attached in the header).
    if lower.ends_with("/worker-configuration.d.ts")
        || lower.ends_with("/cloudflare-env.d.ts")
        || lower.ends_with(".generated.ts")
        || lower.starts_with(".agents/")
        || lower.ends_with("/agents.md")
        || lower == "agents.md"
        || lower.ends_with("/claude.md")
        || lower == "claude.md"
    {
        return 0.08;
    }

    let ftype = classify_file(path, None);
    let mut factor: f64 = match ftype {
        FileType::Code => 1.0,
        FileType::Config => 0.78,
        FileType::Docs => {
            if asks_about_docs {
                0.95
            } else {
                0.35
            }
        }
        FileType::Data | FileType::Unknown | FileType::Logs | FileType::Temp => {
            if asks_about_data {
                0.80
            } else {
                0.15
            }
        }
        FileType::Audio | FileType::Video | FileType::Archives => 0.05,
    };

    if (lower.contains("/cases/")
        || lower.contains("/fixtures/")
        || lower.contains("/messages/")
        || lower.contains("/locales/")
        || lower.contains("/_sources/"))
        && !asks_about_data
    {
        factor *= 0.30;
    }

    let asks_about_evals = q_lower.contains("eval")
        || q_lower.contains("atlas")
        || q_lower.contains("benchmark")
        || q_lower.contains("harness")
        || q_lower.contains("mock");
    if (lower.contains("/atlas/")
        || lower.contains("/evals/")
        || lower.contains("/benchmarks/")
        || lower.contains("/mocks/"))
        && !asks_about_evals
    {
        factor *= 0.55;
    }

    if (lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains("/__tests__/")
        || lower.contains(".test-support.")
        || lower.contains("test-support.")
        || lower.contains("test_support")
        || lower.contains("test-utils")
        || lower.contains(".stories.")
        || lower.ends_with("vitest.config.ts")
        || lower.ends_with("vitest.config.mts")
        || lower.ends_with("jest.config.ts"))
        && !asks_about_tests
    {
        factor *= if lower.contains(".stories.") || lower.contains("vitest.config") {
            0.35
        } else {
            0.65
        };
    }

    let asks_about_local_scripts =
        q_lower.contains("local dev") || q_lower.contains("dev-tandem") || q_lower.contains("script");
    if (lower.contains("/scripts/dev-") || lower.ends_with("/local-dev.ts")) && !asks_about_local_scripts
    {
        factor *= 0.72;
    }

    let asks_about_deploy_ci = q_lower.contains("deploy")
        || q_lower.contains("staging")
        || q_lower.contains("workflow")
        || q_lower.contains("publish")
        || q_lower.contains("branch")
        || q_lower.contains("pipeline")
        || q_lower.contains("wrangler");
    if asks_about_deploy_ci
        && (lower.starts_with(".github/workflows/")
            || lower.ends_with("/wrangler.jsonc")
            || lower.ends_with("/wrangler.toml"))
    {
        factor = factor.max(1.30_f64);
    }
    factor
}

fn parent_dir(path: &str) -> String {
    Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub(crate) fn package_prefix(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 2 && matches!(parts[0], "packages" | "apps" | "crates" | "services" | "libs") {
        format!("{}/{}", parts[0], parts[1])
    } else if !parts.is_empty() {
        parts[0].to_string()
    } else {
        String::new()
    }
}

fn normalize_rel_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_compound_and_split_query_terms() {
        let terms = extract_weighted_terms(
            "How does api-gateway rate-limit IPv6 /64 prefix with Retry-After and OAUTH_TOKEN?",
        );
        let map: HashMap<&str, f64> = terms.iter().map(|t| (t.term.as_str(), t.weight)).collect();
        assert!(map.get("oauth_token").copied().unwrap_or(0.0) > 2.0);
        assert!(map.get("retry-after").copied().unwrap_or(0.0) > 2.0);
        assert!(map.contains_key("ipv6"));
        assert!(map.contains_key("gateway"));
    }

    #[test]
    fn resolves_ts_relative_and_workspace_imports() {
        let eligible: HashSet<String> = [
            "apps/gateway/src/worker.ts",
            "apps/gateway/src/session.ts",
            "packages/utils/src/rate-limit-key.ts",
        ]
        .into_iter()
        .map(ToString::to_string)
        .collect();

        let src = r#"
import { readSession } from "./session.js";
import { rateLimitKey } from "@acme/utils/rate-limit-key";
"#;
        let found = resolve_local_imports("apps/gateway/src/worker.ts", src, &eligible);
        assert!(found.contains(&"apps/gateway/src/session.ts".to_string()));
        assert!(found.contains(&"packages/utils/src/rate-limit-key.ts".to_string()));
    }

    #[test]
    fn resolves_rust_mod_submodules_and_unicode_terms_and_word_boundaries() {
        let eligible: HashSet<String> = [
            "src/lib.rs",
            "src/foo.rs",
            "src/foo/bar.rs",
            "src/bar.rs",
        ]
        .into_iter()
        .map(ToString::to_string)
        .collect();
        // Inside src/foo.rs, `mod bar;` resolves to src/foo/bar.rs (NOT src/bar.rs).
        let from_foo = resolve_local_imports("src/foo.rs", "mod bar;\n", &eligible);
        assert_eq!(from_foo, vec!["src/foo/bar.rs".to_string()]);
        // Inside src/lib.rs, `mod bar;` resolves to src/bar.rs.
        let from_lib = resolve_local_imports("src/lib.rs", "mod bar;\n", &eligible);
        assert_eq!(from_lib, vec!["src/bar.rs".to_string()]);

        // Word-boundary test-query detection avoids false positives on "latest" and "inspect".
        assert!(!query_mentions_tests("How does the latest inspect flow work?"));
        assert!(query_mentions_tests("Which unit tests verify auth?"));

        // Non-Latin Unicode terms are extracted cleanly.
        let cjk = extract_weighted_terms("認証トークン 検証");
        assert!(!cjk.is_empty());
    }
}
