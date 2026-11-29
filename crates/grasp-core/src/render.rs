use crate::hybrid::{extract_weighted_terms, QueryTerm};
use crate::retrieve::NAVIGATION_BYTE_BUDGET;
use crate::types::{InventoryResult, ReadingLead, RetrievalResult, RetrievalStatus};

pub const DEFAULT_MAX_SOURCE_BYTES: usize = 26_000;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256_000;
const MAX_RENDERED_EXCERPT_LINES: usize = 72;
const HIGH_SCORE_EXCERPT_LINES: usize = 175;
const BOILERPLATE_EXCERPT_LINES: usize = 28;
const MIN_OMITTED_LINES: usize = 14;
const SIGNATURE_HEAD_LINES: usize = 16;

fn term_stem(term: &str) -> &str {
    if term.is_ascii() && term.len() >= 5 {
        &term[..5]
    } else {
        term
    }
}

fn line_matches_term(line_lower: &str, qt: &QueryTerm) -> bool {
    if qt.term.chars().count() < 3 {
        return false;
    }
    if line_lower.contains(&qt.term) {
        return true;
    }
    let st = term_stem(&qt.term);
    st.len() >= 5 && line_lower.contains(st)
}

fn looks_like_exported_entry(src: &str) -> bool {
    src.contains("pub fn ")
        || src.contains("pub async fn ")
        || src.contains("pub(crate) fn ")
        || src.contains("pub(crate) async fn ")
        || src.contains("async fn ")
        || src.contains("export function ")
        || src.contains("export async function ")
        || src.contains("export default ")
}

fn looks_like_boilerplate_block(src: &str) -> bool {
    let trimmed = src.trim();
    let line_cnt = trimmed.lines().count();
    if trimmed.contains("fn default(")
        || trimmed.contains("fn as_str(")
        || trimmed.contains("fn from(")
        || (trimmed.contains("fn new(") && line_cnt <= 14)
        || trimmed.contains("cliclack::")
        || trimmed.contains("#[arg(")
    {
        return true;
    }
    let has_fn = src.contains("fn ")
        || src.contains("function ")
        || src.contains("async ")
        || src.contains("def ")
        || src.contains("func ")
        || src.contains("=>");
    if has_fn {
        return false;
    }
    // Compact (<= 30 line) public domain structs/interfaces/types carry critical schema
    // contracts; only treat oversized (> 30 line) type/const/enum blocks as boilerplate.
    let is_compact_pub_schema = line_cnt <= 30
        && (trimmed.contains("pub struct ")
            || trimmed.contains("pub enum ")
            || trimmed.contains("export interface ")
            || trimmed.contains("export type ")
            || (line_cnt <= 8
                && trimmed.contains('=')
                && (trimmed.contains("const ") || trimmed.contains("pub const "))));
    if is_compact_pub_schema {
        return false;
    }
    src.contains("struct ")
        || src.contains("enum ")
        || src.contains("interface ")
        || src.contains("type ")
        || src.contains("const ")
}

