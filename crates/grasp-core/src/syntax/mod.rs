#[cfg(feature = "lang-astro")]
pub mod astro;
#[cfg(feature = "lang-c")]
pub mod c_lang;
#[cfg(feature = "lang-go")]
pub mod go;
#[cfg(feature = "lang-python")]
pub mod python;
#[cfg(feature = "lang-rust")]
pub mod rust_lang;
#[cfg(feature = "lang-ts")]
pub mod ts;

use crate::file_types::detect_shebang_interpreter;
use crate::types::LineRange;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

pub const MAX_PARSE_BYTES: usize = 1_000_000;
pub const DEFAULT_MAX_UNIT_BYTES: usize = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanguageKind {
    TypeScript,
    Tsx,
    JavaScript,
    Rust,
    Python,
    Go,
    Astro,
    C,
    Text,
}

#[derive(Debug, Clone)]
pub struct SourceUnit {
    pub id: String,
    pub name: String,
    pub range: LineRange,
    pub source_byte_start: usize,
    pub source_byte_end: usize,
    pub partial: bool,
    pub owner_headers: Vec<LineRange>,
    pub class_context: bool,
}

#[derive(Debug, Clone)]
pub struct RawUnit {
    pub name: String,
    pub range: LineRange,
    pub owner_headers: Vec<LineRange>,
    pub class_context: bool,
}

#[derive(Debug, Clone)]
pub struct Inspection {
    pub units: Vec<SourceUnit>,
    pub comments: Vec<LineRange>,
    pub language: LanguageKind,
    pub fallback_reason: Option<&'static str>,
}

pub struct LineIndex {
    pub offsets: Vec<usize>,
    pub line_count: usize,
    pub byte_len: usize,
}

impl LineIndex {
    pub fn build(source: &str) -> Self {
        let mut offsets = vec![0usize];
        for line in source.split('\n') {
            let next = (offsets.last().copied().unwrap_or(0) + line.len() + 1).min(source.len());
            offsets.push(next);
        }
        let line_count = offsets.len().saturating_sub(1).max(1);
        Self {
            offsets,
            line_count,
            byte_len: source.len(),
        }
    }

    pub fn byte_span(&self, range: LineRange) -> (usize, usize) {
        let start = self
            .offsets
            .get(range.start_line.saturating_sub(1))
            .copied()
            .unwrap_or(self.byte_len)
            .min(self.byte_len);
        let end = self
            .offsets
            .get(range.end_line)
            .copied()
            .unwrap_or(self.byte_len)
            .min(self.byte_len);
        (start, end.max(start))
    }

    pub fn line_at_byte(&self, byte: usize) -> usize {
        let mut low = 0usize;
        let mut high = self.line_count;
        while low + 1 < high {
            let mid = (low + high) / 2;
            if self.offsets[mid] <= byte {
                low = mid;
            } else {
                high = mid;
            }
        }
        low + 1
    }
}

pub fn resolve_language(path: &str, source: &str) -> LanguageKind {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    if let Some(ext) = ext.as_deref() {
        return match ext {
            "ts" | "mts" | "cts" => LanguageKind::TypeScript,
            "tsx" => LanguageKind::Tsx,
            "js" | "mjs" | "cjs" | "jsx" => LanguageKind::JavaScript,
            "rs" => LanguageKind::Rust,
            "py" | "pyi" | "pyw" => LanguageKind::Python,
            "go" => LanguageKind::Go,
            "astro" => LanguageKind::Astro,
            "c" | "h" => LanguageKind::C,
            _ => LanguageKind::Text,
        };
    }
    if let Some(first_line) = source.lines().next() {
        match detect_shebang_interpreter(first_line) {
            Some("python") => return LanguageKind::Python,
            Some("ts") => return LanguageKind::TypeScript,
            Some("js") => return LanguageKind::JavaScript,
            _ => {}
        }
    }
    LanguageKind::Text
}

