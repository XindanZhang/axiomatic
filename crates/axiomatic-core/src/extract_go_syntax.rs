//! Pure-Rust Go syntax/declaration helpers over `extract_go_lex` token streams (Layer 2).

use rustc_hash::FxHashSet as HashSet;

use crate::ast_helpers::{
    format_method_call_type, is_mutating_method, is_readonly_method, unwrap_type_name, TypeEnv,
    CALL_TYPE_PREFIX,
};
pub use crate::extract_go_lex::{
    go_can_end_stmt, go_slice_text, lex_go, strip_go_quotes, GoTok, GoTokKind,
};

/// Parse a Go `import` declaration (single or grouped `import ( ... )`), returning `(specs, next_i)`.
/// Each spec is `(path, alias, start_tok_idx)`.
pub fn collect_go_import_entries(
    toks: &[GoTok],
    src: &str,
    i: usize,
    end: usize,
) -> (Vec<(String, String, usize)>, usize) {
    let mut specs = Vec::new();
    let parse_one = |mut cur: usize, lim: usize, out: &mut Vec<(String, String, usize)>| -> usize {
        while cur < lim && toks[cur].kind == GoTokKind::Semi { cur += 1; }
        if cur >= lim { return lim; }
        let start = cur;
        let mut alias = String::new();
        if cur + 1 < lim && matches!(toks[cur].kind, GoTokKind::Ident | GoTokKind::Dot) && toks[cur + 1].kind == GoTokKind::Str {
            alias = toks[cur].text(src).to_string();
            cur += 1;
        }
        if cur < lim && toks[cur].kind == GoTokKind::Str {
            let path = strip_go_quotes(toks[cur].text(src)).to_string();
            if !path.is_empty() { out.push((path, alias, start)); }
            return cur + 1;
        }
        cur + 1
    };
    if i < end && toks[i].kind == GoTokKind::LParen {
        let close = toks[i].close as usize;
        if close < end {
            let mut cur = i + 1;
            while cur < close { cur = parse_one(cur, close, &mut specs); }
            return (specs, close + 1);
        }
        return (specs, end);
    }
    let next = parse_one(i, end, &mut specs);
    (specs, next)
}

/// Parse package-level `var` / `const` declarations (single or grouped), returning `(names_with_tok, next_i)`.
pub fn collect_go_pkg_var_names(
    toks: &[GoTok],
    src: &str,
    i: usize,
    end: usize,
) -> (Vec<(String, usize)>, usize) {
    let mut names = Vec::new();
    let parse_one = |mut cur: usize, lim: usize, out: &mut Vec<(String, usize)>| -> usize {
        while cur < lim && toks[cur].kind == GoTokKind::Semi { cur += 1; }
        if cur >= lim { return lim; }
        let e = find_go_stmt_end(toks, cur, lim);
        let mut k = cur;
        while k < e && toks[k].kind == GoTokKind::Ident {
            let nm = toks[k].text(src);
            if nm != "_" { out.push((nm.to_string(), k)); }
            k += 1;
            if k < e && toks[k].kind == GoTokKind::Comma { k += 1; } else { break; }
        }
        if e < lim && toks[e].kind == GoTokKind::Semi { e + 1 } else { e.max(cur + 1) }
    };
    if i < end && toks[i].kind == GoTokKind::LParen {
        let close = toks[i].close as usize;
        if close < end {
            let mut cur = i + 1;
            while cur < close { cur = parse_one(cur, close, &mut names); }
            return (names, close + 1);
        }
        return (names, end);
    }
    let next = parse_one(i, end, &mut names);
    (names, next)
}

fn skip_go_func_type(toks: &[GoTok], src: &str, mut i: usize, end: usize) -> usize {
    if i < end && toks[i].kind == GoTokKind::LParen {
        let c = toks[i].close as usize;
        i = if c < end { c + 1 } else { return end };
    }
    if i < end && !toks[i].nl_before {
        if toks[i].kind == GoTokKind::LParen {
            let c = toks[i].close as usize;
            return if c < end { c + 1 } else { end };
        }
        if !matches!(toks[i].kind, GoTokKind::Comma | GoTokKind::RParen | GoTokKind::LBrace | GoTokKind::Semi | GoTokKind::Eq) {
            return skip_go_type(toks, src, i, end);
        }
    }
    i
}