/// Cap oversized excerpts using relevance- and query-aware line limits:
/// - High-scoring (`>= 0.90`) non-boilerplate functions keep up to 155 lines uncut so full
///   control flow (e.g. HTTP retry/backoff/429/5xx loops) stays completely intact.
/// - Boilerplate blocks (`Default`, `cliclack` wizard prompts, `struct`/`enum` defs) cap at 28 lines.
/// - Never elides fewer than 8 lines (avoids slicing 2 lines out of a tiny helper).
fn cap_excerpt_lines(
    path: &str,
    start_line: usize,
    end_line: usize,
    source: &str,
    leads: &[ReadingLead],
    query_terms: &[QueryTerm],
) -> String {
    let raw_lines: Vec<&str> = source.split('\n').collect();
    let total = raw_lines.len();
    let is_bp = looks_like_boilerplate_block(source);
    let max_lead_score = leads
        .iter()
        .filter(|l| l.start_line <= end_line && l.end_line >= start_line)
        .map(|l| l.score)
        .fold(0.0f64, f64::max);
    let line_limit = if is_bp {
        BOILERPLATE_EXCERPT_LINES
    } else if max_lead_score >= 0.90 {
        HIGH_SCORE_EXCERPT_LINES
    } else {
        MAX_RENDERED_EXCERPT_LINES
    };
    if total <= line_limit + MIN_OMITTED_LINES {
        return source.to_string();
    }

    let lower_lines: Vec<String> = raw_lines.iter().map(|l| l.to_lowercase()).collect();

    // 1. Score every line against query terms + 5-char stems.
    let line_scores: Vec<f64> = lower_lines
        .iter()
        .map(|lower| {
            let mut sc = 0.0f64;
            for qt in query_terms {
                if line_matches_term(lower, qt) {
                    sc += qt.weight;
                }
            }
            sc
        })
        .collect();

    // 2. Preserve the opening signature + pick the highest query-matching interior window
    //    (reserving 20 tail lines when the tail contains assertions/returns/query hits so E2E
    //    test assertions and final return logic survive elision).
    let head_lines = SIGNATURE_HEAD_LINES.min(line_limit / 2).min(total);
    let tail_has_signal = total > line_limit + MIN_OMITTED_LINES
        && raw_lines[total.saturating_sub(24)..].iter().any(|l| {
            let low = l.to_lowercase();
            low.contains("assert")
                || low.contains("expect(")
                || query_terms.iter().any(|qt| line_matches_term(&low, qt))
        });
    let tail_reserve = if tail_has_signal && line_limit >= 60 {
        22
    } else {
        0
    };
    let body_budget = line_limit.saturating_sub(head_lines + tail_reserve);
    let body_end_cap = total.saturating_sub(tail_reserve);
    if body_end_cap > head_lines + body_budget + MIN_OMITTED_LINES && !query_terms.is_empty() {
        let mut best_start = head_lines;
        let mut best_score = 0.0f64;
        for cand_start in head_lines..=(body_end_cap.saturating_sub(body_budget)) {
            let cand_end = (cand_start + body_budget).min(body_end_cap);
            let mut sum = 0.0f64;
            let mut distinct = 0usize;
            for qt in query_terms {
                if qt.term.chars().count() < 3 {
                    continue;
                }
                if lower_lines[cand_start..cand_end]
                    .iter()
                    .any(|l| line_matches_term(l, qt))
                {
                    sum += qt.weight;
                    distinct += 1;
                }
            }
            let density: f64 = line_scores[cand_start..cand_end].iter().sum();
            let score = sum * (1.0 + 0.30 * distinct.saturating_sub(1) as f64) + 0.15 * density;
            if score > best_score {
                best_score = score;
                best_start = cand_start;
            }
        }
        if best_score > 0.0 {
            let best_end = (best_start + body_budget).min(body_end_cap);
            let snapped_start = if best_start.saturating_sub(head_lines) < MIN_OMITTED_LINES {
                head_lines
            } else {
                best_start
            };
            let snapped_end = if body_end_cap.saturating_sub(best_end) < MIN_OMITTED_LINES {
                body_end_cap
            } else {
                best_end
            };
            let mut out: Vec<String> = Vec::with_capacity(line_limit + 3);
            for line in &raw_lines[..head_lines] {
                out.push((*line).to_string());
            }
            if snapped_start > head_lines {
                let om = snapped_start - head_lines;
                let om_s = start_line + head_lines;
                let om_e = start_line + snapped_start - 1;
                out.push(format!(
                    "... ({om} lines omitted: lines {om_s}-{om_e}; read {} for full block)",
                    quote(path)
                ));
            }
            for line in &raw_lines[snapped_start..snapped_end] {
                out.push((*line).to_string());
            }
            if tail_reserve > 0 && snapped_end < body_end_cap {
                let om = body_end_cap - snapped_end;
                let om_s = start_line + snapped_end;
                let om_e = start_line + body_end_cap - 1;
                out.push(format!(
                    "... ({om} lines omitted: lines {om_s}-{om_e}; read {} for full block)",
                    quote(path)
                ));
                for line in &raw_lines[body_end_cap..total] {
                    out.push((*line).to_string());
                }
            } else if snapped_end < total {
                let om = total - snapped_end;
                let om_s = start_line + snapped_end;
                out.push(format!(
                    "... ({om} lines omitted: lines {om_s}-{end_line}; read {} for remaining lines)",
                    quote(path)
                ));
            }
            return out.join("\n");
        }
    }

    // 3. Fallback: anchor on the highest-scoring overlapping declaration lead.
    let anchor_lead = leads
        .iter()
        .filter(|l| l.start_line <= end_line && l.end_line >= start_line)
        .max_by(|a, b| {
            a.score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.start_line.cmp(&a.start_line))
        });

    if let Some(lead) = anchor_lead {
        let rel_anchor = lead.start_line.saturating_sub(start_line);
        if rel_anchor >= 20 && rel_anchor < total {
            let win_start = rel_anchor.saturating_sub(3);
            let win_end = (win_start + line_limit).min(total);
            let mut out: Vec<String> = Vec::with_capacity(line_limit + 2);
            if win_start >= MIN_OMITTED_LINES {
                let om_end = start_line + win_start - 1;
                out.push(format!(
                    "... ({win_start} lines omitted: lines {start_line}-{om_end}; read {} for earlier lines)",
                    quote(path)
                ));
                for line in &raw_lines[win_start..win_end] {
                    out.push((*line).to_string());
                }
            } else {
                for line in &raw_lines[..win_end] {
                    out.push((*line).to_string());
                }
            }
            if total.saturating_sub(win_end) >= MIN_OMITTED_LINES {
                let om = total - win_end;
                let om_start = start_line + win_end;
                out.push(format!(
                    "... ({om} lines omitted: lines {om_start}-{end_line}; read {} for remaining lines)",
                    quote(path)
                ));
            } else {
                for line in &raw_lines[win_end..total] {
                    out.push((*line).to_string());
                }
            }
            return out.join("\n");
        }
    }

    let head_end = ((line_limit * 3) / 4).min(total);
    let tail_start = total.saturating_sub(line_limit / 4).max(head_end);
    let omitted = tail_start.saturating_sub(head_end);
    if omitted < MIN_OMITTED_LINES {
        return source.to_string();
    }
    let omitted_start_line = start_line + head_end;
    let omitted_end_line = (start_line + tail_start).saturating_sub(1).min(end_line);
    let mut out = Vec::with_capacity(head_end + 1 + (total - tail_start));
    out.extend_from_slice(&raw_lines[..head_end]);
    let marker = format!(
        "... ({omitted} lines omitted: lines {omitted_start_line}-{omitted_end_line}; read {} for full block)",
        quote(path)
    );
    out.push(&marker);
    out.extend_from_slice(&raw_lines[tail_start..]);
    out.join("\n")
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("\"{value}\""))
}

