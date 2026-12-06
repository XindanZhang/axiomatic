//! Pure Rust token-level syntax helpers (use-tree expansion, params, chains, RHS inference, pass-through; Layer 2).

use rustc_hash::FxHashSet as HashSet;

use crate::ast_helpers::{
    format_method_call_type, is_mutating_method, is_readonly_method, unwrap_type_name, TypeEnv,
    CALL_TYPE_PREFIX,
};
use crate::extract_rust_lex::{slice_span_text, RsTok, TokKind};

/// Leaf item expanded from a nested Rust `use` tree.
pub struct RustUseLeaf {
    pub full_path: String,
    pub orig_name: String,
    pub local_name: String,
    pub is_wild: bool,
    pub is_namespace: bool,
}

/// Receiver kind for Rust methods (`&mut self`, `&self`, `self`, or none).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RustSelfKind {
    None,
    SharedRef,
    Mutable,
    Owned,
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    let p = prefix.trim_end_matches(':');
    let s = seg.trim_start_matches(':');
    if p.is_empty() {
        s.to_string()
    } else if s.is_empty() {
        p.to_string()
    } else {
        format!("{p}::{s}")
    }
}

/// Expand any nested Rust `use` tree token range into flat `RustUseLeaf` entries.
pub fn expand_rust_use_tokens(
    toks: &[RsTok],
    src: &str,
    range: (usize, usize),
    prefix: (&str, usize),
    out: &mut Vec<RustUseLeaf>,
) {
    let (mut i, end) = range;
    let (pref, depth) = prefix;
    if depth > 64 || i >= end {
        return;
    }
    if toks[i].kind == TokKind::ColonColon {
        i += 1;
    }
    let mut segs: Vec<&str> = Vec::new();
    while i < end {
        match toks[i].kind {
            TokKind::Ident => {
                let txt = toks[i].text(src);
                if txt == "as" && !segs.is_empty() {
                    let raw_p = segs.join("::");
                    let alias = if i + 1 < end && toks[i + 1].kind == TokKind::Ident {
                        toks[i + 1].text(src)
                    } else {
                        ""
                    };
                    push_use_leaf(pref, &raw_p, Some(alias), out);
                    return;
                }
                segs.push(txt);
                i += 1;
            }
            TokKind::ColonColon => i += 1,
            TokKind::Star => {
                let base = join_rust_path(pref, &segs.join("::"));
                let full = if base.is_empty() { "*".to_string() } else { format!("{base}::*") };
                out.push(RustUseLeaf {
                    full_path: full, orig_name: "*".to_string(), local_name: "*".to_string(),
                    is_wild: true, is_namespace: false,
                });
                return;
            }
            TokKind::LBrace => {
                let close = toks[i].close as usize;
                if close >= end { return; }
                let sub_pref = join_rust_path(pref, &segs.join("::"));
                let mut cur = i + 1;
                while cur < close {
                    let item_start = cur;
                    while cur < close && toks[cur].kind != TokKind::Comma {
                        if toks[cur].kind == TokKind::LBrace {
                            let c2 = toks[cur].close as usize;
                            if c2 < close { cur = c2 + 1; continue; }
                        }
                        cur += 1;
                    }
                    expand_rust_use_tokens(toks, src, (item_start, cur), (&sub_pref, depth + 1), out);
                    if cur < close && toks[cur].kind == TokKind::Comma { cur += 1; }
                }
                return;
            }
            _ => break,
        }
    }
    if !segs.is_empty() {
        push_use_leaf(pref, &segs.join("::"), None, out);
    }
}

fn push_use_leaf(prefix: &str, raw_p: &str, alias: Option<&str>, out: &mut Vec<RustUseLeaf>) {
    if raw_p == "self" {
        if !prefix.is_empty() {
            let orig = prefix.rsplit("::").next().unwrap_or(prefix).to_string();
            let local = alias.filter(|a| !a.is_empty()).unwrap_or(&orig).to_string();
            out.push(RustUseLeaf {
                full_path: prefix.to_string(), orig_name: orig, local_name: local,
                is_wild: false, is_namespace: true,
            });
        }
    } else if !raw_p.is_empty() {
        let full = join_rust_path(prefix, raw_p);
        let orig = full.rsplit("::").next().unwrap_or(&full).to_string();
        let local = alias.filter(|a| !a.is_empty()).unwrap_or(&orig).to_string();
        out.push(RustUseLeaf {
            full_path: full, orig_name: orig, local_name: local,
            is_wild: false, is_namespace: false,
        });
    }
}