/// Skip a Go type expression starting at `i` (up to `end`), returning the token index immediately after it.
pub fn skip_go_type(toks: &[GoTok], src: &str, mut i: usize, end: usize) -> usize {
    while i < end {
        match toks[i].kind {
            GoTokKind::Star | GoTokKind::Ellipsis => i += 1,
            GoTokKind::LBracket => {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { return end };
            }
            GoTokKind::Other if toks[i].text(src) == "<" => i += 1,
            GoTokKind::Ident => match toks[i].text(src) {
                "map" => {
                    i += 1;
                    if i < end && toks[i].kind == GoTokKind::LBracket {
                        let c = toks[i].close as usize;
                        i = if c < end { c + 1 } else { return end };
                    }
                }
                "chan" => i += 1,
                "struct" | "interface" => {
                    i += 1;
                    if i < end && toks[i].kind == GoTokKind::LBrace {
                        let c = toks[i].close as usize;
                        return if c < end { c + 1 } else { end };
                    }
                    return i;
                }
                "func" => return skip_go_func_type(toks, src, i + 1, end),
                _ => {
                    i += 1;
                    if i + 1 < end && toks[i].kind == GoTokKind::Dot && toks[i + 1].kind == GoTokKind::Ident {
                        i += 2;
                    }
                    if i < end && toks[i].kind == GoTokKind::LBracket {
                        let c = toks[i].close as usize;
                        if c < end { i = c + 1; }
                    }
                    return i;
                }
            },
            _ => break,
        }
    }
    i
}

/// Extract grouped `(param_name, unwrapped_type)` pairs from a Go `(open..close)` parameter list.
pub fn extract_go_params_tokens(toks: &[GoTok], src: &str, open: usize, close: usize) -> Vec<(String, String)> {
    let mut items: Vec<(Vec<String>, String)> = Vec::new();
    let mut cur_names: Vec<String> = Vec::new();
    let mut i = open + 1;
    while i < close {
        let p_start = i;
        let mut p_end = i;
        while p_end < close && toks[p_end].kind != GoTokKind::Comma {
            if matches!(toks[p_end].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
                let c = toks[p_end].close as usize;
                if c < close { p_end = c + 1; continue; }
            }
            p_end += 1;
        }
        if p_start < p_end {
            // Single ident without type -> grouped parameter name waiting for a following typed param (or unnamed type if last!)
            if p_start + 1 == p_end && toks[p_start].kind == GoTokKind::Ident {
                cur_names.push(toks[p_start].text(src).to_string());
            } else if toks[p_start].kind == GoTokKind::Ident
                && p_start + 1 < p_end
                && !matches!(toks[p_start].text(src), "map" | "chan" | "func" | "struct" | "interface")
                && toks[p_start + 1].kind != GoTokKind::Dot
                && toks[p_start + 1].kind != GoTokKind::LBracket
            {
                cur_names.push(toks[p_start].text(src).to_string());
                let ty = unwrap_type_name(go_slice_text(toks, src, p_start + 1, p_end));
                items.push((std::mem::take(&mut cur_names), ty));
            } else {
                // Flush any preceding single-ident entries as unnamed types (e.g. `(int, *Foo)`)
                for nm in cur_names.drain(..) {
                    items.push((Vec::new(), unwrap_type_name(&nm)));
                }
                let ty = unwrap_type_name(go_slice_text(toks, src, p_start, p_end));
                items.push((Vec::new(), ty));
            }
        }
        i = if p_end < close && toks[p_end].kind == GoTokKind::Comma { p_end + 1 } else { p_end };
    }
    for nm in cur_names {
        items.push((Vec::new(), unwrap_type_name(&nm)));
    }
    let mut out = Vec::new();
    for (names, ty) in items {
        if names.is_empty() {
            out.push((String::new(), ty));
        } else {
            for nm in names {
                out.push((nm, ty.clone()));
            }
        }
    }
    out
}

/// Return true if a Go receiver parameter list `(open..close)` uses a pointer receiver (`*Type`).
pub fn is_go_pointer_receiver_tokens(toks: &[GoTok], open: usize, close: usize) -> bool {
    toks[open + 1..close].iter().any(|t| t.kind == GoTokKind::Star)
}

