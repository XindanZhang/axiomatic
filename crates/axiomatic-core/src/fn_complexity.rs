//! Per-function cyclomatic complexity estimator matching `function_complexity.py`.

use std::sync::OnceLock;

use regex::Regex;

use crate::blank_literals::blank_literals;
use crate::branches::find_branch_starts;

fn first_word(h: &str) -> &str {
    let trimmed = h.trim_start();
    let end = trimmed
        .char_indices()
        .take_while(|&(idx, c)| {
            if idx == 0 {
                c.is_ascii_alphabetic() || c == '_'
            } else {
                c.is_alphanumeric() || c == '_'
            }
        })
        .last()
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    &trimmed[..end]
}

fn is_control_word(word: &str, language: &str) -> bool {
    if matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "catch"
            | "try"
            | "finally"
            | "return"
            | "new"
            | "throw"
    ) {
        return true;
    }
    match language {
        "javascript" | "typescript" => matches!(word, "with" | "await" | "yield" | "typeof"),
        "go" => matches!(word, "go" | "defer" | "select"),
        "rust" => matches!(word, "match" | "loop" | "unsafe"),
        "java" => word == "synchronized",
        "kotlin" => word == "when",
        "csharp" => matches!(
            word,
            "foreach" | "using" | "lock" | "fixed" | "checked" | "unchecked" | "await" | "yield" | "typeof" | "sizeof"
        ),
        "c" | "cpp" => word == "sizeof",
        "swift" => matches!(word, "guard" | "defer" | "repeat"),
        "php" => matches!(word, "foreach" | "elseif"),
        _ => matches!(
            word,
            "with"
                | "await"
                | "yield"
                | "typeof"
                | "go"
                | "defer"
                | "select"
                | "match"
                | "loop"
                | "unsafe"
                | "synchronized"
                | "when"
                | "foreach"
                | "using"
                | "lock"
                | "fixed"
                | "checked"
                | "unchecked"
                | "sizeof"
                | "guard"
                | "repeat"
                | "elseif"
                | "elif"
                | "unless"
                | "until"
        ),
    }
}

