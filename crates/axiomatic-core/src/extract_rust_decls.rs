//! Pure Rust item-header parsers (`fn`, `struct`, `trait`, `impl`, `mod`, qualifiers; Layer 2).

use crate::ast_helpers::unwrap_type_name;
use crate::extract_rust_lex::{parse_visibility, skip_generics, slice_span_text, RsTok, TokKind};
use crate::extract_rust_syntax::{extract_rust_params_tokens, RustSelfKind};

/// Parsed signature and body token bounds of a Rust `fn` item.
pub struct ParsedFnSig {
    pub name: String,
    pub params: Vec<(String, String)>,
    pub self_kind: RustSelfKind,
    pub ret_range: Option<(usize, usize)>,
    pub body_bounds: Option<(usize, usize)>,
    pub end_tok: usize,
    pub next_i: usize,
}

/// Parsed field declarations and span bounds of a Rust `struct` item.
pub struct ParsedStruct {
    pub name: String,
    pub fields: Vec<(String, usize, usize, String)>,
    pub end_tok: usize,
    pub next_i: usize,
}

/// Parsed header and body bounds of a Rust `trait` item.
pub struct ParsedTrait {
    pub name: String,
    pub body_bounds: Option<(usize, usize)>,
    pub end_tok: usize,
    pub next_i: usize,
}

/// Parsed header and body bounds of a Rust `impl` block.
pub struct ParsedImpl {
    pub is_trait_impl: bool,
    pub trait_name: String,
    pub trait_tok: usize,
    pub owner_type: String,
    pub body_bounds: Option<(usize, usize)>,
    pub next_i: usize,
}

/// Skip leading Rust item qualifiers (`async`, `unsafe`, `const`, `default`, `extern "C"`).
/// Returns `(keyword_idx, saw_bare_const)`.
pub fn skip_item_qualifiers(toks: &[RsTok], src: &str, i: usize, end: usize) -> (usize, bool) {
    let mut look = i;
    let mut saw_const = toks[i].text(src) == "const";
    while look < end && toks[look].kind == TokKind::Ident {
        match toks[look].text(src) {
            "async" | "unsafe" | "default" => {
                saw_const = false;
                look += 1;
            }
            "const" => look += 1,
            "extern" => {
                saw_const = false;
                look += 1;
                if look < end && toks[look].kind == TokKind::Literal {
                    look += 1;
                }
            }
            _ => break,
        }
    }
    (look, saw_const)
}

/// Parse a Rust `fn` item header and locate its optional `{ body }` token range.
pub fn parse_fn_sig(toks: &[RsTok], src: &str, fn_kw: usize, end: usize) -> ParsedFnSig {
    let name = if fn_kw + 1 < end && toks[fn_kw + 1].kind == TokKind::Ident {
        toks[fn_kw + 1].text(src).to_string()
    } else {
        "<anon>".to_string()
    };
    let mut j = skip_generics(toks, (fn_kw + 2).min(end), end);
    let (params, self_kind) = if j < end && toks[j].kind == TokKind::LParen {
        let pc = toks[j].close as usize;
        if pc < end {
            let res = extract_rust_params_tokens(toks, src, j, pc);
            j = pc + 1;
            res
        } else {
            return ParsedFnSig {
                name, params: Vec::new(), self_kind: RustSelfKind::None,
                ret_range: None, body_bounds: None, end_tok: fn_kw, next_i: end,
            };
        }
    } else {
        (Vec::new(), RustSelfKind::None)
    };
    let mut ret_range = None;
    if j < end && toks[j].kind == TokKind::Arrow {
        let rs = j + 1;
        let mut re = rs;
        while re < end && !matches!(toks[re].kind, TokKind::LBrace | TokKind::Semi) {
            if toks[re].kind == TokKind::Ident && toks[re].text(src) == "where" {
                break;
            }
            if matches!(toks[re].kind, TokKind::LParen | TokKind::LBracket) {
                let c = toks[re].close as usize;
                if c < end { re = c + 1; continue; }
            }
            re += 1;
        }
        ret_range = Some((rs, re));
        j = re;
    }
    while j < end && !matches!(toks[j].kind, TokKind::LBrace | TokKind::Semi) {
        if matches!(toks[j].kind, TokKind::LParen | TokKind::LBracket) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { end };
        } else {
            j += 1;
        }
    }
    let body_bounds = (j < end && toks[j].kind == TokKind::LBrace)
        .then(|| toks[j].close as usize)
        .filter(|&bc| bc < end)
        .map(|bc| (j, bc));
    let end_tok = body_bounds.map(|(_, c)| c).unwrap_or_else(|| j.min(end.saturating_sub(1)));
    let next_i = body_bounds.map(|(_, c)| c + 1).unwrap_or_else(|| (j + 1).min(end));
    ParsedFnSig { name, params, self_kind, ret_range, body_bounds, end_tok, next_i }
}