/// Walk backwards from `idx` (inclusive) to parse a Go selector/index chain (`q.Items[0].Buf`); returns `(root, parts, start_idx)`.
pub fn go_selector_chain_back(
    toks: &[GoTok],
    src: &str,
    mut idx: usize,
    min_idx: usize,
) -> Option<(String, Vec<String>, usize)> {
    let mut parts = Vec::new();
    for _ in 0..24 {
        while idx > min_idx && matches!(toks[idx].kind, GoTokKind::RBracket | GoTokKind::RParen) {
            let open = toks[idx].close as usize;
            if open < min_idx || open >= idx { return None; }
            if toks[idx].kind == GoTokKind::RBracket {
                if open == min_idx { return None; }
                idx = open - 1;
            } else {
                if open > min_idx && toks[open - 1].kind == GoTokKind::Ident { return None; }
                if idx > open + 1 { idx -= 1; } else { return None; }
            }
        }
        if toks[idx].kind != GoTokKind::Ident { return None; }
        let seg = toks[idx].text(src);
        if idx >= min_idx + 2 && toks[idx - 1].kind == GoTokKind::Dot {
            parts.push(seg.to_string());
            idx -= 2;
        } else {
            let mut cs = idx;
            while cs > min_idx && matches!(toks[cs - 1].kind, GoTokKind::Star | GoTokKind::LParen) { cs -= 1; }
            parts.reverse();
            return Some((seg.to_string(), parts, cs));
        }
    }
    None
}

/// Infer a Go expression's concrete type (`&Queue{}`, `Queue{}`, `NewX()`, `recv.Get()`) from token range `(s, e)`.
pub fn infer_go_expr_tokens(
    toks: &[GoTok],
    src: &str,
    range: (usize, usize),
    types: &TypeEnv,
    owner_recv: (&str, &str),
) -> Option<String> {
    let (mut s, e) = range;
    while s < e && matches!(toks[s].kind, GoTokKind::And | GoTokKind::Star) { s += 1; }
    if s >= e { return None; }
    if toks[e - 1].kind == GoTokKind::RBrace {
        let open = toks[e - 1].close as usize;
        if open > s && open < e {
            let t = unwrap_type_name(go_slice_text(toks, src, s, open));
            return (!t.is_empty()).then_some(t);
        }
    }
    if toks[e - 1].kind != GoTokKind::RParen { return None; }
    let open = toks[e - 1].close as usize;
    if open <= s || open >= e { return None; }
    if open == s + 1 && toks[s].kind == GoTokKind::Ident {
        let nm = toks[s].text(src);
        return (!nm.is_empty()).then(|| format!("{CALL_TYPE_PREFIX}{nm}"));
    }
    let (root, parts, cs) = go_selector_chain_back(toks, src, open - 1, s)?;
    if cs == s && parts.len() == 1 {
        let (owner, recv_var) = owner_recv;
        let own_ov = (!recv_var.is_empty() && root == recv_var).then_some(owner);
        return format_method_call_type(types, &root, own_ov, (".", &parts[0]));
    }
    None
}

/// Detect whether a Go function/method token body `{ open..close }` is a trivial 1:1 forwarding pass-through call.
pub fn check_go_pass_through_tokens(
    toks: &[GoTok],
    src: &str,
    body_range: (usize, usize),
    param_names: &HashSet<String>,
    recv_name: Option<&str>,
) -> Option<String> {
    let (mut s, mut e) = (body_range.0 + 1, body_range.1);
    while s < e && toks[s].kind == GoTokKind::Semi { s += 1; }
    while e > s && toks[e - 1].kind == GoTokKind::Semi { e -= 1; }
    if s >= e { return None; }
    // Must be a single statement (no internal top-level `;` or ASI newline break)
    let mut k = s;
    while k < e {
        if k > s && (toks[k].kind == GoTokKind::Semi || (toks[k].nl_before && go_can_end_stmt(toks[k - 1].kind))) {
            return None;
        }
        if matches!(toks[k].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
            let c = toks[k].close as usize;
            if c < e { k = c + 1; continue; } else { return None; }
        }
        k += 1;
    }
    if toks[s].kind == GoTokKind::Ident && toks[s].text(src) == "return" { s += 1; }
    if s >= e || toks[e - 1].kind != GoTokKind::RParen { return None; }
    let args_open = toks[e - 1].close as usize;
    if args_open <= s || args_open >= e { return None; }

    let (callee_txt, is_recv_field, recv_param) =
        classify_go_pt_callee(toks, src, (s, args_open), param_names, recv_name)?;
    let (total_args, seen_len) = verify_go_pt_args(toks, src, (args_open + 1, e - 1), param_names, recv_param)?;
    let expected = param_names.len();
    if (expected == 0 && !is_recv_field) || total_args != expected || seen_len != expected {
        return None;
    }
    Some(callee_txt)
}