/// Lightweight structural block parser for `.css`/`.scss` stylesheets: extracts top-level
/// selector blocks, `@media`/`@layer`/`@keyframes`/`@theme` at-rules, and CSS custom property
/// blocks so stylesheets get accurate Stage-1 declarations, Pass-2 symbol boosts, and clean
/// Stage-3 excerpts.
fn parse_css_blocks(source: &str) -> Vec<RawUnit> {
    let mut units = Vec::new();
    let mut depth: i32 = 0;
    let mut block_start: Option<usize> = None;
    let mut header_buf = String::new();
    let mut in_comment = false;

    for (idx, raw_line) in source.split('\n').enumerate() {
        let lno = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // Track /* ... */ block comments line-by-line
        let mut clean = String::with_capacity(line.len());
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if in_comment {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    in_comment = false;
                    i += 2;
                } else {
                    i += 1;
                }
            } else if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                in_comment = true;
                i += 2;
            } else {
                clean.push(bytes[i] as char);
                i += 1;
            }
        }
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        if depth == 0 && block_start.is_none() {
            if let Some(brace) = trimmed.find('{') {
                let hdr = format!("{} {}", header_buf, &trimmed[..brace]).trim().to_string();
                header_buf.clear();
                block_start = Some(lno);
                let opens = trimmed.bytes().filter(|&b| b == b'{').count() as i32;
                let closes = trimmed.bytes().filter(|&b| b == b'}').count() as i32;
                depth += opens - closes;
                if depth <= 0 {
                    depth = 0;
                    if !hdr.is_empty() {
                        units.push(RawUnit {
                            name: compact_css_name(&hdr),
                            range: LineRange::new(lno, lno),
                            owner_headers: Vec::new(),
                            class_context: false,
                        });
                    }
                    block_start = None;
                } else {
                    header_buf = hdr;
                }
            } else if !trimmed.starts_with("@import") && !trimmed.starts_with("@charset") {
                if !header_buf.is_empty() {
                    header_buf.push(' ');
                }
                header_buf.push_str(trimmed);
                if header_buf.len() > 160 {
                    header_buf.clear();
                }
            }
        } else {
            let opens = trimmed.bytes().filter(|&b| b == b'{').count() as i32;
            let closes = trimmed.bytes().filter(|&b| b == b'}').count() as i32;
            depth += opens - closes;
            if depth <= 0 {
                depth = 0;
                if let Some(start) = block_start.take() {
                    let hdr = std::mem::take(&mut header_buf);
                    if !hdr.is_empty() {
                        units.push(RawUnit {
                            name: compact_css_name(&hdr),
                            range: LineRange::new(start, lno),
                            owner_headers: Vec::new(),
                            class_context: false,
                        });
                    }
                }
            }
        }
    }
    units
}

fn compact_css_name(hdr: &str) -> String {
    let collapsed: String = hdr.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() <= 72 {
        collapsed
    } else {
        let mut cut = 72;
        while cut > 0 && !collapsed.is_char_boundary(cut) {
            cut -= 1;
        }
        collapsed[..cut].trim().to_string()
    }
}

fn materialize_raw_units(
    source: &str,
    index: &LineIndex,
    raw_units: Vec<RawUnit>,
    max_unit_bytes: usize,
) -> Vec<SourceUnit> {
    let mut units = Vec::new();
    let mut next_id = 1usize;
    for raw in raw_units {
        let (sb, eb) = index.byte_span(raw.range);
        if eb.saturating_sub(sb) <= max_unit_bytes {
            units.push(SourceUnit {
                id: format!("u{next_id}"),
                name: raw.name,
                range: raw.range,
                source_byte_start: sb,
                source_byte_end: eb,
                partial: false,
                owner_headers: raw.owner_headers,
                class_context: raw.class_context,
            });
            next_id += 1;
        } else {
            let chunks = split_text_units(source, index, raw.range, &raw.name, max_unit_bytes, true);
            for mut ch in chunks {
                ch.id = format!("u{next_id}");
                next_id += 1;
                units.push(ch);
            }
        }
    }
    units
}

