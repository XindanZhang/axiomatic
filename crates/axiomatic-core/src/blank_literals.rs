//! String/char literal and polyglot non-branch token blanking (Java, Kotlin, C#, C/C++, Swift, Ruby, PHP).

use crate::comments::is_word_char;

fn push_blanked(out: &mut String, slice: &str) {
    for ch in slice.chars() {
        if ch == '\n' {
            out.push('\n');
        } else {
            out.push('_');
        }
    }
}

fn match_quoted_end(s: &str, start: usize, quote: u8, allow_nl: bool) -> Option<usize> {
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

fn match_triple_end(s: &str, start: usize, quote: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    if start + 3 > bytes.len() || bytes[start + 1] != quote || bytes[start + 2] != quote {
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

fn blank_c_literals(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            if let Some(end) = match_quoted_end(code, i, b, b == b'`') {
                out.push_str(&code[copy_from..i]);
                push_blanked(&mut out, &code[i..end]);
                i = end;
                copy_from = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&code[copy_from..]);
    out
}

fn blank_hash_literals(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            if let Some(end) = match_triple_end(code, i, b).or_else(|| match_quoted_end(code, i, b, false)) {
                out.push_str(&code[copy_from..i]);
                push_blanked(&mut out, &code[i..end]);
                i = end;
                copy_from = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&code[copy_from..]);
    out
}

fn next_is_word(s: &str, pos: usize) -> bool {
    s.get(pos..).and_then(|t| t.chars().next()).is_some_and(is_word_char)
}

fn blank_preproc_lines(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for (idx, line) in code.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.starts_with('#') {
            push_blanked(&mut out, line);
        } else {
            out.push_str(line);
        }
    }
    out
}

fn blank_nullish(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'?' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'?' {
                let end = if i + 2 < bytes.len() && bytes[i + 2] == b'=' {
                    i + 3
                } else {
                    i + 2
                };
                out.push_str(&code[copy_from..i]);
                push_blanked(&mut out, &code[i..end]);
                i = end;
                copy_from = i;
                continue;
            }
            if i + 2 < bytes.len() && bytes[i + 1] == b'.' {
                let next_ch = code[i + 2..].chars().next();
                if next_ch.is_some_and(|c| !c.is_numeric()) {
                    out.push_str(&code[copy_from..i]);
                    out.push('_');
                    i += 1;
                    copy_from = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&code[copy_from..]);
    out
}

fn is_swift_enum_case_tail(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b':' => return false,
            b'(' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b')' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return false;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    true
}

fn blank_swift_non_branch(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    for (idx, line) in code.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let mut line_buf = line.to_string();
        let ws = line.len() - line.trim_start_matches([' ', '\t']).len();
        let mut pos = ws;
        if line[pos..].starts_with("indirect") {
            let after_ind = &line[pos + 8..];
            let ind_ws = after_ind.len() - after_ind.trim_start_matches([' ', '\t']).len();
            if ind_ws > 0 {
                pos += 8 + ind_ws;
            }
        }
        if line[pos..].starts_with("case")
            && !next_is_word(line, pos + 4)
            && is_swift_enum_case_tail(&line[pos + 4..])
        {
            line_buf.replace_range(pos..pos + 4, "____");
        }
        let mut prev_non_space = false;
        for ch in line_buf.chars() {
            if ch == '?' && prev_non_space {
                out.push('_');
                prev_non_space = true;
            } else {
                out.push(ch);
                prev_non_space = !ch.is_whitespace();
            }
        }
    }
    out
}

/// Blank string/char literals and polyglot non-branch tokens, preserving newlines and byte lengths.
pub fn blank_literals(code: &str, language: &str) -> String {
    if language == "ruby" {
        return blank_hash_literals(code);
    }
    let mut out = blank_c_literals(code);
    if matches!(language, "c" | "cpp" | "csharp" | "swift" | "php") {
        out = blank_preproc_lines(&out);
    }
    if matches!(language, "csharp" | "php" | "swift" | "kotlin") {
        out = blank_nullish(&out);
    }
    if language == "kotlin" {
        out = out.replace('?', "_");
    } else if language == "swift" {
        out = blank_swift_non_branch(&out);
    }
    out
}
