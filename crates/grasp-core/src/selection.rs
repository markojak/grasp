use crate::client::{EvalError, EvalMeta, Evaluator};
use crate::config::PromptMode;
use crate::fs::Snapshot;
use crate::hybrid::{extract_weighted_terms, query_mentions_tests};
use crate::prompts::{
    build_batched_declaration_request, build_declaration_request, BatchedFileDecls, DeclSummary,
    DonorEvidence,
};
use crate::protocol::{estimate_request_tokens, estimate_text_tokens};
use crate::syntax::{inspect_source, split_text_units, LineIndex, SourceUnit};
use crate::types::{
    EvidenceOrigin, EvidenceRange, Excerpt, FileEvidence, IssueCount, LineRange, ReadingLead,
    SourceDecision,
};
use std::collections::{BTreeMap, HashMap};

pub const SOURCE_UNIT_BYTES: usize = 12_000;
pub const WHOLE_FILE_CONTEXT_BYTES: usize = 12_000;
pub const SOURCE_BATCH_LIMIT: usize = 24;
const MAX_GROUPS_CODE_FILE: usize = 4;
const MAX_GROUPS_TEST_FILE: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ByteSpan {
    start: usize,
    end: usize,
}

fn merge_spans(mut spans: Vec<ByteSpan>) -> Vec<ByteSpan> {
    spans.retain(|s| s.end > s.start);
    spans.sort();
    let mut merged: Vec<ByteSpan> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.start <= last.end
        {
            last.end = last.end.max(span.end);
            continue;
        }
        merged.push(span);
    }
    merged
}

pub struct SelectionOutcome {
    pub file: FileEvidence,
    pub declarations: Vec<(String, LineRange)>,
    pub groups: usize,
    pub issues: Vec<IssueCount>,
    pub provider_failure: Option<String>,
}

