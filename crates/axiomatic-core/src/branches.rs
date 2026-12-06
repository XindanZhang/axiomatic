//! Byte/char-level cyclomatic branch-token scanner matching Python `BRANCH_TOKEN_RE` (Layer 0).

#[inline]
fn is_py_word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

#[inline]
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c' | '\x1d' | '\x1e' | '\x1f')
}

fn next_char_is_word(s: &str, offset: usize) -> bool {
    s[offset..].chars().next().is_some_and(is_py_word)
}

fn match_keyword_at(s: &str, i: usize) -> Option<usize> {
    let rest = &s[i..];
    let bytes = rest.as_bytes();
    let kw_len = match bytes[0] {
        b'i' if rest.starts_with("if") => Some(2),
        b'e' => {
            if rest.starts_with("elif") {
                Some(4)
            } else if rest.starts_with("except") {
                Some(6)
            } else if let Some(after_else) = rest.strip_prefix("else") {
                let ws_len: usize = after_else
                    .chars()
                    .take_while(|&c| is_py_space(c))
                    .map(char::len_utf8)
                    .sum();
                if ws_len > 0 && after_else[ws_len..].starts_with("if") {
                    Some(4 + ws_len + 2)
                } else {
                    None
                }
            } else {
                None
            }
        }
        b'f' if rest.starts_with("for") => Some(3),
        b'w' => {
            if rest.starts_with("while") {
                Some(5)
            } else if rest.starts_with("when") {
                Some(4)
            } else {
                None
            }
        }
        b'c' => {
            if rest.starts_with("case") {
                Some(4)
            } else if rest.starts_with("catch") {
                Some(5)
            } else {
                None
            }
        }
        b'm' if rest.starts_with("match") => Some(5),
        b'g' if rest.starts_with("guard") => Some(5),
        _ => None,
    }?;
    let end = i + kw_len;
    if next_char_is_word(s, end) {
        None
    } else {
        Some(end)
    }
}

/// Match `\?\s*[^:?]+\s*:` starting at `i` (where `bytes[i] == b'?'`).
fn match_ternary_at(bytes: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let len = bytes.len();
    while j < len {
        let b = bytes[j];
        if b == b'?' {
            return None;
        }
        if b == b':' {
            return if j > i + 1 { Some(j + 1) } else { None };
        }
        j += 1;
    }
    None
}

/// Collect start byte offsets of every non-overlapping `BRANCH_TOKEN_RE` match in `text`.
pub fn find_branch_starts(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut starts = Vec::new();
    let mut i = 0usize;
    let mut prev_is_word = false;

    while i < len {
        let b = bytes[i];
        if !prev_is_word && matches!(b, b'i' | b'e' | b'f' | b'w' | b'c' | b'm' | b'g') {
            if let Some(end) = match_keyword_at(text, i) {
                starts.push(i);
                prev_is_word = true;
                i = end;
                continue;
            }
        }
        if (b == b'&' || b == b'|') && i + 1 < len && bytes[i + 1] == b {
            starts.push(i);
            prev_is_word = false;
            i += 2;
            continue;
        }
        if b == b'?' {
            if let Some(end) = match_ternary_at(bytes, i) {
                starts.push(i);
                prev_is_word = false;
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or('\0');
        prev_is_word = is_py_word(ch);
        i += ch.len_utf8();
    }
    starts
}

/// Return `1 + count(BRANCH_TOKEN_RE)` matching `common.estimate_branch_complexity`.
pub fn estimate_branch_complexity(cleaned_code: &str) -> usize {
    1 + find_branch_starts(cleaned_code).len()
}

#[cfg(test)]
mod tests {
    use super::{estimate_branch_complexity, find_branch_starts};

    #[test]
    fn branch_scanner_basic_and_ternary() {
        assert_eq!(estimate_branch_complexity("if (a && b) { x ? 1 : 2 } else if (c) {}"), 5);
        assert_eq!(find_branch_starts("Xif _for élse if").len(), 1);
        assert_eq!(find_branch_starts("Xif _for _if").len(), 0);
        assert_eq!(find_branch_starts("? :").len(), 1);
        assert_eq!(find_branch_starts("?:").len(), 0);
        assert_eq!(find_branch_starts("? if ? a : b").len(), 2);
    }
}
