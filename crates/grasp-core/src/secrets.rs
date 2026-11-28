use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const KNOWN_PREFIXES: &[&str] = &[
    "github_pat_",
    "sk-live-",
    "sk_test_",
    "sk_live_",
    "rk_live_",
    "sk-ant-",
    "dop_v1_",
    "sq0csp-",
    "sq0atp-",
    "glpat-",
    "whsec_",
    "pypi-",
    "ya29.",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "tvly-",
    "npm_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "AKIA",
    "ASIA",
    "AIza",
    "dsk-",
    "hf_",
    "SG.",
    "sk-",
];

const MIN_SECRET_LENGTH: usize = 16;
const MIN_SECRET_ENTROPY: f64 = 3.5;

struct Patterns {
    private_key: Regex,
    slack_webhook: Regex,
    key_name: Regex,
    assignment: Regex,
    placeholder: Regex,
    uuid: Regex,
    reference: Regex,
    long_token_run: Regex,
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        private_key: Regex::new(r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----").unwrap(),
        slack_webhook: Regex::new(r"hooks\.slack\.com/services/[A-Za-z0-9_\-/]{24,}").unwrap(),
        key_name: Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:api[_-]?key|client[_-]?secret|passwd|password|private[_-]?key|secret|auth[_-]?token|access[_-]?token|api[_-]?token|bearer[_-]?token)(?:[^a-z]|$)",
        )
        .unwrap(),
        assignment: Regex::new(
            r#"^\s*(?:(?:const|let|var|export|default|public|private|protected|static|readonly|final)\s+)*["']?([^"'=\s:]+)["']?\s*[:=]\s*"#,
        )
        .unwrap(),
        placeholder: Regex::new(
            r"(?i)^(?:your|example|test|fake|dummy|sample|changeme|placeholder|redacted|masked|todo|fixme|none|null|undefined|nil|tbd)[\w-]*$|^x+$|^<.*>$|^\*+$|^\$\{[^}]*\}$|^\{\{[^}]*\}\}$",
        )
        .unwrap(),
        uuid: Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").unwrap(),
        reference: Regex::new(
            r"^[A-Za-z_$][\w$]*(?:(?:\?\.|\.)[A-Za-z_$][\w$]*)+$|^[A-Z][A-Z0-9_]{3,}$",
        )
        .unwrap(),
        long_token_run: Regex::new(r"[A-Za-z0-9_\-+=/]{32,}").unwrap(),
    })
}

pub fn contains_private_key(source: &str) -> bool {
    patterns().private_key.is_match(source)
}

pub fn contains_likely_secret(source: &str) -> bool {
    let pats = patterns();
    for line in logical_lines(source) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if has_known_prefix_token(trimmed) || pats.slack_webhook.is_match(trimmed) {
            return true;
        }
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        for (key, raw_value) in extract_assignments(trimmed) {
            if !pats.key_name.is_match(&key) {
                continue;
            }
            let raw_trim = raw_value.trim();
            let quoted = raw_trim.starts_with('"')
                || raw_trim.starts_with('\'')
                || raw_trim.starts_with('`');
            if !quoted && looks_like_code_expression(raw_trim) {
                continue;
            }
            if quoted && has_unclosed_quote(raw_trim) {
                // Multi-line template literals with `${...}` interpolations are code, not static secrets.
                if raw_trim.starts_with('`') && raw_trim.contains("${") {
                    continue;
                }
                return true;
            }
            let cleaned = clean_value(raw_trim);
            if looks_like_secret_value(&cleaned) {
                return true;
            }
        }
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_tail_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_placeholder_tail(tail: &str) -> bool {
    let lower = tail.to_ascii_lowercase();
    if lower.contains("xxx")
        || lower.contains("example")
        || lower.contains("placeholder")
        || lower.contains("redacted")
        || lower.contains("masked")
    {
        return true;
    }
    let uniq: HashSet<char> = lower.chars().collect();
    uniq.len() <= 1
}

fn has_known_prefix_token(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut placeholder_positions = HashSet::new();
    for &prefix in KNOWN_PREFIXES {
        let mut search_from = 0;
        while let Some(rel) = line[search_from..].find(prefix) {
            let idx = search_from + rel;
            search_from = idx + 1;
            if idx > 0 && is_ident_byte(bytes[idx - 1]) {
                continue;
            }
            let tail_start = idx + prefix.len();
            let mut tail_end = tail_start;
            while tail_end < bytes.len() && is_token_tail_byte(bytes[tail_end]) {
                tail_end += 1;
            }
            if tail_end - tail_start < 16 {
                continue;
            }
            let full = &line[idx..tail_end];
            if full.to_ascii_lowercase().starts_with("npm_package_") {
                continue;
            }
            if placeholder_positions.contains(&idx) {
                continue;
            }
            let tail = &line[tail_start..tail_end];
            if !is_placeholder_tail(tail) {
                return true;
            }
            placeholder_positions.insert(idx);
        }
    }
    false
}

fn shannon_entropy(value: &str) -> f64 {
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut len = 0usize;
    for ch in value.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        len += 1;
    }
    if len == 0 {
        return 0.0;
    }
    let n = len as f64;
    counts.values().fold(0.0, |acc, &c| {
        let p = c as f64 / n;
        acc - p * p.log2()
    })
}

