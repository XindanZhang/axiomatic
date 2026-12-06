//! Line counting, UTF-8 lossy/ignore decoding, and byte-offset line lookup (Layer 0).

/// Decode raw bytes ignoring invalid UTF-8 sequences and normalizing `\r\n`/`\r` to `\n`.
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

/// Fast `O(log lines)` lookup from byte offset to 1-based line number.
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

/// Zero-allocation line classifier returning `(code_loc, blank_lines, comment_lines)`.
pub fn count_lines(raw_text: &str, comment_prefix: &str) -> (usize, usize, usize) {
    let c_style = comment_prefix == "//";
    let mut loc = 0usize;
    let mut blank = 0usize;
    let mut comment = 0usize;
    let mut in_block = false;
    for raw_line in raw_text.lines() {
        let s = raw_line.trim();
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