/// Parse a Rust `struct` declaration and its named field type ranges.
pub fn parse_struct_hdr(toks: &[RsTok], src: &str, kw: usize, end: usize) -> ParsedStruct {
    let name = if kw + 1 < end && toks[kw + 1].kind == TokKind::Ident {
        toks[kw + 1].text(src).to_string()
    } else {
        String::new()
    };
    let mut j = skip_generics(toks, (kw + 2).min(end), end);
    let mut fields = Vec::new();
    let mut end_tok = kw;
    while j < end {
        match toks[j].kind {
            TokKind::Semi => { end_tok = j; j += 1; break; }
            TokKind::LParen => {
                let c = toks[j].close as usize;
                if c < end { end_tok = c; j = c + 1; } else { j = end; break; }
            }
            TokKind::LBrace => {
                let c = toks[j].close as usize;
                if c < end {
                    collect_struct_fields(toks, src, j + 1, c, &mut fields);
                    end_tok = c;
                    j = c + 1;
                } else {
                    j = end;
                }
                break;
            }
            _ => j += 1,
        }
    }
    ParsedStruct { name, fields, end_tok, next_i: j }
}

fn collect_struct_fields(
    toks: &[RsTok],
    src: &str,
    start: usize,
    end: usize,
    out: &mut Vec<(String, usize, usize, String)>,
) {
    let mut i = start;
    while i < end {
        while i < end && toks[i].kind == TokKind::Pound {
            if i + 1 < end && toks[i + 1].kind == TokKind::LBracket {
                let c = toks[i + 1].close as usize;
                i = if c < end { c + 1 } else { end };
            } else {
                break;
            }
        }
        let (_, mut fi) = parse_visibility(toks, src, i, end);
        if fi + 2 < end && toks[fi].kind == TokKind::Ident && toks[fi + 1].kind == TokKind::Colon {
            let fnm = toks[fi].text(src).to_string();
            let (ty_s, mut ty_e, mut angle) = (fi + 2, fi + 2, 0usize);
            while ty_e < end {
                match toks[ty_e].kind {
                    TokKind::Comma if angle == 0 => break,
                    TokKind::LParen | TokKind::LBracket | TokKind::LBrace => {
                        let c = toks[ty_e].close as usize;
                        if c < end { ty_e = c; }
                    }
                    TokKind::Lt => angle += 1,
                    TokKind::Gt => angle = angle.saturating_sub(1),
                    _ => {}
                }
                ty_e += 1;
            }
            let ty = unwrap_type_name(slice_span_text(toks, src, ty_s, ty_e));
            out.push((fnm, ty_s, ty_e, ty));
            fi = if ty_e < end && toks[ty_e].kind == TokKind::Comma { ty_e + 1 } else { ty_e };
        } else {
            while fi < end && toks[fi].kind != TokKind::Comma { fi += 1; }
            if fi < end { fi += 1; }
        }
        i = if fi > i { fi } else { i + 1 };
    }
}

/// Parse a Rust `trait` header and body bounds.
pub fn parse_trait_hdr(toks: &[RsTok], src: &str, kw: usize, end: usize) -> ParsedTrait {
    let name = if kw + 1 < end && toks[kw + 1].kind == TokKind::Ident {
        toks[kw + 1].text(src).to_string()
    } else {
        String::new()
    };
    let mut j = kw + 1;
    while j < end && !matches!(toks[j].kind, TokKind::LBrace | TokKind::Semi) {
        if matches!(toks[j].kind, TokKind::LParen | TokKind::LBracket) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { end };
        } else {
            j += 1;
        }
    }
    let close = if j < end && toks[j].kind == TokKind::LBrace { toks[j].close as usize } else { end };
    let end_tok = if close < end { close } else { j.min(end.saturating_sub(1)) };
    let (body_bounds, next_i) = if close < end { (Some((j + 1, close)), close + 1) } else { (None, (j + 1).min(end)) };
    ParsedTrait { name, body_bounds, end_tok, next_i }
}

