//! String/char literal and language-specific non-branch token blanking (mirrors `function_complexity._blank_literals`).

use crate::comments::{is_py_word_char, match_rust_char};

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

fn match_rust_raw(s: &str, start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    if i < bytes.len() && matches!(bytes[i], b'b' | b'c') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'r' {
        return None;
    }
    i += 1;
    let h0 = i;
    while i < bytes.len() && bytes[i] == b'#' {
        i += 1;
    }
    let hashes = i - h0;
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

fn blank_rust_literals(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    let mut prev_is_word = false;

    while i < bytes.len() {
        let b = bytes[i];
        if !prev_is_word && matches!(b, b'"' | b'\'' | b'r' | b'b' | b'c') {
            let end = match b {
                b'"' => match_quoted_end(code, i, b'"', true),
                b'\'' => match_rust_char(code, i, false),
                b'r' => match_rust_raw(code, i),
                b'b' => match_rust_raw(code, i)
                    .or_else(|| {
                        if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                            match_quoted_end(code, i + 1, b'"', true)
                        } else {
                            None
                        }
                    })
                    .or_else(|| match_rust_char(code, i, true)),
                b'c' => match_rust_raw(code, i).or_else(|| {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                        match_quoted_end(code, i + 1, b'"', true)
                    } else {
                        None
                    }
                }),
                _ => None,
            };
            if let Some(end) = end {
                out.push_str(&code[copy_from..i]);
                push_blanked(&mut out, &code[i..end]);
                prev_is_word = true; // replaced with '_' which is a word char
                i = end;
                copy_from = i;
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

fn match_rust_attr(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    if i < bytes.len() && bytes[i] == b'!' {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'[' {
        return None;
    }
    i += 1;
    let mut nested = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return None,
            b'[' if !nested => nested = true,
            b'[' => return None,
            b']' if nested => nested = false,
            b']' => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

fn next_is_word(s: &str, pos: usize) -> bool {
    s.get(pos..).and_then(|t| t.chars().next()).is_some_and(is_py_word_char)
}

fn blank_rust_sized_in(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'?' && is_sized_after(s, i + 1) {
            out.push_str(&s[copy_from..i]);
            out.push('_');
            i += 1;
            copy_from = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&s[copy_from..]);
    out
}

fn is_sized_after(s: &str, pos: usize) -> bool {
    let rest = s[pos..].trim_start_matches(|c: char| c.is_whitespace());
    rest.starts_with("Sized") && !next_is_word(rest, 5)
}

fn find_impl_for_end(s: &str, impl_start: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = impl_start + 4;
    let mut prev_word = true;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b'{' | b'}' | b';') {
            return None;
        }
        if !prev_word && b == b'f' && s[i..].starts_with("for") && !next_is_word(s, i + 3) {
            return Some(i);
        }
        let ch = s[i..].chars().next().unwrap_or('\0');
        prev_word = is_py_word_char(ch);
        i += ch.len_utf8();
    }
    None
}

fn blank_rust_non_branch(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(code.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    let mut prev_word = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            if let Some(end) = match_rust_attr(bytes, i) {
                out.push_str(&code[copy_from..i]);
                push_blanked(&mut out, &code[i..end]);
                prev_word = true;
                i = end;
                copy_from = i;
                continue;
            }
        } else if !prev_word && b == b'i' && code[i..].starts_with("impl") && !next_is_word(code, i + 4) {
            if let Some(for_pos) = find_impl_for_end(code, i) {
                out.push_str(&code[copy_from..i]);
                out.push_str(&blank_rust_sized_in(&code[i..for_pos]));
                out.push_str("___");
                prev_word = true;
                i = for_pos + 3;
                copy_from = i;
                continue;
            }
        } else if !prev_word && b == b'f' && code[i..].starts_with("for") && !next_is_word(code, i + 3) {
            let after = code[i + 3..].trim_start_matches(|c: char| c.is_whitespace());
            if after.starts_with('<') {
                out.push_str(&code[copy_from..i]);
                out.push_str("___");
                prev_word = true;
                i += 3;
                copy_from = i;
                continue;
            }
        } else if b == b'?' && is_sized_after(code, i + 1) {
            out.push_str(&code[copy_from..i]);
            out.push('_');
            prev_word = true;
            i += 1;
            copy_from = i;
            continue;
        }
        let ch = code[i..].chars().next().unwrap_or('\0');
        prev_word = is_py_word_char(ch);
        i += ch.len_utf8();
    }
    out.push_str(&code[copy_from..]);
    out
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

/// Blank string/char literals and language-specific non-branch tokens, preserving newlines and lengths.
pub fn blank_literals(code: &str, language: &str) -> String {
    if language == "rust" {
        return blank_rust_non_branch(&blank_rust_literals(code));
    }
    if language == "ruby" {
        return blank_hash_literals(code);
    }
    let mut out = blank_c_literals(code);
    if matches!(language, "c" | "cpp" | "csharp" | "swift" | "php") {
        out = blank_preproc_lines(&out);
    }
    if matches!(
        language,
        "javascript" | "typescript" | "csharp" | "php" | "swift" | "kotlin"
    ) {
        out = blank_nullish(&out);
    }
    if language == "kotlin" {
        out = out.replace('?', "_");
    } else if language == "swift" {
        out = blank_swift_non_branch(&out);
    }
    out
}