fn classify_go_pt_callee(
    toks: &[GoTok],
    src: &str,
    range: (usize, usize),
    param_names: &HashSet<String>,
    recv_name: Option<&str>,
) -> Option<(String, bool, Option<String>)> {
    let (s, args_open) = range;
    let callee_txt = go_slice_text(toks, src, s, args_open).trim();
    if callee_txt.is_empty() { return None; }
    if args_open == s + 1 && toks[s].kind == GoTokKind::Ident {
        return Some((callee_txt.to_string(), false, None));
    }
    let (root, ps, cs) = go_selector_chain_back(toks, src, args_open - 1, s)?;
    if cs != s || ps.is_empty() { return None; }
    if recv_name == Some(root.as_str()) {
        if ps.len() < 2 { return None; }
        let method = ps.last().map(String::as_str).unwrap_or("");
        if is_mutating_method("go", method) || is_readonly_method(method) { return None; }
        return Some((callee_txt.to_string(), true, None));
    }
    let recv_param = (param_names.contains(&root) && ps.len() == 1).then_some(root);
    Some((callee_txt.to_string(), false, recv_param))
}

fn verify_go_pt_args(
    toks: &[GoTok],
    src: &str,
    arg_range: (usize, usize),
    param_names: &HashSet<String>,
    recv_param: Option<String>,
) -> Option<(usize, usize)> {
    let mut seen: HashSet<String> = HashSet::default();
    let mut total_args = 0usize;
    if let Some(rp) = recv_param {
        seen.insert(rp);
        total_args += 1;
    }
    let (mut ai, end) = arg_range;
    while ai < end {
        let a_start = ai;
        while ai < end && toks[ai].kind != GoTokKind::Comma {
            if matches!(toks[ai].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
                let c = toks[ai].close as usize;
                if c < end { ai = c + 1; continue; } else { return None; }
            }
            ai += 1;
        }
        let mut a_end = ai;
        if ai < end && toks[ai].kind == GoTokKind::Comma { ai += 1; }
        if a_start >= a_end { continue; }
        if a_end > a_start + 1 && toks[a_end - 1].kind == GoTokKind::Ellipsis { a_end -= 1; }
        if a_start + 1 != a_end || toks[a_start].kind != GoTokKind::Ident { return None; }
        let id = toks[a_start].text(src);
        if !param_names.contains(id) || !seen.insert(id.to_string()) { return None; }
        total_args += 1;
    }
    Some((total_args, seen.len()))
}

/// Parsed signature and body bounds of a Go top-level function or method.
pub struct ParsedGoFunc {
    pub is_method: bool,
    pub owner: String,
    pub recv_var: String,
    pub is_ptr_recv: bool,
    pub name: String,
    pub params: Vec<(String, String)>,
    pub res_range: (usize, usize),
    pub body_bounds: Option<(usize, usize)>,
    pub end_tok: usize,
    pub next_i: usize,
}

/// Parse a Go `func [(recv)] Name[T](params) [result] { body }` header.
pub fn parse_go_func_sig(toks: &[GoTok], src: &str, kw: usize, end: usize) -> Option<ParsedGoFunc> {
    let mut i = kw + 1;
    let (mut is_method, mut owner, mut recv_var, mut is_ptr_recv) = (false, String::new(), String::new(), false);
    if i < end && toks[i].kind == GoTokKind::LParen {
        let rc = toks[i].close as usize;
        if rc >= end { return None; }
        is_method = true;
        is_ptr_recv = is_go_pointer_receiver_tokens(toks, i, rc);
        if let Some((rn, rt)) = extract_go_params_tokens(toks, src, i, rc).into_iter().next() {
            if !rt.is_empty() {
                owner = rt;
                recv_var = rn;
            }
        }
        i = rc + 1;
    }
    if i >= end || toks[i].kind != GoTokKind::Ident { return None; }
    let name = toks[i].text(src).to_string();
    i += 1;
    if i < end && toks[i].kind == GoTokKind::LBracket {
        let c = toks[i].close as usize;
        if c < end { i = c + 1; } else { return None; }
    }
    let params = if i < end && toks[i].kind == GoTokKind::LParen {
        let pc = toks[i].close as usize;
        if pc >= end { return None; }
        let p = extract_go_params_tokens(toks, src, i, pc);
        i = pc + 1;
        p
    } else {
        Vec::new()
    };
    let res_start = i;
    while i < end && toks[i].kind != GoTokKind::LBrace && !toks[i].nl_before {
        if matches!(toks[i].kind, GoTokKind::LParen | GoTokKind::LBracket) {
            let c = toks[i].close as usize;
            i = if c < end { c + 1 } else { end };
        } else {
            i += 1;
        }
    }
    let res_end = i;
    let body_bounds = (i < end && toks[i].kind == GoTokKind::LBrace)
        .then(|| toks[i].close as usize)
        .filter(|&bc| bc < end)
        .map(|bc| (i, bc));
    let end_tok = body_bounds.map(|(_, c)| c).unwrap_or_else(|| i.saturating_sub(1).max(kw));
    let next_i = body_bounds.map(|(_, c)| c + 1).unwrap_or(i);
    Some(ParsedGoFunc {
        is_method, owner, recv_var, is_ptr_recv, name, params,
        res_range: (res_start, res_end), body_bounds, end_tok, next_i,
    })
}