/// Parse a Rust `impl` header (`impl Trait for Type` or inherent `impl Type`) and body bounds.
pub fn parse_impl_hdr(toks: &[RsTok], src: &str, kw: usize, end: usize) -> ParsedImpl {
    let mut j = skip_generics(toks, kw + 1, end);
    let hdr_start = j;
    let (mut for_idx, mut where_idx, mut angle) = (None, None, 0usize);
    while j < end && toks[j].kind != TokKind::LBrace {
        match toks[j].kind {
            TokKind::Lt => angle += 1,
            TokKind::Gt => angle = angle.saturating_sub(1),
            TokKind::LParen | TokKind::LBracket => {
                let c = toks[j].close as usize;
                if c < end { j = c; }
            }
            TokKind::Ident if angle == 0 && toks[j].text(src) == "for" && for_idx.is_none() => for_idx = Some(j),
            TokKind::Ident if angle == 0 && toks[j].text(src) == "where" && where_idx.is_none() => where_idx = Some(j),
            _ => {}
        }
        j += 1;
    }
    if j >= end || toks[j].kind != TokKind::LBrace {
        return ParsedImpl {
            is_trait_impl: false, trait_name: String::new(), trait_tok: hdr_start,
            owner_type: String::new(), body_bounds: None, next_i: j,
        };
    }
    let close = toks[j].close as usize;
    if close >= end {
        return ParsedImpl {
            is_trait_impl: false, trait_name: String::new(), trait_tok: hdr_start,
            owner_type: String::new(), body_bounds: None, next_i: end,
        };
    }
    let hdr_end = where_idx.unwrap_or(j);
    let (is_trait_impl, trait_name, owner_type) = if let Some(fi) = for_idx {
        (
            true,
            unwrap_type_name(slice_span_text(toks, src, hdr_start, fi)),
            unwrap_type_name(slice_span_text(toks, src, fi + 1, hdr_end)),
        )
    } else {
        (false, String::new(), unwrap_type_name(slice_span_text(toks, src, hdr_start, hdr_end)))
    };
    ParsedImpl {
        is_trait_impl, trait_name, trait_tok: hdr_start, owner_type,
        body_bounds: Some((j + 1, close)), next_i: close + 1,
    }
}

/// Parse a `const`/`static` item's optional name and return `(Option<name>, next_i)`.
pub fn parse_const_static_hdr(toks: &[RsTok], src: &str, kw: usize, end: usize) -> (Option<String>, usize) {
    let mut n = kw + 1;
    if n < end && toks[n].kind == TokKind::Ident && toks[n].text(src) == "mut" { n += 1; }
    let name = (n < end && toks[n].kind == TokKind::Ident && toks[n].text(src) != "_")
        .then(|| toks[n].text(src).to_string());
    let mut j = kw + 1;
    while j < end && toks[j].kind != TokKind::Semi {
        if matches!(toks[j].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { end };
        } else {
            j += 1;
        }
    }
    (name, if j < end && toks[j].kind == TokKind::Semi { j + 1 } else { j })
}

/// Find the end of a Rust expression/let statement inside a block.
pub fn find_stmt_end(toks: &[RsTok], src: &str, start: usize, end: usize) -> usize {
    let mut i = start;
    while i < end {
        match toks[i].kind {
            TokKind::Semi => return i,
            TokKind::LParen | TokKind::LBracket => {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            }
            TokKind::LBrace => {
                let c = toks[i].close as usize;
                let after = if c < end { c + 1 } else { end };
                let continues = after < end
                    && (matches!(
                        toks[after].kind,
                        TokKind::Dot | TokKind::Question | TokKind::AndAnd | TokKind::OrOr
                            | TokKind::Eq | TokKind::EqEq | TokKind::Ne | TokKind::Other
                    ) || (toks[after].kind == TokKind::Ident && toks[after].text(src) == "else"));
                if continues { i = after; } else { return after; }
            }
            _ => i += 1,
        }
    }
    end
}

/// Count top-level `=>` arms inside a `match { ... }` block.
pub fn count_match_arms(toks: &[RsTok], start: usize, end: usize) -> usize {
    let mut count = 0usize;
    let mut i = start;
    while i < end {
        match toks[i].kind {
            TokKind::FatArrow => { count += 1; i += 1; }
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            }
            _ => i += 1,
        }
    }
    count
}