fn has_embedded_control(h: &str, language: &str) -> bool {
    let mut start: Option<usize> = None;
    for (idx, ch) in h.char_indices() {
        let is_w = ch == '_' || ch.is_alphanumeric();
        match (start, is_w) {
            (None, true) => start = Some(idx),
            (Some(s), false) => {
                let tok = &h[s..idx];
                if is_embeddable_control(tok, language) {
                    return true;
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if is_embeddable_control(&h[s..], language) {
            return true;
        }
    }
    false
}

fn is_embeddable_control(tok: &str, language: &str) -> bool {
    matches!(
        tok,
        "if" | "for"
            | "foreach"
            | "while"
            | "switch"
            | "match"
            | "when"
            | "loop"
            | "unsafe"
            | "catch"
            | "elseif"
    ) && is_control_word(tok, language)
}

fn has_word(h: &str, target: &str) -> bool {
    let mut start: Option<usize> = None;
    for (idx, ch) in h.char_indices() {
        let is_w = ch == '_' || ch.is_alphanumeric();
        match (start, is_w) {
            (None, true) => start = Some(idx),
            (Some(s), false) => {
                if &h[s..idx] == target {
                    return true;
                }
                start = None;
            }
            _ => {}
        }
    }
    start.is_some_and(|s| &h[s..] == target)
}

fn has_lang_fn_keyword(h: &str, language: &str) -> bool {
    match language {
        "javascript" | "typescript" | "php" => has_word(h, "function"),
        "go" | "swift" => has_word(h, "func"),
        "rust" => has_word(h, "fn"),
        "kotlin" => has_word(h, "fun"),
        "csharp" => has_word(h, "delegate"),
        "java" | "c" | "cpp" => false,
        _ => {
            has_word(h, "function")
                || has_word(h, "func")
                || has_word(h, "fn")
                || has_word(h, "fun")
                || has_word(h, "def")
        }
    }
}

fn is_ts_type_context(h: &str) -> bool {
    let last = h.as_bytes().last().copied().unwrap_or(0);
    let tail_ok = matches!(last, b':' | b'<' | b'|' | b'&' | b',')
        || (h.ends_with("extends")
            && (h.len() == 7
                || !h[..h.len() - 7]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')));
    if !tail_ok {
        return false;
    }
    let cut = h
        .bytes()
        .rposition(|b| matches!(b, b'{' | b'}' | b';' | b'='))
        .map(|p| p + 1)
        .unwrap_or(0);
    static TS_START_RE: OnceLock<Regex> = OnceLock::new();
    let re = TS_START_RE.get_or_init(|| Regex::new(r"\)\s*:|\bfunction\b|<").unwrap());
    re.is_match(&h[cut..])
}

fn is_rust_closure_tail(h: &str) -> bool {
    static RUST_CLOSURE_RE: OnceLock<Regex> = OnceLock::new();
    let re = RUST_CLOSURE_RE.get_or_init(|| Regex::new(r"\|\s*(?:->[^|]*)?$").unwrap());
    re.is_match(h)
}

fn is_type_decl_without_c_struct_return(pre: &str, language: &str) -> bool {
    static TYPE_DECL_RE: OnceLock<Regex> = OnceLock::new();
    static C_STRUCT_RET_RE: OnceLock<Regex> = OnceLock::new();
    let td = TYPE_DECL_RE.get_or_init(|| {
        Regex::new(
            r"\b(?:class|struct|interface|enum|trait|impl|object|namespace|record|union|extension|protocol|module|package|mod)\b\s*[<A-Za-z_]",
        )
        .unwrap()
    });
    if !td.is_match(pre) {
        return false;
    }
    if matches!(language, "c" | "cpp") {
        let cs = C_STRUCT_RET_RE
            .get_or_init(|| Regex::new(r"\b(?:struct|enum|union)\s+\w+[\s*&]+\w+\s*$").unwrap());
        if cs.is_match(pre) {
            return false;
        }
    }
    true
}

fn classify_header(header: &str, language: &str) -> (bool, bool) {
    let h = header.trim();
    if h.is_empty() {
        return (false, false);
    }
    let first = first_word(h);
    if language == "typescript" && !matches!(first, "case" | "default") && is_ts_type_context(h) {
        return (false, true);
    }
    if h.ends_with("=>") || h.ends_with("->") {
        let arrow = match language {
            "javascript" | "typescript" | "csharp" => Some("=>"),
            "java" => Some("->"),
            _ => None,
        };
        let is_lambda = arrow.is_some_and(|a| h.ends_with(a)) && !matches!(first, "case" | "default");
        return (is_lambda, false);
    }
    if language == "rust" && !is_control_word(first, language) && is_rust_closure_tail(h) {
        return (true, false);
    }
    if has_lang_fn_keyword(h, language) {
        return (true, false);
    }
    let Some(paren_at) = h.find("()") else {
        return (false, false);
    };
    if is_control_word(first, language) || has_embedded_control(h, language) {
        return (false, false);
    }
    if is_type_decl_without_c_struct_return(&h[..paren_at], language) {
        return (false, false);
    }
    (true, false)
}

type Span = (usize, usize);
type ParenLevel = (usize, Vec<Span>, usize);
type BraceFrame = (usize, Vec<ParenLevel>, usize, Vec<Span>, bool);

fn build_header_text(text: &str, hs: usize, end: usize, excl: &[Span]) -> String {
    if excl.is_empty() {
        return text[hs..end].to_string();
    }
    let mut out = String::with_capacity(end.saturating_sub(hs));
    let mut s = hs;
    for &(a, b) in excl {
        out.push_str(&text[s..a]);
        out.push_str("()");
        s = b;
    }
    out.push_str(&text[s..end]);
    out
}

fn function_change_points(text: &str, language: &str) -> (Vec<usize>, Vec<usize>, usize) {
    let mut cp_pos = vec![0usize];
    let mut cp_frame = vec![0usize];
    let mut n_frames = 1usize;
    let mut cur_fn = 0usize;
    let mut hs = 0usize;
    let mut excl: Vec<Span> = Vec::new();
    let mut lvl_stack: Vec<ParenLevel> = Vec::new();
    let mut brace_stack: Vec<BraceFrame> = Vec::new();

    for (p, &b) in text.as_bytes().iter().enumerate() {
        match b {
            b'(' => {
                lvl_stack.push((hs, std::mem::take(&mut excl), p));
                hs = p + 1;
            }
            b')' => {
                if let Some((old_hs, old_excl, open_pos)) = lvl_stack.pop() {
                    hs = old_hs;
                    excl = old_excl;
                    excl.push((open_pos, p + 1));
                }
            }
            b'{' => {
                let hdr = build_header_text(text, hs, p, &excl);
                let (is_fn, is_type) = classify_header(&hdr, language);
                brace_stack.push((
                    cur_fn,
                    std::mem::take(&mut lvl_stack),
                    hs,
                    std::mem::take(&mut excl),
                    is_type,
                ));
                hs = p + 1;
                if is_fn {
                    cur_fn = n_frames;
                    n_frames += 1;
                    cp_pos.push(p);
                    cp_frame.push(cur_fn);
                }
            }
            b'}' => {
                if let Some((prev_fn, saved_lvls, saved_hs, saved_excl, was_type)) = brace_stack.pop() {
                    lvl_stack = saved_lvls;
                    if prev_fn != cur_fn {
                        cur_fn = prev_fn;
                        cp_pos.push(p);
                        cp_frame.push(cur_fn);
                    }
                    if was_type {
                        hs = saved_hs;
                        excl = saved_excl;
                        continue;
                    }
                }
                hs = p + 1;
                excl.clear();
            }
            b';' => {
                hs = p + 1;
                excl.clear();
            }
            b',' if !lvl_stack.is_empty() => {
                hs = p + 1;
                excl.clear();
            }
            _ => {}
        }
    }
    (cp_pos, cp_frame, n_frames)
}

fn max_frame_branches(blanked: &str, cp_pos: &[usize], cp_frame: &[usize], n_frames: usize) -> usize {
    let mut counts = vec![0usize; n_frames];
    let n_cp = cp_pos.len();
    let mut j = 0usize;
    let mut nxt = if n_cp > 1 { cp_pos[1] } else { usize::MAX };
    let mut frame = cp_frame[0];

    for s in find_branch_starts(blanked) {
        while nxt <= s {
            j += 1;
            frame = cp_frame[j];
            nxt = if j + 1 < n_cp { cp_pos[j + 1] } else { usize::MAX };
        }
        counts[frame] += 1;
    }
    counts.into_iter().max().unwrap_or(0)
}

/// Estimate maximum per-function cyclomatic complexity on comment-stripped source.
pub fn estimate_max_function_complexity(cleaned_code: &str, language: &str) -> usize {
    let text = blank_literals(cleaned_code, language);
    if language == "ruby" {
        static RUBY_DEF_RE: OnceLock<Regex> = OnceLock::new();
        let re = RUBY_DEF_RE.get_or_init(|| Regex::new(r"(?m)^[ \t]*def\b").unwrap());
        let mut seg_starts = vec![0usize];
        for m in re.find_iter(&text) {
            seg_starts.push(m.start());
        }
        let frames: Vec<usize> = (0..seg_starts.len()).collect();
        return 1 + max_frame_branches(&text, &seg_starts, &frames, seg_starts.len());
    }
    let (cp_pos, cp_frame, n_frames) = function_change_points(&text, language);
    1 + max_frame_branches(&text, &cp_pos, &cp_frame, n_frames)
}
