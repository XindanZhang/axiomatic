//! Pure-Rust recursive-descent Go extractor (zero tree-sitter/C dependencies; Layer 2).

use rustc_hash::FxHashSet as HashSet;

use crate::ast_helpers::{
    finalize_file_semantics, is_mutating_method, unwrap_type_name, RefDeduper, TypeEnv,
};
use crate::extract_go_syntax::{
    check_go_pass_through_tokens, collect_go_import_entries, collect_go_pkg_var_names,
    collect_go_type_spans, extract_go_params_tokens, find_go_func_lit_body, find_go_stmt_end,
    go_selector_chain_back, go_slice_text, lex_go, parse_go_func_sig, parse_go_local_bindings,
    parse_go_struct_fields, skip_go_type, split_go_commas, GoTok, GoTokKind,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::{count_lines, LineLocator};
use crate::semantic_types::{FieldAccessSite, FileSemantics, ImportBinding, SymbolDef, SymbolRef};

const MAX_AST_DEPTH: usize = 256;

fn is_go_exported(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

#[derive(Copy, Clone)]
struct GoWalkEnv<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    recv_var: &'a str,
    depth: usize,
}

struct GoExtractor<'a> {
    rel_path: &'a str,
    src: &'a str,
    toks: Vec<GoTok>,
    loc: LineLocator,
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
    cur_method_mutates: bool,
}

impl<'a> GoExtractor<'a> {
    fn new(rel_path: &'a str, src: &'a str) -> Self {
        Self {
            rel_path, src, toks: lex_go(src), loc: LineLocator::new(src),
            imports: Vec::new(), smells: Vec::new(),
            sem: FileSemantics { has_ast_semantics: true, ..FileSemantics::default() },
            types: TypeEnv::default(), seen_refs: RefDeduper::default(),
            stateful_types: HashSet::default(),
            pub_s: 0, priv_s: 0, abst_s: 0, conc_s: 0,
            total_cc: 1, fn_scope_cc: Vec::new(), max_params: 0, cur_method_mutates: false,
        }
    }

    #[inline]
    fn txt(&self, i: usize) -> &'a str { self.toks[i].text(self.src) }

    #[inline]
    fn line_of(&self, i: usize) -> usize { self.loc.line_at(self.toks[i].start as usize) }

    #[inline]
    fn span_lines(&self, s: usize, e: usize) -> usize {
        let l1 = self.loc.line_at(self.toks[s].start as usize);
        let l2 = self.loc.line_at(self.toks[e].end.saturating_sub(1) as usize);
        l2.saturating_sub(l1) + 1
    }