/// Return true if `toks[i - 1]` ends an expression value (distinguishes binary `||` from 0-arg closure `||`).
pub fn is_expr_value_before(toks: &[RsTok], src: &str, i: usize, start: usize) -> bool {
    if i <= start { return false; }
    let prev = toks[i - 1];
    match prev.kind {
        TokKind::Literal | TokKind::RParen | TokKind::RBracket | TokKind::RBrace | TokKind::Question => true,
        TokKind::Ident => !matches!(
            prev.text(src),
            "if" | "else" | "while" | "for" | "in" | "match" | "return" | "break" | "move" | "ref" | "mut"
        ),
        _ => false,
    }
}

/// Find the closing `|` of a Rust closure parameter list (allows `&&` ref patterns like `|&&c|`, rejects OR-patterns like `| Opt::A |`).
pub fn find_closure_pipe_end(toks: &[RsTok], pipe_i: usize, end: usize) -> Option<usize> {
    let mut j = pipe_i + 1;
    let limit = (pipe_i + 48).min(end);
    let mut saw_colon = false;
    while j < limit {
        match toks[j].kind {
            TokKind::Pipe => return Some(j),
            TokKind::Colon => { saw_colon = true; j += 1; }
            TokKind::Comma => { saw_colon = false; j += 1; }
            TokKind::ColonColon if !saw_colon => return None,
            TokKind::Semi | TokKind::LBrace | TokKind::RBrace | TokKind::FatArrow | TokKind::OrOr => {
                return None;
            }
            TokKind::LParen | TokKind::LBracket => {
                let c = toks[j].close as usize;
                if c < limit { j = c + 1; continue; } else { return None; }
            }
            _ => j += 1,
        }
    }
    None
}

/// Parsed target of a Rust call expression before `(`.
pub enum ParsedCallTarget {
    DotChain(String, Vec<String>, usize),
    ScopedCall(String, String, usize),
}

/// Parse the callee immediately preceding `(` (skipping turbofish `::<...>`).
pub fn parse_call_target(toks: &[RsTok], src: &str, lparen: usize, start: usize) -> Option<ParsedCallTarget> {
    let mut fn_end = lparen;
    if fn_end >= start + 3 && toks[fn_end - 1].kind == TokKind::Gt {
        let (mut k, mut angle) = (fn_end - 1, 1usize);
        while k > start && angle > 0 {
            k -= 1;
            match toks[k].kind { TokKind::Gt => angle += 1, TokKind::Lt => angle -= 1, _ => {} }
        }
        if angle == 0 && k > start && toks[k - 1].kind == TokKind::ColonColon { fn_end = k - 1; }
    }
    if fn_end <= start || toks[fn_end - 1].kind != TokKind::Ident { return None; }
    let tok_idx = fn_end - 1;
    if fn_end >= start + 2 && toks[fn_end - 2].kind == TokKind::Dot {
        let (root, parts, _) = crate::extract_rust_syntax::rust_field_chain_back(toks, src, tok_idx, start)?;
        return Some(ParsedCallTarget::DotChain(root, parts, tok_idx));
    }
    let mut ps = tok_idx;
    while ps >= start + 2 && toks[ps - 1].kind == TokKind::ColonColon && toks[ps - 2].kind == TokKind::Ident {
        ps -= 2;
    }
    let full = slice_span_text(toks, src, ps, fn_end);
    let (q, c) = match full.rsplit_once("::") { Some((q, c)) => (q, c), None => ("", full) };
    if matches!(c, "if" | "while" | "for" | "match" | "return" | "fn" | "Some" | "None" | "Ok" | "Err") {
        return None;
    }
    Some(ParsedCallTarget::ScopedCall(q.to_string(), c.to_string(), tok_idx))
}

