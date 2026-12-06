//! Single-pass Python AST extractor using `ruff_python_parser` (Layer 2).
//!
//! Computes imports, re-exports, symbols (`return_type`, `mutates_self`, `field_types`),
//! cyclomatic complexity (file & per-function), Connascence smells, field-access sites,
//! and call/type refs in ONE AST traversal.

use std::collections::HashSet;

use ruff_python_ast::visitor::{walk_expr, walk_pattern, walk_type_params, Visitor};
use ruff_python_ast::{self as ast, Comprehension, ExceptHandler, Expr, Stmt, StmtClassDef, StmtFunctionDef};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;

use crate::ast_helpers::{finalize_file_semantics, is_mutating_method, RefDeduper, TypeEnv};
use crate::extract_python_decls::{
    check_py_mutable_global, classify_py_class, collect_self_fields_and_types, record_py_import,
    record_py_import_from, PyFieldAcc, PyImportSink,
};
use crate::extract_python_syntax::{
    annotation_type_name, collect_dunder_all, count_cls_header_branches, count_fn_header_branches,
    def_keyword_line, expr_to_dotted, infer_py_assign_types, inspect_py_fn_signature, is_dunder,
    is_exempt_py_decorator, is_py_builtin, positional_param_count, py_attr_chain,
    py_method_is_stub, ExprBranchCounter,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::{count_lines, LineLocator};
use crate::semantic_types::{FieldAccessSite, FileSemantics, SymbolDef, SymbolRef};

const MAX_AST_DEPTH: usize = 200;

fn split_dot(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

struct WalkCtx<'a> {
    scope: i32,
    caller: &'a str,
    owner: &'a str,
    in_type_checking: bool,
    is_top_level: bool,
    depth: usize,
}

struct PyWalker<'w> {
    rel_path: &'w str,
    text: &'w str,
    locator: &'w LineLocator,
    is_init: bool,
    all_names: HashSet<String>,
    pub_s: usize,
    priv_s: usize,
    abst_s: usize,
    conc_s: usize,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    imports: Vec<RawImportData>,
    smells: Vec<CodeSmellData>,
    sem: FileSemantics,
    types: TypeEnv,
    seen_refs: RefDeduper,
    cur_method_mutates: bool,
}

struct PyExprVisitor<'w, 'b> {
    walker: &'b mut PyWalker<'w>,
    scope: i32,
    caller: &'b str,
    owner: &'b str,
    depth: usize,
}

impl<'a> Visitor<'a> for PyExprVisitor<'_, '_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.depth > MAX_AST_DEPTH {
            return;
        }
        match expr {
            Expr::If(_) => self.walker.add_cc(1, self.scope),
            Expr::BoolOp(b) => self.walker.add_cc(b.values.len().saturating_sub(1), self.scope),
            Expr::Call(call) => self.walker.handle_call(call, self.caller, self.owner),
            _ => {}
        }
        self.depth += 1;
        walk_expr(self, expr);
        self.depth -= 1;
    }

    fn visit_comprehension(&mut self, comprehension: &'a Comprehension) {
        self.walker.add_cc(1, self.scope);
        ast::visitor::walk_comprehension(self, comprehension);
    }
}

impl<'w> PyWalker<'w> {
    fn line_of(&self, off: ruff_text_size::TextSize) -> usize {
        self.locator.line_at(off.to_usize())
    }

    fn add_cc(&mut self, inc: usize, scope: i32) {
        if inc > 0 {
            self.total_cc += inc;
            if scope >= 0 {
                self.fn_scope_cc[scope as usize] += inc;
            }
        }
    }