/// Find the end of a Go statement inside a block (respecting `;` and ASI newlines).
pub fn find_go_stmt_end(toks: &[GoTok], start: usize, end: usize) -> usize {
    let mut i = start;
    while i < end {
        if i > start && toks[i].nl_before && go_can_end_stmt(toks[i - 1].kind) { return i; }
        match toks[i].kind {
            GoTokKind::Semi => return i,
            GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace => {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            }
            _ => i += 1,
        }
    }
    end
}

/// Find the first top-level token matching `target` in `s..e`.
pub fn find_go_top_level(toks: &[GoTok], s: usize, e: usize, target: GoTokKind) -> Option<usize> {
    let mut i = s;
    while i < e {
        if toks[i].kind == target { return Some(i); }
        if matches!(toks[i].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
            let c = toks[i].close as usize;
            i = if c < e { c + 1 } else { e };
        } else {
            i += 1;
        }
    }
    None
}

/// Split `s..e` by top-level commas.
pub fn split_go_commas(toks: &[GoTok], s: usize, e: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = s;
    while i < e {
        let cur_s = i;
        while i < e && toks[i].kind != GoTokKind::Comma {
            if matches!(toks[i].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
                let c = toks[i].close as usize;
                i = if c < e { c + 1 } else { e };
            } else {
                i += 1;
            }
        }
        if cur_s < i { out.push((cur_s, i)); }
        if i < e && toks[i].kind == GoTokKind::Comma { i += 1; }
    }
    out
}

/// Parsed field lines inside a Go `struct { ... }` block: `(field_names, type_start, type_end, unwrapped_type)`.
pub fn parse_go_struct_fields(
    toks: &[GoTok],
    src: &str,
    start: usize,
    end: usize,
) -> Vec<(Vec<String>, usize, usize, String)> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        while i < end && toks[i].kind == GoTokKind::Semi { i += 1; }
        if i >= end { break; }
        let fs = i;
        let mut fe = i + 1;
        while fe < end && toks[fe].kind != GoTokKind::Semi && !toks[fe].nl_before {
            if matches!(toks[fe].kind, GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace) {
                let c = toks[fe].close as usize;
                if c < end { fe = c + 1; continue; }
            }
            fe += 1;
        }
        let mut line_end = fe;
        if line_end > fs && toks[line_end - 1].kind == GoTokKind::Str { line_end -= 1; }
        let mut k = fs;
        let mut fnames = Vec::new();
        while k < line_end && toks[k].kind == GoTokKind::Ident {
            if k + 1 < line_end && toks[k + 1].kind == GoTokKind::Comma {
                fnames.push(toks[k].text(src).to_string());
                k += 2;
            } else {
                break;
            }
        }
        if k < line_end && toks[k].kind == GoTokKind::Ident && k + 1 < line_end
            && !matches!(toks[k + 1].kind, GoTokKind::Dot | GoTokKind::LBracket)
        {
            fnames.push(toks[k].text(src).to_string());
            let ty_s = k + 1;
            let ty = unwrap_type_name(go_slice_text(toks, src, ty_s, line_end));
            out.push((fnames, ty_s, line_end, ty));
        } else {
            out.push((Vec::new(), fs, line_end, String::new()));
        }
        i = fe;
    }
    out
}

