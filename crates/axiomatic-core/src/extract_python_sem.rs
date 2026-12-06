//! Python AST semantic inventory extractor using `ruff_python_ast` (Layer 2).
//!
//! Mirrors pure-Python `extractors/python_sem.py` for 100% native/fallback parity on Python repos.

use std::collections::{HashMap, HashSet};

use ruff_python_ast::visitor::{walk_expr, Visitor};
use ruff_python_ast::{self as ast, Expr, Stmt, StmtClassDef, StmtFunctionDef};
use ruff_text_size::Ranged;

use crate::ast_helpers::{
    finalize_file_semantics, is_mutating_method, is_readonly_method, unwrap_type_name,
};
use crate::extract_python_syntax::{
    annotation_type_name, classify_py_class, expr_to_dotted, inspect_py_fn_signature,
    is_exempt_py_decorator, is_py_builtin, py_attr_chain,
};
use crate::line_scan::LineLocator;
use crate::semantic_types::{
    FieldAccessSite, FileSemantics, ImportBinding, ReExportSpec, SymbolDef, SymbolRef,
};

const MAX_AST_DEPTH: usize = 200;

fn is_dunder(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

fn split_dot(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

struct PySemWalker<'w> {
    rel_path: &'w str,
    text: &'w str,
    locator: &'w LineLocator,
    sem: FileSemantics,
    seen_refs: HashSet<(String, String, String)>,
}

fn find_kw_line(text: &str, locator: &LineLocator, start: usize, end: usize, is_class: bool) -> usize {
    let slice = text.get(start..end.min(text.len())).unwrap_or("");
    let mut off = start;
    for chunk in slice.split_inclusive('\n') {
        let trimmed = chunk.trim_start();
        let matched = if is_class {
            trimmed.starts_with("class ")
        } else {
            trimmed.starts_with("def ") || trimmed.starts_with("async def ")
        };
        if matched {
            return locator.line_at(off);
        }
        off += chunk.len();
    }
    locator.line_at(start)
}

struct PyExprVisitor<'w, 'b> {
    walker: &'b mut PySemWalker<'w>,
    caller: &'b str,
    owner: &'b str,
    types: &'b HashMap<String, String>,
    depth: usize,
}

impl<'a> Visitor<'a> for PyExprVisitor<'_, '_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.depth > MAX_AST_DEPTH {
            return;
        }
        if let Expr::Call(call) = expr {
            self.walker
                .handle_call(call, self.caller, self.owner, self.types);
        }
        self.depth += 1;
        walk_expr(self, expr);
        self.depth -= 1;
    }
}

impl<'w> PySemWalker<'w> {
    fn line_of(&self, off: ruff_text_size::TextSize) -> usize {
        self.locator.line_at(off.to_usize())
    }