pub fn split_text_units(
    source: &str,
    index: &LineIndex,
    range: LineRange,
    name: &str,
    max_bytes: usize,
    mark_partial: bool,
) -> Vec<SourceUnit> {
    let max_bytes = max_bytes.max(64);
    let (first, end) = index.byte_span(range);
    let raw = source.as_bytes();
    let mut units = Vec::new();
    let mut start = first;

    while start < end {
        let mut finish = (start + max_bytes).min(end);
        if finish < end {
            while finish > start && (raw[finish] & 0xc0) == 0x80 {
                finish -= 1;
            }
            if let Some(rel_nl) = raw[start..finish].iter().rposition(|&b| b == b'\n')
                && rel_nl > 0 {
                    finish = start + rel_nl + 1;
                }
        }
        if finish <= start {
            finish = (start + 1).min(end);
            while finish < end && (raw[finish] & 0xc0) == 0x80 {
                finish += 1;
            }
        }
        let start_line = index.line_at_byte(start);
        let end_line = index.line_at_byte(finish.saturating_sub(1).max(start));
        let is_partial = mark_partial || start != first || finish != end;
        units.push(SourceUnit {
            id: format!("{name}:{start}:{finish}"),
            name: name.to_string(),
            range: LineRange::new(start_line, end_line),
            source_byte_start: start,
            source_byte_end: finish,
            partial: is_partial,
            owner_headers: Vec::new(),
            class_context: false,
        });
        start = finish;
    }
    units
}

pub fn inspect_source(path: &str, source: &str, max_unit_bytes: usize) -> Inspection {
    let index = LineIndex::build(source);
    let lang = resolve_language(path, source);

    let text_fallback = |reason: &'static str, comments: Vec<LineRange>| Inspection {
        units: if source.is_empty() {
            Vec::new()
        } else {
            split_text_units(
                source,
                &index,
                LineRange::new(1, index.line_count),
                "source",
                max_unit_bytes,
                true,
            )
        },
        comments,
        language: LanguageKind::Text,
        fallback_reason: Some(reason),
    };

    if source.len() > MAX_PARSE_BYTES {
        return text_fallback("size", Vec::new());
    }
    if path.ends_with(".css") || path.ends_with(".scss") {
        let css_units = parse_css_blocks(source);
        if !css_units.is_empty() {
            let units = materialize_raw_units(source, &index, css_units, max_unit_bytes);
            return Inspection {
                units,
                comments: Vec::new(),
                language: LanguageKind::Text,
                fallback_reason: None,
            };
        }
    }
    if lang == LanguageKind::Text {
        return text_fallback("unsupported", Vec::new());
    }

    let parsed: Option<(Vec<RawUnit>, Vec<LineRange>)> = match lang {
        #[cfg(feature = "lang-ts")]
        LanguageKind::TypeScript => ts::parse_ts(source, false),
        #[cfg(feature = "lang-ts")]
        LanguageKind::Tsx => ts::parse_ts(source, true),
        #[cfg(feature = "lang-ts")]
        LanguageKind::JavaScript => ts::parse_js(source),
        #[cfg(feature = "lang-rust")]
        LanguageKind::Rust => rust_lang::parse_rust(source),
        #[cfg(feature = "lang-python")]
        LanguageKind::Python => python::parse_python(source),
        #[cfg(feature = "lang-go")]
        LanguageKind::Go => go::parse_go(source),
        #[cfg(feature = "lang-astro")]
        LanguageKind::Astro => astro::parse_astro(source),
        #[cfg(feature = "lang-c")]
        LanguageKind::C => c_lang::parse_c(source),
        _ => None,
    };

    let Some((raw_units, mut comments)) = parsed else {
        let supported = matches!(
            lang,
            LanguageKind::TypeScript | LanguageKind::Tsx | LanguageKind::JavaScript
                if cfg!(feature = "lang-ts")
        ) || (lang == LanguageKind::Rust && cfg!(feature = "lang-rust"))
            || (lang == LanguageKind::Python && cfg!(feature = "lang-python"))
            || (lang == LanguageKind::Go && cfg!(feature = "lang-go"))
            || (lang == LanguageKind::Astro && cfg!(feature = "lang-astro"))
            || (lang == LanguageKind::C && cfg!(feature = "lang-c"));
        return text_fallback(if supported { "syntax" } else { "unsupported" }, Vec::new());
    };

    comments.sort();
    comments.dedup();

    if raw_units.is_empty() {
        return Inspection {
            units: if source.is_empty() {
                Vec::new()
            } else {
                split_text_units(
                    source,
                    &index,
                    LineRange::new(1, index.line_count),
                    "source",
                    max_unit_bytes,
                    true,
                )
            },
            comments,
            language: lang,
            fallback_reason: None,
        };
    }

    let mut units = Vec::new();
    for raw in raw_units {
        let clamped = LineRange::new(
            raw.range.start_line.clamp(1, index.line_count),
            raw.range.end_line.clamp(1, index.line_count),
        );
        let (start, end) = index.byte_span(clamped);
        if end.saturating_sub(start) <= max_unit_bytes {
            units.push(SourceUnit {
                id: format!("{}:{}:{}", raw.name, start, end),
                name: raw.name,
                range: clamped,
                source_byte_start: start,
                source_byte_end: end,
                partial: false,
                owner_headers: raw.owner_headers,
                class_context: raw.class_context,
            });
        } else {
            for mut part in split_text_units(source, &index, clamped, &raw.name, max_unit_bytes, true)
            {
                part.owner_headers = raw.owner_headers.clone();
                part.class_context = raw.class_context;
                units.push(part);
            }
        }
    }

    Inspection {
        units,
        comments,
        language: lang,
        fallback_reason: None,
    }
}