/// Collect Go type reference spans `(qual, callee, tok_idx)` from a type token range `start..end`.
pub fn collect_go_type_spans(toks: &[GoTok], src: &str, start: usize, end: usize) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        if toks[i].kind == GoTokKind::Ident {
            let w = toks[i].text(src);
            if matches!(w, "map" | "chan" | "func" | "struct" | "interface") { i += 1; continue; }
            if i + 2 < end && toks[i + 1].kind == GoTokKind::Dot && toks[i + 2].kind == GoTokKind::Ident {
                let t = unwrap_type_name(go_slice_text(toks, src, i, i + 3));
                let (q, c) = match t.rsplit_once('.') { Some((q, c)) => (q, c), None => ("", t.as_str()) };
                out.push((q.to_string(), c.to_string(), i));
                i += 3;
                continue;
            }
            let t = unwrap_type_name(w);
            if !t.is_empty() { out.push((String::new(), t, i)); }
        }
        i += 1;
    }
    out
}

/// Local `(var, type)` bindings and optional explicit type range from one Go statement.
pub type GoLocalBindings = (Vec<(String, String)>, Option<(usize, usize)>);

/// Extract local variable `(name, inferred_type)` bindings and optional explicit type range from a Go statement.
pub fn parse_go_local_bindings(
    toks: &[GoTok],
    src: &str,
    range: (usize, usize),
    types: &TypeEnv,
    owner_recv: (&str, &str),
) -> GoLocalBindings {
    let (s, e) = range;
    let mut out = Vec::new();
    if s >= e { return (out, None); }
    if toks[s].kind == GoTokKind::Ident && toks[s].text(src) == "var" {
        let mut k = s + 1;
        let mut names = Vec::new();
        while k < e && toks[k].kind == GoTokKind::Ident {
            names.push(toks[k].text(src).to_string());
            k += 1;
            if k < e && toks[k].kind == GoTokKind::Comma { k += 1; } else { break; }
        }
        let eq = (k..e).find(|&idx| toks[idx].kind == GoTokKind::Eq);
        let ty_end = eq.unwrap_or(e);
        let explicit = (k < ty_end).then_some((k, ty_end));
        let mut ty = if k < ty_end { unwrap_type_name(go_slice_text(toks, src, k, ty_end)) } else { String::new() };
        if ty.is_empty() {
            if let Some(eq_i) = eq {
                ty = infer_go_expr_tokens(toks, src, (eq_i + 1, e), types, owner_recv).unwrap_or_default();
            }
        }
        if !ty.is_empty() { for nm in names { out.push((nm, ty.clone())); } }
        return (out, explicit);
    }
    if let Some(ce) = find_go_top_level(toks, s, e, GoTokKind::ColonEq) {
        let lhs: Vec<&str> = (s..ce).filter(|&k| toks[k].kind == GoTokKind::Ident).map(|k| toks[k].text(src)).collect();
        for (l, (rs, re)) in lhs.into_iter().zip(split_go_commas(toks, ce + 1, e)) {
            if let Some(ty) = infer_go_expr_tokens(toks, src, (rs, re), types, owner_recv) {
                out.push((l.to_string(), ty));
            }
        }
    }
    (out, None)
}

/// Locate the `{ open, close }` block of an anonymous Go `func(...) { ... }` literal starting after `func`.
pub fn find_go_func_lit_body(toks: &[GoTok], mut j: usize, end: usize) -> Option<(usize, usize)> {
    if j >= end || toks[j].kind != GoTokKind::LParen {
        return None;
    }
    let pc = toks[j].close as usize;
    if pc >= end { return None; }
    j = pc + 1;
    while j < end && toks[j].kind != GoTokKind::LBrace {
        if toks[j].nl_before
            || matches!(
                toks[j].kind,
                GoTokKind::RParen | GoTokKind::RBracket | GoTokKind::RBrace
                    | GoTokKind::Semi | GoTokKind::Comma | GoTokKind::Eq | GoTokKind::ColonEq
                    | GoTokKind::EqEq | GoTokKind::Ne | GoTokKind::AndAnd | GoTokKind::OrOr
            )
        {
            return None;
        }
        if matches!(toks[j].kind, GoTokKind::LParen | GoTokKind::LBracket) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { return None };
        } else {
            j += 1;
        }
    }
    if j < end && toks[j].kind == GoTokKind::LBrace {
        let c = toks[j].close as usize;
        if c < end { return Some((j, c)); }
    }
    None
}