fn inline_label(value: &str) -> String {
    let escaped = quote(value);
    if escaped.len() >= 2 && &escaped[1..escaped.len() - 1] == value {
        value.to_string()
    } else {
        escaped
    }
}

/// Agent-first plain text renderer: compact summary and ranked file list first, then verbatim
/// fenced source blocks, then declaration reading leads, with fence-safe byte truncation.
pub fn render_result_text(
    result: &RetrievalResult,
    max_source_bytes: usize,
    max_output_bytes: usize,
    no_locations: bool,
) -> String {
    let mut remaining = if max_source_bytes == 0 {
        usize::MAX
    } else {
        max_source_bytes
    };

    let query_terms = extract_weighted_terms(&result.query);
    let cap_blocks = max_source_bytes > 0;
    let rendered_per_file: Vec<Vec<(&crate::types::Excerpt, String)>> = result
        .files
        .iter()
        .map(|file| {
            file.excerpts
                .iter()
                .map(|ex| {
                    let rendered_src = if cap_blocks {
                        cap_excerpt_lines(
                            &file.path,
                            ex.start_line,
                            ex.end_line,
                            &ex.source,
                            &file.leads,
                            &query_terms,
                        )
                    } else {
                        ex.source.clone()
                    };
                    (ex, rendered_src)
                })
                .collect()
        })
        .collect();

    // Pass 1: strict fair-share allocation (<= fair_quota per file so NO file in the top-K
    // ever starves to 0 bytes; leftover bytes flow in Pass 2 by global score order).
    let files_with_excerpts = rendered_per_file
        .iter()
        .filter(|v| !v.is_empty())
        .count()
        .max(1);
    let fair_quota = if remaining == usize::MAX {
        usize::MAX
    } else {
        (remaining / files_with_excerpts).max(2_200)
    };

    let mut kept_flags: Vec<Vec<bool>> = rendered_per_file
        .iter()
        .map(|v| vec![false; v.len()])
        .collect();

    let block_scores: Vec<Vec<f64>> = rendered_per_file
        .iter()
        .enumerate()
        .map(|(fi, blocks)| {
            let file = &result.files[fi];
            blocks
                .iter()
                .map(|(ex, src)| {
                    let overlapping: Vec<&ReadingLead> = file
                        .leads
                        .iter()
                        .filter(|l| l.start_line <= ex.end_line && l.end_line >= ex.start_line)
                        .collect();
                    let lead_score = overlapping
                        .iter()
                        .map(|l| l.score)
                        .fold(0.0f64, f64::max);
                    let sym_name_hit = overlapping.iter().any(|l| {
                        let u_low = l.name.to_lowercase();
                        query_terms.iter().any(|qt| line_matches_term(&u_low, qt))
                    });
                    let low = src.to_lowercase();
                    let q_hits: f64 = query_terms
                        .iter()
                        .filter(|qt| line_matches_term(&low, qt))
                        .map(|qt| qt.weight)
                        .sum::<f64>()
                        .min(4.0);
                    let bp_mult = if looks_like_boilerplate_block(src) {
                        0.40
                    } else {
                        1.0
                    };
                    let export_bonus = if looks_like_exported_entry(src) {
                        5.0
                    } else if src.lines().count() <= 24
                        && (src.contains("pub struct ")
                            || src.contains("export interface ")
                            || src.contains("export type "))
                    {
                        4.0
                    } else {
                        0.0
                    };
                    let sym_bonus = if sym_name_hit { 4.0 } else { 0.0 };
                    // Favor concise executable methods (<= 30 lines) over huge helpers when
                    // scores are close so short core glue (e.g. `send`, `lookup`, `redact`) fits.
                    let line_cnt_blk = src.lines().count();
                    let concise_fn_bonus = if !looks_like_boilerplate_block(src)
                        && (4..=30).contains(&line_cnt_blk)
                        && (src.contains("fn ")
                            || src.contains("function ")
                            || src.contains("async ")
                            || src.contains("=>"))
                    {
                        3.5
                    } else {
                        0.0
                    };
                    (lead_score * 38.0 + export_bonus + sym_bonus + concise_fn_bonus + q_hits)
                        * bp_mult
                })
                .collect()
        })
        .collect();

    // Pass 1: allocate up to `fair_quota` per file, prioritizing the highest model-scored
    // executable functions ahead of lower-scoring boilerplate or type definitions.
    for (fi, blocks) in rendered_per_file.iter().enumerate() {
        let mut used_in_file = 0usize;
        let mut order: Vec<usize> = (0..blocks.len()).collect();
        if cap_blocks && blocks.len() > 1 {
            order.sort_by(|&a, &b| {
                block_scores[fi][b]
                    .partial_cmp(&block_scores[fi][a])
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.cmp(&b))
            });
        }
        // Strictly respect `fair_quota` in Pass 1 (always allowing the single #1 block even if
        // slightly larger than fair_quota) so later files NEVER starve to `source omitted`;
        // additional blocks from large core files get filled in Pass 2 by global score order.
        // Give the #1 ranked primary file 1.6x fair quota so its core functions (e.g.
        // entry point + fallback splitter) fit together without starving lower-ranked files.
        let file_quota = if fi == 0 && fair_quota != usize::MAX {
            fair_quota.saturating_mul(16) / 10
        } else {
            fair_quota
        };
        for (rank_in_file, bi) in order.into_iter().enumerate() {
            let bytes = blocks[bi].1.len();
            let src_ref = blocks[bi].1.as_str();
            let line_cnt = src_ref.lines().count();
            // Skip tiny 1-2 line unclosed headers (`impl Foo {`) or bodiless signature stubs,
            // while preserving 1-2 line value definitions (`const X = ...;`).
            let is_stub = line_cnt <= 2
                && !src_ref.contains('=')
                && ((!src_ref.contains('{') && !src_ref.contains("=>"))
                    || (src_ref.contains('{') && !src_ref.contains('}')));
            if is_stub && blocks.len() > 1 {
                continue;
            }
            let is_bp = looks_like_boilerplate_block(src_ref);
            if is_bp && used_in_file > 0 {
                continue;
            }
            if rank_in_file >= 2 && used_in_file > 0 && block_scores[fi][bi] < 31.0 {
                continue;
            }
            if bytes <= remaining && (used_in_file == 0 || used_in_file + bytes <= file_quota) {
                kept_flags[fi][bi] = true;
                used_in_file += bytes;
                if remaining != usize::MAX {
                    remaining -= bytes;
                }
            }
        }
    }

    // Pass 2: fill remaining budget ONLY with high-signal executable blocks (score >= 30.0)
    // rather than padding the packet with marginal low-scoring maintenance/boilerplate code.
    if remaining != usize::MAX && remaining > 0 {
        let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
        // Pass 2: fill remaining budget ONLY with high-signal executable/schema blocks
        // (score >= 34.0) so packets stay compact and dense instead of padding with maintenance code.
        for (fi, blocks) in rendered_per_file.iter().enumerate() {
            for (bi, (_, src)) in blocks.iter().enumerate() {
                let line_cnt = src.lines().count();
                let is_stub = line_cnt <= 2
                    && !src.contains('=')
                    && ((!src.contains('{') && !src.contains("=>"))
                        || (src.contains('{') && !src.contains('}')));
                if !kept_flags[fi][bi]
                    && !is_stub
                    && !looks_like_boilerplate_block(src)
                    && block_scores[fi][bi] >= 32.0
                {
                    candidates.push((fi, bi, block_scores[fi][bi]));
                }
            }
        }
        candidates.sort_by(|a, b| {
            b.2.partial_cmp(&a.2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        for (fi, bi, _) in candidates {
            let bytes = rendered_per_file[fi][bi].1.len();
            if bytes <= remaining {
                kept_flags[fi][bi] = true;
                remaining -= bytes;
            }
        }
    }

    let mut prepared = Vec::with_capacity(result.files.len());
    for ((file, blocks), flags) in result
        .files
        .iter()
        .zip(rendered_per_file)
        .zip(kept_flags)
    {
        let mut omitted = file.source_omitted;
        let mut kept = Vec::new();
        for (block, keep) in blocks.into_iter().zip(flags) {
            if keep {
                kept.push(block);
            } else {
                omitted = true;
            }
        }
        // Keep file-list "(partially omitted)" strictly consistent with partial/elided
        // blocks and trailing declaration locations.
        if !kept.is_empty()
            && !omitted
            && (kept
                .iter()
                .any(|(ex, src)| ex.partial || src.contains("lines omitted:"))
                || file.leads.iter().any(|l| {
                    !l.name.starts_with("tests.")
                        && !l.name.starts_with("tests::")
                        && !kept
                            .iter()
                            .any(|(ex, _)| l.start_line <= ex.end_line && l.end_line >= ex.start_line)
                }))
        {
            omitted = true;
        }
        prepared.push((file, kept, omitted));
    }

    let omitted_count = prepared.iter().filter(|(_, _, om)| *om).count();
    let mut lines: Vec<String> = Vec::new();

    let has_model_selected = prepared
        .iter()
        .any(|(file, _, _)| !file.selected.is_empty());
    let unit_noun = if result.status != RetrievalStatus::Complete && !has_model_selected {
        if prepared.len() == 1 {
            "candidate lead"
        } else {
            "candidate leads"
        }
    } else if prepared.len() == 1 {
        "relevant file"
    } else {
        "relevant files"
    };
    let sym_note = if no_locations {
        "top-K sample — pair with `grasp callers <SYMBOL>` or rg for exhaustive sweeps"
    } else {
        "top-K sample — pair with `grasp callers <SYMBOL>` or rg for exhaustive sweeps; symbols: name@start-end"
    };
    let lex_note = if result.lexical_match_files > prepared.len() {
        format!("; {} repo files matched query terms", result.lexical_match_files)
    } else {
        String::new()
    };
    lines.push(format!(
        "grasp: {} {}{}{} ({sym_note}).",
        prepared.len(),
        unit_noun,
        if result.status != RetrievalStatus::Complete {
            "; discovery incomplete"
        } else {
            ""
        },
        lex_note
    ));

    if prepared.is_empty() && result.status == RetrievalStatus::Complete {
        lines.push("No confident match found under this root.".into());
    }
    if result.issues.iter().any(|i| i.kind == "low_confidence_budget") {
        lines.push(format!(
            "No confident match within the navigation budget ({NAVIGATION_BYTE_BUDGET} serialized bytes); narrow the root to continue."
        ));
    }

    let inst = if result.repository_context.instruction_files.is_empty() {
        "none found".to_string()
    } else {
        format!(
            "{} (read before editing)",
            result
                .repository_context
                .instruction_files
                .iter()
                .map(|p| quote(p))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    lines.push(format!(
        "Repo instructions (AGENTS.md): {inst}{}.",
        if result.repository_context.instruction_lookup_incomplete {
            "; lookup incomplete"
        } else {
            ""
        }
    ));

    if result.status == RetrievalStatus::Interrupted {
        lines.push("Interrupted.".into());
    }
    let locations_only_count = prepared
        .iter()
        .filter(|(file, ex, om)| ex.is_empty() && !*om && !file.leads.is_empty())
        .count();
    if omitted_count > 0 {
        let loc_part = if locations_only_count > 0 {
            format!("; {locations_only_count} lower-ranked file(s) show symbol locations only")
        } else {
            String::new()
        };
        lines.push(format!(
            "Source budget: {omitted_count} file(s) had extra excerpts omitted under source cap{loc_part} (relevant symbol locations remain available)."
        ));
    }
    for w in &result.warnings {
        lines.push(format!("Warning: {}: {}", quote(&w.kind), w.count));
    }
    for i in &result.issues {
        lines.push(format!("Issue: {}: {}", quote(&i.kind), i.count));
    }
    if result.issues.iter().any(|i| i.kind == "request-limit") {
        lines.push(
            "Hint: search stopped at --max-requests; raise --max-requests for fuller coverage."
                .into(),
        );
    }
    if result.issues.iter().any(|i| i.kind == "timeout") {
        lines.push(
            "Hint: search reached --timeout; increase --timeout for fuller coverage.".into(),
        );
    }
    if let Some(err) = &result.provider_failure {
        lines.push(format!("Provider error: {}", quote(err)));
    }

    for (file, excerpts, omitted) in &prepared {
        let roles = if file.roles.is_empty() {
            "relevant; role uncertain".to_string()
        } else {
            file.roles.join(", ")
        };
        let state = if !excerpts.is_empty() && *omitted {
            "source below (partially omitted)"
        } else if !excerpts.is_empty() {
            "source below"
        } else if *omitted {
            "source omitted"
        } else if no_locations || file.leads.is_empty() {
            "path only"
        } else {
            "locations only"
        };
        // Truth-in-advertising inline symbols: when source is shown below, list ONLY symbols
        // whose range overlaps the actually shown excerpts, preferring exported entry points
        // over private leaf helpers so module headlines accurately reflect the file's API.
        let top_syms: Vec<String> = if !excerpts.is_empty() {
            let mut matching: Vec<(bool, f64, usize, String)> = file
                .leads
                .iter()
                .filter_map(|l| {
                    if l.name == "source" || l.name == "imports" {
                        return None;
                    }
                    let ex_src = excerpts
                        .iter()
                        .find(|(ex, _)| l.start_line <= ex.end_line && l.end_line >= ex.start_line)
                        .map(|(_, s)| s.as_str())?;
                    let is_pub = looks_like_exported_entry(ex_src)
                        && !l.name.ends_with(".new")
                        && !l.name.ends_with(".default");
                    let label = format!("{}@{}-{}", inline_label(&l.name), l.start_line, l.end_line);
                    Some((is_pub, l.score, l.start_line, label))
                })
                .collect();
            matching.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            });
            let mut picked: Vec<(usize, String)> =
                matching.into_iter().take(3).map(|(_, _, sl, n)| (sl, n)).collect();
            picked.sort_by_key(|(sl, _)| *sl);
            picked.into_iter().map(|(_, n)| n).collect()
        } else {
            let mut picked: Vec<(usize, String)> = file
                .leads
                .iter()
                .filter(|l| l.name != "source" && l.name != "imports")
                .take(3)
                .map(|l| (l.start_line, format!("{}@{}-{}", inline_label(&l.name), l.start_line, l.end_line)))
                .collect();
            picked.sort_by_key(|(sl, _)| *sl);
            picked.into_iter().map(|(_, n)| n).collect()
        };
        let sym_hint = if top_syms.is_empty() {
            String::new()
        } else {
            format!(" [{}]", top_syms.join(", "))
        };
        lines.push(format!(
            "- {} — {}; {}{}",
            quote(&file.path),
            roles,
            state,
            sym_hint
        ));
    }

    if !result.additional_leads.is_empty() {
        let shown = result.additional_leads.len();
        let extra_note = if result.omitted_candidates > shown {
            format!(
                "Additional qualified paths ({shown} shown of {} beyond top {} — use rg for exhaustive symbol/caller sweeps):",
                result.omitted_candidates,
                prepared.len()
            )
        } else {
            format!(
                "Additional qualified paths ({shown} shown — use rg for exhaustive symbol/caller sweeps):"
            )
        };
        lines.push(extra_note);
        for path in &result.additional_leads {
            let hint = result
                .additional_lead_symbols
                .get(path)
                .filter(|v| !v.is_empty())
                .map(|v| format!(" [{}]", v.join(", ")))
                .unwrap_or_default();
            lines.push(format!("- {} — qualified lead{hint}", quote(path)));
        }
    } else if result.omitted_candidates > 0 {
        lines.push(format!(
            "Note: {} additional qualified {} beyond top {} (use rg for exhaustive symbol/caller sweeps).",
            result.omitted_candidates,
            if result.omitted_candidates == 1 { "file" } else { "files" },
            prepared.len()
        ));
    }

    let any_locations = !no_locations
        && prepared
            .iter()
            .any(|(file, _, omitted)| !file.leads.is_empty() || *omitted);
    lines.push(if any_locations {
        "End file list. Declaration locations follow source.".into()
    } else {
        "End file list.".into()
    });

    for (file, excerpts, _) in &prepared {
        for (ex, rendered_src) in excerpts {
            let has_inline_omission = rendered_src.contains("lines omitted:");
            let is_partial = ex.partial || has_inline_omission;
            let annotation = if has_inline_omission {
                let shown_lines = rendered_src
                    .lines()
                    .filter(|l| !l.starts_with("... ("))
                    .count();
                let orig_lines = ex.end_line.saturating_sub(ex.start_line) + 1;
                format!(" (elided; showing {shown_lines} of {orig_lines} lines)")
            } else if is_partial {
                match (ex.source_byte_start, ex.source_byte_end) {
                    (Some(s), Some(e)) => format!(" (partial excerpt; UTF-8 bytes [{s}, {e}))"),
                    _ => " (partial excerpt)".to_string(),
                }
            } else {
                String::new()
            };
            lines.push(String::new());
            lines.push(format!(
                "Source block {} lines {}-{}{}:",
                quote(&file.path),
                ex.start_line,
                ex.end_line,
                annotation
            ));
            let fence = safe_fence(rendered_src);
            lines.push(fence.clone());
            let enclosing_decl = if ex.partial && !has_inline_omission {
                file.leads
                    .iter()
                    .find(|l| l.start_line <= ex.start_line && l.end_line >= ex.end_line && (l.start_line < ex.start_line || l.end_line > ex.end_line))
            } else {
                None
            };
            if let Some(decl) = enclosing_decl
                && ex.start_line > decl.start_line
            {
                lines.push(format!(
                    "... (lines {}-{} omitted above; partial excerpt of {}@{}-{})",
                    decl.start_line,
                    ex.start_line - 1,
                    inline_label(&decl.name),
                    decl.start_line,
                    decl.end_line
                ));
            }
            let mut cur_line_no = ex.start_line;
            for l in rendered_src.split('\n') {
                if l.starts_with("... (") {
                    lines.push(l.to_string());
                    // Advance line counter across inline omission marker `... (N lines omitted: lines A-B; ...)`
                    if let Some(rest) = l.split("lines ").nth(1)
                        && let Some(range_tok) = rest.split([';', ')']).next()
                        && let Some((_, end_tok)) = range_tok.split_once('-')
                        && let Ok(omitted_end) = end_tok.trim().parse::<usize>()
                    {
                        cur_line_no = omitted_end + 1;
                    }
                } else {
                    lines.push(format!("{cur_line_no:>5} | {l}"));
                    cur_line_no += 1;
                }
            }
            if ex.partial && !has_inline_omission {
                if let Some(decl) = enclosing_decl {
                    if ex.end_line < decl.end_line {
                        let rem_start = ex.end_line + 1;
                        lines.push(format!(
                            "... (lines {}-{} omitted below; read {} for full {}@{}-{})",
                            rem_start,
                            decl.end_line,
                            quote(&file.path),
                            inline_label(&decl.name),
                            decl.start_line,
                            decl.end_line
                        ));
                    }
                } else {
                    lines.push(format!(
                        "... (partial excerpt; read {} around lines {}-{} for full context)",
                        quote(&file.path),
                        ex.start_line,
                        ex.end_line
                    ));
                }
            }
            lines.push(fence);
        }
    }

    if !result.caller_sweeps.is_empty() {
        for sw in &result.caller_sweeps {
            lines.push(String::new());
            for l in crate::callers::render_caller_sweep_text(sw).trim_end().split('\n') {
                lines.push(l.to_string());
            }
        }
    }

    if !no_locations && !prepared.is_empty() {
        let with_leads: Vec<_> = prepared
            .iter()
            .filter(|(file, _, omitted)| !file.leads.is_empty() || *omitted)
            .collect();
        if !with_leads.is_empty() {
            lines.push(String::new());
            lines.push("Relevant declaration locations (not exhaustive):".into());
            for (file, _, omitted) in with_leads {
                lines.push(format!("- {}", quote(&file.path)));
                let mut ordered_leads: Vec<&ReadingLead> = file.leads.iter().collect();
                ordered_leads.sort_by_key(|l| (l.start_line, l.end_line));
                for lead in ordered_leads {
                    lines.push(format!(
                        "  {}@{}-{}",
                        inline_label(&lead.name),
                        lead.start_line,
                        lead.end_line
                    ));
                }
                if *omitted {
                    lines.push("  Some source omitted; locations remain available.".into());
                }
            }
        }
    }

    // Omit nondeterministic timing/call counters from stdout (emitted on stderr instead)
    // so cold and cached stdout context packets remain 100% byte-for-byte deterministic.
    let full = format!("{}\n\nEnd context.\n", lines.join("\n"));
    if max_output_bytes == 0 || full.len() <= max_output_bytes {
        return full;
    }

    let suffix_template = |omitted_bytes: usize| {
        format!(
            "\nOutput truncated at the byte limit ({max_output_bytes} bytes); {omitted_bytes} original bytes omitted.\n\nEnd context.\n"
        )
    };
    let worst_suffix = suffix_template(full.len());
    let mut prefix = String::new();
    let mut open_fence = String::new();
    for line in &lines {
        let next_fence = if !open_fence.is_empty() {
            if line == &open_fence {
                String::new()
            } else {
                open_fence.clone()
            }
        } else if line.len() >= 3 && line.bytes().all(|b| b == b'`') {
            line.clone()
        } else {
            String::new()
        };
        let closing_bytes = if next_fence.is_empty() {
            0
        } else {
            next_fence.len() + 1
        };
        if prefix.len() + line.len() + 1 + closing_bytes + worst_suffix.len() > max_output_bytes {
            break;
        }
        prefix.push_str(line);
        prefix.push('\n');
        open_fence = next_fence;
    }
    let omitted_bytes = full.len().saturating_sub(prefix.len());
    if !open_fence.is_empty() {
        prefix.push_str(&open_fence);
        prefix.push('\n');
    }
    prefix.push_str(&suffix_template(omitted_bytes));
    prefix
}

/// Ultra-compact grep-style output (`path:start-end: symbol — role (p=conf)`), directly
/// pipeable into editor reads or shell pipelines with minimal token footprint.
pub fn render_result_grep(result: &RetrievalResult) -> String {
    let mut lines = Vec::new();
    for f in &result.files {
        let role = if f.roles.is_empty() {
            "match".to_string()
        } else {
            f.roles.join(",")
        };
        let score_tag = match f.score {
            Some(p) => format!("p={p:.2}"),
            None => match f.origin {
                crate::types::EvidenceOrigin::AstClosure => "not judged by model — ast_closure".into(),
                crate::types::EvidenceOrigin::LexicalFallback => "not judged by model — lexical_fallback".into(),
                crate::types::EvidenceOrigin::Model => "unscored".into(),
            },
        };
        if !f.excerpts.is_empty() {
            for ex in &f.excerpts {
                let sym = f
                    .leads
                    .iter()
                    .find(|l| l.start_line <= ex.end_line && l.end_line >= ex.start_line)
                    .map(|l| inline_label(&l.name))
                    .unwrap_or_else(|| "block".to_string());
                lines.push(format!(
                    "{}:{}-{}: {} — {} ({score_tag})",
                    f.path, ex.start_line, ex.end_line, sym, role
                ));
            }
        } else if !f.leads.is_empty() {
            for l in f.leads.iter().take(4) {
                lines.push(format!(
                    "{}:{}-{}: {} — {} ({score_tag})",
                    f.path,
                    l.start_line,
                    l.end_line,
                    inline_label(&l.name),
                    role
                ));
            }
        } else {
            lines.push(format!("{}:1: — {} ({score_tag})", f.path, role));
        }
    }
    for sw in &result.caller_sweeps {
        for s in &sw.sites {
            let enc = s
                .enclosing
                .as_deref()
                .map(|e| format!(" [{e}]"))
                .unwrap_or_default();
            lines.push(format!(
                "{}:{}: {}{} ({}) — {}",
                s.path, s.line, sw.symbol, enc, s.kind, s.snippet
            ));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    }
}

/// Minimal paths-only output (one ranked path per line).
pub fn render_result_paths(result: &RetrievalResult) -> String {
    let mut out = String::new();
    for f in &result.files {
        out.push_str(&f.path);
        out.push('\n');
    }
    out
}

pub fn render_result_json(result: &RetrievalResult) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(result)
}

pub fn render_inventory_text(inv: &InventoryResult, max_dirs: usize) -> String {
    let mut lines = Vec::new();
    let suffix = match inv.status {
        RetrievalStatus::Complete => "",
        RetrievalStatus::Interrupted => "; interrupted",
        RetrievalStatus::Incomplete => "; listing incomplete",
    };
    lines.push(format!(
        "grasp files: {} {} ({}){}. No provider requests were made.",
        inv.files,
        if inv.files == 1 { "file" } else { "files" },
        human_bytes(inv.bytes),
        suffix
    ));
    lines.push(
        "A search reads only what it explores; content checks may further exclude binary, credential-like, or over-16 MiB files."
            .into(),
    );
    if !inv.excluded.is_empty() {
        let mut pairs: Vec<(&String, &usize)> = inv.excluded.iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let summary = pairs
            .into_iter()
            .map(|(r, c)| format!("{} {}", quote(r), c))
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!(
            "Skipped paths (a skipped directory counts once): {summary}."
        ));
    }
    for i in &inv.issues {
        lines.push(format!("Issue: {}: {}", quote(&i.kind), i.count));
    }
    for dir in inv.directories.iter().take(max_dirs) {
        lines.push(format!(
            "- {} — {} {}, {}",
            quote(&dir.path),
            dir.files,
            if dir.files == 1 { "file" } else { "files" },
            human_bytes(dir.bytes)
        ));
    }
    if inv.directories.len() > max_dirs {
        let rest = inv.directories.len() - max_dirs;
        lines.push(format!(
            "- {} more {}",
            rest,
            if rest == 1 { "directory" } else { "directories" }
        ));
    }
    if let Some(paths) = &inv.paths {
        if paths.is_empty() {
            lines.push("Eligible paths: none.".into());
        } else {
            lines.push("Eligible paths:".into());
            for p in paths {
                lines.push(format!("- {}", quote(p)));
            }
        }
    }
    format!("{}\n\nEnd files.\n", lines.join("\n"))
}

fn safe_fence(source: &str) -> String {
    let mut max_run = 2usize;
    let mut cur = 0usize;
    for b in source.bytes() {
        if b == b'`' {
            cur += 1;
            max_run = max_run.max(cur);
        } else {
            cur = 0;
        }
    }
    "`".repeat(max_run + 1)
}

fn human_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB"];
    let mut val = bytes as f64 / 1024.0;
    let mut idx = 0usize;
    while idx + 1 < units.len() && val >= 1024.0 {
        val /= 1024.0;
        idx += 1;
    }
    format!("{val:.1} {}", units[idx])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Excerpt, FileEvidence, RepositoryContext, SearchCounts};

    #[test]
    fn truncates_cleanly_closing_open_fences() {
        let res = RetrievalResult {
            schema_version: 1,
            root: "/tmp/repo".into(),
            query: "test".into(),
            status: RetrievalStatus::Complete,
            files: vec![FileEvidence {
                path: "src/a.rs".into(),
                content_hash: "abc".into(),
                score: Some(0.9),
                raw_score: None,
                origin: crate::types::EvidenceOrigin::Model,
                priority: Some(0.9),
                roles: vec!["implementation".into()],
                selected: vec![],
                excerpts: vec![Excerpt {
                    start_line: 1,
                    end_line: 40,
                    source: "fn a() {\n  println!(\"hello world\");\n}\n".repeat(40),
                    source_byte_start: None,
                    source_byte_end: None,
                    partial: false,
                }],
                all_excerpts: vec![],
                selected_presentation_excerpts: vec![],
                source_decisions: vec![],
                leads: vec![],
                source_omitted: false,
            }],
            additional_leads: vec!["src/overflow.rs".into()],
            additional_lead_symbols: std::collections::BTreeMap::new(),
            omitted_candidates: 3,
            lexical_match_files: 10,
            caller_sweeps: vec![],
            calibrated_discover_scores: vec![],
            repository_context: RepositoryContext {
                instruction_files: vec![],
                instruction_lookup_incomplete: false,
            },
            issues: vec![],
            warnings: vec![],
            hint: None,
            provider_failure: None,
            counts: SearchCounts::default(),
        };

        let full = render_result_text(&res, 32_000, 100_000, false);
        assert!(full.contains("src/overflow.rs"));
        assert!(full.contains("top-K sample"));
        assert!(full.contains("1 shown of 3 beyond top 1"));
        assert!(full.contains("lines omitted"));

        // Verify symbol-centered elision keeps a middle high-scoring function intact.
        let mut big_lines = Vec::new();
        for i in 1..=200 {
            if i == 110 {
                big_lines.push("pub fn target_redact_secret() { /* critical */ }".to_string());
            } else {
                big_lines.push(format!("// padding line {i}"));
            }
        }
        let centered = cap_excerpt_lines(
            "src/client.rs",
            1,
            200,
            &big_lines.join("\n"),
            &[ReadingLead {
                name: "target_redact_secret".into(),
                start_line: 110,
                end_line: 115,
                source_byte_start: None,
                source_byte_end: None,
                score: 0.85,
            }],
            &extract_weighted_terms("Where is target_redact_secret implemented?"),
        );
        assert!(
            centered.contains("target_redact_secret"),
            "symbol-centered elision must preserve middle high-scoring symbol:\n{centered}"
        );
        assert!(centered.contains("lines omitted:"));

        let out = render_result_text(&res, 0, 700, false);
        assert!(out.len() <= 700);
        assert!(out.ends_with("End context.\n"));
        let fence_count = out.lines().filter(|l| *l == "```").count();
        assert_eq!(fence_count % 2, 0, "unclosed fence in:\n{out}");
    }
}
