//! Heading-aware document chunker and document exploration engine (`grasp "<question>" <dir> --only docs`).
//!
//! Splits Markdown/MDX, reStructuredText, AsciiDoc, HTML, and plain text at structural headings
//! rather than fixed line windows, harvests candidate passages via BM25, and scores them through
//! the shared decision-model reranker using document-specific prompts (never the code rubric).

use crate::calibrate::CalibrationDomain;
use crate::client::Evaluator;
use crate::fs::{RepoFilesystem, SnapshotOutcome};
use crate::rerank::{
    bm25_rank_candidates, rerank_passages, RerankCandidate, RerankOptions, RerankPromptStyle,
};
use crate::types::{
    EvidenceOrigin, EvidenceRange, Excerpt, FileEvidence, ReadingLead, RepositoryContext,
    RetrievalResult, RetrievalStatus,
};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

pub const DEFAULT_DOC_CHUNK_BYTES: usize = 2_200;
const MAX_DOC_FILE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_DOC_CANDIDATES: usize = 60;
const FAST_DOC_CANDIDATES: usize = 24;
const MAX_DOC_RETURNED_FILES: usize = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocChunk {
    pub path: String,
    pub heading: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

/// Returns true if a relative path has a supported document extension (`md`, `mdx`, `markdown`,
/// `rst`, `txt`, `adoc`, `asciidoc`, `html`, `htm`).
pub fn is_explorable_doc_path(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("md" | "mdx" | "markdown" | "rst" | "txt" | "adoc" | "asciidoc" | "html" | "htm")
    )
}

/// Split a document at structural headings while preserving exact 1-based line numbers.
pub fn chunk_document(path: &str, text: &str, max_chunk_bytes: usize) -> Vec<DocChunk> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let max_bytes = max_chunk_bytes.max(400);

    let sections = match ext.as_str() {
        "md" | "mdx" | "markdown" => split_markdown_sections(path, text),
        "rst" => split_rst_sections(path, text),
        "adoc" | "asciidoc" => split_asciidoc_sections(path, text),
        "html" | "htm" => split_html_sections(path, text),
        _ => split_plaintext_sections(path, text, max_bytes),
    };

    let mut out = Vec::new();
    for sec in sections {
        if sec.text.trim().is_empty() {
            continue;
        }
        if sec.text.len() <= max_bytes {
            out.push(sec);
        } else {
            out.extend(split_oversized_section(sec, max_bytes));
        }
    }
    out
}

fn push_heading_stack(stack: &mut Vec<(usize, String)>, level: usize, title: String) {
    while stack.last().is_some_and(|(lvl, _)| *lvl >= level) {
        stack.pop();
    }
    stack.push((level, title));
}

fn format_heading_breadcrumb(stack: &[(usize, String)], fallback: &str) -> String {
    if stack.is_empty() {
        fallback.to_string()
    } else {
        stack
            .iter()
            .map(|(_, t)| t.as_str())
            .collect::<Vec<_>>()
            .join(" > ")
    }
}