    fn add_cc(&mut self, scope: i32) {
        self.total_cc += 1;
        if scope >= 0 { self.fn_scope_cc[scope as usize] += 1; }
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

    fn extract_top_level(&mut self) {
        let end = self.toks.len();
        let mut i = 0usize;
        while i < end {
            if self.toks[i].kind != GoTokKind::Ident { i += 1; continue; }
            i = match self.txt(i) {
                "package" if i + 1 < end && self.toks[i + 1].kind == GoTokKind::Ident => {
                    self.sem.package_name = self.txt(i + 1).to_string();
                    i + 2
                }
                "import" => self.extract_import_decl(i + 1, end),
                "type" => self.extract_type_decl(i + 1, end),
                "func" => self.extract_func(i, end),
                "var" | "const" => self.extract_pkg_var_const(i + 1, end),
                _ => i + 1,
            };
        }
    }

    fn extract_import_decl(&mut self, i: usize, end: usize) -> usize {
        let (specs, next) = collect_go_import_entries(&self.toks, self.src, i, end);
        for (path, alias, tok_i) in specs {
            let line = self.line_of(tok_i);
            let is_wild = alias == ".";
            self.imports.push(RawImportData {
                raw_target: path.clone(), line, kind: "import".to_string(),
                is_wildcard: is_wild, imported_names: Vec::new(),
            });
            if alias != "_" {
                let local = if is_wild { "*".to_string() }
                    else if !alias.is_empty() { alias }
                    else { path.rsplit('/').next().unwrap_or(&path).to_string() };
                self.sem.import_bindings.push(ImportBinding {
                    raw_target: path.clone(), orig_name: "*".to_string(), local_name: local,
                    is_namespace: !is_wild, is_type_only: false, is_wildcard: is_wild, line,
                });
            }
            if is_wild {
                self.smells.push(CodeSmellData {
                    kind: "wildcard-import".to_string(), file: self.rel_path.to_string(), line,
                    symbol: path.clone(),
                    detail: format!("Dot import `. \"{path}\"` leaks package namespace."),
                    connascence_level: "static".to_string(),
                });
            }
        }
        next
    }

    fn extract_type_decl(&mut self, i: usize, end: usize) -> usize {
        if i < end && self.toks[i].kind == GoTokKind::LParen {
            let close = self.toks[i].close as usize;
            if close < end {
                let mut cur = i + 1;
                while cur < close { cur = self.parse_one_type_spec(cur, close); }
                return close + 1;
            }
            return end;
        }
        self.parse_one_type_spec(i, end)
    }

    fn parse_one_type_spec(&mut self, mut i: usize, end: usize) -> usize {
        while i < end && self.toks[i].kind == GoTokKind::Semi { i += 1; }
        if i >= end || self.toks[i].kind != GoTokKind::Ident { return (i + 1).min(end); }
        let start = i;
        let name = self.txt(i).to_string();
        i += 1;
        if i < end && self.toks[i].kind == GoTokKind::LBracket {
            let c = self.toks[i].close as usize;
            i = if c < end { c + 1 } else { return end };
        }
        if i < end && self.toks[i].kind == GoTokKind::Eq { i += 1; }
        let is_pub = is_go_exported(&name);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        let line = self.line_of(start);
        if i < end && self.toks[i].kind == GoTokKind::Ident && self.txt(i) == "interface" {
            self.abst_s += 1;
            let ty_end = skip_go_type(&self.toks, self.src, i, end);
            self.sem.symbols.push(SymbolDef {
                name, kind: "interface".to_string(), is_public: is_pub, is_abstract: true,
                is_dto: true, line, complexity: 1,
                body_lines: self.span_lines(start, ty_end.saturating_sub(1).max(start)),
                ..SymbolDef::default()
            });
            return ty_end;
        }
        if i < end && self.toks[i].kind == GoTokKind::Ident && self.txt(i) == "struct" {
            self.conc_s += 1;
            let (mut fields, mut field_types) = (Vec::new(), Vec::new());
            let mut next = i + 1;
            if next < end && self.toks[next].kind == GoTokKind::LBrace {
                let c = self.toks[next].close as usize;
                if c < end {
                    for (fnames, ts, te, ty) in parse_go_struct_fields(&self.toks, self.src, next + 1, c) {
                        self.collect_go_type_refs_range(ts, te, &name);
                        for fnm in fnames {
                            fields.push(fnm.clone());
                            if !ty.is_empty() { field_types.push((fnm, ty.clone())); }
                        }
                    }
                    next = c + 1;
                } else {
                    next = end;
                }
            }
            self.sem.symbols.push(SymbolDef {
                name, kind: "struct".to_string(), is_public: is_pub, is_dto: true,
                fields, field_types, line, complexity: 1,
                body_lines: self.span_lines(start, next.saturating_sub(1).max(start)),
                ..SymbolDef::default()
            });
            return next;
        }
        self.conc_s += 1;
        let ty_end = skip_go_type(&self.toks, self.src, i, end);
        self.collect_go_type_refs_range(i, ty_end, &name);
        self.sem.symbols.push(SymbolDef {
            name, kind: "type_alias".to_string(), is_public: is_pub, is_dto: true,
            line, complexity: 1, ..SymbolDef::default()
        });
        ty_end.max(i + 1)
    }

    fn extract_pkg_var_const(&mut self, i: usize, end: usize) -> usize {
        let (names, next) = collect_go_pkg_var_names(&self.toks, self.src, i, end);
        for (nm, tok_i) in names {
            self.sem.symbols.push(SymbolDef {
                is_public: is_go_exported(&nm), name: nm, kind: "const".to_string(),
                is_dto: true, line: self.line_of(tok_i), complexity: 1, ..SymbolDef::default()
            });
        }
        next
    }

    fn extract_func(&mut self, kw: usize, end: usize) -> usize {
        let Some(sig) = parse_go_func_sig(&self.toks, self.src, kw, end) else {
            return (kw + 1).min(end);
        };
        let is_pub = is_go_exported(&sig.name);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.conc_s += 1;
        let line = self.line_of(kw);
        let pcount = sig.params.len();
        if pcount > self.max_params { self.max_params = pcount; }
        if pcount >= 6 {
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(), file: self.rel_path.to_string(), line,
                symbol: sig.name.clone(),
                detail: format!("Function `{}` takes {pcount} parameters (Connascence of Position); consider an Options struct.", sig.name),
                connascence_level: "static".to_string(),
            });
        }
        let mark = self.types.mark();
        if !sig.owner.is_empty() {
            self.stateful_types.insert(sig.owner.clone());
            if !sig.recv_var.is_empty() {
                self.types.insert(sig.recv_var.clone(), sig.owner.clone());
            }
        }
        let full_caller = if !sig.owner.is_empty() { format!("{}.{}", sig.owner, sig.name) } else { sig.name.clone() };
        if !sig.owner.is_empty() { self.record_ref(&full_caller, "", &sig.owner, "type_ref", line); }
        for (pn, pt) in &sig.params {
            if !pt.is_empty() {
                if !pn.is_empty() { self.types.insert(pn.clone(), pt.clone()); }
                let (q, c) = split_dot(pt);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }
        let return_type = self.parse_go_result_type(sig.res_range.0, sig.res_range.1, &full_caller);

        let prev_mut = self.cur_method_mutates;
        self.cur_method_mutates = false;
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        if let Some((bo, bc)) = sig.body_bounds {
            let env = GoWalkEnv { scope: new_scope, caller: &full_caller, owner: &sig.owner, recv_var: &sig.recv_var, depth: 0 };
            self.walk_block(bo + 1, bc, &env);
        }
        let did_mut = self.cur_method_mutates;
        self.cur_method_mutates = prev_mut;
        self.types.rollback(mark);
        let own_cc = self.fn_scope_cc[new_scope as usize];
        let pnames: HashSet<String> = sig.params.into_iter().map(|(n, _)| n).filter(|n| !n.is_empty()).collect();
        let pt = if is_pub && own_cc == 1 && !matches!(sig.name.as_str(), "main" | "init" | "String" | "Error") && !sig.name.starts_with("New") {
            sig.body_bounds.and_then(|br| {
                check_go_pass_through_tokens(&self.toks, self.src, br, &pnames, (!sig.recv_var.is_empty()).then_some(sig.recv_var.as_str()))
            })
        } else {
            None
        };
        let mutates_self = if sig.is_method {
            if !sig.is_ptr_recv { Some(false) } else { sig.body_bounds.map(|_| did_mut) }
        } else {
            None
        };
        self.sem.symbols.push(SymbolDef {
            name: sig.name, kind: if sig.is_method { "method" } else { "fn" }.to_string(),
            owner: sig.owner, is_public: is_pub, is_pass_through: pt.is_some(),
            delegate_target: pt.unwrap_or_default(), return_type, mutates_self,
            param_count: pcount, line, complexity: own_cc,
            body_lines: self.span_lines(kw, sig.end_tok), ..SymbolDef::default()
        });
        sig.next_i
    }