/// Extract `(var_name, resolved_type)` from a `let [mut] var [: Type] [= rhs]` statement.
pub fn extract_let_binding(
    toks: &[RsTok],
    src: &str,
    range: (usize, usize),
    owner: &str,
    types: &crate::ast_helpers::TypeEnv,
) -> Option<(String, String)> {
    let (let_i, end) = range;
    let mut i = let_i + 1;
    if i < end && toks[i].kind == TokKind::Ident && toks[i].text(src) == "mut" { i += 1; }
    if i >= end || toks[i].kind != TokKind::Ident { return None; }
    let var = toks[i].text(src);
    i += 1;
    if i < end && toks[i].kind == TokKind::Colon {
        let ts = i + 1;
        let mut te = ts;
        while te < end && toks[te].kind != TokKind::Eq {
            if matches!(toks[te].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
                let c = toks[te].close as usize;
                if c < end { te = c + 1; continue; }
            }
            te += 1;
        }
        let t = unwrap_type_name(slice_span_text(toks, src, ts, te));
        if !t.is_empty() { return Some((var.to_string(), t)); }
        i = te;
    }
    if i < end && toks[i].kind == TokKind::Eq {
        let t = crate::extract_rust_syntax::infer_rust_rhs_tokens(toks, src, (i + 1, end), owner, types)?;
        return Some((var.to_string(), t));
    }
    None
}

/// Locate the `{ open, close }` brace bounds of a `match` block starting after `match`.
pub fn find_match_brace(toks: &[RsTok], after_match: usize, end: usize) -> Option<(usize, usize)> {
    let mut j = after_match;
    while j < end && toks[j].kind != TokKind::LBrace {
        if matches!(toks[j].kind, TokKind::LParen | TokKind::LBracket) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { end };
        } else {
            j += 1;
        }
    }
    if j < end && toks[j].kind == TokKind::LBrace {
        let c = toks[j].close as usize;
        if c < end { return Some((j, c)); }
    }
    None
}

/// Locate the end of a closure body starting at `body_start` (after `|...|` or `||`), skipping optional `-> Ret`.
pub fn locate_closure_body(toks: &[RsTok], mut body_start: usize, end: usize) -> Option<(bool, usize, usize)> {
    if body_start >= end { return None; }
    if toks[body_start].kind == TokKind::Arrow {
        body_start += 1;
        while body_start < end && toks[body_start].kind != TokKind::LBrace {
            if matches!(toks[body_start].kind, TokKind::LParen | TokKind::LBracket) {
                let c = toks[body_start].close as usize;
                body_start = if c < end { c + 1 } else { end };
            } else {
                body_start += 1;
            }
        }
    }
    if body_start < end && toks[body_start].kind == TokKind::LBrace {
        let c = toks[body_start].close as usize;
        return Some((true, body_start + 1, c.min(end)));
    }
    let mut j = body_start;
    while j < end && !matches!(toks[j].kind, TokKind::Comma | TokKind::Semi | TokKind::RParen | TokKind::RBracket | TokKind::RBrace) {
        if matches!(toks[j].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
            let c = toks[j].close as usize;
            j = if c < end { c + 1 } else { end };
        } else {
            j += 1;
        }
    }
    Some((false, body_start, j))
}

/// Parsed guard and RHS token bounds for one `match` arm.
pub struct MatchArmRange {
    pub guard: Option<(usize, usize)>,
    pub is_block: bool,
    pub start: usize,
    pub end: usize,
}

/// Split match-block arms into `MatchArmRange` descriptors.
pub fn split_match_arms(toks: &[RsTok], src: &str, start: usize, end: usize) -> Vec<MatchArmRange> {
    let mut arms = Vec::new();
    let mut i = start;
    while i < end {
        let mut guard_start = None;
        while i < end && toks[i].kind != TokKind::FatArrow {
            if toks[i].kind == TokKind::Ident && toks[i].text(src) == "if" && guard_start.is_none() {
                guard_start = Some(i + 1);
            }
            if matches!(toks[i].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            } else {
                i += 1;
            }
        }
        let guard = guard_start.map(|gs| (gs, i));
        if i >= end {
            if guard.is_some() {
                arms.push(MatchArmRange { guard, is_block: false, start: end, end });
            }
            break;
        }
        i += 1;
        let rhs_start = i;
        if i < end && toks[i].kind == TokKind::LBrace {
            let c = toks[i].close as usize;
            if c < end {
                arms.push(MatchArmRange { guard, is_block: true, start: i + 1, end: c });
                i = c + 1;
                if i < end && toks[i].kind == TokKind::Comma { i += 1; }
                continue;
            }
        }
        while i < end && toks[i].kind != TokKind::Comma {
            if matches!(toks[i].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace) {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            } else {
                i += 1;
            }
        }
        arms.push(MatchArmRange { guard, is_block: false, start: rhs_start, end: i });
        if i < end && toks[i].kind == TokKind::Comma { i += 1; }
    }
    arms
}

