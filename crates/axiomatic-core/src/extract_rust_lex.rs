//! Pure-Rust `ra-ap-rustc_lexer` tokenizer and stateless token navigation helpers (Layer 1).

use ra_ap_rustc_lexer::{FrontmatterAllowed, TokenKind};

/// Compact token kind with merged 2-char/3-char Rust operators.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TokKind {
    Ident,
    Lifetime,
    Literal,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Semi,
    Comma,
    Dot,
    DotDot,
    Colon,
    ColonColon,
    Arrow,
    FatArrow,
    Pound,
    Bang,
    Question,
    And,
    AndAnd,
    Pipe,
    OrOr,
    Eq,
    EqEq,
    Ne,
    Lt,
    Gt,
    AssignOp,
    Star,
    Other,
}

/// Zero-copy token slice with precomputed matching delimiter index (`close`).
#[derive(Copy, Clone, Debug)]
pub struct RsTok {
    pub kind: TokKind,
    pub start: u32,
    pub end: u32,
    pub close: u32,
}

impl RsTok {
    #[inline]
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start as usize..self.end as usize]
    }
}

/// Attribute flags extracted from stacked `#[...]` items preceding a Rust declaration.
pub struct RustAttrFlags {
    pub cfg_test: bool,
    pub ffi_or_inline: bool,
}

#[inline]
pub fn slice_span_text<'a>(toks: &[RsTok], src: &'a str, s: usize, e: usize) -> &'a str {
    if s >= e || e > toks.len() {
        ""
    } else {
        &src[toks[s].start as usize..toks[e - 1].end as usize]
    }
}

/// Lex Rust source into a compact, comment-free token stream with merged operators and matched delimiters.
pub fn lex_rust(src: &str) -> Vec<RsTok> {
    let mut out: Vec<RsTok> = Vec::with_capacity(src.len() / 5 + 16);
    let mut pos: u32 = 0;

    for t in ra_ap_rustc_lexer::tokenize(src, FrontmatterAllowed::No) {
        let start = pos;
        pos += t.len;
        let end = pos;
        let kind = match t.kind {
            TokenKind::Whitespace
            | TokenKind::LineComment { .. }
            | TokenKind::BlockComment { .. }
            | TokenKind::Frontmatter { .. } => continue,
            TokenKind::Ident | TokenKind::RawIdent | TokenKind::ForcedKeywordIdent => TokKind::Ident,
            TokenKind::Lifetime { .. } | TokenKind::RawLifetime => TokKind::Lifetime,
            TokenKind::Literal { .. } => TokKind::Literal,
            TokenKind::OpenParen => TokKind::LParen,
            TokenKind::CloseParen => TokKind::RParen,
            TokenKind::OpenBracket => TokKind::LBracket,
            TokenKind::CloseBracket => TokKind::RBracket,
            TokenKind::OpenBrace => TokKind::LBrace,
            TokenKind::CloseBrace => TokKind::RBrace,
            TokenKind::Semi => TokKind::Semi,
            TokenKind::Comma => TokKind::Comma,
            TokenKind::Dot => TokKind::Dot,
            TokenKind::Colon => TokKind::Colon,
            TokenKind::Pound => TokKind::Pound,
            TokenKind::Bang => TokKind::Bang,
            TokenKind::Question => TokKind::Question,
            TokenKind::And => TokKind::And,
            TokenKind::Or => TokKind::Pipe,
            TokenKind::Eq => TokKind::Eq,
            TokenKind::Lt => TokKind::Lt,
            TokenKind::Gt => TokKind::Gt,
            TokenKind::Star => TokKind::Star,
            _ => TokKind::Other,
        };
        if let Some(prev) = out.last_mut() {
            if prev.end == start {
                if let Some(mk) = merge_adjacent_tok(prev.kind, kind, src, prev.start, end) {
                    prev.kind = mk;
                    prev.end = end;
                    continue;
                }
            }
        }
        out.push(RsTok { kind, start, end, close: u32::MAX });
    }
    pair_delimiters(&mut out);
    out
}

