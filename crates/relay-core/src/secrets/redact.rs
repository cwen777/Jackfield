use std::sync::LazyLock;

use regex::Regex;

static SK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"sk-[A-Za-z0-9_-]{16,}").expect("valid sk regex"));
static RK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"rk-[A-Za-z0-9]{16,}").expect("valid rk regex"));
static BEARER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"Bearer\s+[A-Za-z0-9_.-]{12,}").expect("valid bearer regex"));

/// Produce a non-reversible display hint for a key.
///
/// Examples: sk-1234567890abcdef -> sk-***cdef, rk-<64 hex> -> rk-xxxx***yyyy.
/// Keys shorter than 12 characters become *** plus the last two characters.
pub fn hint(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    let len = chars.len();
    if len == 0 {
        return "***".to_string();
    }
    if len < 12 {
        let tail: String = chars[len.saturating_sub(2)..].iter().collect();
        return format!("***{tail}");
    }
    if key.starts_with("sk-") {
        let tail: String = chars[len - 4..].iter().collect();
        return format!("sk-***{tail}");
    }
    if key.starts_with("rk-") {
        let head: String = chars[..7].iter().collect();
        let tail: String = chars[len - 4..].iter().collect();
        return format!("{head}***{tail}");
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[len - 4..].iter().collect();
    format!("{head}***{tail}")
}

/// Replace known plaintext secrets with their hint, then scrub common key
/// shapes (sk-..., rk-..., Bearer ...) anywhere in the text.
pub fn scrub<S: AsRef<str>>(text: &str, secrets: &[S]) -> String {
    let mut out = text.to_string();
    let mut known: Vec<&str> = secrets
        .iter()
        .map(|secret| secret.as_ref())
        .filter(|secret| !secret.is_empty())
        .collect();
    known.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    for secret in known {
        if out.contains(secret) {
            out = out.replace(secret, &hint(secret));
        }
    }
    out = SK_RE.replace_all(&out, "sk-***").into_owned();
    out = RK_RE.replace_all(&out, "rk-***").into_owned();
    out = BEARER_RE.replace_all(&out, "Bearer ***").into_owned();
    out
}