    fn record_ref(&mut self, caller: &str, qual: &str, callee: &str, kind: &str, line: usize) {
        if caller.is_empty() || callee.is_empty() || is_py_builtin(callee) {
            return;
        }
        let key = (caller.to_string(), qual.to_string(), callee.to_string());
        if self.seen_refs.insert(key) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: caller.to_string(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn handle_call(
        &mut self,
        call: &ast::ExprCall,
        caller: &str,
        owner: &str,
        types: &HashMap<String, String>,
    ) {
        let line = self.line_of(call.range().start());
        match call.func.as_ref() {
            Expr::Name(n) => self.record_ref(caller, "", n.id.as_str(), "call", line),
            Expr::Attribute(_) => {
                if let Some((root, parts)) = py_attr_chain(&call.func) {
                    if parts.len() == 1 {
                        let qual = types.get(&root).map(String::as_str).unwrap_or(&root);
                        self.record_ref(caller, qual, &parts[0], "call", line);
                    } else if parts.len() >= 2 && root != "self" && root != "cls" {
                        if let Some(rty) = types.get(&root) {
                            let method = parts.last().map(String::as_str).unwrap_or("");
                            let ak = if is_mutating_method("python", method) {
                                Some("mutate_call")
                            } else if parts.len() >= 3 && !is_readonly_method(method) {
                                Some("deep_chain")
                            } else {
                                None
                            };
                            if let Some(kind) = ak {
                                self.sem.field_accesses.push(FieldAccessSite {
                                    receiver: root,
                                    receiver_type: rty.clone(),
                                    field: parts[0].clone(),
                                    chain: parts.join("."),
                                    access_kind: kind.to_string(),
                                    caller_symbol: caller.to_string(),
                                    caller_owner: owner.to_string(),
                                    line,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_expr_tree(
        &mut self,
        expr: &Expr,
        caller: &str,
        owner: &str,
        types: &HashMap<String, String>,
    ) {
        let mut v = PyExprVisitor {
            walker: self,
            caller,
            owner,
            types,
            depth: 0,
        };
        v.visit_expr(expr);
    }

    fn collect_module_body(&mut self, body: &[Stmt]) {
        let is_init = self.rel_path.ends_with("/__init__.py") || self.rel_path == "__init__.py";
        let all_names = collect_dunder_all(body);
        let mut mod_types: HashMap<String, String> = HashMap::new();

        for stmt in body {
            match stmt {
                Stmt::Import(imp) => self.record_import_typed(imp, false),
                Stmt::ImportFrom(imp) => self.record_import_from_typed(imp, false, is_init, &all_names),
                Stmt::If(if_s) => {
                    let is_tc = expr_to_dotted(&if_s.test)
                        .is_some_and(|d| d == "TYPE_CHECKING" || d.ends_with(".TYPE_CHECKING"));
                    if is_tc {
                        for sub in &if_s.body {
                            match sub {
                                Stmt::Import(imp) => self.record_import_typed(imp, true),
                                Stmt::ImportFrom(imp) => {
                                    self.record_import_from_typed(imp, true, is_init, &all_names);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Stmt::FunctionDef(f) => self.extract_function(f, "", true, &mod_types),
                Stmt::ClassDef(cls) => self.extract_class(cls, &mod_types),
                Stmt::AnnAssign(a) => {
                    if let Expr::Name(n) = a.target.as_ref() {
                        let ty = annotation_type_name(&a.annotation);
                        if !ty.is_empty() {
                            mod_types.insert(n.id.as_str().to_string(), ty);
                        }
                    } else {
                        self.record_write(&a.target, "<module>", "", &mod_types, self.line_of(a.range.start()));
                    }
                    if let Some(v) = &a.value {
                        self.visit_expr_tree(v, "<module>", "", &mod_types);
                    }
                }
                Stmt::Assign(a) => {
                    infer_assign_types(&a.targets, &a.value, &mut mod_types);
                    let line = self.line_of(a.range.start());
                    for t in &a.targets {
                        self.record_write(t, "<module>", "", &mod_types, line);
                    }
                    self.visit_expr_tree(&a.value, "<module>", "", &mod_types);
                }
                Stmt::AugAssign(a) => {
                    self.record_write(&a.target, "<module>", "", &mod_types, self.line_of(a.range.start()));
                    self.visit_expr_tree(&a.value, "<module>", "", &mod_types);
                }
                Stmt::Delete(d) => {
                    let line = self.line_of(d.range.start());
                    for t in &d.targets {
                        self.record_write(t, "<module>", "", &mod_types, line);
                    }
                }
                Stmt::Expr(e) => self.visit_expr_tree(&e.value, "<module>", "", &mod_types),
                _ => {}
            }
        }
    }

    fn record_import_typed(&mut self, imp: &ast::StmtImport, is_type_only: bool) {
        let line = self.line_of(imp.range.start());
        for alias in &imp.names {
            let raw = alias.name.as_str();
            let local = alias
                .asname
                .as_ref()
                .map(|a| a.as_str())
                .unwrap_or_else(|| raw.split('.').next().unwrap_or(raw));
            self.sem.import_bindings.push(ImportBinding {
                raw_target: raw.to_string(),
                orig_name: "*".to_string(),
                local_name: local.to_string(),
                is_namespace: true,
                is_type_only,
                is_wildcard: false,
                line,
            });
        }
    }

    fn record_import_from_typed(
        &mut self,
        imp: &ast::StmtImportFrom,
        is_type_only: bool,
        is_init: bool,
        all_names: &HashSet<String>,
    ) {
        let line = self.line_of(imp.range.start());
        let mut full_target = ".".repeat(imp.level as usize);
        if let Some(m) = &imp.module {
            full_target.push_str(m.as_str());
        }
        for alias in &imp.names {
            let orig = alias.name.as_str();
            let is_wild = orig == "*";
            let local = alias.asname.as_ref().map(|a| a.as_str()).unwrap_or(orig);
            self.sem.import_bindings.push(ImportBinding {
                raw_target: full_target.clone(),
                orig_name: orig.to_string(),
                local_name: local.to_string(),
                is_namespace: false,
                is_type_only,
                is_wildcard: is_wild,
                line,
            });
            if is_init || all_names.contains(local) {
                self.sem.reexports.push(ReExportSpec {
                    raw_target: full_target.clone(),
                    orig_name: orig.to_string(),
                    exported_name: local.to_string(),
                    is_wildcard: is_wild,
                    is_type_only,
                    line,
                });
            }
        }
    }

    fn extract_class(&mut self, cls: &StmtClassDef, mod_types: &HashMap<String, String>) {
        let cname = cls.name.as_str().to_string();
        let is_pub = !cname.starts_with('_');
        let (is_dc, is_frozen_dc, is_abs, is_dto_base, bases) = classify_py_class(cls);
        let line = if cls.decorator_list.is_empty() {
            self.line_of(cls.range.start())
        } else {
            find_kw_line(
                self.text,
                self.locator,
                cls.range.start().to_usize(),
                cls.range.end().to_usize(),
                true,
            )
        };
        for b in &bases {
            let (q, c) = split_dot(b);
            self.record_ref(&cname, q, c, "inherit", line);
        }

        let mut fields = Vec::new();
        let mut field_set = HashSet::new();
        let mut behavioral = 0usize;
        let mut methods = Vec::new();

        for stmt in &cls.body {
            match stmt {
                Stmt::AnnAssign(a) => {
                    if let Expr::Name(n) = a.target.as_ref() {
                        let fnm = n.id.as_str().to_string();
                        if field_set.insert(fnm.clone()) {
                            fields.push(fnm);
                        }
                        let ty = annotation_type_name(&a.annotation);
                        if !ty.is_empty() {
                            let (q, c) = split_dot(&ty);
                            self.record_ref(&cname, q, c, "type_ref", self.line_of(a.range.start()));
                        }
                    }
                }
                Stmt::Assign(a) => collect_slots_fields(a, &mut field_set, &mut fields),
                Stmt::FunctionDef(m) => {
                    let mname = m.name.as_str();
                    if !is_exempt_py_decorator(m) {
                        collect_self_fields(&m.body, &mut field_set, &mut fields);
                    }
                    if mname != "__init__"
                        && !is_dunder(mname)
                        && !is_exempt_py_decorator(m)
                        && !matches!(mname, "to_dict" | "to_json" | "iter_json" | "as_dict" | "to_lists")
                    {
                        behavioral += 1;
                    }
                    methods.push(m);
                }
                _ => {}
            }
        }

        let is_dto = is_frozen_dc || is_dto_base || (is_dc && behavioral == 0) || (!is_abs && behavioral == 0);
        let is_stateful = !is_abs && !is_dto && behavioral > 0;
        let end_line = self.line_of(cls.range.end());
        self.sem.symbols.push(SymbolDef {
            name: cname.clone(),
            kind: "class".to_string(),
            is_public: is_pub,
            is_abstract: is_abs,
            is_dto,
            is_stateful,
            fields,
            line,
            complexity: 1,
            body_lines: end_line.saturating_sub(line) + 1,
            ..SymbolDef::default()
        });

        for m in methods {
            self.extract_function(m, &cname, is_pub && !is_abs, mod_types);
        }
    }

    fn extract_function(
        &mut self,
        f: &StmtFunctionDef,
        owner: &str,
        owner_pub: bool,
        parent_types: &HashMap<String, String>,
    ) {
        let name = f.name.as_str().to_string();
        let is_method = !owner.is_empty();
        let is_pub = if is_method {
            owner_pub && !name.starts_with('_')
        } else {
            !name.starts_with('_')
        };
        let line = if f.decorator_list.is_empty() {
            self.line_of(f.range.start())
        } else {
            find_kw_line(
                self.text,
                self.locator,
                f.range.start().to_usize(),
                f.range.end().to_usize(),
                false,
            )
        };
        let end_line = self.line_of(f.range.end());
        let full_caller = if is_method { format!("{owner}.{name}") } else { name.clone() };
        let check_pt = is_pub && !is_dunder(&name) && !is_exempt_py_decorator(f);
        let (all_params, pt) = inspect_py_fn_signature(f, is_method, check_pt);

        let mut local_types = parent_types.clone();
        let mut pcount = 0usize;
        for (idx, (pn, pt_ty)) in all_params.iter().enumerate() {
            if idx == 0 && matches!(pn.as_str(), "self" | "cls") {
                continue;
            }
            pcount += 1;
            if !pt_ty.is_empty() {
                local_types.insert(pn.clone(), pt_ty.clone());
                let (q, c) = split_dot(pt_ty);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }
        if let Some(ret) = &f.returns {
            let rty = annotation_type_name(ret);
            if !rty.is_empty() {
                let (q, c) = split_dot(&rty);
                self.record_ref(&full_caller, q, c, "type_ref", line);
            }
        }

        self.walk_stmts(&f.body, &full_caller, owner, &mut local_types, 0);

        self.sem.symbols.push(SymbolDef {
            name,
            kind: if is_method { "method" } else { "fn" }.to_string(),
            owner: owner.to_string(),
            is_public: is_pub,
            is_pass_through: pt.is_some(),
            delegate_target: pt.unwrap_or_default(),
            param_count: pcount,
            line,
            complexity: 1,
            body_lines: end_line.saturating_sub(line) + 1,
            ..SymbolDef::default()
        });
    }

    fn walk_stmts(
        &mut self,
        stmts: &[Stmt],
        caller: &str,
        owner: &str,
        types: &mut HashMap<String, String>,
        depth: usize,
    ) {
        if depth > MAX_AST_DEPTH {
            return;
        }
        for s in stmts {
            match s {
                Stmt::Import(imp) => self.record_import_typed(imp, false),
                Stmt::ImportFrom(imp) => self.record_import_from_typed(imp, false, false, &HashSet::new()),
                Stmt::Assign(a) => {
                    infer_assign_types(&a.targets, &a.value, types);
                    let line = self.line_of(a.range.start());
                    for t in &a.targets {
                        self.record_write(t, caller, owner, types, line);
                    }
                    self.visit_expr_tree(&a.value, caller, owner, types);
                }
                Stmt::AugAssign(a) => {
                    self.record_write(&a.target, caller, owner, types, self.line_of(a.range.start()));
                    self.visit_expr_tree(&a.value, caller, owner, types);
                }
                Stmt::AnnAssign(a) => {
                    if let Expr::Name(n) = a.target.as_ref() {
                        let ty = annotation_type_name(&a.annotation);
                        if !ty.is_empty() {
                            types.insert(n.id.as_str().to_string(), ty);
                        }
                    } else {
                        self.record_write(&a.target, caller, owner, types, self.line_of(a.range.start()));
                    }
                    if let Some(v) = &a.value {
                        self.visit_expr_tree(v, caller, owner, types);
                    }
                }
                Stmt::Delete(d) => {
                    let line = self.line_of(d.range.start());
                    for t in &d.targets {
                        self.record_write(t, caller, owner, types, line);
                    }
                }
                Stmt::Expr(e) => self.visit_expr_tree(&e.value, caller, owner, types),
                Stmt::Return(r) => {
                    if let Some(v) = &r.value {
                        self.visit_expr_tree(v, caller, owner, types);
                    }
                }
                Stmt::If(_)
                | Stmt::For(_)
                | Stmt::While(_)
                | Stmt::With(_)
                | Stmt::Try(_)
                | Stmt::Match(_)
                | Stmt::FunctionDef(_) => self.walk_compound_stmt(s, caller, owner, types, depth),
                _ => {}
            }
        }
    }

    fn walk_compound_stmt(
        &mut self,
        s: &Stmt,
        caller: &str,
        owner: &str,
        types: &mut HashMap<String, String>,
        depth: usize,
    ) {
        match s {
            Stmt::If(i) => {
                self.visit_expr_tree(&i.test, caller, owner, types);
                self.walk_stmts(&i.body, caller, owner, types, depth + 1);
                for c in &i.elif_else_clauses {
                    if let Some(t) = &c.test {
                        self.visit_expr_tree(t, caller, owner, types);
                    }
                    self.walk_stmts(&c.body, caller, owner, types, depth + 1);
                }
            }
            Stmt::For(f) => {
                self.visit_expr_tree(&f.iter, caller, owner, types);
                self.walk_stmts(&f.body, caller, owner, types, depth + 1);
                self.walk_stmts(&f.orelse, caller, owner, types, depth + 1);
            }
            Stmt::While(w) => {
                self.visit_expr_tree(&w.test, caller, owner, types);
                self.walk_stmts(&w.body, caller, owner, types, depth + 1);
                self.walk_stmts(&w.orelse, caller, owner, types, depth + 1);
            }
            Stmt::With(w) => {
                for item in &w.items {
                    self.visit_expr_tree(&item.context_expr, caller, owner, types);
                }
                self.walk_stmts(&w.body, caller, owner, types, depth + 1);
            }
            Stmt::Try(t) => {
                self.walk_stmts(&t.body, caller, owner, types, depth + 1);
                for h in &t.handlers {
                    let ast::ExceptHandler::ExceptHandler(eh) = h;
                    self.walk_stmts(&eh.body, caller, owner, types, depth + 1);
                }
                self.walk_stmts(&t.orelse, caller, owner, types, depth + 1);
                self.walk_stmts(&t.finalbody, caller, owner, types, depth + 1);
            }
            Stmt::Match(m) => {
                self.visit_expr_tree(&m.subject, caller, owner, types);
                for c in &m.cases {
                    self.walk_stmts(&c.body, caller, owner, types, depth + 1);
                }
            }
            Stmt::FunctionDef(nested) => {
                let mut sub_types = types.clone();
                self.walk_stmts(&nested.body, caller, owner, &mut sub_types, depth + 1);
            }
            _ => {}
        }
    }

    fn record_write(
        &mut self,
        target: &Expr,
        caller: &str,
        owner: &str,
        types: &HashMap<String, String>,
        line: usize,
    ) {
        let Some((root, parts)) = py_attr_chain(target) else {
            return;
        };
        if parts.is_empty() || root == "self" || root == "cls" {
            return;
        }
        if let Some(rty) = types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root,
                receiver_type: rty.clone(),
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

fn collect_dunder_all(body: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    for stmt in body {
        if let Stmt::Assign(a) = stmt {
            if a.targets
                .iter()
                .any(|t| matches!(t, Expr::Name(n) if n.id.as_str() == "__all__"))
            {
                let elts: &[Expr] = match a.value.as_ref() {
                    Expr::List(l) => &l.elts,
                    Expr::Tuple(t) => &t.elts,
                    _ => &[],
                };
                for e in elts {
                    if let Expr::StringLiteral(s) = e {
                        out.insert(s.value.to_str().to_string());
                    }
                }
            }
        }
    }
    out
}

fn collect_slots_fields(a: &ast::StmtAssign, field_set: &mut HashSet<String>, fields: &mut Vec<String>) {
    if !a
        .targets
        .iter()
        .any(|t| matches!(t, Expr::Name(n) if n.id.as_str() == "__slots__"))
    {
        return;
    }
    let elts: &[Expr] = match a.value.as_ref() {
        Expr::Tuple(t) => &t.elts,
        Expr::List(l) => &l.elts,
        _ => &[],
    };
    for e in elts {
        if let Expr::StringLiteral(s) = e {
            let fnm = s.value.to_str().to_string();
            if field_set.insert(fnm.clone()) {
                fields.push(fnm);
            }
        }
    }
}

fn collect_self_fields(stmts: &[Stmt], field_set: &mut HashSet<String>, fields: &mut Vec<String>) {
    for s in stmts {
        match s {
            Stmt::Assign(a) => {
                for t in &a.targets {
                    if let Some((root, parts)) = py_attr_chain(t) {
                        if root == "self" && parts.len() == 1 && field_set.insert(parts[0].clone()) {
                            fields.push(parts[0].clone());
                        }
                    }
                }
            }
            Stmt::AnnAssign(a) => {
                if let Some((root, parts)) = py_attr_chain(&a.target) {
                    if root == "self" && parts.len() == 1 && field_set.insert(parts[0].clone()) {
                        fields.push(parts[0].clone());
                    }
                }
            }
            Stmt::If(i) => {
                collect_self_fields(&i.body, field_set, fields);
                for c in &i.elif_else_clauses {
                    collect_self_fields(&c.body, field_set, fields);
                }
            }
            _ => {}
        }
    }
}

fn infer_assign_types(targets: &[Expr], value: &Expr, types: &mut HashMap<String, String>) {
    if let Expr::Call(call) = value {
        if let Some(dotted) = expr_to_dotted(&call.func) {
            let last = dotted.rsplit('.').next().unwrap_or(&dotted);
            if last.starts_with(|c: char| c.is_uppercase()) && !is_py_builtin(last) {
                let ty = unwrap_type_name(&dotted);
                if !ty.is_empty() {
                    for t in targets {
                        if let Expr::Name(n) = t {
                            types.insert(n.id.as_str().to_string(), ty.clone());
                        }
                    }
                }
            }
        }
    }
}

/// Extract Python semantic inventory (symbols, imports, field accesses, calls, pass-throughs).
pub fn extract_python_semantics(
    rel_path: &str,
    text: &str,
    body: &[Stmt],
    locator: &LineLocator,
) -> FileSemantics {
    let mut w = PySemWalker {
        rel_path,
        text,
        locator,
        sem: FileSemantics {
            has_ast_semantics: true,
            ..FileSemantics::default()
        },
        seen_refs: HashSet::new(),
    };
    w.collect_module_body(body);
    finalize_file_semantics(&mut w.sem);
    w.sem
}