fn split_markdown_sections(path: &str, text: &str) -> Vec<DocChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut sections = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut cur_start = 1usize;
    let mut cur_heading = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();
    let mut in_fence = false;
    let mut fence_marker = "";

    let mut i = 0usize;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let marker = if trimmed.starts_with("```") { "```" } else { "~~~" };
            if !in_fence {
                in_fence = true;
                fence_marker = marker;
            } else if marker == fence_marker {
                in_fence = false;
            }
            i += 1;
            continue;
        }
        if !in_fence {
            // ATX heading: `# Title`, `## Sub`
            let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
            if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
                let title = trimmed[hashes..].trim().trim_end_matches('#').trim();
                if !title.is_empty() {
                    if i + 1 > cur_start {
                        let body = lines[cur_start - 1..i].join("\n");
                        if !body.trim().is_empty() {
                            sections.push(DocChunk {
                                path: path.to_string(),
                                heading: cur_heading.clone(),
                                start_line: cur_start,
                                end_line: i,
                                text: body,
                            });
                        }
                    }
                    push_heading_stack(&mut stack, hashes, title.to_string());
                    cur_heading = format_heading_breadcrumb(&stack, path);
                    cur_start = i + 1;
                    i += 1;
                    continue;
                }
            }
            // Setext heading: `Title\n===` or `Title\n---`
            if i + 1 < lines.len() {
                let next_t = lines[i + 1].trim();
                let is_h1 = next_t.len() >= 3 && next_t.bytes().all(|b| b == b'=');
                let is_h2 = next_t.len() >= 3 && next_t.bytes().all(|b| b == b'-');
                let title = lines[i].trim();
                if (is_h1 || is_h2)
                    && !title.is_empty()
                    && !title.starts_with('-')
                    && !title.starts_with('*')
                {
                    if i + 1 > cur_start {
                        let body = lines[cur_start - 1..i].join("\n");
                        if !body.trim().is_empty() {
                            sections.push(DocChunk {
                                path: path.to_string(),
                                heading: cur_heading.clone(),
                                start_line: cur_start,
                                end_line: i,
                                text: body,
                            });
                        }
                    }
                    push_heading_stack(&mut stack, if is_h1 { 1 } else { 2 }, title.to_string());
                    cur_heading = format_heading_breadcrumb(&stack, path);
                    cur_start = i + 1;
                    i += 2;
                    continue;
                }
            }
        }
        i += 1;
    }

    if cur_start <= lines.len() {
        let body = lines[cur_start - 1..].join("\n");
        if !body.trim().is_empty() {
            sections.push(DocChunk {
                path: path.to_string(),
                heading: cur_heading,
                start_line: cur_start,
                end_line: lines.len(),
                text: body,
            });
        }
    }
    sections
}

fn is_rst_adornment(line: &str) -> Option<u8> {
    let t = line.trim();
    if t.len() < 3 {
        return None;
    }
    let first = t.as_bytes()[0];
    if matches!(first, b'=' | b'-' | b'~' | b'^' | b'+' | b'*' | b'#')
        && t.bytes().all(|b| b == first)
    {
        Some(first)
    } else {
        None
    }
}

fn split_rst_sections(path: &str, text: &str) -> Vec<DocChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut sections = Vec::new();
    let mut seen_chars: Vec<u8> = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut cur_start = 1usize;
    let mut cur_heading = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();

    let mut i = 0usize;
    while i + 1 < lines.len() {
        let title = lines[i].trim();
        if !title.is_empty()
            && is_rst_adornment(title).is_none()
            && let Some(ch) = is_rst_adornment(lines[i + 1])
            && lines[i + 1].trim().len() >= title.len().min(3)
        {
            let lvl = if let Some(pos) = seen_chars.iter().position(|&c| c == ch) {
                pos + 1
            } else {
                seen_chars.push(ch);
                seen_chars.len()
            };
            let heading_line = if i > 0 && is_rst_adornment(lines[i - 1]) == Some(ch) {
                i // 1-based line of overline
            } else {
                i + 1
            };
            if heading_line > cur_start {
                let body = lines[cur_start - 1..heading_line - 1].join("\n");
                if !body.trim().is_empty() {
                    sections.push(DocChunk {
                        path: path.to_string(),
                        heading: cur_heading.clone(),
                        start_line: cur_start,
                        end_line: heading_line - 1,
                        text: body,
                    });
                }
            }
            push_heading_stack(&mut stack, lvl, title.to_string());
            cur_heading = format_heading_breadcrumb(&stack, path);
            cur_start = heading_line;
            i += 2;
            continue;
        }
        i += 1;
    }

    if cur_start <= lines.len() {
        let body = lines[cur_start - 1..].join("\n");
        if !body.trim().is_empty() {
            sections.push(DocChunk {
                path: path.to_string(),
                heading: cur_heading,
                start_line: cur_start,
                end_line: lines.len(),
                text: body,
            });
        }
    }
    sections
}