    fn parse_go_result_type(&mut self, s: usize, e: usize, caller: &str) -> String {
        if s >= e { return String::new(); }
        self.collect_go_type_refs_range(s, e, caller);
        if self.toks[s].kind == GoTokKind::LParen {
            let c = self.toks[s].close as usize;
            if c < e {
                return extract_go_params_tokens(&self.toks, self.src, s, c)
                    .into_iter().map(|(_, ty)| ty).find(|t| !t.is_empty()).unwrap_or_default();
            }
        }
        unwrap_type_name(go_slice_text(&self.toks, self.src, s, e))
    }

    fn collect_go_type_refs_range(&mut self, start: usize, end: usize, caller: &str) {
        if caller.is_empty() || start >= end { return; }
        for (q, c, tok_i) in collect_go_type_spans(&self.toks, self.src, start, end) {
            self.record_ref(caller, &q, &c, "type_ref", self.line_of(tok_i));
        }
    }

    fn walk_block(&mut self, start: usize, end: usize, env: &GoWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH || start >= end { return; }
        let mark = self.types.mark();
        let mut i = start;
        while i < end {
            if self.toks[i].kind == GoTokKind::Semi { i += 1; continue; }
            let stmt_end = find_go_stmt_end(&self.toks, i, end);
            let (bindings, explicit) = parse_go_local_bindings(&self.toks, self.src, (i, stmt_end), &self.types, (env.owner, env.recv_var));
            if let Some((ts, te)) = explicit { self.collect_go_type_refs_range(ts, te, env.caller); }
            for (nm, ty) in bindings { self.types.insert(nm, ty); }
            let child_env = GoWalkEnv { depth: env.depth + 1, ..*env };
            self.walk_expr_range(i, stmt_end, &child_env);
            let next = if stmt_end < end && self.toks[stmt_end].kind == GoTokKind::Semi { stmt_end + 1 } else { stmt_end };
            i = if next > i { next } else { i + 1 };
        }
        self.types.rollback(mark);
    }