/// Extract non-`self` `(param_name, unwrapped_type)` pairs and `RustSelfKind` from `(open..close)`.
pub fn extract_rust_params_tokens(
    toks: &[RsTok],
    src: &str,
    open: usize,
    close: usize,
) -> (Vec<(String, String)>, RustSelfKind) {
    let mut params = Vec::new();
    let mut self_kind = RustSelfKind::None;
    let mut i = open + 1;
    while i < close {
        let p_start = i;
        let mut colon_idx: Option<usize> = None;
        let mut angle = 0usize;
        while i < close {
            match toks[i].kind {
                TokKind::Comma if angle == 0 => break,
                TokKind::Colon if angle == 0 && colon_idx.is_none() => colon_idx = Some(i),
                TokKind::LParen | TokKind::LBracket | TokKind::LBrace => {
                    let c = toks[i].close as usize;
                    if c < close { i = c; }
                }
                TokKind::Lt => angle += 1,
                TokKind::Gt => angle = angle.saturating_sub(1),
                _ => {}
            }
            i += 1;
        }
        let p_end = i;
        if i < close && toks[i].kind == TokKind::Comma { i += 1; }
        if p_start >= p_end { continue; }
        if let Some(ci) = colon_idx {
            let raw_pat = slice_span_text(toks, src, p_start, ci).trim();
            let clean = raw_pat.trim_start_matches("mut ").trim_start_matches("ref ").trim();
            let raw_ty = slice_span_text(toks, src, ci + 1, p_end);
            if clean == "self" {
                self_kind = if raw_pat.starts_with("mut ") || raw_ty.contains("mut ") {
                    RustSelfKind::Mutable
                } else if raw_ty.trim_start().starts_with('&') {
                    RustSelfKind::SharedRef
                } else {
                    RustSelfKind::Owned
                };
            } else {
                params.push((clean.to_string(), unwrap_type_name(raw_ty)));
            }
        } else {
            let txt = slice_span_text(toks, src, p_start, p_end).trim();
            if txt.ends_with("self") {
                self_kind = if txt.contains("mut ") {
                    RustSelfKind::Mutable
                } else if txt.starts_with('&') {
                    RustSelfKind::SharedRef
                } else {
                    RustSelfKind::Owned
                };
            }
        }
    }
    (params, self_kind)
}

/// Return true if a Rust method name mutates interior state through a `&self` receiver.
pub fn is_rust_interior_mut_method(method: &str) -> bool {
    matches!(
        method,
        "borrow_mut" | "try_borrow_mut" | "lock" | "try_lock" | "write" | "try_write"
            | "store" | "swap" | "fetch_add" | "fetch_sub" | "fetch_or" | "fetch_and"
            | "set" | "replace" | "take" | "get_mut"
    )
}

/// Walk backwards from `idx` (inclusive) to parse a Rust field/index chain; returns `(root, parts, start_idx)`.
pub fn rust_field_chain_back(
    toks: &[RsTok],
    src: &str,
    mut idx: usize,
    min_idx: usize,
) -> Option<(String, Vec<String>, usize)> {
    let mut parts = Vec::new();
    for _ in 0..24 {
        while idx > min_idx && matches!(toks[idx].kind, TokKind::Question | TokKind::RBracket | TokKind::RParen) {
            if toks[idx].kind == TokKind::Question {
                idx -= 1;
            } else if toks[idx].kind == TokKind::RBracket {
                let open = toks[idx].close as usize;
                if open <= min_idx || open >= idx { return None; }
                idx = open - 1;
            } else {
                let open = toks[idx].close as usize;
                if open < min_idx || open >= idx { return None; }
                // Never unwrap a function call `foo(...)` as a parenthesized field receiver
                if open > min_idx && matches!(toks[open - 1].kind, TokKind::Ident | TokKind::Gt) {
                    return None;
                }
                if idx > open + 1 { idx -= 1; } else { return None; }
            }
        }
        if toks[idx].kind != TokKind::Ident {
            return None;
        }
        let seg = toks[idx].text(src);
        if idx >= min_idx + 2 && toks[idx - 1].kind == TokKind::Dot {
            parts.push(seg.to_string());
            idx -= 2;
        } else {
            // Walk past leading unary `*` / `(` attached to root
            let mut chain_start = idx;
            while chain_start > min_idx && matches!(toks[chain_start - 1].kind, TokKind::Star | TokKind::LParen) {
                chain_start -= 1;
            }
            parts.reverse();
            return Some((seg.to_string(), parts, chain_start));
        }
    }
    None
}