fn split_asciidoc_sections(path: &str, text: &str) -> Vec<DocChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut sections = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut cur_start = 1usize;
    let mut cur_heading = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();
    let mut in_listing = false;

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed == "----" || trimmed == "...." {
            in_listing = !in_listing;
            continue;
        }
        if !in_listing {
            let eqs = trimmed.bytes().take_while(|&b| b == b'=').count();
            if (1..=6).contains(&eqs) && trimmed.as_bytes().get(eqs) == Some(&b' ') {
                let title = trimmed[eqs..].trim();
                if !title.is_empty() {
                    if i + 1 > cur_start {
                        let body = lines[cur_start - 1..i].join("\n");
                        if !body.trim().is_empty() {
                            sections.push(DocChunk {
                                path: path.to_string(),
                                heading: cur_heading.clone(),
                                start_line: cur_start,
                                end_line: i,
                                text: body,
                            });
                        }
                    }
                    push_heading_stack(&mut stack, eqs, title.to_string());
                    cur_heading = format_heading_breadcrumb(&stack, path);
                    cur_start = i + 1;
                }
            }
        }
    }

    if cur_start <= lines.len() {
        let body = lines[cur_start - 1..].join("\n");
        if !body.trim().is_empty() {
            sections.push(DocChunk {
                path: path.to_string(),
                heading: cur_heading,
                start_line: cur_start,
                end_line: lines.len(),
                text: body,
            });
        }
    }
    sections
}

fn strip_html_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_html_heading(line: &str) -> Option<(usize, String)> {
    let lower = line.to_ascii_lowercase();
    for lvl in 1..=6 {
        let tag = format!("<h{lvl}");
        if let Some(pos) = lower.find(&tag) {
            let after = &lower[pos + tag.len()..];
            if after.starts_with('>') || after.starts_with(' ') || after.starts_with('\t') {
                let cleaned = strip_html_tags(&line[pos..]);
                if !cleaned.is_empty() {
                    return Some((lvl, cleaned));
                }
            }
        }
    }
    None
}

fn split_html_sections(path: &str, text: &str) -> Vec<DocChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut sections = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut cur_start = 1usize;
    let mut cur_heading = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();

    for (i, line) in lines.iter().enumerate() {
        if let Some((lvl, title)) = extract_html_heading(line) {
            if i + 1 > cur_start {
                let body = lines[cur_start - 1..i].join("\n");
                if !strip_html_tags(&body).is_empty() {
                    sections.push(DocChunk {
                        path: path.to_string(),
                        heading: cur_heading.clone(),
                        start_line: cur_start,
                        end_line: i,
                        text: body,
                    });
                }
            }
            push_heading_stack(&mut stack, lvl, title);
            cur_heading = format_heading_breadcrumb(&stack, path);
            cur_start = i + 1;
        }
    }

    if cur_start <= lines.len() {
        let body = lines[cur_start - 1..].join("\n");
        if !strip_html_tags(&body).is_empty() {
            sections.push(DocChunk {
                path: path.to_string(),
                heading: cur_heading,
                start_line: cur_start,
                end_line: lines.len(),
                text: body,
            });
        }
    }
    sections
}

fn split_plaintext_sections(path: &str, text: &str, max_bytes: usize) -> Vec<DocChunk> {
    let lines: Vec<&str> = text.split('\n').collect();
    let default_title = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string();
    let mut chunks = Vec::new();
    let mut cur_start = 1usize;
    let mut cur_len = 0usize;

    for (i, line) in lines.iter().enumerate() {
        let is_blank = line.trim().is_empty();
        if is_blank && cur_len >= (max_bytes * 2 / 3).max(300) {
            let body = lines[cur_start - 1..i].join("\n");
            if !body.trim().is_empty() {
                chunks.push(DocChunk {
                    path: path.to_string(),
                    heading: default_title.clone(),
                    start_line: cur_start,
                    end_line: i,
                    text: body,
                });
            }
            cur_start = i + 2;
            cur_len = 0;
        } else {
            cur_len += line.len() + 1;
        }
    }

    if cur_start <= lines.len() {
        let body = lines[cur_start - 1..].join("\n");
        if !body.trim().is_empty() {
            chunks.push(DocChunk {
                path: path.to_string(),
                heading: default_title,
                start_line: cur_start,
                end_line: lines.len(),
                text: body,
            });
        }
    }
    chunks
}

