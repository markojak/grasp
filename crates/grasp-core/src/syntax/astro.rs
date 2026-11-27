use super::{ts, RawUnit};
use crate::types::LineRange;

/// Extract frontmatter TypeScript (`--- ... ---`), inline `<script>` blocks, and the template
/// section of `.astro` components so Astro pages/layouts get real declaration-level granularity.
pub fn parse_astro(source: &str) -> Option<(Vec<RawUnit>, Vec<LineRange>)> {
    let lines: Vec<&str> = source.split('\n').collect();
    if lines.is_empty() {
        return Some((Vec::new(), Vec::new()));
    }

    let mut units = Vec::new();
    let mut comments = Vec::new();
    let mut body_start_line = 1usize;

    if lines[0].trim() == "---"
        && let Some(close_idx) = lines[1..].iter().position(|l| l.trim() == "---") {
            let fm_start_line = 2usize; // 1-based line right after opening ---
            let fm_end_idx = close_idx + 1; // 0-based index of closing ---
            let fm_source = lines[1..fm_end_idx].join("\n");
            if let Some((fm_units, fm_comments)) = ts::parse_ts(&fm_source, false) {
                for mut u in fm_units {
                    u.range.start_line += fm_start_line - 1;
                    u.range.end_line += fm_start_line - 1;
                    for h in &mut u.owner_headers {
                        h.start_line += fm_start_line - 1;
                        h.end_line += fm_start_line - 1;
                    }
                    units.push(u);
                }
                for mut c in fm_comments {
                    c.start_line += fm_start_line - 1;
                    c.end_line += fm_start_line - 1;
                    comments.push(c);
                }
            } else if fm_end_idx > 1 {
                units.push(RawUnit {
                    name: "astro.frontmatter".to_string(),
                    range: LineRange::new(1, fm_end_idx + 1),
                    owner_headers: Vec::new(),
                    class_context: false,
                });
            }
            body_start_line = fm_end_idx + 2;
        }

    // Scan remaining template lines for <script>...</script> blocks and keep template ranges.
    let mut cursor_line = body_start_line;
    let total = lines.len();
    let mut i = body_start_line.saturating_sub(1);
    while i < total {
        let lower = lines[i].trim_start().to_ascii_lowercase();
        if lower.starts_with("<script") && !lower.contains("</script>") {
            let script_open_line = i + 1;
            if script_open_line > cursor_line {
                let tpl_range = LineRange::new(cursor_line, script_open_line - 1);
                if has_non_empty(&lines, tpl_range) {
                    units.push(RawUnit {
                        name: "astro.template".to_string(),
                        range: tpl_range,
                        owner_headers: Vec::new(),
                        class_context: false,
                    });
                }
            }
            if let Some(rel_close) = lines[i + 1..]
                .iter()
                .position(|l| l.to_ascii_lowercase().contains("</script>"))
            {
                let script_close_idx = i + 1 + rel_close;
                let script_body = lines[i + 1..script_close_idx].join("\n");
                let offset = i + 2; // 1-based line inside <script>
                if let Some((s_units, s_comments)) = ts::parse_ts(&script_body, false) {
                    for mut u in s_units {
                        u.range.start_line += offset - 1;
                        u.range.end_line += offset - 1;
                        for h in &mut u.owner_headers {
                            h.start_line += offset - 1;
                            h.end_line += offset - 1;
                        }
                        units.push(u);
                    }
                    for mut c in s_comments {
                        c.start_line += offset - 1;
                        c.end_line += offset - 1;
                        comments.push(c);
                    }
                } else {
                    units.push(RawUnit {
                        name: "astro.script".to_string(),
                        range: LineRange::new(script_open_line, script_close_idx + 1),
                        owner_headers: Vec::new(),
                        class_context: false,
                    });
                }
                i = script_close_idx + 1;
                cursor_line = i + 1;
                continue;
            }
        }
        i += 1;
    }

    if cursor_line <= total {
        let tail_range = LineRange::new(cursor_line, total);
        if has_non_empty(&lines, tail_range) {
            units.push(RawUnit {
                name: "astro.template".to_string(),
                range: tail_range,
                owner_headers: Vec::new(),
                class_context: false,
            });
        }
    }

    Some((units, comments))
}

fn has_non_empty(lines: &[&str], range: LineRange) -> bool {
    lines[range.start_line - 1..range.end_line]
        .iter()
        .any(|l| !l.trim().is_empty())
}