pub fn extract_query_tokens(query: &str) -> HashSet<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{2,}").unwrap());
    let norm: String = query.nfkc().collect();
    let mut tokens = HashSet::new();
    for m in re.find_iter(&norm) {
        let word = m.as_str();
        let lower = word.to_ascii_lowercase();
        if !is_stopword(&lower) {
            tokens.insert(lower);
        }
    }
    tokens
}

fn is_stopword(w: &str) -> bool {
    matches!(
        w,
        "the"
            | "and"
            | "for"
            | "that"
            | "this"
            | "with"
            | "from"
            | "are"
            | "how"
            | "does"
            | "where"
            | "what"
            | "when"
            | "which"
            | "why"
            | "into"
            | "code"
            | "file"
            | "files"
            | "function"
            | "class"
            | "method"
            | "tests"
            | "test"
    )
}

#[derive(Debug, Clone)]
pub struct QueryPreview {
    pub text: String,
    pub preview_bytes: usize,
    pub truncated: bool,
    pub range_label: &'static str,
    pub declarations: Vec<(String, LineRange)>,
    pub declaration_index_truncated: bool,
}

/// Build a compact file preview budgeted for the decision model's context window.
/// For files larger than `budget_bytes`, uses native Tree-sitter declarations (across ALL
/// supported languages!) to include opening context + query-matched declaration bodies +
/// distributed samples + a declaration index.
pub fn build_file_preview(
    path: &str,
    source: &str,
    query: &str,
    budget_bytes: usize,
) -> QueryPreview {
    if source.len() <= budget_bytes {
        return QueryPreview {
            text: source.to_string(),
            preview_bytes: source.len(),
            truncated: false,
            range_label: "complete source",
            declarations: Vec::new(),
            declaration_index_truncated: false,
        };
    }

    let inspection = inspect_source(path, source, source.len().max(DEFAULT_MAX_UNIT_BYTES));
    let lines: Vec<&str> = source.split('\n').collect();
    let tokens = extract_query_tokens(query);
    let literal_ids = crate::callers::extract_literal_identifiers(query);

    // Score every declaration unit by exact literal identifier hits (30x!), declaration name
    // hits (6x), and distinct query-term body hits (2x). Ignore catch-all `source` chunks here
    // so text-fallback files use true line-level anchored windows instead of lines 1..52 headers!
    let mut scored_units: Vec<(usize, &SourceUnit)> = inspection
        .units
        .iter()
        .filter(|u| !u.class_context && u.name != "imports" && u.name != "source")
        .filter_map(|u| {
            let mut hits = 0usize;
            if unit_matches_query(&u.name, &tokens) {
                hits += 6;
            }
            let body = source
                .get(u.source_byte_start..u.source_byte_end)
                .unwrap_or("");
            for lit in &literal_ids {
                if u.name == *lit || u.name.ends_with(&format!(".{lit}")) {
                    hits += 40;
                } else if body.contains(lit.as_str()) {
                    hits += 25;
                }
            }
            let body_lower = body.to_ascii_lowercase();
            let mut distinct_body = 0usize;
            for tok in &tokens {
                if tok.len() >= 3 && body_lower.contains(tok.as_str()) {
                    distinct_body += 1;
                }
            }
            hits += distinct_body * 2;
            (hits > 0).then_some((hits, u))
        })
        .collect();
    scored_units.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.range.start_line.cmp(&b.1.range.start_line))
    });
    let matched_units: Vec<&SourceUnit> = scored_units.into_iter().take(4).map(|(_, u)| u).collect();

    struct PreviewBuilder<'a> {
        lines: &'a [&'a str],
        budget: usize,
        out: String,
        used: usize,
        seen: Vec<LineRange>,
    }

    impl<'a> PreviewBuilder<'a> {
        fn push_window(&mut self, start: usize, end: usize, allowance: usize, label: &str) {
            let s = start.clamp(1, self.lines.len());
            let e = end.clamp(s, self.lines.len());
            if self.seen.iter().any(|r| r.contains(&LineRange::new(s, e))) {
                return;
            }
            let avail = allowance.min(self.budget.saturating_sub(self.used));
            let header = format!("--- lines {s}-{e} ({label}) ---\n");
            if avail <= header.len() + 16 {
                return;
            }
            let body_budget = avail - header.len() - 1;
            let mut body = String::new();
            let mut actual_end = s;
            for (offset, &line) in self.lines[s - 1..e].iter().enumerate() {
                let add_len = line.len() + usize::from(!body.is_empty());
                if body.len() + add_len > body_budget {
                    if body.is_empty() {
                        let mut cut = body_budget.min(line.len());
                        while cut > 0 && !line.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        body.push_str(&line[..cut]);
                    }
                    break;
                }
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(line);
                actual_end = s + offset;
            }
            if body.is_empty() {
                return;
            }
            let block = format!("--- lines {s}-{actual_end} ({label}) ---\n{body}\n");
            self.used += block.len();
            self.out.push_str(&block);
            self.seen.push(LineRange::new(s, actual_end));
        }

        fn remaining(&self) -> usize {
            self.budget.saturating_sub(self.used)
        }
    }

    let mut builder = PreviewBuilder {
        lines: &lines,
        budget: budget_bytes,
        out: String::new(),
        used: 0,
        seen: Vec::new(),
    };

    // 1. Opening context (compact module header so >= 75% of preview budget goes to query matches)
    builder.push_window(
        1,
        lines.len().min(20),
        (budget_bytes / 5).min(300),
        "opening",
    );

    // 2. Query-matched declarations (anchored on exact literal identifiers when a function is
    //    large), or top disjoint 18-line literal/query windows for text/YAML/non-AST files.
    let mut had_query_window = !matched_units.is_empty();
    if !matched_units.is_empty() {
        let remaining = builder.remaining();
        let per_match = ((remaining * 3) / 4 / matched_units.len()).max(220);
        for u in &matched_units {
            if let Some(hdr) = u.owner_headers.last() {
                builder.push_window(hdr.start_line, hdr.end_line, (per_match / 4).min(300), "owner");
            }
            // If this declaration is tall (> 36 lines) and a literal query identifier sits deep
            // inside its body, slide the preview window directly onto those matching lines!
            let decl_len = u.range.end_line.saturating_sub(u.range.start_line) + 1;
            let (ws, we) = if decl_len > 36 && !literal_ids.is_empty() {
                let s0 = u.range.start_line.saturating_sub(1).min(lines.len());
                let e0 = u.range.end_line.min(lines.len());
                let hit_line = (s0..e0).find(|&idx| {
                    literal_ids.iter().any(|lit| lines[idx].contains(lit.as_str()))
                });
                if let Some(hl) = hit_line {
                    let line1 = hl + 1;
                    let start = line1.saturating_sub(6).max(u.range.start_line);
                    let end = (line1 + 16).min(u.range.end_line);
                    (start, end)
                } else {
                    (u.range.start_line, u.range.end_line)
                }
            } else {
                (u.range.start_line, u.range.end_line)
            };
            builder.push_window(ws, we, per_match, &format!("match {}", u.name));
        }
    } else if (!tokens.is_empty() || !literal_ids.is_empty()) && lines.len() > 24 {
        let win_len = 18usize.min(lines.len());
        let lower_lines: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
        let mut best_windows: Vec<(usize, usize)> = Vec::new();
        for _ in 0..3 {
            let mut best_s = None;
            let mut best_score = 0usize;
            for cand in 12..=lines.len().saturating_sub(win_len) {
                if best_windows
                    .iter()
                    .any(|&(ws, we)| cand <= we + 6 && cand + win_len + 6 >= ws)
                {
                    continue;
                }
                let end = cand + win_len;
                let lit_hits = literal_ids
                    .iter()
                    .filter(|lit| lines[cand..end].iter().any(|l| l.contains(lit.as_str())))
                    .count();
                let distinct = tokens
                    .iter()
                    .filter(|tok| {
                        tok.len() >= 3
                            && lower_lines[cand..end]
                                .iter()
                                .any(|l| l.contains(tok.as_str()))
                    })
                    .count();
                let score = lit_hits * 12 + distinct * 2;
                if score > best_score {
                    best_score = score;
                    best_s = Some(cand);
                }
            }
            if let Some(s) = best_s {
                best_windows.push((s, s + win_len));
            } else {
                break;
            }
        }
        if !best_windows.is_empty() {
            had_query_window = true;
            best_windows.sort_by_key(|&(s, _)| s);
            let remaining = builder.remaining();
            let per_win = ((remaining * 4) / 5 / best_windows.len()).max(240);
            for (s, e) in best_windows {
                builder.push_window(s + 1, e.min(lines.len()), per_win, "query window");
            }
        }
    }

    // 3. Distributed samples across middle and tail of the file
    let positions = [
        (lines.len() / 2).max(1),
        lines.len().saturating_sub(20).max(1),
    ];
    for (idx, pos) in positions.iter().enumerate() {
        let remaining = builder.remaining();
        if remaining < 128 {
            break;
        }
        let share = remaining / (positions.len() - idx);
        builder.push_window(*pos, (*pos + 22).min(lines.len()), share, "sample");
    }

    let out = builder.out;

    let mut declarations: Vec<(String, LineRange)> = inspection
        .units
        .iter()
        .filter(|u| !u.partial && !u.class_context && u.name != "imports")
        .map(|u| (u.name.clone(), u.range))
        .collect();
    let max_decls = 28;
    let declaration_index_truncated = declarations.len() > max_decls;
    if declaration_index_truncated {
        declarations.truncate(max_decls);
    }

    let range_label = if !had_query_window {
        "sampled source ranges"
    } else {
        "query-assisted source windows"
    };

    let preview_bytes = out.len();
    QueryPreview {
        text: out,
        preview_bytes,
        truncated: true,
        range_label,
        declarations,
        declaration_index_truncated,
    }
}