fn split_oversized_section(sec: DocChunk, max_bytes: usize) -> Vec<DocChunk> {
    let lines: Vec<&str> = sec.text.split('\n').collect();
    let mut parts = Vec::new();
    let mut start_idx = 0usize;
    let mut acc_bytes = 0usize;
    let mut part_num = 1usize;

    for (i, line) in lines.iter().enumerate() {
        let line_bytes = line.len() + 1;
        let is_para_break = line.trim().is_empty() && acc_bytes >= max_bytes / 2;
        let hard_overflow = acc_bytes + line_bytes > max_bytes && i > start_idx;
        if is_para_break || hard_overflow {
            let body = lines[start_idx..i].join("\n");
            if !body.trim().is_empty() {
                let heading = if part_num == 1 {
                    sec.heading.clone()
                } else {
                    format!("{} (part {part_num})", sec.heading)
                };
                parts.push(DocChunk {
                    path: sec.path.clone(),
                    heading,
                    start_line: sec.start_line + start_idx,
                    end_line: sec.start_line + i.saturating_sub(1),
                    text: body,
                });
                part_num += 1;
            }
            start_idx = if line.trim().is_empty() { i + 1 } else { i };
            acc_bytes = if line.trim().is_empty() { 0 } else { line_bytes };
        } else {
            acc_bytes += line_bytes;
        }
    }

    if start_idx < lines.len() {
        let body = lines[start_idx..].join("\n");
        if !body.trim().is_empty() {
            let heading = if part_num == 1 {
                sec.heading
            } else {
                format!("{} (part {part_num})", sec.heading)
            };
            parts.push(DocChunk {
                path: sec.path,
                heading,
                start_line: sec.start_line + start_idx,
                end_line: sec.start_line + lines.len().saturating_sub(1),
                text: body,
            });
        }
    }
    parts
}

