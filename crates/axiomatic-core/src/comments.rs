//! Byte-level C-style and `#` comment stripping for secondary polyglot languages (Layer 0).

#[inline]
pub fn is_word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// Find end byte offset (exclusive) of a quoted string starting at `start` (`"`, `'`, or `` ` ``).
fn match_quoted_string(s: &str, start: usize, quote: u8, allow_nl: bool) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Some(i + 1);
        }
        if b == b'\\' {
            let next_ch = s.get(i + 1..)?.chars().next()?;
            i += 1 + next_ch.len_utf8();
            continue;
        }
        if !allow_nl && b == b'\n' {
            return None;
        }
        i += 1;
    }
    None
}

fn find_block_comment_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

fn try_skip_c_comment(code: &str, i: usize, copy_from: &mut usize, out: &mut String) -> Option<usize> {
    let bytes = code.as_bytes();
    if bytes[i] != b'/' {
        return None;
    }
    match bytes.get(i + 1) {
        Some(&b'/') => {
            out.push_str(&code[*copy_from..i]);
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                j += 1;
            }
            *copy_from = j;
            Some(j)
        }
        Some(&b'*') => {
            let end = find_block_comment_end(bytes, i)?;
            out.push_str(&code[*copy_from..i]);
            for _ in 0..bytes[i..end].iter().filter(|&&c| c == b'\n').count() {
                out.push('\n');
            }
            *copy_from = end;
            Some(end)
        }
        _ => None,
    }
}

/// Strip `//` and `/* */` comments preserving strings and newlines.
pub fn strip_c_style_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;

    while i < len {
        let b = bytes[i];
        if matches!(b, b'"' | b'\'' | b'`') {
            i = match_quoted_string(code, i, b, b == b'`').unwrap_or(i + 1);
        } else if let Some(next_i) = try_skip_c_comment(code, i, &mut copy_from, &mut out) {
            i = next_i;
        } else {
            i += 1;
        }
    }
    out.push_str(&code[copy_from..]);
    out
}

fn match_triple_string(s: &str, start: usize, quote: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start + 1) != Some(&quote) || bytes.get(start + 2) != Some(&quote) {
        return None;
    }
    let mut i = start + 3;
    while i + 2 < bytes.len() {
        if bytes[i] == quote && bytes[i + 1] == quote && bytes[i + 2] == quote {
            return Some(i + 3);
        }
        if bytes[i] == b'\\' {
            let next_ch = s.get(i + 1..)?.chars().next()?;
            i += 1 + next_ch.len_utf8();
        } else {
            i += 1;
        }
    }
    None
}

/// Strip `#` line comments preserving single and triple-quoted strings (used for Ruby).
pub fn strip_hash_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            if let Some(end) = match_triple_string(code, i, b).or_else(|| match_quoted_string(code, i, b, false)) {
                i = end;
                continue;
            }
            i += 1;
        } else if b == b'#' {
            out.push_str(&code[copy_from..i]);
            i += 1;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            copy_from = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&code[copy_from..]);
    out
}