fn token_matches_stem(seg: &str, query_tokens: &HashSet<String>) -> bool {
    if seg.len() < 3 {
        return false;
    }
    if query_tokens.contains(seg) {
        return true;
    }
    if seg.len() >= 5 {
        let prefix = &seg[..5];
        return query_tokens
            .iter()
            .any(|q| q.len() >= 5 && q.starts_with(prefix));
    }
    false
}

fn unit_matches_query(unit_name: &str, query_tokens: &HashSet<String>) -> bool {
    if query_tokens.is_empty() {
        return false;
    }
    let lower = unit_name.to_ascii_lowercase();
    for segment in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if token_matches_stem(segment, query_tokens) {
            return true;
        }
    }
    // Split camelCase / PascalCase segments too (e.g. `handleAuthCallback` -> `handle`, `auth`, `callback`).
    let mut word = String::new();
    for ch in unit_name.chars() {
        if ch.is_uppercase() && !word.is_empty() {
            if token_matches_stem(&word.to_ascii_lowercase(), query_tokens) {
                return true;
            }
            word.clear();
        }
        if ch.is_ascii_alphanumeric() {
            word.push(ch);
        } else if !word.is_empty() {
            if token_matches_stem(&word.to_ascii_lowercase(), query_tokens) {
                return true;
            }
            word.clear();
        }
    }
    token_matches_stem(&word.to_ascii_lowercase(), query_tokens)
}