/// Walk forward from `i` to parse a Rust field/index chain (`obj.items[i].buf`).
pub fn rust_field_chain_fwd(
    toks: &[RsTok],
    src: &str,
    mut i: usize,
    end: usize,
) -> Option<(String, Vec<String>, usize)> {
    while i < end && matches!(toks[i].kind, TokKind::Star | TokKind::LParen | TokKind::And) {
        i += 1;
    }
    if i >= end || toks[i].kind != TokKind::Ident {
        return None;
    }
    let root = toks[i].text(src).to_string();
    i += 1;
    let mut parts = Vec::new();
    while i < end && parts.len() < 16 {
        if toks[i].kind == TokKind::Dot && i + 1 < end && toks[i + 1].kind == TokKind::Ident {
            parts.push(toks[i + 1].text(src).to_string());
            i += 2;
        } else if toks[i].kind == TokKind::LBracket {
            let c = toks[i].close as usize;
            if c < end { i = c + 1; } else { break; }
        } else if matches!(toks[i].kind, TokKind::Question | TokKind::RParen) {
            i += 1;
        } else {
            break;
        }
    }
    Some((root, parts, i))
}

fn unwrap_rhs_wrappers(toks: &[RsTok], src: &str, mut s: usize, mut e: usize) -> (usize, usize) {
    while s < e && matches!(toks[s].kind, TokKind::And | TokKind::Star) {
        s += 1;
        if s < e && toks[s].kind == TokKind::Ident && toks[s].text(src) == "mut" { s += 1; }
    }
    for _ in 0..8 {
        while s < e && toks[e - 1].kind == TokKind::Question { e -= 1; }
        if s + 2 <= e && toks[s].kind == TokKind::LParen && toks[s].close as usize == e - 1 {
            s += 1;
            e -= 1;
            continue;
        }
        if s + 2 <= e && toks[e - 2].kind == TokKind::Dot && toks[e - 1].kind == TokKind::Ident && toks[e - 1].text(src) == "await" {
            e -= 2;
            continue;
        }
        if s + 3 <= e && toks[e - 1].kind == TokKind::RParen {
            let open = toks[e - 1].close as usize;
            if open >= s + 2 && toks[open - 1].kind == TokKind::Ident && toks[open - 2].kind == TokKind::Dot
                && matches!(toks[open - 1].text(src), "unwrap" | "expect" | "ok" | "as_mut" | "as_ref")
            {
                e = open - 2;
                continue;
            }
        }
        break;
    }
    (s, e)
}

/// Infer a Rust `let` RHS token slice's concrete struct type or `@call:<target>` sentinel.
pub fn infer_rust_rhs_tokens(
    toks: &[RsTok],
    src: &str,
    range: (usize, usize),
    owner: &str,
    types: &TypeEnv,
) -> Option<String> {
    let (s, e) = unwrap_rhs_wrappers(toks, src, range.0, range.1);
    if s >= e { return None; }
    if toks[e - 1].kind == TokKind::RBrace {
        let open = toks[e - 1].close as usize;
        if open > s && open < e {
            let t = unwrap_type_name(slice_span_text(toks, src, s, open));
            return (!t.is_empty()).then_some(t);
        }
    }
    if toks[e - 1].kind != TokKind::RParen { return None; }
    let open = toks[e - 1].close as usize;
    if open <= s || open >= e { return None; }
    let mut fn_end = open;
    if fn_end >= s + 3 && toks[fn_end - 1].kind == TokKind::Gt {
        if let Some(cc) = (s..fn_end).rev().find(|&k| toks[k].kind == TokKind::ColonColon) {
            if cc + 1 < fn_end && toks[cc + 1].kind == TokKind::Lt { fn_end = cc; }
        }
    }
    if fn_end > s && toks[s..fn_end].iter().all(|t| matches!(t.kind, TokKind::Ident | TokKind::ColonColon)) {
        let txt = slice_span_text(toks, src, s, fn_end).trim();
        return (!txt.is_empty()).then(|| format!("{CALL_TYPE_PREFIX}{txt}"));
    }
    let (root, parts, cs) = rust_field_chain_back(toks, src, fn_end - 1, s)?;
    if cs == s && parts.len() == 1 {
        let own_ov = (root == "self").then_some(owner);
        return format_method_call_type(types, &root, own_ov, ("::", &parts[0]));
    }
    None
}