/// Unquoted code expressions (function calls, type annotations, comparisons, property chains,
/// array/object literals, keywords) are source code rather than hardcoded literal credentials.
fn looks_like_code_expression(raw: &str) -> bool {
    let val = raw
        .trim()
        .trim_end_matches(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .trim();
    if val.is_empty() {
        return true;
    }
    if val.contains('(')
        || val.contains(')')
        || val.contains('[')
        || val.contains(']')
        || val.contains('{')
        || val.contains("=>")
        || val.contains("==")
        || val.contains("!=")
        || val.contains("&&")
        || val.contains("||")
        || val.contains('?')
        || val.contains(' ')
        || val.contains('\t')
        || val.contains('\n')
    {
        return true;
    }
    // Single-word camelCase / snake_case code identifier or TypeScript type annotation (`string`, `secretString`).
    if val
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'$')
    {
        return true;
    }
    false
}

fn looks_like_secret_value(value: &str) -> bool {
    let pats = patterns();
    if value.len() < MIN_SECRET_LENGTH || pats.placeholder.is_match(value) {
        return false;
    }
    if pats.reference.is_match(value) || pats.uuid.is_match(value) {
        return false;
    }
    if has_known_prefix_token(value) {
        return true;
    }
    // Standard RFC protocol URNs (e.g. `urn:ietf:params:oauth:token-type:access_token`),
    // public URLs without embedded credentials (`user:pass@`), and prose strings with spaces
    // are source constants, not hardcoded credentials.
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("urn:") {
        return false;
    }
    if (lower.starts_with("http://") || lower.starts_with("https://"))
        && !value.contains('@')
        && !lower.contains("key=")
        && !lower.contains("token=")
        && !lower.contains("secret=")
    {
        return false;
    }
    // Multi-word English error/log sentences containing spaces are not opaque tokens.
    if value.split_whitespace().count() >= 3 {
        return false;
    }
    // Pure lowercase words joined only by `:`, `-`, `_`, `/`, `.` with zero digits (e.g.
    // protocol identifiers, MIME types, scope strings) are structured identifiers, not secrets.
    let has_digit = value.bytes().any(|b| b.is_ascii_digit());
    let has_upper = value.bytes().any(|b| b.is_ascii_uppercase());
    if !has_digit
        && !has_upper
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || matches!(b, b':' | b'-' | b'_' | b'/' | b'.')
        })
    {
        return false;
    }
    if pats.long_token_run.is_match(value) {
        return true;
    }
    shannon_entropy(value) >= MIN_SECRET_ENTROPY
}

fn clean_value(raw: &str) -> String {
    let mut val = raw
        .trim()
        .trim_end_matches(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .trim();
    if val.ends_with('}') && !val.starts_with("${") && !val.starts_with("{{") {
        val = val[..val.len() - 1].trim();
    }
    let bytes = val.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'"' | b'\'' | b'`') {
        let quote = bytes[0];
        let mut i = 1;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == quote {
                return val[1..i].trim().to_string();
            }
            i += 1;
        }
    }
    val.to_string()
}

fn has_unclosed_quote(raw: &str) -> bool {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() || !matches!(bytes[0], b'"' | b'\'' | b'`') {
        return false;
    }
    let quote = bytes[0];
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return false;
        }
        i += 1;
    }
    true
}