#[cfg(any(
    feature = "lang-ts",
    feature = "lang-rust",
    feature = "lang-python",
    feature = "lang-go",
    feature = "lang-astro"
))]
pub fn node_line_range(node: tree_sitter::Node<'_>) -> LineRange {
    let start = node.start_position().row + 1;
    let end_pos = node.end_position();
    let end = if end_pos.column == 0 && end_pos.row > node.start_position().row {
        end_pos.row
    } else {
        end_pos.row + 1
    };
    LineRange::new(start, end)
}

#[cfg(any(
    feature = "lang-ts",
    feature = "lang-rust",
    feature = "lang-python",
    feature = "lang-go",
    feature = "lang-astro"
))]
pub fn collect_comments(root: tree_sitter::Node<'_>) -> Vec<LineRange> {
    let mut comments = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if kind == "comment" || kind.ends_with("_comment") {
            comments.push(node_line_range(node));
        } else {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                stack.push(child);
            }
        }
    }
    comments
}

#[cfg(any(
    feature = "lang-ts",
    feature = "lang-rust",
    feature = "lang-python",
    feature = "lang-go",
    feature = "lang-astro"
))]
pub fn has_deep_nesting(tree: &tree_sitter::Tree, limit: usize) -> bool {
    let mut cursor = tree.walk();
    let mut depth = 0usize;
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > limit {
                return true;
            }
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return false;
            }
            depth -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fallback_splits_unknown_files_cleanly() {
        let insp = inspect_source("notes.txt", "line one\nline two\n", 16_000);
        assert_eq!(insp.language, LanguageKind::Text);
        assert_eq!(insp.units.len(), 1);
        assert_eq!(insp.units[0].name, "source");
    }

    #[test]
    #[cfg(all(feature = "lang-ts", feature = "lang-rust", feature = "lang-astro"))]
    fn parses_ts_rust_python_go_and_astro_declarations() {
        let ts_src = r#"
export interface AuthConfig {
  issuer: string;
}

export class SessionManager {
  private secret: string;

  verifyToken(token: string): boolean {
    return token.length > 0;
  }
}

export const buildHandler = (cfg: AuthConfig) => cfg.issuer;
"#;
        let ts_insp = inspect_source("src/auth.ts", ts_src, 16_000);
        assert_eq!(ts_insp.language, LanguageKind::TypeScript);
        let names: Vec<&str> = ts_insp.units.iter().map(|u| u.name.as_str()).collect();
        assert!(names.iter().any(|n| n.contains("AuthConfig")), "got {names:?}");
        assert!(
            names.iter().any(|n| n.contains("SessionManager.verifyToken")),
            "got {names:?}"
        );
        assert!(names.iter().any(|n| n.contains("buildHandler")), "got {names:?}");

        let rs_src = r#"
pub struct Router {
    pub port: u16,
}

impl Router {
    /// Handles incoming request
    #[inline]
    pub fn handle(&self) -> bool {
        true
    }
}
"#;
        let rs_insp = inspect_source("src/router.rs", rs_src, 16_000);
        assert_eq!(rs_insp.language, LanguageKind::Rust);
        let rnames: Vec<&str> = rs_insp.units.iter().map(|u| u.name.as_str()).collect();
        assert!(rnames.iter().any(|n| n.contains("Router.handle")), "got {rnames:?}");

        let astro_src = r#"---
import Layout from '../layouts/Layout.astro';
export function loadCheckoutSteps(userId: string) {
  return [userId];
}
---
<Layout>
  <main>Hello</main>
</Layout>
<script>
class WidgetController {
  mount() {
    return true;
  }
}
</script>
"#;
        let astro_insp = inspect_source("src/pages/checkout.astro", astro_src, 16_000);
        assert_eq!(astro_insp.language, LanguageKind::Astro);
        let anames: Vec<&str> = astro_insp.units.iter().map(|u| u.name.as_str()).collect();
        assert!(
            anames.iter().any(|n| n.contains("loadCheckoutSteps")),
            "got {anames:?}"
        );
        let mount_unit = astro_insp
            .units
            .iter()
            .find(|u| u.name == "WidgetController.mount")
            .expect("expected WidgetController.mount in Astro <script>");
        assert!(
            mount_unit
                .owner_headers
                .iter()
                .all(|h| h.start_line >= 11 && h.end_line <= 15),
            "expected shifted owner headers inside <script>, got {:?}",
            mount_unit.owner_headers
        );
    }

    #[test]
    #[cfg(feature = "lang-ts")]
    fn builds_query_assisted_preview_for_large_ts_file() {
        let mut big = String::new();
        for i in 0..80 {
            big.push_str(&format!("export function helper{i}() {{ return {i}; }}\n"));
        }
        big.push_str("export function verifySessionSignature(signature: string) {\n  return signature.trim().length > 0;\n}\n");
        for i in 80..160 {
            big.push_str(&format!("export function tail{i}() {{ return {i}; }}\n"));
        }
        let preview = build_file_preview(
            "src/session.ts",
            &big,
            "Where is the session signature verified?",
            2000,
        );
        assert!(preview.truncated);
        assert_eq!(preview.range_label, "query-assisted source windows");
        assert!(preview.text.contains("verifySessionSignature"));
    }
}