fn classify_pt_callee(
    toks: &[RsTok],
    src: &str,
    callee_range: (usize, usize),
    param_names: &HashSet<String>,
    is_inherent_method: bool,
) -> Option<(String, bool, Option<String>)> {
    let (s, args_open) = callee_range;
    let callee_txt = slice_span_text(toks, src, s, args_open).trim();
    if callee_txt.is_empty() { return None; }
    let is_path = toks[s..args_open].iter().all(|t| matches!(t.kind, TokKind::Ident | TokKind::ColonColon));
    if is_path {
        return Some((callee_txt.to_string(), false, None));
    }
    let (root, ps, chain_start) = rust_field_chain_back(toks, src, args_open - 1, s)?;
    if chain_start != s || ps.is_empty() { return None; }
    if root == "self" {
        if !is_inherent_method || ps.len() < 2 { return None; }
        let method = ps.last().map(String::as_str).unwrap_or("");
        if is_mutating_method("rust", method) || is_readonly_method(method) { return None; }
        return Some((callee_txt.to_string(), true, None));
    }
    let recv_param = (param_names.contains(&root) && ps.len() == 1).then_some(root);
    Some((callee_txt.to_string(), false, recv_param))
}

fn verify_pt_args(
    toks: &[RsTok],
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
        while ai < end && toks[ai].kind != TokKind::Comma {
            if matches!(toks[ai].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
                let c = toks[ai].close as usize;
                if c < end { ai = c + 1; continue; } else { return None; }
            }
            ai += 1;
        }
        let a_end = ai;
        if ai < end && toks[ai].kind == TokKind::Comma { ai += 1; }
        if a_start >= a_end { continue; }
        let mut p = a_start;
        while p < a_end && toks[p].kind == TokKind::And {
            p += 1;
            if p < a_end && toks[p].kind == TokKind::Ident && toks[p].text(src) == "mut" { p += 1; }
        }
        if p + 1 != a_end || toks[p].kind != TokKind::Ident { return None; }
        let id = toks[p].text(src);
        if !param_names.contains(id) || !seen.insert(id.to_string()) { return None; }
        total_args += 1;
    }
    Some((total_args, seen.len()))
}

/// Detect whether a Rust function/method token body `{ open..close }` is a trivial 1:1 pass-through call.
pub fn check_rust_pass_through_tokens(
    toks: &[RsTok],
    src: &str,
    body_range: (usize, usize),
    param_names: &HashSet<String>,
    is_inherent_method: bool,
) -> Option<String> {
    let (mut s, mut e) = (body_range.0 + 1, body_range.1);
    if s >= e { return None; }
    if toks[e - 1].kind == TokKind::Semi { e -= 1; }
    let mut k = s;
    while k < e {
        if toks[k].kind == TokKind::Semi { return None; }
        if matches!(toks[k].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
            let c = toks[k].close as usize;
            if c < e { k = c + 1; continue; } else { return None; }
        }
        k += 1;
    }
    if s < e && toks[s].kind == TokKind::Ident && toks[s].text(src) == "return" { s += 1; }
    if s + 2 <= e && toks[e - 2].kind == TokKind::Dot && toks[e - 1].kind == TokKind::Ident && toks[e - 1].text(src) == "await" {
        e -= 2;
    }
    if s >= e || toks[e - 1].kind != TokKind::RParen { return None; }
    let args_open = toks[e - 1].close as usize;
    if args_open <= s || args_open >= e { return None; }

    let (callee_txt, is_self_field, recv_param) =
        classify_pt_callee(toks, src, (s, args_open), param_names, is_inherent_method)?;
    let (total_args, seen_len) = verify_pt_args(toks, src, (args_open + 1, e - 1), param_names, recv_param)?;
    let expected = param_names.len();
    if (expected == 0 && !is_self_field) || total_args != expected || seen_len != expected {
        return None;
    }
    Some(callee_txt)
}
