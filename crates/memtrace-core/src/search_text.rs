use std::sync::LazyLock;

use crate::policy::sanitize_text;
use regex::Regex;

fn is_han(ch: char) -> bool {
    let cp = u32::from(ch);
    (0x3400..=0x4DBF).contains(&cp) || (0x4E00..=0x9FFF).contains(&cp) || (0xF900..=0xFAFF).contains(&cp)
}

/// Deterministic pre-tokenization for `text_config='simple'` so Chinese Han runs
/// are searchable by unigram and overlapping bigram terms while keeping English
/// and code identifiers intact.
pub fn to_index_terms(text: &str) -> String {
    let cleaned = sanitize_text(text).to_lowercase();
    let chars: Vec<char> = cleaned.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if is_han(c) {
            let start = i;
            while i < chars.len() && is_han(chars[i]) {
                i += 1;
            }
            let run = &chars[start..i];
            for (j, rc) in run.iter().enumerate() {
                tokens.push(rc.to_string());
                if j + 1 < run.len() {
                    tokens.push(format!("{rc}{}", run[j + 1]));
                }
                if tokens.len() >= 40_000 {
                    return tokens.join(" ");
                }
            }
        } else if c.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || ['_', '-', '.'].contains(&chars[i])) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            tokens.push(word.clone());
            for part in word.split(['_', '-', '.']) {
                if !part.is_empty() && part != word {
                    tokens.push(part.to_string());
                }
            }
            if tokens.len() >= 40_000 {
                return tokens.join(" ");
            }
        } else {
            i += 1;
        }
    }
    tokens.join(" ")
}

pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut cjk = 0usize;
    let mut ascii_run = 0usize;
    let mut other_tokens = 0usize;
    for ch in text.chars() {
        if is_han(ch) || ('\u{3000}'..='\u{303F}').contains(&ch) || ('\u{FF00}'..='\u{FFEF}').contains(&ch) {
            if ascii_run > 0 {
                other_tokens += ascii_run.div_ceil(4);
                ascii_run = 0;
            }
            cjk += 1;
        } else if ch.is_alphanumeric() {
            ascii_run += 1;
        } else if !ch.is_whitespace() {
            if ascii_run > 0 {
                other_tokens += ascii_run.div_ceil(4);
                ascii_run = 0;
            }
            other_tokens += 1;
        }
    }
    if ascii_run > 0 {
        other_tokens += ascii_run.div_ceil(4);
    }
    cjk + other_tokens
}

static SECRET_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
        r"\bsk-[A-Za-z0-9_-]{20,}\b",
        r"\bghp_[A-Za-z0-9]{20,}\b",
        r"\bAKIA[0-9A-Z]{16}\b",
        r"[a-zA-Z][a-zA-Z0-9+.-]*://[^/\s:@]+:[^@\s/]{4,}@",
    ]
    .into_iter()
    .map(|p| Regex::new(p).expect("static secret regex valid"))
    .collect()
});

pub fn redact_secrets(text: &str) -> (String, bool) {
    let mut cur = text.to_string();
    let mut found = false;
    for re in SECRET_RES.iter() {
        if re.is_match(&cur) {
            found = true;
            cur = re.replace_all(&cur, "[REDACTED:SECRET]").to_string();
        }
    }
    (cur, found)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn han_unigram_and_overlapping_bigram_terms() {
        assert_eq!(to_index_terms("北京"), "北 北京 京");
        let terms = to_index_terms("星桥网关");
        let parts: Vec<&str> = terms.split_whitespace().collect();
        for expected in ["星", "星桥", "桥", "桥网", "网", "网关", "关"] {
            assert!(parts.contains(&expected), "missing {expected} in {terms}");
        }
    }

    #[test]
    fn ascii_identifier_subwords_and_casefold() {
        let terms = to_index_terms("ERR_CONN-RESET.v2");
        let parts: Vec<&str> = terms.split_whitespace().collect();
        for expected in ["err_conn-reset.v2", "err", "conn", "reset", "v2"] {
            assert!(parts.contains(&expected), "missing {expected} in {terms}");
        }
    }

    #[test]
    fn token_count_cap_is_bounded() {
        let s = "中".repeat(30_000);
        let terms = to_index_terms(&s);
        let n = terms.split_whitespace().count();
        assert!((39_999..=40_002).contains(&n), "unexpected token count {n}");
    }

    #[test]
    fn estimate_tokens_cjk_and_ascii() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("网关熔断"), 4);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("ab cd"), 1, "whitespace does not flush ascii_run in original estimator");
    }

    #[test]
    fn redact_secrets_replaces_tokens_and_flags() {
        let sk = format!("token = sk-{}", "a".repeat(24));
        let (clean, found) = redact_secrets(&sk);
        assert!(found);
        assert_eq!(clean, "token = [REDACTED:SECRET]");
        assert!(!clean.contains(&"a".repeat(24)));

        let ghp = format!("ghp_{}", "B".repeat(22));
        let (clean2, found2) = redact_secrets(&ghp);
        assert!(found2 && clean2 == "[REDACTED:SECRET]");

        let (plain, p_found) = redact_secrets("普通文本没有密钥");
        assert!(!p_found && plain == "普通文本没有密钥");
    }
}
