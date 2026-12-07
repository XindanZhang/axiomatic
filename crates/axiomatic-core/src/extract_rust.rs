//! Pure-Rust recursive-descent extractor over `ra-ap-rustc_lexer` token streams (Layer 3).

use rustc_hash::FxHashSet as HashSet;

use crate::ast_helpers::{finalize_file_semantics, unwrap_type_name_with_self, RefDeduper, TypeEnv};
use crate::extract_rust_decls::{
    collect_type_ident_spans, count_match_arms, extract_let_binding, find_closure_pipe_end,
    find_match_brace, find_stmt_end, find_use_end, is_expr_value_before, item_brace_macro_body, locate_closure_body,
    parse_call_target, parse_const_static_hdr, parse_fn_sig, parse_impl_hdr, parse_mod_hdr,
    parse_struct_hdr, parse_struct_lit_path, parse_trait_hdr, skip_item_qualifiers,
    skip_macro_invocation, split_match_arms, ParsedCallTarget,
};
use crate::extract_rust_lex::{
    lex_rust, parse_rust_attrs, parse_visibility, skip_item, slice_span_text, RsTok, RustAttrFlags,
    TokKind,
};
use crate::extract_rust_syntax::{
    check_rust_pass_through_tokens, expand_rust_use_tokens, is_rust_interior_mut_method,
    rust_field_chain_back, rust_field_chain_fwd, RustSelfKind,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::{count_lines, LineLocator};
use crate::semantic_types::{
    FieldAccessSite, FileSemantics, ImportBinding, ReExportSpec, SymbolDef, SymbolRef,
};

const MAX_AST_DEPTH: usize = 256;

#[derive(Copy, Clone)]
struct RsWalkEnv<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    in_trait_impl: bool,
    depth: usize,
}

struct SubBlockTask {
    start: usize,
    end: usize,
    owner: String,
    in_trait_impl: bool,
}

struct RustExtractor<'a> {
    rel_path: &'a str,
    src: &'a str,
    toks: Vec<RsTok>,
    loc: LineLocator,
    include_tests: bool,
    imports: Vec<RawImportData>,
    smells: Vec<CodeSmellData>,
    sem: FileSemantics,
    types: TypeEnv,
    seen_refs: RefDeduper,
    stateful_types: HashSet<String>,
    pub_s: usize,
    priv_s: usize,
    abst_s: usize,
    conc_s: usize,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    cur_fn_interior_mut: bool,
}

impl<'a> RustExtractor<'a> {
    fn new(rel_path: &'a str, src: &'a str, include_tests: bool) -> Self {
        Self {
            rel_path, src, toks: lex_rust(src), loc: LineLocator::new(src), include_tests,
            imports: Vec::new(), smells: Vec::new(),
            sem: FileSemantics { has_ast_semantics: true, ..FileSemantics::default() },
            types: TypeEnv::default(), seen_refs: RefDeduper::default(),
            stateful_types: HashSet::default(),
            pub_s: 0, priv_s: 0, abst_s: 0, conc_s: 0,
            total_cc: 1, fn_scope_cc: Vec::new(), max_params: 0, cur_fn_interior_mut: false,
        }
    }

    #[inline]
    fn line_of(&self, tok_idx: usize) -> usize {
        self.loc.line_at(self.toks[tok_idx].start as usize)
    }

    #[inline]
    fn span_lines(&self, start_tok: usize, end_tok: usize) -> usize {
        let s = self.loc.line_at(self.toks[start_tok].start as usize);
        let e = self.loc.line_at(self.toks[end_tok].end.saturating_sub(1) as usize);
        e.saturating_sub(s) + 1
    }

