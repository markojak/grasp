use crate::retrieve::NAVIGATION_BYTE_BUDGET;
use crate::types::{InventoryResult, RetrievalResult, RetrievalStatus};

pub const DEFAULT_MAX_SOURCE_BYTES: usize = 0;
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256_000;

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

    let mut prepared = Vec::with_capacity(result.files.len());
    for file in &result.files {
        let mut omitted = file.source_omitted;
        let mut kept = Vec::new();
        for ex in &file.excerpts {
            let bytes = ex.source.len();
            if bytes > remaining {
                omitted = true;
                continue;
            }
            if remaining != usize::MAX {
                remaining -= bytes;
            }
            kept.push(ex);
        }
        prepared.push((file, kept, omitted));
    }

    let omitted_count = prepared.iter().filter(|(_, _, om)| *om).count();
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!(
        "grasp: {} relevant {}{}.",
        prepared.len(),
        if prepared.len() == 1 { "file" } else { "files" },
        if result.status != RetrievalStatus::Complete {
            "; discovery incomplete"
        } else {
            ""
        }
    ));

    if prepared.is_empty() && result.status == RetrievalStatus::Complete {
        lines.push("No confident match found under this root.".into());
    }
    if result.issues.iter().any(|i| i.kind == "low_confidence_budget") {
        lines.push(format!(
            "No confident match within the navigation budget ({NAVIGATION_BYTE_BUDGET} serialized bytes); narrow the root to continue."
        ));
    }

    lines.push(if no_locations {
        "Roles are estimates. Declaration locations omitted. Ranked semantic top-K sample (not exhaustive) — pair with rg for complete symbol/caller sweeps.".into()
    } else {
        "Symbols use name@start-end. Roles are estimates; locations-only files remain reading leads. Ranked semantic top-K sample (not exhaustive) — pair with rg for complete symbol/caller sweeps."
            .into()
    });

    let inst = if result.repository_context.instruction_files.is_empty() {
        "none found".to_string()
    } else {
        result
            .repository_context
            .instruction_files
            .iter()
            .map(|p| quote(p))
            .collect::<Vec<_>>()
            .join(", ")
    };
    lines.push(format!(
        "AGENTS.md lookup (root and returned-file ancestors): {inst}{}.",
        if result.repository_context.instruction_lookup_incomplete {
            "; lookup incomplete"
        } else {
            ""
        }
    ));

    if result.status == RetrievalStatus::Interrupted {
        lines.push("Interrupted.".into());
    }
    if omitted_count > 0 {
        lines.push(format!("Source omitted: {omitted_count} file(s)."));
    }
    for w in &result.warnings {
        lines.push(format!("Warning: {}: {}", quote(&w.kind), w.count));
    }
    for i in &result.issues {
        lines.push(format!("Issue: {}: {}", quote(&i.kind), i.count));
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
        let state = if !excerpts.is_empty() {
            "source below"
        } else if *omitted {
            "source omitted"
        } else if no_locations {
            "path only"
        } else {
            "locations only"
        };
        lines.push(format!("- {} — {}; {}", quote(&file.path), roles, state));
    }

    if !result.additional_leads.is_empty() || result.omitted_candidates > 0 {
        let extra_note = if result.omitted_candidates > result.additional_leads.len() {
            format!(
                "Additional high-scoring paths ({} more admitted files beyond top {}; use rg for exhaustive symbol/caller sweeps):",
                result.omitted_candidates,
                prepared.len()
            )
        } else {
            "Additional high-scoring paths (not excerpted; use rg for exhaustive symbol/caller sweeps):"
                .to_string()
        };
        lines.push(extra_note);
        for path in &result.additional_leads {
            lines.push(format!("- {} — path lead", quote(path)));
        }
    }

    lines.push(if no_locations {
        "End file list.".into()
    } else {
        "End file list. Declaration locations follow source.".into()
    });

    for (file, excerpts, _) in &prepared {
        for ex in excerpts {
            let annotation = if ex.partial {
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
            let fence = safe_fence(&ex.source);
            lines.push(fence.clone());
            for l in ex.source.split('\n') {
                lines.push(l.to_string());
            }
            lines.push(fence);
        }
    }

    if !no_locations && !prepared.is_empty() {
        lines.push(String::new());
        lines.push("Declaration locations:".into());
        for (file, _, omitted) in &prepared {
            lines.push(format!("- {}", quote(&file.path)));
            let mut sorted_leads = file.leads.clone();
            sorted_leads.sort_by_key(|l| (l.start_line, l.end_line));
            for lead in sorted_leads {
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
                score: 0.9,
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
            omitted_candidates: 3,
            repository_context: RepositoryContext {
                instruction_files: vec![],
                instruction_lookup_incomplete: false,
            },
            issues: vec![],
            warnings: vec![],
            provider_failure: None,
            counts: SearchCounts::default(),
        };

        let full = render_result_text(&res, 0, 100_000, false);
        assert!(full.contains("src/overflow.rs"));
        assert!(full.contains("not exhaustive"));
        assert!(full.contains("3 more admitted files"));

        let out = render_result_text(&res, 0, 700, false);
        assert!(out.len() <= 700);
        assert!(out.ends_with("End context.\n"));
        let fence_count = out.lines().filter(|l| *l == "```").count();
        assert_eq!(fence_count % 2, 0, "unclosed fence in:\n{out}");
    }
}
