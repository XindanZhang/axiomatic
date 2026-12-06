//! Byte-level C-style, Rust, and `#` comment stripping (Layer 0).

#[inline]
pub fn is_py_word_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// Find end byte offset (exclusive) of a quoted string starting at `start` (`"`, `'`, or `` ` ``).
fn match_c_string(s: &str, start: usize, quote: u8, allow_nl: bool) -> Option<usize> {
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

/// Find end byte offset (exclusive) of Rust raw string `[bc]?r(#*)"..."\1` starting at `start`.
fn match_rust_raw_string(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    if i < bytes.len() && matches!(bytes[i], b'b' | b'c') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'r' {
        return None;
    }
    i += 1;
    let hash_start = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    let hashes = i - hash_start;
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut h = 0usize;
            while h < hashes && i + 1 + h < bytes.len() && bytes[i + 1 + h] == b'#' {
                h += 1;
            }
            if h == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    None
}

fn match_rust_escape(bytes: &[u8], i: usize) -> Option<usize> {
    match *bytes.get(i)? {
        b'\'' | b'"' | b'\\' | b'n' | b'r' | b't' | b'0' => Some(i + 1),
        b'x' => {
            if bytes.get(i + 1)?.is_ascii_hexdigit() && bytes.get(i + 2)?.is_ascii_hexdigit() {
                Some(i + 3)
            } else {
                None
            }
        }
        b'u' => {
            if *bytes.get(i + 1)? != b'{' {
                return None;
            }
            let mut j = i + 2;
            let hex_start = j;
            while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                j += 1;
            }
            if j > hex_start && bytes.get(j) == Some(&b'}') {
                Some(j + 1)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Find end byte offset (exclusive) of Rust char literal `b?'...'`.
pub fn match_rust_char(s: &str, start: usize, allow_b_prefix: bool) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    if allow_b_prefix && bytes.get(i) == Some(&b'b') {
        i += 1;
    }
    if bytes.get(i) != Some(&b'\'') {
        return None;
    }
    i += 1;
    let next_b = *bytes.get(i)?;
    if next_b == b'\\' {
        i = match_rust_escape(bytes, i + 1)?;
    } else if next_b == b'\'' || next_b == b'\n' {
        return None;
    } else {
        i += s[i..].chars().next()?.len_utf8();
    }
    if bytes.get(i) == Some(&b'\'') {
        Some(i + 1)
    } else {
        None
    }
}

fn match_rust_string_token(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if let Some(end) = match_rust_raw_string(s, start) {
        return Some(end);
    }
    let b = bytes[start];
    if b == b'"' {
        return match_c_string(s, start, b'"', true);
    }
    if matches!(b, b'b' | b'c') && bytes.get(start + 1) == Some(&b'"') {
        return match_c_string(s, start + 1, b'"', true);
    }
    if b == b'\'' || b == b'b' {
        return match_rust_char(s, start, true);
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

/// Strip `//` and `/* */` comments preserving strings and newlines (matches `common.strip_c_style_comments`).
pub fn strip_c_style_comments(code: &str, rust_lifetimes: bool) -> String {
    if rust_lifetimes {
        strip_rust_comments(code)
    } else {
        strip_plain_c_comments(code)
    }
}

fn strip_plain_c_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;

    while i < len {
        let b = bytes[i];
        if matches!(b, b'"' | b'\'' | b'`') {
            if let Some(end) = match_c_string(code, i, b, b == b'`') {
                i = end;
                continue;
            }
            i += 1;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push_str(&code[copy_from..i]);
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            copy_from = i;
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if let Some(end) = find_block_comment_end(bytes, i) {
                out.push_str(&code[copy_from..i]);
                for _ in 0..bytes[i..end].iter().filter(|&&c| c == b'\n').count() {
                    out.push('\n');
                }
                i = end;
                copy_from = i;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out.push_str(&code[copy_from..]);
    out
}

fn strip_rust_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;
    let mut prev_is_word = false;

    while i < len {
        let b = bytes[i];
        if !prev_is_word && matches!(b, b'"' | b'\'' | b'r' | b'b' | b'c') {
            if let Some(end) = match_rust_string_token(code, i) {
                prev_is_word = code[..end].chars().next_back().is_some_and(is_py_word_char);
                i = end;
                continue;
            }
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            out.push_str(&code[copy_from..i]);
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            copy_from = i;
            prev_is_word = false;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if let Some(end) = find_block_comment_end(bytes, i) {
                out.push_str(&code[copy_from..i]);
                for _ in 0..bytes[i..end].iter().filter(|&&c| c == b'\n').count() {
                    out.push('\n');
                }
                i = end;
                copy_from = i;
                prev_is_word = false;
                continue;
            }
        }
        let ch = code[i..].chars().next().unwrap_or('\0');
        prev_is_word = is_py_word_char(ch);
        i += ch.len_utf8();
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

/// Strip `#` line comments preserving single and triple-quoted strings (matches `common.strip_hash_comments`).
pub fn strip_hash_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut copy_from = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            if let Some(end) = match_triple_string(code, i, b).or_else(|| match_c_string(code, i, b, false)) {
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