    fn walk_expr_range(&mut self, start: usize, end: usize, env: &GoWalkEnv<'_>) {
        if env.depth > MAX_AST_DEPTH || start >= end { return; }
        let mut i = start;
        while i < end {
            match self.toks[i].kind {
                GoTokKind::LBrace => {
                    let c = self.toks[i].close as usize;
                    if c < end {
                        if i > start && self.toks[i - 1].kind == GoTokKind::Ident {
                            self.maybe_record_composite_lit(i, start, env);
                        }
                        self.walk_block(i + 1, c, env);
                        i = c + 1;
                        continue;
                    }
                }
                GoTokKind::AndAnd | GoTokKind::OrOr => self.add_cc(env.scope),
                GoTokKind::Eq | GoTokKind::AssignOp if i > start => {
                    for (s, e) in split_go_commas(&self.toks, start, i) {
                        if s < e { self.record_go_write_target(s, e - 1, env, self.line_of(i)); }
                    }
                }
                GoTokKind::IncDec if i > start => self.record_go_write_target(start, i - 1, env, self.line_of(i)),
                GoTokKind::LParen if i > start => self.handle_go_call(i, start, end, env),
                GoTokKind::Ident => match self.txt(i) {
                    "if" | "for" | "case" => self.add_cc(env.scope),
                    "func" => {
                        if let Some((bo, bc)) = find_go_func_lit_body(&self.toks, i + 1, end) {
                            let new_scope = self.fn_scope_cc.len() as i32;
                            self.fn_scope_cc.push(1);
                            let next_env = GoWalkEnv { scope: new_scope, depth: env.depth + 1, ..*env };
                            self.walk_block(bo + 1, bc, &next_env);
                            i = bc + 1;
                            continue;
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            i += 1;
        }
    }

    fn maybe_record_composite_lit(&mut self, lbrace: usize, start: usize, env: &GoWalkEnv<'_>) {
        let w = self.txt(lbrace - 1);
        if matches!(w, "if" | "else" | "for" | "switch" | "select" | "struct" | "interface" | "func") { return; }
        let mut ts = lbrace - 1;
        if ts >= start + 2 && self.toks[ts - 1].kind == GoTokKind::Dot && self.toks[ts - 2].kind == GoTokKind::Ident {
            ts -= 2;
        }
        let t = unwrap_type_name(go_slice_text(&self.toks, self.src, ts, lbrace));
        if !t.is_empty() && (t.contains('.') || is_go_exported(&t) || self.sem.symbols.iter().any(|s| s.name == t)) {
            let (q, c) = split_dot(&t);
            self.record_ref(env.caller, q, c, "type_ref", self.line_of(ts));
        }
    }

    fn handle_go_call(&mut self, lparen: usize, start: usize, end: usize, env: &GoWalkEnv<'_>) {
        let fn_tok = lparen - 1;
        if self.toks[fn_tok].kind != GoTokKind::Ident { return; }
        let line = self.line_of(fn_tok);
        if fn_tok >= start + 2 && self.toks[fn_tok - 1].kind == GoTokKind::Dot {
            if let Some((root, parts, _)) = go_selector_chain_back(&self.toks, self.src, fn_tok, start) {
                if parts.len() == 1 {
                    let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                    self.record_ref(env.caller, &qual, &parts[0], "call", line);
                } else if parts.len() >= 2 && !env.recv_var.is_empty() && root == env.recv_var {
                    if is_mutating_method("go", parts.last().map(String::as_str).unwrap_or("")) {
                        self.cur_method_mutates = true;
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
            return;
        }
        let fn_name = self.txt(fn_tok);
        if fn_name == "delete" {
            let close = self.toks[lparen].close as usize;
            if close < end && lparen + 1 < close {
                let first_end = (lparen + 1..close).find(|&k| self.toks[k].kind == GoTokKind::Comma).unwrap_or(close);
                if first_end > lparen + 1 { self.record_go_write_target(lparen + 1, first_end - 1, env, line); }
            }
        } else if !matches!(fn_name, "if" | "for" | "switch" | "func" | "return" | "go" | "defer") {
            self.record_ref(env.caller, "", fn_name, "call", line);
        }
    }

    fn record_go_write_target(&mut self, s: usize, last: usize, env: &GoWalkEnv<'_>, line: usize) {
        if !env.recv_var.is_empty() && s + 1 == last && self.toks[s].kind == GoTokKind::Star
            && self.toks[last].kind == GoTokKind::Ident && self.txt(last) == env.recv_var
        {
            self.cur_method_mutates = true;
            return;
        }
        let Some((root, parts, _)) = go_selector_chain_back(&self.toks, self.src, last, s) else { return };
        if parts.is_empty() { return; }
        if !env.recv_var.is_empty() && root == env.recv_var {
            self.cur_method_mutates = true;
            return;
        }
        if let Some(rty) = self.types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root, receiver_type: rty.to_string(),
                field: parts[0].clone(), chain: parts.join("."),
                access_kind: "write".to_string(),
                caller_symbol: env.caller.to_string(), caller_owner: env.owner.to_string(), line,
            });
        }
    }
}

fn split_dot(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') { Some((q, c)) => (q, c), None => ("", s) }
}

/// Extract Go package name, imports, symbols, AST complexity, and semantic facts (100% pure Rust).
pub fn extract_go_file(rel_path: &str, text: &str, module_id: &str) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let mut ex = GoExtractor::new(rel_path, text);
    ex.extract_top_level();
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
        rel_path: rel_path.to_string(), language: "go".to_string(), module_id: module_id.to_string(),
        loc, blank_lines: blank, comment_lines: comment,
        public_symbols: ex.pub_s, private_symbols: ex.priv_s,
        abstract_symbols: ex.abst_s, concrete_symbols: ex.conc_s,
        cyclomatic_complexity: ex.total_cc, max_function_complexity: max_fn_cc,
        max_param_count: ex.max_params, imports: ex.imports, smells: ex.smells,
        is_test: is_test_path(rel_path), semantics: ex.sem,
    }
}