fn extract_assignments(line: &str) -> Vec<(String, String)> {
    let pats = patterns();
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut quote: Option<char> = None;
    let mut idx = 0;
    while idx < chars.len() {
        let (byte_pos, ch) = chars[idx];
        if let Some(q) = quote {
            if ch == '\\' {
                idx += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            idx += 1;
            continue;
        }
        if matches!(ch, '"' | '\'' | '`') {
            quote = Some(ch);
            idx += 1;
            continue;
        }
        if idx == 0 || matches!(ch, '{' | ',' | ';') {
            let slice_start = if idx == 0 {
                0
            } else {
                byte_pos + ch.len_utf8()
            };
            let candidate = &line[slice_start..];
            if let Some(caps) = pats.assignment.captures(candidate) {
                let key = caps[1].to_string();
                let val_start = caps.get(0).unwrap().end();
                out.push((key, candidate[val_start..].to_string()));
            }
        }
        idx += 1;
    }
    out
}

fn logical_lines(source: &str) -> Vec<String> {
    // Scan line-by-line so an unmatched apostrophe (`don't`, Rust `'a`) never swallows
    // subsequent lines, and preserve `#` inside values/assignments so secrets containing
    // `#` or appearing after `#` are never skipped.
    let mut out = Vec::new();
    for physical in source.split('\n') {
        let line = physical.trim_end_matches('\r');
        if !line.trim().is_empty() {
            out.push(line.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_real_looking_secrets_and_allows_placeholders_and_uuids() {
        // Construct synthetic token strings dynamically so this test file does not self-trigger
        // grasp's own secret scanner when indexing this repository.
        let gh_tok = format!("{}{}", "ghp_", "1234567890abcdef1234567890abcdef");
        assert!(contains_likely_secret(&format!(
            "const apiKey = \"{gh_tok}\";"
        )));
        let pw1 = format!("{}{}", "SuperSecret", "123!@#99");
        assert!(contains_likely_secret(&format!("password = \"{pw1}\"")));
        assert!(!contains_likely_secret(
            "const apiKey = process.env.API_KEY;"
        ));
        assert!(!contains_likely_secret(
            "const clientSecret = \"123e4567-e89b-12d3-a456-426614174000\";"
        ));
        assert!(!contains_likely_secret(
            "const api_key = \"your-api-key-here\";"
        ));
        assert!(!contains_likely_secret(
            "const name = \"npm_package_version_abcdef123456\";"
        ));
        // Real TypeScript / Zod / credential-forwarding code expressions must not be false-flagged.
        assert!(!contains_likely_secret(
            r#"
const password = z.string().safeParse(form.get("password"));
const cfg = {
  CLOUDFLARE_API_TOKEN: z.string().min(1),
  SESSION_SECRET: secretString,
  apiToken: credentials.CLOUDFLARE_API_TOKEN,
  hashed: policy.password === undefined ? undefined : await hashPassword(policy.password),
};
export const PASSWORD_KEY_PREFIX = "FEAT_PASSWORD_";
export const ENV_NAME = "CLOUDFLARE_API_TOKEN";
"#
        ));
        // Unquoted .env secret must still be caught.
        let env_secret = format!("{}{}", "API_KEY=", "Sup3rR4nd0mS3cr3tValu3XyZ99");
        assert!(contains_likely_secret(&env_secret));
        // Unmatched apostrophe (`don't` / Rust lifetime `'a`) must not swallow following lines.
        let key_after_quote = format!(
            "// don't forget lifetime 'a\nconst api_key = \"{}{}\";\n",
            "aK9mPq2xR7vN", "4wL8zB3cF6jH1"
        );
        assert!(contains_likely_secret(&key_after_quote));
        // Secret containing `#` or appearing after `#` must still be caught.
        let pw_hash = format!("password = \"{}{}\"\n", "Ab3#Cd5$Ef7&", "Gh9!Jk2@Lm4");
        assert!(contains_likely_secret(&pw_hash));
        let comment_tok = format!("# leaked token {}{}\n", "ghp_", "1234567890abcdef1234567890abcdef1234");
        assert!(contains_likely_secret(&comment_tok));
        // Standard RFC protocol URNs, non-credential public URLs, and English error strings must NOT false-trigger.
        assert!(!contains_likely_secret(
            "const TOKEN_TYPE_ACCESS_TOKEN = \"urn:ietf:params:oauth:token-type:access_token\";"
        ));
        assert!(!contains_likely_secret(
            "const access_token = \"Missing required bearer token in authorization header\";"
        ));
        assert!(!contains_likely_secret(
            "const auth_token = \"https://idp.example.gov/api/openid_connect/token\";"
        ));
    }
}