/// Find the terminating `;` of a `use ...;` declaration.
pub fn find_use_end(toks: &[RsTok], start: usize, end: usize) -> usize {
    let mut j = start;
    while j < end && toks[j].kind != TokKind::Semi {
        if toks[j].kind == TokKind::LBrace {
            let c = toks[j].close as usize;
            if c < end { j = c + 1; continue; } else { break; }
        }
        j += 1;
    }
    j
}

/// Parse a `mod name { ... }` or `mod name;` header; returns `(next_i, Option<(body_s, body_e)>)`.
pub fn parse_mod_hdr(toks: &[RsTok], kw: usize, end: usize) -> (usize, Option<(usize, usize)>) {
    let mut j = kw + 1;
    if j < end && toks[j].kind == TokKind::Ident { j += 1; }
    if j < end && toks[j].kind == TokKind::LBrace {
        let c = toks[j].close as usize;
        return if c < end { (c + 1, Some((j + 1, c))) } else { (end, None) };
    }
    (if j < end && toks[j].kind == TokKind::Semi { j + 1 } else { j }, None)
}

/// Collect capitalized type path names and token indices in `start..end`.
pub fn collect_type_ident_spans(toks: &[RsTok], src: &str, start: usize, end: usize) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut i = start;
    while i < end {
        if toks[i].kind == TokKind::Ident {
            let ps = i;
            while i + 2 < end && toks[i + 1].kind == TokKind::ColonColon && toks[i + 2].kind == TokKind::Ident {
                i += 2;
            }
            let t = unwrap_type_name(slice_span_text(toks, src, ps, i + 1));
            if !t.is_empty() && t.chars().next().is_some_and(char::is_uppercase) {
                out.push((t, ps));
            }
        }
        i += 1;
    }
    out
}

/// Check if `toks[i]` is a struct literal `Path::Type {` and return `(type_name, start_tok)`.
pub fn parse_struct_lit_path(toks: &[RsTok], src: &str, i: usize, start: usize, end: usize) -> Option<(String, usize)> {
    let w = toks[i].text(src);
    if !w.chars().next().is_some_and(char::is_uppercase) || i + 1 >= end || toks[i + 1].kind != TokKind::LBrace {
        return None;
    }
    let mut ps = i;
    while ps >= start + 2 && toks[ps - 1].kind == TokKind::ColonColon && toks[ps - 2].kind == TokKind::Ident {
        ps -= 2;
    }
    let t = unwrap_type_name(slice_span_text(toks, src, ps, i + 1));
    (!t.is_empty()).then_some((t, ps))
}

/// Body of an item/statement-position brace macro `path::name! { ... }` (not `macro_rules!`).
///
/// Returns `(body_start, body_end, after)`: the token range inside the braces and the index past `}`.
/// Such macros (`cfg_rt! { ... }`, `cfg_if! { ... }`, `thread_local! { ... }`) wrap ordinary items.
pub fn item_brace_macro_body(toks: &[RsTok], src: &str, i: usize, end: usize) -> Option<(usize, usize, usize)> {
    if i >= end || toks[i].kind != TokKind::Ident {
        return None;
    }
    let mut j = i;
    while j + 2 < end && toks[j + 1].kind == TokKind::ColonColon && toks[j + 2].kind == TokKind::Ident {
        j += 2;
    }
    if toks[j].text(src) == "macro_rules" || j + 2 >= end || toks[j + 1].kind != TokKind::Bang {
        return None;
    }
    let open = j + 2;
    if toks[open].kind != TokKind::LBrace {
        return None;
    }
    let close = toks[open].close as usize;
    (close < end && close > open).then_some((open + 1, close, close + 1))
}

/// Check if `toks[i]` starts a Rust macro invocation `name!(...)` (excluding keywords like `if!(...)`).
pub fn skip_macro_invocation(toks: &[RsTok], src: &str, i: usize, end: usize) -> Option<usize> {
    let w = toks[i].text(src);
    if matches!(w, "if" | "while" | "for" | "match" | "return" | "else" | "in" | "break" | "loop" | "let") {
        return None;
    }
    if i + 2 < end && toks[i + 1].kind == TokKind::Bang
        && matches!(toks[i + 2].kind, TokKind::LParen | TokKind::LBracket | TokKind::LBrace)
    {
        let c = toks[i + 2].close as usize;
        return Some(if c < end { c + 1 } else { end });
    }
    None
}