/// Inspect a candidate file, group its declarations within the model's token window, score each
/// declaration via the decision backend (supporting both `Noul` and `ScoreChoice` modes), and build
/// donor + presentation excerpts with comment-absorbing context windows.
#[allow(clippy::too_many_arguments)]
pub async fn select_file<F>(
    snapshot: &Snapshot,
    query: &str,
    file_score: f64,
    evaluator: &Evaluator,
    selected_evidence: Option<&[DonorEvidence]>,
    previous: Option<&FileEvidence>,
    max_groups_override: Option<usize>,
    check_fresh: F,
) -> SelectionOutcome
where
    F: Fn() -> Result<(), EvalError>,
{
    let thresholds = evaluator.profile().thresholds;
    let max_state_tokens = evaluator.profile().max_state_tokens;
    let max_branch_tokens = evaluator.profile().max_branch_tokens;
    let prompt_mode = evaluator.profile().prompt_mode;
    let model = evaluator.profile().model.clone();

    let mut issues: BTreeMap<String, usize> = BTreeMap::new();
    let mut provider_failure: Option<String> = None;
    let source = snapshot.source.as_str();
    let lines: Vec<&str> = source.split('\n').collect();
    let index = LineIndex::build(source);

    let span_for_range = |r: &EvidenceRange| -> ByteSpan {
        if let (Some(s), Some(e)) = (r.source_byte_start, r.source_byte_end) {
            ByteSpan { start: s, end: e }
        } else {
            let (s, e) = index.byte_span(r.line_range());
            ByteSpan { start: s, end: e }
        }
    };

    let range_for_span = |span: ByteSpan| -> EvidenceRange {
        let start_line = index.line_at_byte(span.start);
        let end_line = index.line_at_byte(span.end.saturating_sub(1).max(span.start));
        let (line_start_b, line_end_b) = index.byte_span(LineRange::new(start_line, end_line));
        if span.start != line_start_b || span.end != line_end_b {
            EvidenceRange {
                start_line,
                end_line,
                source_byte_start: Some(span.start),
                source_byte_end: Some(span.end),
            }
        } else {
            EvidenceRange::whole_lines(LineRange::new(start_line, end_line))
        }
    };

    let is_partial_line = |u: &SourceUnit| -> bool {
        let (ls, le) = index.byte_span(u.range);
        u.source_byte_start != ls || u.source_byte_end != le
    };

    let giant_line = lines.iter().any(|l| l.len() > SOURCE_UNIT_BYTES);
    let inspection = inspect_source(
        &snapshot.path,
        source,
        if giant_line {
            SOURCE_UNIT_BYTES
        } else {
            SOURCE_UNIT_BYTES.max(source.len())
        },
    );

    // Record each declaration's true full AST span before giant-function chunking so a
    // mid-function chunk scoring above lead threshold never reports a misleading start_line.
    let mut full_decl_spans: HashMap<String, (usize, usize)> = HashMap::new();
    for u in &inspection.units {
        if u.class_context || u.name == "source" || u.name == "imports" {
            continue;
        }
        let entry = full_decl_spans
            .entry(u.name.clone())
            .or_insert((u.range.start_line, u.range.end_line));
        entry.0 = entry.0.min(u.range.start_line);
        entry.1 = entry.1.max(u.range.end_line);
    }

    let mut units: Vec<SourceUnit> = inspection
        .units
        .iter()
        .filter(|u| u.name != "imports")
        .cloned()
        .collect();
    if units.is_empty() {
        units = inspection.units.clone();
    }
    if !giant_line && (inspection.fallback_reason.is_some() || units.iter().all(|u| u.partial)) {
        units = split_text_units(
            source,
            &index,
            LineRange::new(1, index.line_count),
            "source",
            2_400,
            false,
        );
    }
    if !giant_line {
        let mut split_units = Vec::new();
        for u in units {
            let (s, e) = index.byte_span(u.range);
            if e.saturating_sub(s) <= SOURCE_UNIT_BYTES {
                split_units.push(u);
            } else {
                let mut start = u.range.start_line;
                while start <= u.range.end_line {
                    let end = (start + 15).min(u.range.end_line);
                    let (bs, be) = index.byte_span(LineRange::new(start, end));
                    split_units.push(SourceUnit {
                        id: format!("{}:{}:{}", u.name, start, end),
                        name: u.name.clone(),
                        range: LineRange::new(start, end),
                        source_byte_start: bs,
                        source_byte_end: be,
                        partial: true,
                        owner_headers: u.owner_headers.clone(),
                        class_context: u.class_context,
                    });
                    start = end + 1;
                }
            }
        }
        units = split_units;
    }

    let prev =
        previous.filter(|p| p.path == snapshot.path && p.content_hash == snapshot.content_hash);
    let mut selected: Vec<ByteSpan> = prev
        .map(|p| p.selected.iter().map(span_for_range).collect())
        .unwrap_or_default();
    let mut context_spans: Vec<ByteSpan> = selected.clone();
    let mut source_decisions: HashMap<(usize, usize), SourceDecision> = HashMap::new();
    if let Some(p) = prev {
        for d in &p.source_decisions {
            let sp = span_for_range(&d.range);
            source_decisions.insert((sp.start, sp.end), d.clone());
        }
    }
    let mut leads: BTreeMap<(String, usize, usize), ReadingLead> = BTreeMap::new();
    if let Some(p) = prev {
        for l in &p.leads {
            leads.insert((l.name.clone(), l.start_line, l.end_line), l.clone());
        }
    }

    let path_lower = snapshot.path.to_ascii_lowercase();
    let is_test_file = path_lower.contains(".test.")
        || path_lower.contains(".spec.")
        || path_lower.contains("/__tests__/");
    let asks_tests = query_mentions_tests(query);

    // Filter out inline test modules (`mod tests`, `tests.*`) inside production source files
    // when the user is not asking about tests so source budget goes to production logic.
    let units: Vec<SourceUnit> = if !is_test_file && !asks_tests {
        let filtered: Vec<SourceUnit> = units
            .into_iter()
            .filter(|u| {
                let n = u.name.as_str();
                !(n == "tests"
                    || n.starts_with("tests.")
                    || n.starts_with("tests::")
                    || u.owner_headers.iter().any(|h| {
                        lines
                            .get(h.start_line.saturating_sub(1))
                            .is_some_and(|l| l.contains("mod tests"))
                    }))
            })
            .collect();
        if filtered.is_empty() {
            inspection
                .units
                .iter()
                .filter(|u| !u.class_context)
                .cloned()
                .collect()
        } else {
            filtered
        }
    } else {
        units
    };

    let group_byte_cap = max_state_tokens.saturating_mul(2).clamp(9_500, 12_500);
    let mut groups: Vec<Vec<SourceUnit>> = Vec::new();
    let mut pending: Vec<SourceUnit> = Vec::new();
    for u in &units {
        if !pending.is_empty() {
            let span_bytes = u.source_byte_end.saturating_sub(pending[0].source_byte_start);
            if pending.len() >= SOURCE_BATCH_LIMIT || span_bytes > group_byte_cap {
                groups.push(std::mem::take(&mut pending));
            }
        }
        pending.push(u.clone());
    }
    if !pending.is_empty() {
        groups.push(pending);
    }

    // For giant files (>3 declaration groups, e.g. 100 KB test suites), select only the highest
    // query-term-scoring declaration groups instead of sending 10-16 redundant model calls.
    let max_groups = if is_test_file && !asks_tests {
        MAX_GROUPS_TEST_FILE
    } else {
        max_groups_override.unwrap_or(MAX_GROUPS_CODE_FILE).max(1)
    };
    if groups.len() > max_groups {
        let terms = extract_weighted_terms(query);
        struct GroupScore {
            matched: Vec<usize>,
            sym_bonus: f64,
            kind_mult: f64,
            units: Vec<SourceUnit>,
        }
        let group_matches: Vec<GroupScore> = groups
            .into_iter()
            .map(|grp| {
                let start = grp[0].source_byte_start;
                let end = grp.last().map(|u| u.source_byte_end).unwrap_or(start);
                let chunk = source.get(start..end).unwrap_or("");
                let chunk_lower = chunk.to_lowercase();
                let mut matched = Vec::new();
                for (ti, qt) in terms.iter().enumerate() {
                    let stem = if qt.term.is_ascii() && qt.term.len() >= 5 {
                        &qt.term[..5]
                    } else {
                        qt.term.as_str()
                    };
                    if chunk_lower.contains(&qt.term) || (stem.len() >= 5 && chunk_lower.contains(stem)) {
                        matched.push(ti);
                    }
                }
                // Strongly boost groups that define a symbol whose name directly matches a
                // query term or 5-char stem.
                let mut sym_name_bonus = 0.0f64;
                for u in &grp {
                    let u_low = u.name.to_lowercase();
                    for qt in &terms {
                        if qt.term.chars().count() < 3 {
                            continue;
                        }
                        let stem = if qt.term.is_ascii() && qt.term.len() >= 5 {
                            &qt.term[..5]
                        } else {
                            qt.term.as_str()
                        };
                        if u_low.contains(&qt.term) || (stem.len() >= 5 && u_low.contains(stem)) {
                            sym_name_bonus += qt.weight * 5.0;
                        }
                    }
                }
                // Favor substantive executable logic groups over pure type/enum/const/Default
                // definitions so core logic beats configuration boilerplate.
                let has_substantive_fn = grp.iter().any(|u| {
                    let n = u.name.as_str();
                    let is_trivial = n.ends_with(".default")
                        || n.ends_with(".as_str")
                        || n.ends_with(".kind_str")
                        || n.ends_with(".parse")
                        || u.range.end_line.saturating_sub(u.range.start_line) < 4;
                    if is_trivial {
                        return false;
                    }
                    // Split chunks (`u.partial`) of a large function (e.g. `run`, `streamChat`)
                    // do not repeat the opening `fn`/`function` keyword in chunks 1..N.
                    if u.partial {
                        return true;
                    }
                    let u_src = source
                        .get(u.source_byte_start..u.source_byte_end)
                        .unwrap_or("");
                    u_src.contains("fn ")
                        || u_src.contains("function ")
                        || u_src.contains("async ")
                        || u_src.contains("def ")
                        || u_src.contains("func ")
                        || u_src.contains("=>")
                });
                let is_cli_args_group = chunk.contains("#[arg(") && !chunk.contains("async fn ");
                let kind_mult = if is_cli_args_group {
                    0.30
                } else if has_substantive_fn {
                    1.0
                } else {
                    0.45
                };
                GroupScore {
                    matched,
                    sym_bonus: sym_name_bonus,
                    kind_mult,
                    units: grp,
                }
            })
            .collect();

        // Greedy set-cover group selection: reward uncovered query terms 3x + direct symbol-name
        // matches 5x so every facet of a multi-part query gets a selected declaration group.
        let mut covered = vec![false; terms.len()];
        let mut used = vec![false; group_matches.len()];
        let mut picked_indices: Vec<usize> = Vec::with_capacity(max_groups);

        for _ in 0..max_groups {
            let mut best_pos: Option<usize> = None;
            let mut best_gain = -1.0f64;
            for (pos, gm) in group_matches.iter().enumerate() {
                if used[pos] {
                    continue;
                }
                let mut gain = gm.sym_bonus;
                let mut new_terms = 0usize;
                for &ti in &gm.matched {
                    if !covered[ti] {
                        gain += terms[ti].weight * 3.0;
                        new_terms += 1;
                    } else {
                        gain += terms[ti].weight * 0.25;
                    }
                }
                gain *= (1.0 + 0.20 * new_terms.saturating_sub(1) as f64) * gm.kind_mult;
                if gain > best_gain {
                    best_gain = gain;
                    best_pos = Some(pos);
                }
            }
            let Some(pos) = best_pos else {
                break;
            };
            used[pos] = true;
            for &ti in &group_matches[pos].matched {
                covered[ti] = true;
            }
            picked_indices.push(pos);
        }
        picked_indices.sort_unstable();
        let picked_set: std::collections::HashSet<usize> = picked_indices.into_iter().collect();
        groups = group_matches
            .into_iter()
            .enumerate()
            .filter_map(|(pos, gm)| picked_set.contains(&pos).then_some(gm.units))
            .collect();
    }

    // Scale whole-file byte cap with `max_state_tokens` so larger-context backends send whole
    // files in a single pass, while still enforcing estimated token headroom.
    let whole_file_byte_cap = WHOLE_FILE_CONTEXT_BYTES.max(max_state_tokens.saturating_mul(2));
    let whole_file_fits =
        source.len() <= whole_file_byte_cap
            && estimate_text_tokens(source) <= max_state_tokens.saturating_sub(1_600);

    let build_context = |group: &[SourceUnit], compact: bool| -> String {
        let pad = if compact { 2 } else { 4 };
        let first_line = group[0].range.start_line.saturating_sub(pad).max(1);
        let last_line = (group.last().unwrap().range.end_line + pad).min(lines.len());
        let has_giant = lines[..lines.len().min(12)]
            .iter()
            .chain(lines[first_line - 1..last_line].iter())
            .any(|l| l.len() > SOURCE_UNIT_BYTES);
        if compact || group.iter().any(is_partial_line) || has_giant {
            let mut text = group
                .iter()
                .map(|u| {
                    let slice = &source[u.source_byte_start..u.source_byte_end];
                    format!(
                        "Lines {}-{}:\n{}",
                        u.range.start_line, u.range.end_line, slice
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            if compact && text.len() > 5_000 {
                let mut cut = 5_000;
                while cut > 0 && !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
            }
            text
        } else if whole_file_fits {
            source.to_string()
        } else {
            let open_end = lines.len().min(12);
            let opening = lines[..open_end].join("\n");
            let window = lines[first_line - 1..last_line].join("\n");
            format!(
                "Opening (lines 1-{open_end}):\n{opening}\n\nLines {first_line}-{last_line}:\n{window}"
            )
        }
    };

    let stage = if selected_evidence.is_some() {
        "select_followup"
    } else {
        "select"
    };

    let mut queue: Vec<(Vec<SourceUnit>, bool)> =
        groups.into_iter().rev().map(|g| (g, false)).collect();
    let mut evaluated_groups = 0usize;
    let mut invalidated = false;

    while let Some((group, compact)) = queue.pop() {
        let decls: Vec<DeclSummary> = group
            .iter()
            .map(|u| DeclSummary {
                name: u.name.clone(),
                start_line: u.range.start_line,
                end_line: u.range.end_line,
            })
            .collect();
        let ctx = build_context(&group, compact);
        let donors_for_req = if compact { None } else { selected_evidence };
        let req = build_declaration_request(
            &model,
            prompt_mode,
            query,
            &snapshot.path,
            &ctx,
            &decls,
            donors_for_req,
        );

        let (state_toks, max_br_toks, total_toks) = estimate_request_tokens(&req);
        if (state_toks > max_state_tokens
            || state_toks + max_br_toks > max_state_tokens + max_branch_tokens
            || total_toks > max_state_tokens + max_branch_tokens.saturating_mul(4))
            && group.len() > 1
        {
            let mid = group.len().div_ceil(2);
            queue.push((group[mid..].to_vec(), compact));
            queue.push((group[..mid].to_vec(), compact));
            continue;
        }

        let req = if state_toks > max_state_tokens && !compact {
            let shrunk = build_context(&group, true);
            build_declaration_request(
                &model,
                prompt_mode,
                query,
                &snapshot.path,
                &shrunk,
                &decls,
                None,
            )
        } else {
            req
        };

        let has_ref = req.questions.contains_key("ref0");
        match evaluator
            .evaluate_scores(
                &req,
                EvalMeta {
                    stage,
                    navigation: false,
                },
                &check_fresh,
            )
            .await
        {
            Ok(scores) => {
                evaluated_groups += 1;
                for (i, unit) in group.iter().enumerate() {
                    let base = match prompt_mode {
                        PromptMode::Noul => {
                            let rel = scores.get(&format!("rel{i}")).copied().unwrap_or(0.0);
                            if let Some(&scope) = scores.get(&format!("scope{i}")) {
                                rel.min(scope)
                            } else {
                                rel
                            }
                        }
                        PromptMode::ScoreChoice => {
                            scores.get(&format!("s{i}")).copied().unwrap_or(0.0)
                        }
                    };
                    let ref_s = if has_ref {
                        scores.get(&format!("ref{i}")).copied().unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let combined = base.max(ref_s);
                    let span = ByteSpan {
                        start: unit.source_byte_start,
                        end: unit.source_byte_end,
                    };
                    source_decisions.insert(
                        (span.start, span.end),
                        SourceDecision {
                            range: range_for_span(span),
                            score: combined,
                        },
                    );
                    if has_ref && combined <= thresholds.admit {
                        selected = selected
                            .into_iter()
                            .flat_map(|s| {
                                if s.end <= span.start || s.start >= span.end {
                                    vec![s]
                                } else {
                                    let mut parts = Vec::new();
                                    if s.start < span.start {
                                        parts.push(ByteSpan {
                                            start: s.start,
                                            end: span.start,
                                        });
                                    }
                                    if s.end > span.end {
                                        parts.push(ByteSpan {
                                            start: span.end,
                                            end: s.end,
                                        });
                                    }
                                    parts
                                }
                            })
                            .collect();
                    }
                    if combined > thresholds.admit {
                        selected.push(span);
                        context_spans.push(span);
                    }
                    if combined > thresholds.lead && !unit.class_context {
                        let r = range_for_span(span);
                        let (full_s, full_e) = full_decl_spans
                            .get(&unit.name)
                            .copied()
                            .unwrap_or((r.start_line, r.end_line));
                        leads
                            .entry((unit.name.clone(), full_s, full_e))
                            .and_modify(|existing| existing.score = existing.score.max(combined))
                            .or_insert(ReadingLead {
                                name: unit.name.clone(),
                                start_line: full_s,
                                end_line: full_e,
                                source_byte_start: None,
                                source_byte_end: None,
                                score: combined,
                            });
                    }
                }
            }
            Err(EvalError::SourceInvalid) => {
                invalidated = true;
                selected.clear();
                context_spans.clear();
                leads.clear();
                *issues.entry("changed".into()).or_insert(0) += 1;
                break;
            }
            Err(err) if err.is_split_eligible() && group.len() > 1 => {
                let mid = group.len().div_ceil(2);
                queue.push((group[mid..].to_vec(), compact));
                queue.push((group[..mid].to_vec(), compact));
            }
            Err(EvalError::PayloadTooLarge { .. }) if !compact => {
                queue.push((group, true));
            }
            Err(err) => {
                let kind = err.kind_str().to_string();
                if matches!(
                    err,
                    EvalError::Provider { .. } | EvalError::PayloadTooLarge { .. }
                ) && provider_failure.is_none()
                {
                    provider_failure = Some(err.to_string());
                }
                *issues.entry(kind).or_insert(0) += 1;
                if err.is_terminal() {
                    break;
                }
            }
        }
    }

    let chosen = merge_spans(selected);
    let non_blank_prefix = build_non_blank_prefix(&lines);

    let build_excerpts = |spans: &[ByteSpan]| -> Vec<Excerpt> {
        let mut whole_ranges: Vec<LineRange> = Vec::new();
        let mut partial_spans: Vec<ByteSpan> = Vec::new();
        for &sp in spans {
            let r = range_for_span(sp);
            if r.is_partial() {
                partial_spans.push(sp);
            } else {
                whole_ranges.push(r.line_range());
            }
        }
        // Keep owner headers only for non-Rust trait/class contexts where methods lack
        // standalone signatures; Rust `impl` methods already carry full type-qualified leads
        // (`Type.method@start-end`), and prepending `impl X {` causes off-by-1 ranges and unclosed braces.
        let is_rust = snapshot.path.ends_with(".rs");
        if !is_rust {
            for u in &inspection.units {
                if spans
                    .iter()
                    .any(|sp| sp.start < u.source_byte_end && sp.end > u.source_byte_start)
                {
                    for &hdr in &u.owner_headers {
                        if u.range.start_line.saturating_sub(hdr.end_line) <= 12 {
                            let (hs, he) = index.byte_span(hdr);
                            if he.saturating_sub(hs) <= SOURCE_UNIT_BYTES {
                                whole_ranges.push(hdr);
                            }
                        }
                    }
                }
            }
        }

        // Avoid padding across sibling function boundaries when multiple ranges exist so
        // adjacent declarations stay separate clean blocks.
        let pad = if whole_ranges.len() > 1 { 0 } else { 1 };
        let mut expanded_spans = partial_spans;
        for r in whole_ranges {
            let mut win = LineRange::new(
                r.start_line.saturating_sub(pad).max(1),
                (r.end_line + pad).min(lines.len()),
            );
            absorb_comments(&mut win, &inspection.comments, &non_blank_prefix);
            let (ws, we) = index.byte_span(win);
            expanded_spans.push(ByteSpan { start: ws, end: we });
        }

        // Merge strictly overlapping spans, and only merge adjacent spans when the combined
        // block stays compact (<= 55 lines) so separate methods stay independently scannable.
        let bounded_spans = merge_spans_bounded(expanded_spans, &index, 55);
        bounded_spans
            .into_iter()
            .filter_map(|sp| {
                let r = range_for_span(sp);
                let mut start_line = r.start_line;
                let mut end_line = r.end_line;
                // Mark as partial ONLY when truly byte-sliced or overlapping a Tree-sitter
                // split chunk unit (never via naive brace counting that breaks on regex/strings).
                let overlaps_chunk = inspection.units.iter().any(|u| {
                    u.partial && u.range.start_line <= end_line && u.range.end_line >= start_line
                });
                let partial = r.is_partial() || overlaps_chunk;
                let text = if r.is_partial() {
                    source[sp.start..sp.end].to_string()
                } else {
                    // Trim stray closing braces / blank lines left over from a preceding
                    // declaration when context padding crossed a sibling boundary.
                    while start_line < end_line {
                        let t = lines[start_line - 1].trim();
                        if t.is_empty() || matches!(t, "}" | "};" | "}," | ");" | "])" | "});") {
                            start_line += 1;
                        } else {
                            break;
                        }
                    }
                    // Trim trailing blank lines and comment-only lines belonging to the NEXT
                    // declaration's doc comment so excerpts stop cleanly at the declaration end.
                    while end_line > start_line {
                        let t = lines[end_line - 1].trim();
                        if t.is_empty()
                            || t.starts_with("//")
                            || t.starts_with("/*")
                            || t.starts_with('*')
                            || t.starts_with("*/")
                            || t.starts_with("#[")
                        {
                            end_line -= 1;
                        } else {
                            break;
                        }
                    }
                    lines[start_line - 1..end_line].join("\n")
                };
                if text.trim().is_empty() {
                    return None;
                }
                Some(Excerpt {
                    start_line,
                    end_line,
                    source: text,
                    source_byte_start: r.source_byte_start,
                    source_byte_end: r.source_byte_end,
                    partial,
                })
            })
            .collect()
    };

    let display_threshold = match prompt_mode {
        PromptMode::Noul => thresholds.source_display,
        PromptMode::ScoreChoice => thresholds.source_display.min(0.62),
    };

    let displayed_spans: Vec<ByteSpan> = {
        let high: Vec<ByteSpan> = source_decisions
            .values()
            .filter(|d| d.score > display_threshold)
            .map(|d| span_for_range(&d.range))
            .flat_map(|sp| {
                chosen.iter().filter_map(move |sel| {
                    let s = sp.start.max(sel.start);
                    let e = sp.end.min(sel.end);
                    (s < e).then_some(ByteSpan { start: s, end: e })
                })
            })
            .collect();
        merge_spans(high)
    };

    let presentation_excerpts = build_excerpts(&displayed_spans);
    let selected_presentation_excerpts = build_excerpts(&chosen);
    let all_excerpts = build_excerpts(&merge_spans(context_spans));

    let file = FileEvidence {
        path: snapshot.path.clone(),
        content_hash: snapshot.content_hash.clone(),
        score: Some(file_score),
        raw_score: None,
        origin: EvidenceOrigin::Model,
        priority: prev.and_then(|p| p.priority),
        roles: prev.map(|p| p.roles.clone()).unwrap_or_default(),
        selected: chosen.iter().copied().map(range_for_span).collect(),
        excerpts: presentation_excerpts,
        all_excerpts,
        selected_presentation_excerpts,
        source_decisions: source_decisions.into_values().collect(),
        leads: leads.into_values().collect(),
        source_omitted: invalidated,
    };

    SelectionOutcome {
        file,
        declarations: units.iter().map(|u| (u.name.clone(), u.range)).collect(),
        groups: evaluated_groups.max(1),
        issues: issues
            .into_iter()
            .map(|(kind, count)| IssueCount { kind, count })
            .collect(),
        provider_failure,
    }
}

/// Evaluate declarations across multiple compact files in ONE single KV-cached System One call.
/// Falls back cleanly to per-file `select_file` on payload overflow or partial invalidation.
pub async fn select_files_batched<F>(
    items: &[(&Snapshot, f64)],
    query: &str,
    evaluator: &Evaluator,
    check_fresh: F,
) -> Vec<SelectionOutcome>
where
    F: Fn() -> Result<(), EvalError>,
{
    if items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 {
        let (snap, score) = items[0];
        return vec![
            select_file(snap, query, score, evaluator, None, None, Some(1), &check_fresh).await,
        ];
    }

    let thresholds = evaluator.profile().thresholds;
    let prompt_mode = evaluator.profile().prompt_mode;
    let max_state_tokens = evaluator.profile().max_state_tokens;
    let max_branch_tokens = evaluator.profile().max_branch_tokens;
    let model = evaluator.profile().model.clone();
    let asks_tests = query_mentions_tests(query);

    struct PreparedFile<'a> {
        snapshot: &'a Snapshot,
        file_score: f64,
        lines: Vec<&'a str>,
        index: LineIndex,
        inspection: crate::syntax::Inspection,
        full_decl_spans: HashMap<String, (usize, usize)>,
        units: Vec<SourceUnit>,
        decls: Vec<DeclSummary>,
    }

    let mut prepared: Vec<PreparedFile<'_>> = Vec::with_capacity(items.len());
    for &(snap, file_score) in items {
        let source = snap.source.as_str();
        let lines: Vec<&str> = source.split('\n').collect();
        let index = LineIndex::build(source);
        let inspection = inspect_source(&snap.path, source, SOURCE_UNIT_BYTES.max(source.len()));
        let mut full_decl_spans: HashMap<String, (usize, usize)> = HashMap::new();
        for u in &inspection.units {
            if u.class_context || u.name == "source" || u.name == "imports" {
                continue;
            }
            let entry = full_decl_spans
                .entry(u.name.clone())
                .or_insert((u.range.start_line, u.range.end_line));
            entry.0 = entry.0.min(u.range.start_line);
            entry.1 = entry.1.max(u.range.end_line);
        }
        let mut units: Vec<SourceUnit> = inspection
            .units
            .iter()
            .filter(|u| u.name != "imports")
            .cloned()
            .collect();
        if units.is_empty() {
            units = inspection.units.clone();
        }
        if inspection.fallback_reason.is_some() || units.iter().all(|u| u.partial) {
            units = split_text_units(
                source,
                &index,
                LineRange {
                    start_line: 1,
                    end_line: lines.len().max(1),
                },
                "source",
                SOURCE_UNIT_BYTES,
                false,
            );
        }
        let has_non_test = units
            .iter()
            .any(|u| !(u.name.starts_with("tests.") || u.name.starts_with("tests::")));
        if !asks_tests && has_non_test {
            units.retain(|u| !(u.name.starts_with("tests.") || u.name.starts_with("tests::")));
        }
        let decls: Vec<DeclSummary> = units
            .iter()
            .map(|u| DeclSummary {
                name: u.name.clone(),
                start_line: u.range.start_line,
                end_line: u.range.end_line,
            })
            .collect();
        prepared.push(PreparedFile {
            snapshot: snap,
            file_score,
            lines,
            index,
            inspection,
            full_decl_spans,
            units,
            decls,
        });
    }

    let batched_inputs: Vec<BatchedFileDecls<'_>> = prepared
        .iter()
        .map(|p| BatchedFileDecls {
            path: &p.snapshot.path,
            source_context: p.snapshot.source.as_str(),
            declarations: &p.decls,
        })
        .collect();
    let req = build_batched_declaration_request(&model, prompt_mode, query, &batched_inputs);
    let (state_toks, max_br_toks, total_toks) = estimate_request_tokens(&req);
    let fits = state_toks <= max_state_tokens
        && state_toks + max_br_toks <= max_state_tokens + max_branch_tokens
        && total_toks <= max_state_tokens + max_branch_tokens.saturating_mul(4);

    if !fits {
        let mut out = Vec::with_capacity(items.len());
        for &(snap, score) in items {
            out.push(
                select_file(snap, query, score, evaluator, None, None, Some(1), &check_fresh).await,
            );
        }
        return out;
    }

    let scores_res = evaluator
        .evaluate_scores(
            &req,
            EvalMeta {
                stage: "select",
                navigation: false,
            },
            &check_fresh,
        )
        .await;

    let scores = match scores_res {
        Ok(s) => s,
        Err(EvalError::PayloadTooLarge { .. } | EvalError::SourceInvalid) => {
            let mut out = Vec::with_capacity(items.len());
            for &(snap, score) in items {
                out.push(
                    select_file(snap, query, score, evaluator, None, None, Some(1), &check_fresh)
                        .await,
                );
            }
            return out;
        }
        Err(err) => {
            let kind = err.kind_str().to_string();
            let msg = err.to_string();
            return items
                .iter()
                .map(|&(snap, score)| SelectionOutcome {
                    file: FileEvidence {
                        path: snap.path.clone(),
                        content_hash: snap.content_hash.clone(),
                        score: Some(score),
                        raw_score: None,
                        origin: EvidenceOrigin::Model,
                        roles: Vec::new(),
                        priority: None,
                        selected: Vec::new(),
                        excerpts: Vec::new(),
                        all_excerpts: Vec::new(),
                        selected_presentation_excerpts: Vec::new(),
                        source_decisions: Vec::new(),
                        leads: Vec::new(),
                        source_omitted: false,
                    },
                    declarations: Vec::new(),
                    groups: 1,
                    issues: vec![IssueCount {
                        kind: kind.clone(),
                        count: 1,
                    }],
                    provider_failure: Some(msg.clone()),
                })
                .collect();
        }
    };

    let mut outcomes = Vec::with_capacity(prepared.len());
    for (fi, pf) in prepared.into_iter().enumerate() {
        let source = pf.snapshot.source.as_str();
        let range_for_span = |span: ByteSpan| -> EvidenceRange {
            let start_line = pf.index.line_at_byte(span.start);
            let end_line = pf.index.line_at_byte(span.end.saturating_sub(1).max(span.start));
            let (ls, le) = pf.index.byte_span(LineRange {
                start_line,
                end_line,
            });
            if span.start != ls || span.end != le {
                EvidenceRange {
                    start_line,
                    end_line,
                    source_byte_start: Some(span.start),
                    source_byte_end: Some(span.end),
                }
            } else {
                EvidenceRange {
                    start_line,
                    end_line,
                    source_byte_start: None,
                    source_byte_end: None,
                }
            }
        };

        let mut selected: Vec<ByteSpan> = Vec::new();
        let mut source_decisions: HashMap<(usize, usize), SourceDecision> = HashMap::new();
        let mut leads: HashMap<(String, usize, usize), ReadingLead> = HashMap::new();

        for (di, unit) in pf.units.iter().enumerate() {
            let key = match prompt_mode {
                PromptMode::Noul => format!("rel_{fi}_{di}"),
                PromptMode::ScoreChoice => format!("s_{fi}_{di}"),
            };
            let combined = scores.get(&key).copied().unwrap_or(0.0);
            let span = ByteSpan {
                start: unit.source_byte_start,
                end: unit.source_byte_end,
            };
            source_decisions.insert(
                (span.start, span.end),
                SourceDecision {
                    range: range_for_span(span),
                    score: combined,
                },
            );
            if combined > thresholds.admit {
                selected.push(span);
            }
            if combined > thresholds.lead && !unit.class_context {
                let r = range_for_span(span);
                let (full_s, full_e) = pf
                    .full_decl_spans
                    .get(&unit.name)
                    .copied()
                    .unwrap_or((r.start_line, r.end_line));
                leads
                    .entry((unit.name.clone(), full_s, full_e))
                    .and_modify(|existing| existing.score = existing.score.max(combined))
                    .or_insert(ReadingLead {
                        name: unit.name.clone(),
                        start_line: full_s,
                        end_line: full_e,
                        source_byte_start: None,
                        source_byte_end: None,
                        score: combined,
                    });
            }
        }

        let merged_selected = merge_spans(selected);
        let selected_ranges: Vec<EvidenceRange> =
            merged_selected.iter().copied().map(&range_for_span).collect();

        let build_excerpts_local = |spans: &[ByteSpan]| -> Vec<Excerpt> {
            let mut whole_ranges: Vec<LineRange> = Vec::new();
            let mut partial_spans: Vec<ByteSpan> = Vec::new();
            for &sp in spans {
                let r = range_for_span(sp);
                if r.is_partial() {
                    partial_spans.push(sp);
                } else {
                    whole_ranges.push(r.line_range());
                }
            }
            let is_rust = pf.snapshot.path.ends_with(".rs");
            if !is_rust {
                for u in &pf.inspection.units {
                    if spans
                        .iter()
                        .any(|sp| sp.start < u.source_byte_end && sp.end > u.source_byte_start)
                    {
                        for &hdr in &u.owner_headers {
                            if u.range.start_line.saturating_sub(hdr.end_line) <= 12 {
                                let (hs, he) = pf.index.byte_span(hdr);
                                if he.saturating_sub(hs) <= SOURCE_UNIT_BYTES {
                                    whole_ranges.push(hdr);
                                }
                            }
                        }
                    }
                }
            }
            let pad = if whole_ranges.len() > 1 { 0 } else { 1 };
            let mut expanded_spans = partial_spans;
            for lr in whole_ranges {
                let s_line = lr.start_line.saturating_sub(pad).max(1);
                let e_line = (lr.end_line + pad).min(pf.lines.len().max(1));
                let (bs, be) = pf.index.byte_span(LineRange {
                    start_line: s_line,
                    end_line: e_line,
                });
                expanded_spans.push(ByteSpan { start: bs, end: be });
            }
            let bounded_spans = merge_spans_bounded(expanded_spans, &pf.index, 55);
            bounded_spans
                .into_iter()
                .filter_map(|sp| {
                    let r = range_for_span(sp);
                    let mut start_line = r.start_line;
                    let mut end_line = r.end_line;
                    let overlaps_chunk = pf.inspection.units.iter().any(|u| {
                        u.partial && u.range.start_line <= end_line && u.range.end_line >= start_line
                    });
                    let partial = r.is_partial() || overlaps_chunk;
                    let text = if r.is_partial() {
                        source[sp.start..sp.end].to_string()
                    } else {
                        while start_line < end_line {
                            let t = pf.lines[start_line - 1].trim();
                            if t.is_empty()
                                || matches!(t, "}" | "};" | "}," | ");" | "])" | "});")
                            {
                                start_line += 1;
                            } else {
                                break;
                            }
                        }
                        while end_line > start_line {
                            let t = pf.lines[end_line - 1].trim();
                            if t.is_empty()
                                || t.starts_with("//")
                                || t.starts_with("/*")
                                || t.starts_with('*')
                                || t.starts_with("*/")
                                || t.starts_with("#[")
                            {
                                end_line -= 1;
                            } else {
                                break;
                            }
                        }
                        pf.lines[start_line - 1..end_line].join("\n")
                    };
                    if text.trim().is_empty() {
                        return None;
                    }
                    Some(Excerpt {
                        start_line,
                        end_line,
                        source: text,
                        source_byte_start: if r.is_partial() { Some(sp.start) } else { None },
                        source_byte_end: if r.is_partial() { Some(sp.end) } else { None },
                        partial,
                    })
                })
                .collect()
        };

        let all_excerpts = build_excerpts_local(&merged_selected);
        let strong_spans: Vec<ByteSpan> = source_decisions
            .iter()
            .filter(|(_, d)| d.score > thresholds.source_display)
            .map(|((s, e), _)| ByteSpan { start: *s, end: *e })
            .collect();
        let excerpts = if strong_spans.is_empty() {
            all_excerpts.clone()
        } else {
            build_excerpts_local(&merge_spans(strong_spans))
        };

        outcomes.push(SelectionOutcome {
            file: FileEvidence {
                path: pf.snapshot.path.clone(),
                content_hash: pf.snapshot.content_hash.clone(),
                score: Some(pf.file_score),
                raw_score: None,
                origin: EvidenceOrigin::Model,
                roles: Vec::new(),
                priority: None,
                selected: selected_ranges,
                excerpts,
                all_excerpts: all_excerpts.clone(),
                selected_presentation_excerpts: all_excerpts,
                source_decisions: source_decisions.into_values().collect(),
                leads: leads.into_values().collect(),
                source_omitted: false,
            },
            declarations: pf.units.iter().map(|u| (u.name.clone(), u.range)).collect(),
            groups: 1,
            issues: Vec::new(),
            provider_failure: None,
        });
    }

    outcomes
}

fn merge_spans_bounded(
    mut spans: Vec<ByteSpan>,
    index: &LineIndex,
    max_merged_lines: usize,
) -> Vec<ByteSpan> {
    if spans.is_empty() {
        return spans;
    }
    spans.sort_by_key(|s| (s.start, s.end));
    let mut out: Vec<ByteSpan> = Vec::with_capacity(spans.len());
    for sp in spans {
        if let Some(last) = out.last_mut() {
            if sp.start < last.end {
                // Strictly overlapping: always merge to avoid duplicating lines.
                last.end = last.end.max(sp.end);
                continue;
            }
            let gap_lines = index
                .line_at_byte(sp.start)
                .saturating_sub(index.line_at_byte(last.end.saturating_sub(1).max(last.start)));
            if gap_lines <= 3 {
                let start_l = index.line_at_byte(last.start);
                let end_l = index.line_at_byte(sp.end.saturating_sub(1).max(last.start));
                if end_l.saturating_sub(start_l) < max_merged_lines {
                    last.end = sp.end;
                    continue;
                }
            }
        }
        out.push(sp);
    }
    out
}

fn build_non_blank_prefix(lines: &[&str]) -> Vec<usize> {
    let mut prefix = Vec::with_capacity(lines.len() + 1);
    prefix.push(0);
    for line in lines {
        let prev = *prefix.last().unwrap();
        prefix.push(prev + usize::from(!line.trim().is_empty()));
    }
    prefix
}

fn blank_between(prefix: &[usize], first: usize, last: usize) -> bool {
    if last < first {
        return true;
    }
    let hi = last.min(prefix.len() - 1);
    let lo = first.saturating_sub(1).min(prefix.len() - 1);
    prefix[hi] == prefix[lo]
}

fn absorb_comments(win: &mut LineRange, comments: &[LineRange], non_blank_prefix: &[usize]) {
    let mut changed = true;
    while changed {
        changed = false;
        for c in comments {
            let touches = win.overlaps(c)
                || (c.end_line < win.start_line
                    && blank_between(non_blank_prefix, c.end_line + 1, win.start_line - 1))
                || (c.start_line > win.end_line
                    && blank_between(non_blank_prefix, win.end_line + 1, c.start_line - 1));
            if touches {
                let s = win.start_line.min(c.start_line);
                let e = win.end_line.max(c.end_line);
                if s != win.start_line || e != win.end_line {
                    win.start_line = s;
                    win.end_line = e;
                    changed = true;
                }
            }
        }
    }
}
