//! Pure-Rust Go byte-slice lexer with automatic-semicolon newline markers (Layer 1).

/// Compact Go token kind with automatic-semicolon newline markers.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GoTokKind {
    Ident,
    Str,
    Lit,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Semi,
    Comma,
    Dot,
    Ellipsis,
    Colon,
    ColonEq,
    Eq,
    EqEq,
    Ne,
    AssignOp,
    IncDec,
    AndAnd,
    OrOr,
    Star,
    And,
    Other,
}

/// Zero-copy Go token slice with precomputed delimiter match and preceding-newline flag.
#[derive(Copy, Clone, Debug)]
pub struct GoTok {
    pub kind: GoTokKind,
    pub start: u32,
    pub end: u32,
    pub close: u32,
    pub nl_before: bool,
}

impl GoTok {
    #[inline]
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start as usize..self.end as usize]
    }
}

#[inline]
pub fn go_slice_text<'a>(toks: &[GoTok], src: &'a str, s: usize, e: usize) -> &'a str {
    if s >= e || e > toks.len() {
        ""
    } else {
        &src[toks[s].start as usize..toks[e - 1].end as usize]
    }
}

/// Strip surrounding double or raw backtick quotes from a Go import path literal.
pub fn strip_go_quotes(s: &str) -> &str {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('`') && t.ends_with('`'))) {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// Return true if a Go token triggers automatic semicolon insertion at a following newline.
#[inline]
pub fn go_can_end_stmt(k: GoTokKind) -> bool {
    matches!(
        k,
        GoTokKind::Ident | GoTokKind::Str | GoTokKind::Lit | GoTokKind::RParen | GoTokKind::RBracket | GoTokKind::RBrace | GoTokKind::IncDec
    )
}

/// Lex Go source in one pure-Rust pass (skipping `//` & `/* */` comments and pairing delimiters).
pub fn lex_go(src: &str) -> Vec<GoTok> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out: Vec<GoTok> = Vec::with_capacity(n / 5 + 16);
    let mut i = 0usize;
    let mut nl_before = false;

    while i < n {
        let b = bytes[i];
        if b == b'\n' { nl_before = true; i += 1; continue; }
        if matches!(b, b' ' | b'\t' | b'\r') { i += 1; continue; }
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' { i += 1; }
            continue;
        }
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' { nl_before = true; }
                i += 1;
            }
            i = (i + 2).min(n);
            continue;
        }
        let start = i;
        let (kind, next_i) = scan_go_token(bytes, i);
        out.push(GoTok { kind, start: start as u32, end: next_i as u32, close: u32::MAX, nl_before });
        nl_before = false;
        i = next_i;
    }
    pair_go_delims(&mut out);
    out
}

fn scan_go_token(b: &[u8], i: usize) -> (GoTokKind, usize) {
    let n = b.len();
    let c = b[i];
    if c == b'"' || c == b'\'' {
        let mut j = i + 1;
        while j < n && b[j] != c && b[j] != b'\n' {
            if b[j] == b'\\' && j + 1 < n { j += 2; } else { j += 1; }
        }
        let end = if j < n && b[j] == c { j + 1 } else { j };
        return (if c == b'"' { GoTokKind::Str } else { GoTokKind::Lit }, end);
    }
    if c == b'`' {
        let mut j = i + 1;
        while j < n && b[j] != b'`' { j += 1; }
        return (GoTokKind::Str, if j < n { j + 1 } else { j });
    }
    if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
        let mut j = i + 1;
        while j < n && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] >= 0x80) { j += 1; }
        return (GoTokKind::Ident, j);
    }
    if c.is_ascii_digit() {
        let mut j = i + 1;
        while j < n && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'.') { j += 1; }
        return (GoTokKind::Lit, j);
    }
    scan_go_punct(b, i)
}

fn scan_go_punct(b: &[u8], i: usize) -> (GoTokKind, usize) {
    let n = b.len();
    let c = b[i];
    let c1 = if i + 1 < n { b[i + 1] } else { 0 };
    let c2 = if i + 2 < n { b[i + 2] } else { 0 };
    match (c, c1) {
        (b'(', _) => (GoTokKind::LParen, i + 1),
        (b')', _) => (GoTokKind::RParen, i + 1),
        (b'[', _) => (GoTokKind::LBracket, i + 1),
        (b']', _) => (GoTokKind::RBracket, i + 1),
        (b'{', _) => (GoTokKind::LBrace, i + 1),
        (b'}', _) => (GoTokKind::RBrace, i + 1),
        (b';', _) => (GoTokKind::Semi, i + 1),
        (b',', _) => (GoTokKind::Comma, i + 1),
        (b'.', b'.') if c2 == b'.' => (GoTokKind::Ellipsis, i + 3),
        (b'.', _) => (GoTokKind::Dot, i + 1),
        (b':', b'=') => (GoTokKind::ColonEq, i + 2),
        (b':', _) => (GoTokKind::Colon, i + 1),
        (b'=', b'=') => (GoTokKind::EqEq, i + 2),
        (b'=', _) => (GoTokKind::Eq, i + 1),
        (b'!', b'=') => (GoTokKind::Ne, i + 2),
        (b'&', b'&') => (GoTokKind::AndAnd, i + 2),
        (b'|', b'|') => (GoTokKind::OrOr, i + 2),
        (b'+', b'+') | (b'-', b'-') => (GoTokKind::IncDec, i + 2),
        (b'&', b'^') if c2 == b'=' => (GoTokKind::AssignOp, i + 3),
        (b'<', b'<') | (b'>', b'>') if c2 == b'=' => (GoTokKind::AssignOp, i + 3),
        (b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^', b'=') => (GoTokKind::AssignOp, i + 2),
        (b'*', _) => (GoTokKind::Star, i + 1),
        (b'&', _) => (GoTokKind::And, i + 1),
        _ => (GoTokKind::Other, i + 1),
    }
}

fn pair_go_delims(toks: &mut [GoTok]) {
    let mut stack: Vec<(GoTokKind, usize)> = Vec::new();
    for i in 0..toks.len() {
        match toks[i].kind {
            GoTokKind::LParen | GoTokKind::LBracket | GoTokKind::LBrace => stack.push((toks[i].kind, i)),
            GoTokKind::RParen | GoTokKind::RBracket | GoTokKind::RBrace => {
                let want = match toks[i].kind {
                    GoTokKind::RParen => GoTokKind::LParen,
                    GoTokKind::RBracket => GoTokKind::LBracket,
                    _ => GoTokKind::LBrace,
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