    fn record_ref(&mut self, caller: &str, qual: &str, callee: &str, kind: &str, line: usize) {
        if caller.is_empty() || callee.is_empty() || is_py_builtin(callee) {
            return;
        }
        if self.seen_refs.insert(caller, qual, callee) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn visit_expr_unified(&mut self, expr: &Expr, ctx: &WalkCtx<'_>) {
        let mut v = PyExprVisitor {
            walker: self,
            scope: ctx.scope,
            caller: ctx.caller,
            owner: ctx.owner,
            depth: 0,
        };
        v.visit_expr(expr);
    }

    fn check_high_arity(&mut self, f: &StmtFunctionDef, line: usize) {
        let pos_count = positional_param_count(f);
        self.max_params = self.max_params.max(pos_count);
        if pos_count >= 6 {
            let nm = f.name.as_str();
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: nm.to_string(),
                detail: format!(
                    "Function `{nm}` takes {pos_count} positional parameters (Connascence of Position); use `*` keyword-only params or a typed config object."
                ),
                connascence_level: "static".to_string(),
            });
        }
    }

    fn handle_call(&mut self, call: &ast::ExprCall, caller: &str, owner: &str) {
        let line = self.line_of(call.range().start());
        match call.func.as_ref() {
            Expr::Name(n) => self.record_ref(caller, "", n.id.as_str(), "call", line),
            Expr::Attribute(_) => {
                if let Some((root, parts)) = py_attr_chain(&call.func) {
                    if parts.len() == 1 {
                        let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                        self.record_ref(caller, &qual, &parts[0], "call", line);
                    } else if parts.len() >= 2 && root == "self" {
                        if is_mutating_method("python", parts.last().map(String::as_str).unwrap_or("")) {
                            self.cur_method_mutates = true;
                        } else if !owner.is_empty() && !caller.is_empty() {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root, receiver_type: owner.to_string(),
                                field: parts[0].clone(), chain: parts.join("."),
                                access_kind: "self_field_call".to_string(),
                                caller_symbol: caller.to_string(), caller_owner: owner.to_string(), line,
                            });
                        }
                    } else if parts.len() >= 2 && root != "cls" {
                        if let Some(rty) = self.types.get(&root) {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root,
                                receiver_type: rty.to_string(),
                                field: parts[0].clone(),
                                chain: parts.join("."),
                                access_kind: "field_call".to_string(),
                                caller_symbol: caller.to_string(),
                                caller_owner: owner.to_string(),
                                line,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn record_write(&mut self, target: &Expr, caller: &str, owner: &str, line: usize) {
        let Some((root, parts)) = py_attr_chain(target) else {
            return;
        };
        if parts.is_empty() {
            return;
        }
        if root == "self" {
            self.cur_method_mutates = true;
            return;
        }
        if root != "cls" {
            if let Some(rty) = self.types.get(&root) {
                self.sem.field_accesses.push(FieldAccessSite {
                    receiver: root,
                    receiver_type: rty.to_string(),
                    field: parts[0].clone(),
                    chain: parts.join("."),
                    access_kind: "write".to_string(),
                    caller_symbol: caller.to_string(),
                    caller_owner: owner.to_string(),
                    line,
                });
            }
        }
    }

    fn walk_module(&mut self, body: &[Stmt]) {
        let top_ctx = WalkCtx {
            scope: -1,
            caller: "<module>",
            owner: "",
            in_type_checking: false,
            is_top_level: true,
            depth: 0,
        };
        for stmt in body {
            match stmt {
                Stmt::FunctionDef(f) => {
                    if f.name.as_str().starts_with('_') { self.priv_s += 1; } else { self.pub_s += 1; }
                    self.conc_s += 1;
                    self.extract_function(f, "", true, true);
                }
                Stmt::ClassDef(cls) => self.extract_class(cls, true),
                Stmt::Assign(a) => {
                    let line = self.line_of(a.range.start());
                    check_py_mutable_global(a, self.rel_path, line, &mut self.smells);
                    self.walk_stmt(stmt, &top_ctx);
                }
                _ => self.walk_stmt(stmt, &top_ctx),
            }
        }
    }

    fn extract_class(&mut self, cls: &StmtClassDef, is_top_level: bool) {
        let cname = cls.name.as_str().to_string();
        let is_pub = !cname.starts_with('_');
        let flags = classify_py_class(cls);
        if is_top_level {
            if !flags.is_dc {
                if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
            }
            if flags.is_abstract_metric { self.abst_s += 1; } else if !flags.is_dc { self.conc_s += 1; }
        }
        self.add_cc(count_cls_header_branches(cls), -1);

        let last_dec_end = cls.decorator_list.last().map(|d| d.range.end().to_usize());
        let line = def_keyword_line(
            cls.range.start().to_usize(),
            cls.name.range.start().to_usize(),
            last_dec_end,
            self.text,
            self.locator,
        );
        if is_top_level {
            for b in &flags.bases {
                let (q, c) = split_dot(b);
                self.record_ref(&cname, q, c, "inherit", line);
            }
        }

        let mut field_acc = PyFieldAcc::default();
        let mut behavioral = 0usize;
        let sym_idx = is_top_level.then(|| {
            let idx = self.sem.symbols.len();
            self.sem.symbols.push(SymbolDef::default());
            idx
        });

        let cls_ctx = WalkCtx {
            scope: -1,
            caller: &cname,
            owner: &cname,
            in_type_checking: false,
            is_top_level: false,
            depth: 1,
        };
        for stmt in &cls.body {
            match stmt {
                Stmt::FunctionDef(m) => {
                    if is_top_level {
                        behavioral += usize::from(self.account_class_method(m, &mut field_acc));
                    }
                    self.extract_function(m, &cname, is_pub && !flags.is_abstract, is_top_level);
                }
                Stmt::AnnAssign(a) => {
                    if is_top_level {
                        if let Expr::Name(n) = a.target.as_ref() {
                            let ty = annotation_type_name(&a.annotation);
                            field_acc.record(n.id.as_str(), Some(&ty));
                            if !ty.is_empty() {
                                let (q, c) = split_dot(&ty);
                                self.record_ref(&cname, q, c, "type_ref", self.line_of(a.range.start()));
                            }
                        }
                    }
                    self.walk_stmt(stmt, &cls_ctx);
                }
                Stmt::Assign(a) => {
                    if is_top_level {
                        field_acc.record_slots(a);
                    }
                    self.walk_stmt(stmt, &cls_ctx);
                }
                Stmt::ClassDef(inner_cls) => self.extract_class(inner_cls, false),
                _ => self.walk_stmt(stmt, &cls_ctx),
            }
        }

        if let Some(idx) = sym_idx {
            let is_dto = flags.is_frozen_dc
                || flags.is_dto_base
                || (flags.is_dc && behavioral == 0)
                || (!flags.is_abstract && behavioral == 0);
            let is_stateful = !flags.is_abstract && !is_dto && behavioral > 0;
            let end_line = self.line_of(cls.range.end());
            self.sem.symbols[idx] = SymbolDef {
                name: cname,
                kind: "class".to_string(),
                is_public: is_pub,
                is_abstract: flags.is_abstract,
                is_dto,
                is_stateful,
                fields: field_acc.fields,
                field_types: field_acc.field_types,
                line,
                complexity: 1,
                body_lines: end_line.saturating_sub(line) + 1,
                ..SymbolDef::default()
            };
        }
    }

    fn account_class_method(&mut self, m: &StmtFunctionDef, field_acc: &mut PyFieldAcc) -> bool {
        let mname = m.name.as_str();
        if mname.starts_with('_') && !is_dunder(mname) {
            self.priv_s += 1;
        } else if !mname.starts_with("__") {
            self.pub_s += 1;
        }
        if !is_exempt_py_decorator(m) {
            collect_self_fields_and_types(m, field_acc);
        }
        mname != "__init__"
            && !is_dunder(mname)
            && !is_exempt_py_decorator(m)
            && !matches!(mname, "to_dict" | "to_json" | "iter_json" | "as_dict" | "to_lists")
    }

    fn extract_function(&mut self, f: &StmtFunctionDef, owner: &str, owner_pub: bool, record_symbol: bool) {
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);

        let name = f.name.as_str().to_string();
        let is_method = !owner.is_empty();
        let is_pub = if is_method { owner_pub && !name.starts_with('_') } else { !name.starts_with('_') };
        let last_dec_end = f.decorator_list.last().map(|d| d.range.end().to_usize());
        let line = def_keyword_line(
            f.range.start().to_usize(),
            f.name.range.start().to_usize(),
            last_dec_end,
            self.text,
            self.locator,
        );
        self.check_high_arity(f, line);
        self.add_cc(count_fn_header_branches(f), new_scope);

        let full_caller = if is_method { format!("{owner}.{name}") } else { name.clone() };
        let check_pt = record_symbol && is_pub && !is_dunder(&name) && !is_exempt_py_decorator(f);
        let (all_params, pt) = inspect_py_fn_signature(f, is_method, check_pt);

        let mark = self.types.mark();
        let mut sem_pcount = 0usize;
        for (idx, (pn, pt_ty)) in all_params.iter().enumerate() {
            if idx == 0 && matches!(pn.as_str(), "self" | "cls") {
                continue;
            }
            sem_pcount += 1;
            if !pt_ty.is_empty() {
                self.types.insert(pn.clone(), pt_ty.clone());
                if record_symbol {
                    let (q, c) = split_dot(pt_ty);
                    self.record_ref(&full_caller, q, c, "type_ref", line);
                }
            }
        }
        let return_type = f.returns.as_deref().map(annotation_type_name).unwrap_or_default();
        if record_symbol && !return_type.is_empty() {
            let (q, c) = split_dot(&return_type);
            self.record_ref(&full_caller, q, c, "type_ref", line);
        }

        let prev_mut = self.cur_method_mutates;
        self.cur_method_mutates = false;
        let body_ctx = WalkCtx {
            scope: new_scope,
            caller: &full_caller,
            owner,
            in_type_checking: false,
            is_top_level: false,
            depth: 0,
        };
        for s in &f.body {
            self.walk_stmt(s, &body_ctx);
        }
        let did_mutate = self.cur_method_mutates;
        self.cur_method_mutates = prev_mut;
        self.types.rollback(mark);

        if record_symbol {
            let own_cc = self.fn_scope_cc[new_scope as usize];
            let end_line = self.line_of(f.range.end());
            let mutates_self = if is_method && !py_method_is_stub(f) { Some(did_mutate) } else { None };
            self.sem.symbols.push(SymbolDef {
                name,
                kind: if is_method { "method" } else { "fn" }.to_string(),
                owner: owner.to_string(),
                is_public: is_pub,
                is_pass_through: pt.is_some(),
                delegate_target: pt.unwrap_or_default(),
                return_type,
                mutates_self,
                param_count: sem_pcount,
                line,
                complexity: own_cc,
                body_lines: end_line.saturating_sub(line) + 1,
                ..SymbolDef::default()
            });
        }
    }

    fn walk_ann_assign(&mut self, a: &ast::StmtAnnAssign, ctx: &WalkCtx<'_>) {
        if let Expr::Name(n) = a.target.as_ref() {
            let ty = annotation_type_name(&a.annotation);
            if !ty.is_empty() {
                self.types.insert(n.id.as_str().to_string(), ty);
            } else if let Some(v) = &a.value {
                infer_py_assign_types(std::slice::from_ref(a.target.as_ref()), v, ctx.owner, &mut self.types);
            }
        } else {
            self.record_write(&a.target, ctx.caller, ctx.owner, self.line_of(a.range.start()));
        }
        self.visit_expr_unified(&a.target, ctx);
        let mut ac = ExprBranchCounter { count: 0 };
        ac.visit_expr(&a.annotation);
        self.add_cc(ac.count, ctx.scope);
        if let Some(v) = &a.value {
            self.visit_expr_unified(v, ctx);
        }
    }

    /// Handle leaf (non-compound) statements without mutual recursion.
    fn walk_simple_stmt(&mut self, stmt: &Stmt, ctx: &WalkCtx<'_>) {
        match stmt {
            Stmt::Import(imp) => {
                let line = self.line_of(imp.range.start());
                let mut sink = PyImportSink {
                    rel_path: self.rel_path,
                    is_init: self.is_init,
                    all_names: &self.all_names,
                    imports: &mut self.imports,
                    smells: &mut self.smells,
                    bindings: &mut self.sem.import_bindings,
                    reexports: &mut self.sem.reexports,
                };
                record_py_import(&mut sink, imp, line, ctx.in_type_checking);
            }
            Stmt::ImportFrom(imp) => {
                let line = self.line_of(imp.range.start());
                let mut sink = PyImportSink {
                    rel_path: self.rel_path,
                    is_init: self.is_init,
                    all_names: &self.all_names,
                    imports: &mut self.imports,
                    smells: &mut self.smells,
                    bindings: &mut self.sem.import_bindings,
                    reexports: &mut self.sem.reexports,
                };
                record_py_import_from(
                    &mut sink,
                    imp,
                    line,
                    (ctx.in_type_checking, ctx.is_top_level || ctx.in_type_checking),
                );
            }
            Stmt::Assign(a) => {
                infer_py_assign_types(&a.targets, &a.value, ctx.owner, &mut self.types);
                let line = self.line_of(a.range.start());
                for t in &a.targets {
                    self.record_write(t, ctx.caller, ctx.owner, line);
                    self.visit_expr_unified(t, ctx);
                }
                self.visit_expr_unified(&a.value, ctx);
            }
            Stmt::AugAssign(a) => {
                self.record_write(&a.target, ctx.caller, ctx.owner, self.line_of(a.range.start()));
                self.visit_expr_unified(&a.target, ctx);
                self.visit_expr_unified(&a.value, ctx);
            }
            Stmt::AnnAssign(a) => self.walk_ann_assign(a, ctx),
            Stmt::Delete(d) => {
                let line = self.line_of(d.range.start());
                for t in &d.targets {
                    self.record_write(t, ctx.caller, ctx.owner, line);
                    self.visit_expr_unified(t, ctx);
                }
            }
            Stmt::Expr(e) => self.visit_expr_unified(&e.value, ctx),
            Stmt::Return(r) => { if let Some(v) = &r.value { self.visit_expr_unified(v, ctx); } }
            Stmt::Raise(r) => {
                if let Some(e) = &r.exc { self.visit_expr_unified(e, ctx); }
                if let Some(c) = &r.cause { self.visit_expr_unified(c, ctx); }
            }
            Stmt::Assert(a) => {
                self.visit_expr_unified(&a.test, ctx);
                if let Some(m) = &a.msg { self.visit_expr_unified(m, ctx); }
            }
            Stmt::TypeAlias(ta) => {
                let mut tc = ExprBranchCounter { count: 0 };
                tc.visit_expr(&ta.name);
                if let Some(tp) = &ta.type_params { walk_type_params(&mut tc, tp); }
                tc.visit_expr(&ta.value);
                self.add_cc(tc.count, ctx.scope);
            }
            _ => {}
        }
    }

    fn walk_nested_fn(&mut self, nested: &StmtFunctionDef, next: &WalkCtx<'_>) {
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let last_dec_end = nested.decorator_list.last().map(|d| d.range.end().to_usize());
        let line = def_keyword_line(
            nested.range.start().to_usize(),
            nested.name.range.start().to_usize(),
            last_dec_end,
            self.text,
            self.locator,
        );
        self.check_high_arity(nested, line);
        self.add_cc(count_fn_header_branches(nested), new_scope);
        let prev_mut = self.cur_method_mutates;
        self.cur_method_mutates = false;
        let mark = self.types.mark();
        let nested_ctx = WalkCtx { scope: new_scope, ..*next };
        for sub in &nested.body { self.walk_stmt(sub, &nested_ctx); }
        self.types.rollback(mark);
        self.cur_method_mutates = prev_mut;
    }

    fn walk_stmt(&mut self, stmt: &Stmt, ctx: &WalkCtx<'_>) {
        if ctx.depth > MAX_AST_DEPTH {
            return;
        }
        let next = WalkCtx { is_top_level: false, depth: ctx.depth + 1, ..*ctx };
        match stmt {
            Stmt::If(s) => {
                self.add_cc(1, ctx.scope);
                self.visit_expr_unified(&s.test, ctx);
                let is_tc = ctx.is_top_level
                    && expr_to_dotted(&s.test)
                        .is_some_and(|d| d == "TYPE_CHECKING" || d.ends_with(".TYPE_CHECKING"));
                let body_ctx = WalkCtx { in_type_checking: ctx.in_type_checking || is_tc, ..next };
                for sub in &s.body { self.walk_stmt(sub, &body_ctx); }
                for c in &s.elif_else_clauses {
                    if let Some(t) = &c.test { self.add_cc(1, ctx.scope); self.visit_expr_unified(t, ctx); }
                    for sub in &c.body { self.walk_stmt(sub, &next); }
                }
            }
            Stmt::For(f) => {
                self.add_cc(1, ctx.scope);
                self.visit_expr_unified(&f.target, ctx);
                self.visit_expr_unified(&f.iter, ctx);
                for sub in f.body.iter().chain(&f.orelse) { self.walk_stmt(sub, &next); }
            }
            Stmt::While(w) => {
                self.add_cc(1, ctx.scope);
                self.visit_expr_unified(&w.test, ctx);
                for sub in w.body.iter().chain(&w.orelse) { self.walk_stmt(sub, &next); }
            }
            Stmt::With(w) => {
                self.add_cc(1, ctx.scope);
                for item in &w.items {
                    self.visit_expr_unified(&item.context_expr, ctx);
                    if let Some(v) = &item.optional_vars { self.visit_expr_unified(v, ctx); }
                }
                for sub in &w.body { self.walk_stmt(sub, &next); }
            }
            Stmt::Try(t) => {
                for sub in &t.body { self.walk_stmt(sub, &next); }
                for ExceptHandler::ExceptHandler(eh) in &t.handlers {
                    self.add_cc(1, ctx.scope);
                    if let Some(ty) = &eh.type_ { self.visit_expr_unified(ty, ctx); }
                    for sub in &eh.body { self.walk_stmt(sub, &next); }
                }
                for sub in t.orelse.iter().chain(&t.finalbody) { self.walk_stmt(sub, &next); }
            }
            Stmt::Match(m) => {
                self.add_cc(m.cases.len().saturating_sub(1), ctx.scope);
                self.visit_expr_unified(&m.subject, ctx);
                for c in &m.cases {
                    let mut pc = ExprBranchCounter { count: 0 };
                    walk_pattern(&mut pc, &c.pattern);
                    self.add_cc(pc.count, ctx.scope);
                    if let Some(g) = &c.guard { self.visit_expr_unified(g, ctx); }
                    for sub in &c.body { self.walk_stmt(sub, &next); }
                }
            }
            Stmt::FunctionDef(nested) => self.walk_nested_fn(nested, &next),
            Stmt::ClassDef(nested_cls) => self.extract_class(nested_cls, false),
            _ => self.walk_simple_stmt(stmt, ctx),
        }
    }
}

fn empty_fallback_file(rel: &str, mod_id: &str, lines: (usize, usize, usize)) -> ExtractedFileData {
    let (loc, blank, comment) = lines;
    ExtractedFileData {
        rel_path: rel.to_string(),
        language: "python".to_string(),
        module_id: mod_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols: 0,
        private_symbols: 0,
        abstract_symbols: 0,
        concrete_symbols: 0,
        cyclomatic_complexity: 1,
        max_function_complexity: 1,
        max_param_count: 0,
        imports: Vec::new(),
        smells: check_god_file_smell(rel, loc, 1, None),
        is_test: is_test_path(rel),
        semantics: FileSemantics::default(),
    }
}

/// Extract Python AST imports, symbols, cyclomatic complexity, smells, and semantic facts in a single pass.
pub fn extract_python_file(rel_path: &str, text: &str, module_id: &str) -> ExtractedFileData {
    let counts = count_lines(text, "#");
    if text.contains('\0') {
        return empty_fallback_file(rel_path, module_id, counts);
    }
    let Ok(parsed) = parse_module(text) else {
        return empty_fallback_file(rel_path, module_id, counts);
    };

    let locator = LineLocator::new(text);
    let body = parsed.suite();
    let mut walker = PyWalker {
        rel_path,
        text,
        locator: &locator,
        is_init: rel_path.ends_with("/__init__.py") || rel_path == "__init__.py",
        all_names: collect_dunder_all(body),
        pub_s: 0,
        priv_s: 0,
        abst_s: 0,
        conc_s: 0,
        total_cc: 1,
        fn_scope_cc: Vec::new(),
        max_params: 0,
        imports: Vec::new(),
        smells: Vec::new(),
        sem: FileSemantics {
            has_ast_semantics: true,
            ..FileSemantics::default()
        },
        types: TypeEnv::default(),
        seen_refs: RefDeduper::default(),
        cur_method_mutates: false,
    };
    walker.walk_module(body);
    finalize_file_semantics(&mut walker.sem);

    let max_fn_cc = walker.fn_scope_cc.into_iter().max().unwrap_or(1);
    let (loc, blank, comment) = counts;
    walker
        .smells
        .extend(check_god_file_smell(rel_path, loc, walker.total_cc, Some(max_fn_cc)));

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "python".to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols: walker.pub_s,
        private_symbols: walker.priv_s,
        abstract_symbols: walker.abst_s,
        concrete_symbols: walker.conc_s,
        cyclomatic_complexity: walker.total_cc,
        max_function_complexity: max_fn_cc,
        max_param_count: walker.max_params,
        imports: walker.imports,
        smells: walker.smells,
        is_test: is_test_path(rel_path),
        semantics: walker.sem,
    }
}