fn merge_adjacent_tok(a: TokKind, b: TokKind, src: &str, a_start: u32, b_end: u32) -> Option<TokKind> {
    let s = &src[a_start as usize..b_end as usize];
    match (a, b) {
        (TokKind::Colon, TokKind::Colon) => Some(TokKind::ColonColon),
        (TokKind::Dot, TokKind::Dot) => Some(TokKind::DotDot),
        (TokKind::And, TokKind::And) => Some(TokKind::AndAnd),
        (TokKind::Pipe, TokKind::Pipe) => Some(TokKind::OrOr),
        (TokKind::Eq, TokKind::Eq) => Some(TokKind::EqEq),
        (TokKind::Eq, TokKind::Gt) => Some(TokKind::FatArrow),
        (TokKind::Bang, TokKind::Eq) => Some(TokKind::Ne),
        (TokKind::Other, TokKind::Gt) if s == "->" => Some(TokKind::Arrow),
        (TokKind::And | TokKind::Pipe | TokKind::Star, TokKind::Eq) => Some(TokKind::AssignOp),
        (TokKind::Other, TokKind::Eq) if matches!(s, "+=" | "-=" | "/=" | "%=" | "^=" | "<<=" | ">>=") => {
            Some(TokKind::AssignOp)
        }
        _ => None,
    }
}

fn pair_delimiters(toks: &mut [RsTok]) {
    let mut stack: Vec<(TokKind, usize)> = Vec::new();
    for i in 0..toks.len() {
        match toks[i].kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => stack.push((toks[i].kind, i)),
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                let want = match toks[i].kind {
                    TokKind::RParen => TokKind::LParen,
                    TokKind::RBracket => TokKind::LBracket,
                    _ => TokKind::LBrace,
                };
                if let Some(pos) = stack.iter().rposition(|&(k, _)| k == want) {
                    let (_, open_i) = stack[pos];
                    toks[open_i].close = i as u32;
                    toks[i].close = open_i as u32;
                    stack.truncate(pos);
                }
            }
            _ => {}
        }
    }
}

/// Skip balanced `<...>` generic arguments/parameters if `toks[i]` is `<`.
pub fn skip_generics(toks: &[RsTok], i: usize, end: usize) -> usize {
    if i >= end || toks[i].kind != TokKind::Lt {
        return i;
    }
    let mut j = i + 1;
    let mut depth = 1usize;
    while j < end && depth > 0 {
        match toks[j].kind {
            TokKind::Lt => depth += 1,
            TokKind::Gt => depth -= 1,
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => {
                let c = toks[j].close as usize;
                if c < end { j = c; } else { return i; }
            }
            TokKind::Semi => return i,
            _ => {}
        }
        j += 1;
    }
    if depth == 0 { j } else { i }
}

/// Inspect stacked Rust `#[...]` byte ranges for `cfg(test)` and FFI/inline exemptions.
pub fn parse_rust_attrs(attr_spans: &[(u32, u32)], src: &str) -> RustAttrFlags {
    let mut cfg_test = false;
    let mut ffi_or_inline = false;
    for &(s, e) in attr_spans {
        let compact: String = src[s as usize..e as usize]
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if compact.contains("cfg(test)")
            || compact.contains("cfg(all(test,")
            || compact.contains("cfg(any(test,")
            || compact == "#[test]"
        {
            cfg_test = true;
        }
        if compact.contains("pyfunction")
            || compact.contains("pymethods")
            || compact.contains("pyclass")
            || compact.contains("pymodule")
            || compact.contains("inline")
            || compact.contains("no_mangle")
        {
            ffi_or_inline = true;
        }
    }
    RustAttrFlags { cfg_test, ffi_or_inline }
}

/// Parse optional `pub` / `pub(...)` visibility modifier; returns `(is_non_self_pub, next_idx)`.
pub fn parse_visibility(toks: &[RsTok], src: &str, i: usize, end: usize) -> (bool, usize) {
    if i >= end || toks[i].kind != TokKind::Ident || toks[i].text(src) != "pub" {
        return (false, i);
    }
    if i + 1 < end && toks[i + 1].kind == TokKind::LParen {
        let close = toks[i + 1].close as usize;
        if close < end {
            return (slice_span_text(toks, src, i + 2, close).trim() != "self", close + 1);
        }
    }
    (true, i + 1)
}

/// Skip an item declaration (`...;` or `... { ... }`) in O(1) across matched blocks.
pub fn skip_item(toks: &[RsTok], mut i: usize, end: usize) -> usize {
    while i < end {
        match toks[i].kind {
            TokKind::Semi => return i + 1,
            TokKind::LBrace => {
                let c = toks[i].close as usize;
                return if c < end { c + 1 } else { end };
            }
            TokKind::LParen | TokKind::LBracket => {
                let c = toks[i].close as usize;
                i = if c < end { c + 1 } else { end };
            }
            _ => i += 1,
        }
    }
    end
}
