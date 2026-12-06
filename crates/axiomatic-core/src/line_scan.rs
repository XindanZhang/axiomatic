//! Line counting, UTF-8 ignore-mode decoding, and byte-offset line lookup (Layer 0).

/// Decode raw bytes with Python `raw.decode("utf-8", "ignore")` + universal newline normalization.
pub fn decode_utf8_ignore_and_normalize(raw: &[u8]) -> String {
    let decoded = match std::str::from_utf8(raw) {
        Ok(s) => {
            if !raw.contains(&b'\r') {
                return s.to_string();
            }
            s.to_string()
        }
        Err(_) => {
            let mut out = String::with_capacity(raw.len());
            let mut rest = raw;
            while !rest.is_empty() {
                match std::str::from_utf8(rest) {
                    Ok(valid) => {
                        out.push_str(valid);
                        break;
                    }
                    Err(e) => {
                        let valid_len = e.valid_up_to();
                        if valid_len > 0 {
                            out.push_str(std::str::from_utf8(&rest[..valid_len]).unwrap_or(""));
                        }
                        let skip = e.error_len().unwrap_or(rest.len() - valid_len);
                        rest = &rest[valid_len + skip..];
                    }
                }
            }
            if !out.as_bytes().contains(&b'\r') {
                return out;
            }
            out
        }
    };
    normalize_newlines(&decoded)
}

fn normalize_newlines(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push_str(&s[start..i]);
            out.push('\n');
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[start..]);
    out
}

/// Fast `O(log lines)` lookup from byte offset to 1-based line number (`count('\n', 0..offset) + 1`).
pub struct LineLocator {
    nl_offsets: Vec<usize>,
}

impl LineLocator {
    pub fn new(text: &str) -> Self {
        let mut nl_offsets = Vec::new();
        for (i, &b) in text.as_bytes().iter().enumerate() {
            if b == b'\n' {
                nl_offsets.push(i);
            }
        }
        Self { nl_offsets }
    }

    #[inline]
    pub fn line_at(&self, byte_offset: usize) -> usize {
        self.nl_offsets.partition_point(|&nl| nl < byte_offset) + 1
    }
}

#[inline]
fn is_py_whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c' | '\x1d' | '\x1e' | '\x1f')
}

/// Yield lines using exact Python `str.splitlines()` boundary rules.
fn py_splitlines(raw: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut iter = raw.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        let is_break = matches!(
            ch,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{0085}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if is_break {
            lines.push(&raw[start..idx]);
            if ch == '\r' && matches!(iter.peek(), Some(&(_, '\n'))) {
                iter.next();
                start = idx + 2;
            } else {
                start = idx + ch.len_utf8();
            }
        }
    }
    if start < raw.len() {
        lines.push(&raw[start..]);
    }
    lines
}

/// Count `(code_loc, blank_lines, comment_lines)` matching `common.count_lines` identically.
pub fn count_lines(raw_text: &str, comment_prefix: &str) -> (usize, usize, usize) {
    let lines = py_splitlines(raw_text);
    let c_style = comment_prefix == "//";
    let mut loc = 0usize;
    let mut blank = 0usize;
    let mut comment = 0usize;
    let mut in_block = false;
    for raw_line in lines {
        let s = raw_line.trim_matches(is_py_whitespace);
        if s.is_empty() {
            blank += 1;
            continue;
        }
        if in_block {
            comment += 1;
            if s.contains("*/") {
                in_block = false;
            }
            continue;
        }
        if c_style && s.starts_with("/*") {
            comment += 1;
            if !s.contains("*/") {
                in_block = true;
            }
            continue;
        }
        if s.starts_with(comment_prefix) || (c_style && s.starts_with('*')) {
            comment += 1;
            continue;
        }
        loc += 1;
    }
    (loc, blank, comment)
}