    #[inline]
    fn txt(&self, i: usize) -> &'a str {
        self.toks[i].text(self.src)
    }

    fn add_cc(&mut self, scope: i32, inc: usize) {
        self.total_cc += inc;
        if scope >= 0 { self.fn_scope_cc[scope as usize] += inc; }
    }

    fn record_ref(&mut self, caller: &str, qual: &str, callee: &str, kind: &str, line: usize) {
        if caller.is_empty() || callee.is_empty() { return; }
        if self.seen_refs.insert(caller, qual, callee) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(), qualifier: qual.to_string(),
                callee: callee.to_string(), ref_kind: kind.to_string(), line,
            });
        }
    }

    fn walk_block(&mut self, start: usize, end: usize, env: &RsWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH || start >= end { return; }
        let mark = self.types.mark();
        let mut attrs: Vec<(u32, u32)> = Vec::new();
        let mut i = start;
        while i < end {
            if self.toks[i].kind == TokKind::Pound {
                if i + 2 < end && self.toks[i + 1].kind == TokKind::Bang && self.toks[i + 2].kind == TokKind::LBracket {
                    let c = self.toks[i + 2].close as usize;
                    i = if c < end { c + 1 } else { end };
                    continue;
                }
                if i + 1 < end && self.toks[i + 1].kind == TokKind::LBracket {
                    let c = self.toks[i + 1].close as usize;
                    if c < end { attrs.push((self.toks[i].start, self.toks[c].end)); i = c + 1; continue; }
                }
            }
            if self.toks[i].kind == TokKind::Semi { attrs.clear(); i += 1; continue; }
            let flags = parse_rust_attrs(&attrs, self.src);
            attrs.clear();
            let item_start = i;
            let (is_pub, kw_i) = parse_visibility(&self.toks, self.src, i, end);
            if !self.include_tests && flags.cfg_test {
                i = skip_item(&self.toks, kw_i, end);
                continue;
            }
            if let Some((body_s, body_e, after)) = item_brace_macro_body(&self.toks, self.src, item_start, end) {
                // Walk wrapped items in place: imports, fns and types inside `cfg_*! { ... }` are real code.
                let inner_env = RsWalkEnv { depth: env.depth + 1, ..*env };
                self.walk_block(body_s, body_e, &inner_env);
                i = if after < end && self.toks[after].kind == TokKind::Semi { after + 1 } else { after };
                continue;
            }
            if let Some((next_i, sub_opt)) = self.parse_item_hdr((item_start, kw_i, end), is_pub, &flags, env) {
                if let Some(sub) = sub_opt {
                    let next_env = RsWalkEnv {
                        scope: -1, caller: &sub.owner, owner: &sub.owner,
                        in_trait_impl: sub.in_trait_impl, depth: env.depth + 1,
                    };
                    self.walk_block(sub.start, sub.end, &next_env);
                }
                i = next_i;
                continue;
            }
            let stmt_end = find_stmt_end(&self.toks, self.src, item_start, end);
            if self.toks[item_start].kind == TokKind::Ident && self.txt(item_start) == "let" {
                self.collect_let_type(item_start, stmt_end, env.owner);
            }
            let child_env = RsWalkEnv { depth: env.depth + 1, ..*env };
            self.walk_expr_range(item_start, stmt_end, &child_env);
            i = if stmt_end < end && self.toks[stmt_end].kind == TokKind::Semi { stmt_end + 1 } else { stmt_end };
            if i <= item_start { i = item_start + 1; }
        }
        self.types.rollback(mark);
    }

    fn parse_item_hdr(
        &mut self,
        span: (usize, usize, usize),
        is_pub: bool,
        flags: &RustAttrFlags,
        env: &RsWalkEnv<'_>,
    ) -> Option<(usize, Option<SubBlockTask>)> {
        let (item_start, mut i, end) = span;
        if i >= end || self.toks[i].kind != TokKind::Ident { return None; }
        let kw0 = self.txt(i);
        let (kw_i, saw_const) = if matches!(kw0, "async" | "unsafe" | "const" | "default" | "extern") {
            let (look, sc) = skip_item_qualifiers(&self.toks, self.src, i, end);
            if look >= end || self.toks[look].kind != TokKind::Ident {
                if kw0 == "extern" && look < end && self.toks[look].kind == TokKind::LBrace {
                    let c = self.toks[look].close as usize;
                    return Some((if c < end { c + 1 } else { end }, None));
                }
                return sc.then(|| (self.extract_const_static(item_start, i, end, is_pub), None));
            }
            (look, sc)
        } else {
            (i, false)
        };
        match self.txt(kw_i) {
            "use" => Some((self.extract_use(item_start, kw_i, end, is_pub), None)),
            "struct" => Some((self.extract_struct((item_start, kw_i, end), is_pub, env.depth), None)),
            "enum" => Some((self.extract_simple_type((item_start, kw_i, end), is_pub, "enum"), None)),
            "trait" => Some(self.register_trait((item_start, kw_i, end), is_pub)),
            "type" => Some((self.extract_simple_type((item_start, kw_i, end), is_pub, "type_alias"), None)),
            "static" => Some((self.extract_const_static(item_start, kw_i, end, is_pub), None)),
            "impl" => Some(self.register_impl(kw_i, end)),
            "mod" => Some(self.register_mod(kw_i, end, env)),
            "fn" => Some((self.extract_fn((item_start, kw_i, end), is_pub, flags, env), None)),
            "macro_rules" if kw_i + 1 < end && self.toks[kw_i + 1].kind == TokKind::Bang => {
                i = kw_i + 2;
                if i < end && self.toks[i].kind == TokKind::Ident { i += 1; }
                Some((skip_item(&self.toks, i, end), None))
            }
            _ => saw_const.then(|| (self.extract_const_static(item_start, i, end, is_pub), None)),
        }
    }

    fn extract_use(&mut self, item_start: usize, use_kw: usize, end: usize, is_pub: bool) -> usize {
        let j = find_use_end(&self.toks, use_kw + 1, end);
        let line = self.line_of(item_start);
        let mut leaves = Vec::new();
        expand_rust_use_tokens(&self.toks, self.src, (use_kw + 1, j), ("", 0), &mut leaves);
        for leaf in leaves {
            self.imports.push(RawImportData {
                raw_target: leaf.full_path.clone(), line, kind: "use".to_string(),
                is_wildcard: leaf.is_wild,
                imported_names: if leaf.is_wild { Vec::new() } else { vec![leaf.orig_name.clone()] },
            });
            self.sem.import_bindings.push(ImportBinding {
                raw_target: leaf.full_path.clone(), orig_name: leaf.orig_name.clone(),
                local_name: leaf.local_name.clone(), is_namespace: leaf.is_namespace,
                is_type_only: false, is_wildcard: leaf.is_wild, line,
            });
            if is_pub {
                self.sem.reexports.push(ReExportSpec {
                    raw_target: leaf.full_path.clone(), orig_name: leaf.orig_name,
                    exported_name: leaf.local_name, is_wildcard: leaf.is_wild, is_type_only: false, line,
                });
            }
            if leaf.is_wild {
                self.smells.push(CodeSmellData {
                    kind: "wildcard-import".to_string(), file: self.rel_path.to_string(), line,
                    symbol: leaf.full_path.clone(),
                    detail: format!("Glob import `use {};` obscures symbol provenance.", leaf.full_path),
                    connascence_level: "static".to_string(),
                });
            }
        }
        if j < end && self.toks[j].kind == TokKind::Semi { j + 1 } else { j }
    }

    fn extract_const_static(&mut self, item_start: usize, kw: usize, end: usize, is_pub: bool) -> usize {
        let (name, next_i) = parse_const_static_hdr(&self.toks, self.src, kw, end);
        if is_pub {
            self.pub_s += 1;
            if let Some(nm) = name {
                self.sem.symbols.push(SymbolDef {
                    name: nm, kind: "const".to_string(), is_public: true,
                    is_dto: true, line: self.line_of(item_start), complexity: 1, ..SymbolDef::default()
                });
            }
        }
        next_i
    }

    fn extract_struct(&mut self, span: (usize, usize, usize), is_pub: bool, depth: usize) -> usize {
        let (item_start, kw, end) = span;
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.conc_s += 1;
        let ps = parse_struct_hdr(&self.toks, self.src, kw, end);
        let (mut fields, mut field_types) = (Vec::with_capacity(ps.fields.len()), Vec::new());
        for (fnm, ty_s, ty_e, ty) in ps.fields {
            self.collect_type_refs_range(ty_s, ty_e, &ps.name, depth + 1);
            fields.push(fnm.clone());
            if !ty.is_empty() { field_types.push((fnm, ty)); }
        }
        if !ps.name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name: ps.name, kind: "struct".to_string(), is_public: is_pub, is_dto: true,
                fields, field_types, line: self.line_of(item_start), complexity: 1,
                body_lines: self.span_lines(item_start, ps.end_tok), ..SymbolDef::default()
            });
        }
        ps.next_i
    }

    fn extract_simple_type(&mut self, span: (usize, usize, usize), is_pub: bool, kind: &str) -> usize {
        let (item_start, kw, end) = span;
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        if kind == "enum" { self.conc_s += 1; }
        let name = if kw + 1 < end && self.toks[kw + 1].kind == TokKind::Ident {
            self.txt(kw + 1).to_string()
        } else {
            String::new()
        };
        let next = skip_item(&self.toks, kw + 1, end);
        let end_tok = next.saturating_sub(1).max(item_start);
        if !name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name, kind: kind.to_string(), is_public: is_pub, is_dto: true,
                line: self.line_of(item_start), complexity: 1,
                body_lines: self.span_lines(item_start, end_tok), ..SymbolDef::default()
            });
        }
        next
    }

    fn register_trait(&mut self, span: (usize, usize, usize), is_pub: bool) -> (usize, Option<SubBlockTask>) {
        let (item_start, kw, end) = span;
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.abst_s += 1;
        let pt = parse_trait_hdr(&self.toks, self.src, kw, end);
        if !pt.name.is_empty() {
            self.sem.symbols.push(SymbolDef {
                name: pt.name.clone(), kind: "trait".to_string(), is_public: is_pub, is_abstract: true,
                is_dto: true, line: self.line_of(item_start), complexity: 1,
                body_lines: self.span_lines(item_start, pt.end_tok), ..SymbolDef::default()
            });
        }
        let sub = pt.body_bounds.map(|(s, e)| SubBlockTask { start: s, end: e, owner: pt.name, in_trait_impl: true });
        (pt.next_i, sub)
    }

    fn register_impl(&mut self, kw: usize, end: usize) -> (usize, Option<SubBlockTask>) {
        let pi = parse_impl_hdr(&self.toks, self.src, kw, end);
        if pi.is_trait_impl && !pi.owner_type.is_empty() && !pi.trait_name.is_empty() {
            let (q, c) = split_rust_qual(&pi.trait_name);
            self.record_ref(&pi.owner_type, q, c, "inherit", self.line_of(pi.trait_tok));
        }
        let sub = pi.body_bounds.map(|(s, e)| SubBlockTask {
            start: s, end: e, owner: pi.owner_type, in_trait_impl: pi.is_trait_impl,
        });
        (pi.next_i, sub)
    }

    fn register_mod(&self, kw: usize, end: usize, env: &RsWalkEnv<'_>) -> (usize, Option<SubBlockTask>) {
        let (next_i, body) = parse_mod_hdr(&self.toks, kw, end);
        let sub = body.map(|(s, e)| SubBlockTask {
            start: s, end: e, owner: env.owner.to_string(), in_trait_impl: env.in_trait_impl,
        });
        (next_i, sub)
    }

    fn extract_fn(&mut self, span: (usize, usize, usize), is_pub: bool, flags: &RustAttrFlags, env: &RsWalkEnv<'_>) -> usize {
        let (item_start, fn_kw, end) = span;
        let in_impl = !env.owner.is_empty();
        if !env.in_trait_impl {
            if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
            self.conc_s += 1;
        }
        let sig = parse_fn_sig(&self.toks, self.src, fn_kw, end);
        let has_self = sig.self_kind != RustSelfKind::None;
        if in_impl && !env.in_trait_impl && has_self { self.stateful_types.insert(env.owner.to_string()); }
        let pcount = sig.params.len();
        if pcount > self.max_params { self.max_params = pcount; }
        let line = self.line_of(item_start);
        if pcount >= 6 {
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(), file: self.rel_path.to_string(), line,
                symbol: sig.name.clone(),
                detail: format!("Function `{}` takes {pcount} parameters (Connascence of Position); pass a config struct.", sig.name),
                connascence_level: "static".to_string(),
            });
        }
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let mark = self.types.mark();
        let full_caller = if in_impl { format!("{}.{}", env.owner, sig.name) } else { sig.name.clone() };
        for (pn, pt) in &sig.params {
            if !pn.is_empty() && !pt.is_empty() {
                self.types.insert(pn.clone(), pt.clone());
                let (q, c) = split_rust_qual(pt);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }
        let return_type = sig.ret_range.map(|(rs, re)| {
            self.collect_type_refs_range(rs, re, &full_caller, env.depth + 1);
            unwrap_type_name_with_self(slice_span_text(&self.toks, self.src, rs, re), env.owner)
        }).unwrap_or_default();

        let prev_mut = self.cur_fn_interior_mut;
        self.cur_fn_interior_mut = false;
        if let Some((bo, bc)) = sig.body_bounds {
            let body_env = RsWalkEnv {
                scope: new_scope, caller: &full_caller, owner: env.owner,
                in_trait_impl: env.in_trait_impl, depth: env.depth + 1,
            };
            self.walk_block(bo + 1, bc, &body_env);
        }
        let interior_mut = self.cur_fn_interior_mut;
        self.cur_fn_interior_mut = prev_mut;
        self.types.rollback(mark);

        let own_cc = self.fn_scope_cc[new_scope as usize];
        let pnames: HashSet<String> = sig.params.into_iter().map(|(n, _)| n).collect();
        let pt = if is_pub && !env.in_trait_impl && !flags.ffi_or_inline && own_cc == 1
            && !matches!(sig.name.as_str(), "new" | "default" | "from" | "into" | "main")
        {
            sig.body_bounds.and_then(|br| check_rust_pass_through_tokens(&self.toks, self.src, br, &pnames, in_impl && has_self))
        } else {
            None
        };
        let mutates_self = if in_impl && has_self {
            match sig.self_kind {
                RustSelfKind::Mutable => Some(true),
                RustSelfKind::SharedRef | RustSelfKind::Owned => sig.body_bounds.map(|_| interior_mut),
                RustSelfKind::None => None,
            }
        } else {
            None
        };
        self.sem.symbols.push(SymbolDef {
            name: sig.name, kind: if in_impl { "method" } else { "fn" }.to_string(),
            owner: env.owner.to_string(), is_public: is_pub && !env.in_trait_impl,
            is_pass_through: pt.is_some(), delegate_target: pt.unwrap_or_default(),
            return_type, mutates_self, param_count: pcount, line, complexity: own_cc,
            body_lines: self.span_lines(item_start, sig.end_tok), ..SymbolDef::default()
        });
        sig.next_i
    }

    fn collect_type_refs_range(&mut self, start: usize, end: usize, caller: &str, depth: usize) {
        if depth > MAX_AST_DEPTH || caller.is_empty() { return; }
        for (t, ps) in collect_type_ident_spans(&self.toks, self.src, start, end) {
            let (q, c) = split_rust_qual(&t);
            self.record_ref(caller, q, c, "type_ref", self.line_of(ps));
        }
    }

    fn collect_let_type(&mut self, let_i: usize, end: usize, owner: &str) {
        if let Some((var, ty)) = extract_let_binding(&self.toks, self.src, (let_i, end), owner, &self.types) {
            self.types.insert(var, ty);
        }
    }

    fn walk_expr_range(&mut self, start: usize, end: usize, env: &RsWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH || start >= end { return; }
        let mut i = start;
        while i < end {
            match self.toks[i].kind {
                TokKind::LBrace => {
                    let c = self.toks[i].close as usize;
                    if c < end { self.walk_block(i + 1, c, env); i = c + 1; continue; }
                }
                TokKind::AndAnd => self.add_cc(env.scope, 1),
                TokKind::OrOr => {
                    if is_expr_value_before(&self.toks, self.src, i, start) {
                        self.add_cc(env.scope, 1);
                    } else if let Some(after) = self.walk_closure(i + 1, end, env) {
                        i = after;
                        continue;
                    }
                }
                TokKind::Pipe => {
                    if !is_expr_value_before(&self.toks, self.src, i, start) {
                        if let Some(cp) = find_closure_pipe_end(&self.toks, i, end) {
                            if let Some(after) = self.walk_closure(cp + 1, end, env) {
                                i = after;
                                continue;
                            }
                        }
                    }
                }
                TokKind::Eq | TokKind::AssignOp if i > start => {
                    if let Some((root, parts, _)) = rust_field_chain_back(&self.toks, self.src, i - 1, start) {
                        self.record_field_access_parts(root, parts, env, "write", self.line_of(i));
                    }
                }
                TokKind::And if i + 2 < end && self.toks[i + 1].kind == TokKind::Ident && self.txt(i + 1) == "mut" => {
                    if let Some((root, parts, _)) = rust_field_chain_fwd(&self.toks, self.src, i + 2, end) {
                        self.record_field_access_parts(root, parts, env, "mut_borrow", self.line_of(i));
                    }
                }
                TokKind::LParen if i > start => self.handle_rust_call(i, start, env),
                TokKind::Ident => {
                    if let Some(after) = self.handle_expr_ident(i, start, end, env) {
                        i = after;
                        continue;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn handle_expr_ident(&mut self, i: usize, start: usize, end: usize, env: &RsWalkEnv<'_>) -> Option<usize> {
        if let Some(after) = skip_macro_invocation(&self.toks, self.src, i, end) {
            return Some(after);
        }
        match self.txt(i) {
            "if" | "for" | "while" | "loop" => { self.add_cc(env.scope, 1); None }
            "match" => {
                let (j, c) = find_match_brace(&self.toks, i + 1, end)?;
                self.walk_expr_range(i + 1, j, env);
                self.add_cc(env.scope, count_match_arms(&self.toks, j + 1, c).saturating_sub(1));
                for arm in split_match_arms(&self.toks, self.src, j + 1, c) {
                    if let Some((gs, ge)) = arm.guard { self.walk_expr_range(gs, ge, env); }
                    if arm.is_block { self.walk_block(arm.start, arm.end, env); } else { self.walk_expr_range(arm.start, arm.end, env); }
                }
                Some(c + 1)
            }
            _ => {
                if let Some((t, ps)) = parse_struct_lit_path(&self.toks, self.src, i, start, end) {
                    let (q, c) = split_rust_qual(&t);
                    self.record_ref(env.caller, q, c, "type_ref", self.line_of(ps));
                }
                None
            }
        }
    }

    fn walk_closure(&mut self, body_start: usize, end: usize, env: &RsWalkEnv<'_>) -> Option<usize> {
        let (is_blk, s, e) = locate_closure_body(&self.toks, body_start, end)?;
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let next_env = RsWalkEnv { scope: new_scope, depth: env.depth + 1, ..*env };
        if is_blk {
            self.walk_block(s, e, &next_env);
            Some((e + 1).min(end))
        } else {
            self.walk_expr_range(s, e, &next_env);
            Some(e)
        }
    }

    fn handle_rust_call(&mut self, lparen: usize, start: usize, env: &RsWalkEnv<'_>) {
        match parse_call_target(&self.toks, self.src, lparen, start) {
            Some(ParsedCallTarget::ScopedCall(q, c, tok_idx)) => {
                self.record_ref(env.caller, &q, &c, "call", self.line_of(tok_idx));
            }
            Some(ParsedCallTarget::DotChain(root, parts, tok_idx)) => {
                let line = self.line_of(tok_idx);
                if parts.len() == 1 {
                    let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                    self.record_ref(env.caller, &qual, &parts[0], "call", line);
                } else if parts.len() >= 2 && root == "self" {
                    if is_rust_interior_mut_method(parts.last().map(String::as_str).unwrap_or("")) {
                        self.cur_fn_interior_mut = true;
                    } else if !env.owner.is_empty() && !env.caller.is_empty() {
                        self.sem.field_accesses.push(FieldAccessSite {
                            receiver: root, receiver_type: env.owner.to_string(),
                            field: parts[0].clone(), chain: parts.join("."),
                            access_kind: "self_field_call".to_string(),
                            caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
                        });
                    }
                } else if parts.len() >= 2 {
                    if let Some(rty) = self.types.get(&root) {
                        self.sem.field_accesses.push(FieldAccessSite {
                            receiver: root, receiver_type: rty.to_string(),
                            field: parts[0].clone(), chain: parts.join("."),
                            access_kind: "field_call".to_string(),
                            caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
                        });
                    }
                }
            }
            None => {}
        }
    }

    fn record_field_access_parts(&mut self, root: String, parts: Vec<String>, env: &RsWalkEnv<'_>, kind: &str, line: usize) {
        if parts.is_empty() { return; }
        if root == "self" {
            if kind == "write" { self.cur_fn_interior_mut = true; }
            return;
        }
        if let Some(rty) = self.types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root, receiver_type: rty.to_string(),
                field: parts[0].clone(), chain: parts.join("."),
                access_kind: kind.to_string(),
                caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
            });
        }
    }
}

fn split_rust_qual(s: &str) -> (&str, &str) {
    match s.rsplit_once("::") { Some((q, c)) => (q, c), None => ("", s) }
}

/// Extract imports, re-exports, symbols, AST complexity, and semantic facts from Rust via `ra-ap-rustc_lexer`.
pub fn extract_rust_file(rel_path: &str, text: &str, module_id: &str, include_tests: bool) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let mut ex = RustExtractor::new(rel_path, text, include_tests);
    let end = ex.toks.len();
    let root_env = RsWalkEnv { scope: -1, caller: "", owner: "", in_trait_impl: false, depth: 0 };
    ex.walk_block(0, end, &root_env);

    for sym in &mut ex.sem.symbols {
        if sym.kind == "struct" && ex.stateful_types.contains(&sym.name) {
            sym.is_stateful = true;
            sym.is_dto = false;
        }
    }
    let max_fn_cc = ex.fn_scope_cc.into_iter().max().unwrap_or(1).min(ex.total_cc);
    ex.smells.extend(check_god_file_smell(rel_path, loc, ex.total_cc, Some(max_fn_cc)));
    finalize_file_semantics(&mut ex.sem);

    ExtractedFileData {
        rel_path: rel_path.to_string(), language: "rust".to_string(), module_id: module_id.to_string(),
        loc, blank_lines: blank, comment_lines: comment,
        public_symbols: ex.pub_s, private_symbols: ex.priv_s,
        abstract_symbols: ex.abst_s, concrete_symbols: ex.conc_s,
        cyclomatic_complexity: ex.total_cc, max_function_complexity: max_fn_cc,
        max_param_count: ex.max_params, imports: ex.imports, smells: ex.smells,
        is_test: is_test_path(rel_path), semantics: ex.sem,
    }
}