/// Explore a directory of documentation files (`--only docs`):
/// 1. Walk all eligible doc files (`md`, `mdx`, `rst`, `txt`, `adoc`, `html`) and split at headings.
/// 2. Rank heading-chunked passages locally with BM25 for complete lexical candidate recall.
/// 3. Score top candidate passages via the decision model with document-specific prompts (never
///    the code rubric), or return unjudged BM25 candidates under `local_only`.
pub async fn retrieve_documents(
    repo: &RepoFilesystem,
    query: &str,
    evaluator: Option<Arc<Evaluator>>,
    fast: bool,
    local_only: bool,
    max_files: usize,
) -> Result<RetrievalResult, String> {
    let started = Instant::now();
    let inv = repo.inventory(true, |_| {});
    let doc_paths: Vec<String> = inv
        .paths
        .unwrap_or_default()
        .into_iter()
        .filter(|p| is_explorable_doc_path(p))
        .collect();

    // Chunk all eligible documents in parallel and keep snapshot hashes.
    let per_file_chunks: Vec<(String, String, Vec<DocChunk>)> = doc_paths
        .par_iter()
        .filter_map(|rel| {
            let SnapshotOutcome::Ok(snap) = repo.read_snapshot(rel, true) else {
                return None;
            };
            if snap.source.len() > MAX_DOC_FILE_BYTES {
                return None;
            }
            let chunks = chunk_document(&snap.path, &snap.source, DEFAULT_DOC_CHUNK_BYTES);
            (!chunks.is_empty()).then_some((snap.path, snap.content_hash, chunks))
        })
        .collect();

    let mut hash_by_path: HashMap<String, String> = HashMap::new();
    let mut all_chunks: Vec<DocChunk> = Vec::new();
    for (p, h, chunks) in per_file_chunks {
        hash_by_path.insert(p, h);
        all_chunks.extend(chunks);
    }

    let lexical_match_files = hash_by_path.len();
    let all_candidates: Vec<RerankCandidate> = all_chunks
        .iter()
        .enumerate()
        .map(|(idx, ch)| RerankCandidate {
            id: format!("{}@{}-{}", ch.path, ch.start_line, ch.end_line),
            title: Some(format!("{} — {}", ch.path, ch.heading)),
            text: ch.text.clone(),
            meta: Some(serde_json::json!({ "chunk_idx": idx })),
        })
        .collect();

    let bm25_order = bm25_rank_candidates(query, &all_candidates);
    let cand_budget = if fast {
        FAST_DOC_CANDIDATES
    } else {
        DEFAULT_DOC_CANDIDATES
    };
    let top_bm25_indices: Vec<usize> = bm25_order
        .into_iter()
        .filter(|&(_, s)| s > 0.0)
        .take(cand_budget)
        .map(|(i, _)| i)
        .collect();

    let shortlist_candidates: Vec<RerankCandidate> = top_bm25_indices
        .iter()
        .map(|&i| all_candidates[i].clone())
        .collect();

    let rerank_opts = RerankOptions {
        domain: CalibrationDomain::Docs,
        top_k: 0,
        max_passage_chars: 1_800,
        max_batch_items: 10,
        prompt_style: RerankPromptStyle::Noul,
        local_only,
    };

    let rerank_res =
        rerank_passages(query, &shortlist_candidates, evaluator, &rerank_opts).await?;

    // Group scored heading chunks by file while preserving rank order and verbatim excerpts.
    type GroupedDocEntry<'a> = (&'a DocChunk, Option<f64>, Option<f64>, EvidenceOrigin);
    let mut file_order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, Vec<GroupedDocEntry<'_>>> = HashMap::new();
    let mut calibrated_discover_scores: Vec<(String, f64)> = Vec::new();
    let mut seen_discover: HashMap<String, f64> = HashMap::new();

    for item in &rerank_res.items {
        let orig_chunk_idx = top_bm25_indices[item.original_index];
        let ch = &all_chunks[orig_chunk_idx];
        if let Some(sc) = item.score {
            let entry = seen_discover.entry(ch.path.clone()).or_insert(sc);
            if sc > *entry {
                *entry = sc;
            }
        }
        // When model judged passages, admit passages with raw_score >= 0.45 (always keeping top 6
        // passages so answers are never empty on tough phrasings).
        if !local_only && item.rank > 6 && item.raw_score.is_some_and(|r| r < 0.45) {
            continue;
        }
        if !grouped.contains_key(&ch.path) {
            file_order.push(ch.path.clone());
        }
        grouped
            .entry(ch.path.clone())
            .or_default()
            .push((ch, item.score, item.raw_score, item.origin));
    }

    for (p, s) in seen_discover {
        calibrated_discover_scores.push((p, s));
    }
    calibrated_discover_scores.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let file_limit = if max_files == 0 {
        MAX_DOC_RETURNED_FILES
    } else {
        max_files
    };
    let mut files: Vec<FileEvidence> = Vec::new();
    for path in file_order.into_iter().take(file_limit) {
        let Some(entries) = grouped.remove(&path) else {
            continue;
        };
        let content_hash = hash_by_path.get(&path).cloned().unwrap_or_default();
        let top_score = entries.iter().filter_map(|e| e.1).fold(None, |acc: Option<f64>, s| {
            Some(acc.map_or(s, |a| a.max(s)))
        });
        let top_raw = entries.iter().filter_map(|e| e.2).fold(None, |acc: Option<f64>, s| {
            Some(acc.map_or(s, |a| a.max(s)))
        });
        let origin = entries
            .first()
            .map(|e| e.3)
            .unwrap_or(EvidenceOrigin::LexicalFallback);

        let mut selected = Vec::new();
        let mut excerpts = Vec::new();
        let mut leads = Vec::new();
        for (ch, sc, _raw, _orig) in entries.into_iter().take(3) {
            selected.push(EvidenceRange {
                start_line: ch.start_line,
                end_line: ch.end_line,
                source_byte_start: None,
                source_byte_end: None,
            });
            excerpts.push(Excerpt {
                start_line: ch.start_line,
                end_line: ch.end_line,
                source: ch.text.clone(),
                source_byte_start: None,
                source_byte_end: None,
                partial: false,
            });
            leads.push(ReadingLead {
                name: ch.heading.clone(),
                start_line: ch.start_line,
                end_line: ch.end_line,
                source_byte_start: None,
                source_byte_end: None,
                score: sc.unwrap_or(0.0),
            });
        }
        files.push(FileEvidence {
            path,
            content_hash,
            score: top_score,
            raw_score: top_raw,
            origin,
            priority: None,
            roles: vec!["documentation".into()],
            selected,
            excerpts: excerpts.clone(),
            all_excerpts: excerpts.clone(),
            selected_presentation_excerpts: excerpts,
            source_decisions: Vec::new(),
            leads,
            source_omitted: false,
        });
    }

    let mut counts = rerank_res.counts;
    counts.wall_ms = started.elapsed().as_millis() as u64;
    counts.inspected_files = doc_paths.len();

    let instruction_files = repo
        .resolve_instruction_file_in_dir("")
        .into_iter()
        .collect();

    Ok(RetrievalResult {
        schema_version: 1,
        root: repo.root().display().to_string(),
        query: query.to_string(),
        status: RetrievalStatus::Complete,
        files,
        additional_leads: Vec::new(),
        additional_lead_symbols: BTreeMap::new(),
        omitted_candidates: 0,
        lexical_match_files,
        caller_sweeps: Vec::new(),
        calibrated_discover_scores,
        repository_context: RepositoryContext {
            instruction_files,
            instruction_lookup_incomplete: false,
        },
        issues: Vec::new(),
        warnings: Vec::new(),
        hint: None,
        provider_failure: None,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{build_http_backend, Evaluator};
    use crate::config::{AuthKind, ProfileConfig, ProtocolKind};
    use crate::file_types::FileType;
    use crate::fs::FilesystemPolicy;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use tempfile::tempdir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn markdown_chunker_splits_at_headings_and_ignores_fenced_code_hashes() {
        let md = "\
# Guide

Intro paragraph.

## Authentication

Use bearer tokens.
```bash
# not a heading inside code fence
echo ok
```

### Token Rotation

Rotate keys every 30 days.
";
        let chunks = chunk_document("docs/guide.md", md, 2_000);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading, "Guide");
        assert_eq!(chunks[0].start_line, 1);
        assert_eq!(chunks[1].heading, "Guide > Authentication");
        assert!(chunks[1].text.contains("# not a heading inside code fence"));
        assert_eq!(chunks[2].heading, "Guide > Authentication > Token Rotation");
        assert_eq!(chunks[2].start_line, 13);
    }

    #[test]
    fn rst_asciidoc_and_html_chunkers_preserve_headings_and_line_ranges() {
        let rst = "Overview\n========\n\nTop text.\n\nRetries\n-------\n\nExponential backoff.\n";
        let rc = chunk_document("guide.rst", rst, 2_000);
        assert_eq!(rc.len(), 2);
        assert_eq!(rc[0].heading, "Overview");
        assert_eq!(rc[1].heading, "Overview > Retries");
        assert_eq!(rc[1].start_line, 6);

        let adoc = "= Manual\n\nIntro.\n\n== Caching\n\nCache TTL is 60s.\n";
        let ac = chunk_document("manual.adoc", adoc, 2_000);
        assert_eq!(ac.len(), 2);
        assert_eq!(ac[1].heading, "Manual > Caching");

        let html = "<html><body>\n<h1>API</h1>\n<p>Overview</p>\n<h2>Rate Limits</h2>\n<p>100 rpm</p>\n</body></html>\n";
        let hc = chunk_document("api.html", html, 2_000);
        assert!(hc.iter().any(|c| c.heading.contains("Rate Limits")));
    }

    #[test]
    fn oversized_section_splits_on_paragraph_boundaries_carrying_parent_heading() {
        let para = "Alpha sentence about distributed consensus and Raft leader election. ".repeat(12);
        let md = format!("# Consensus\n\n{para}\n\n{para}\n\n{para}\n");
        let chunks = chunk_document("raft.md", &md, 900);
        assert!(chunks.len() >= 2);
        assert!(chunks[0].heading.starts_with("Consensus"));
        assert!(chunks[1].heading.contains("Consensus"));
    }

    #[tokio::test]
    async fn retrieve_documents_scores_heading_chunks_with_docs_prompt_and_no_synthetic_scores() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("guide.md"),
            "# Intro\n\nGeneral overview.\n\n## Rate Limits\n\nAPI requests are capped at 60 per minute.\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("changelog.txt"),
            "Version 1.0 released with initial setup.\n",
        )
        .unwrap();

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(|req: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                let mut answers = serde_json::Map::new();
                if let Some(qs) = body.get("questions").and_then(|v| v.as_object()) {
                    for (k, v) in qs {
                        let instr = v
                            .get("instructions")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let p = if instr.contains("Rate Limits") { 0.94 } else { 0.12 };
                        answers.insert(k.clone(), json!({ "type": "noul", "noul": p }));
                    }
                }
                ResponseTemplate::new(200).set_body_json(json!({
                    "answers": answers,
                    "usage": { "input_tokens": 90, "output_tokens": 6 }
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

        let repo = RepoFilesystem::new(
            dir.path(),
            FilesystemPolicy {
                only: vec![FileType::Docs],
                ..Default::default()
            },
            cancelled,
        )
        .unwrap();

        let res = retrieve_documents(&repo, "What are the API rate limits?", Some(evaluator), false, false, 0)
            .await
            .unwrap();
        assert!(!res.files.is_empty());
        assert_eq!(res.files[0].path, "guide.md");
        assert_eq!(res.files[0].origin, EvidenceOrigin::Model);
        assert!(res.files[0].score.is_some());
        assert!(res.files[0].excerpts[0].source.contains("60 per minute"));
        assert_eq!(res.files[0].leads[0].name, "Intro > Rate Limits");

        // Local-only ablation must emit score: None and LexicalFallback origin!
        let local = retrieve_documents(&repo, "What are the API rate limits?", None, false, true, 0)
            .await
            .unwrap();
        assert!(!local.files.is_empty());
        assert!(local.files.iter().all(|f| f.score.is_none() && f.raw_score.is_none()));
        assert!(local
            .files
            .iter()
            .all(|f| f.origin == EvidenceOrigin::LexicalFallback));
    }

    #[test]
    fn setext_markdown_and_plaintext_chunkers_work_cleanly() {
        let md = "Top Title\n=========\n\nIntro.\n\nSub Section\n-----------\n\nDetails.\n";
        let chunks = chunk_document("README.md", md, 2_000);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].heading, "Top Title");
        assert_eq!(chunks[1].heading, "Top Title > Sub Section");

        let para = "Plain paragraph line with technical documentation content. ".repeat(8);
        let txt = format!("{para}\n\n{para}\n\n{para}\n");
        let tchunks = chunk_document("notes.txt", &txt, 600);
        assert!(tchunks.len() >= 2);
        assert!(is_explorable_doc_path("a/b.mdx"));
        assert!(is_explorable_doc_path("a/b.html"));
        assert!(!is_explorable_doc_path("a/b.rs"));
    }
}
