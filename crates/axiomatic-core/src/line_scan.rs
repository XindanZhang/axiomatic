//! SIMD `memchr` line counting, zero-copy UTF-8 decoding, and byte-offset line lookup (Layer 0).

/// Decode owned raw bytes ignoring invalid UTF-8 and normalizing `\r\n`/`\r` to `\n` (zero-copy fast path).
pub fn decode_utf8_ignore_and_normalize_owned(raw: Vec<u8>) -> String {
    match String::from_utf8(raw) {
        Ok(s) => {
            if memchr::memchr(b'\r', s.as_bytes()).is_none() {
                s
            } else {
                normalize_newlines(&s)
            }
        }
        Err(err) => decode_invalid_utf8_ignore(err.as_bytes()),
    }
}

/// Decode borrowed raw bytes ignoring invalid UTF-8 sequences and normalizing `\r\n`/`\r` to `\n`.
pub fn decode_utf8_ignore_and_normalize(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => {
            if memchr::memchr(b'\r', raw).is_none() {
                s.to_string()
            } else {
                normalize_newlines(s)
            }
        }
        Err(_) => decode_invalid_utf8_ignore(raw),
    }
}

fn decode_invalid_utf8_ignore(raw: &[u8]) -> String {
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
    if memchr::memchr(b'\r', out.as_bytes()).is_none() {
        out
    } else {
        normalize_newlines(&out)
    }
}

fn normalize_newlines(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut start = 0usize;
    let mut i = 0usize;
    while let Some(rel) = memchr::memchr(b'\r', &bytes[i..]) {
        let pos = i + rel;
        out.push_str(&s[start..pos]);
        out.push('\n');
        i = if pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
            pos + 2
        } else {
            pos + 1
        };
        start = i;
    }
    out.push_str(&s[start..]);
    out
}

/// Fast `O(log lines)` lookup from byte offset to 1-based line number using SIMD `memchr`.
pub struct LineLocator {
    nl_offsets: Vec<usize>,
}

impl LineLocator {
    pub fn new(text: &str) -> Self {
        let nl_offsets = memchr::memchr_iter(b'\n', text.as_bytes()).collect();
        Self { nl_offsets }
    }

    #[inline]
    pub fn line_at(&self, byte_offset: usize) -> usize {
        self.nl_offsets.partition_point(|&nl| nl < byte_offset) + 1
    }
}

/// Zero-allocation line classifier returning `(code_loc, blank_lines, comment_lines)`.
pub fn count_lines(raw_text: &str, comment_prefix: &str) -> (usize, usize, usize) {
    let c_style = comment_prefix == "//";
    let mut loc = 0usize;
    let mut blank = 0usize;
    let mut comment = 0usize;
    let mut in_block = false;
    let bytes = raw_text.as_bytes();
    let mut start = 0usize;
    let mut nl_iter = memchr::memchr_iter(b'\n', bytes);
    loop {
        let end = match nl_iter.next() {
            Some(pos) => pos,
            None => {
                if start >= bytes.len() {
                    break;
                }
                bytes.len()
            }
        };
        let mut line_end = end;
        if line_end > start && bytes[line_end - 1] == b'\r' {
            line_end -= 1;
        }
        let s = raw_text[start..line_end].trim();
        start = end.saturating_add(1);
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
        if (!comment_prefix.is_empty() && s.starts_with(comment_prefix))
            || (c_style && s.starts_with('*'))
        {
            comment += 1;
            continue;
        }
        loc += 1;
    }
    (loc, blank, comment)
}
