//! Pure-Rust single-pass `oxc_parser` AST extractor for TypeScript, TSX, and JavaScript (Layer 3).

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, ArrowFunctionBody, ArrowFunctionExpression, AssignmentExpression, BindingPattern,
    BlockStatement, CallExpression, CatchClause, Class, ClassElement, ConditionalExpression,
    Declaration, DoWhileStatement, ExportDefaultDeclaration, ExportDefaultDeclarationKind,
    Expression, ForInStatement, ForOfStatement, ForStatement, Function, IfStatement,
    ImportExpression, LogicalExpression, MethodDefinition, MethodDefinitionKind, NewExpression,
    Statement, SwitchCase, TSAccessibility, TSInterfaceDeclaration, TSTypeReference,
    UnaryExpression, UpdateExpression, VariableDeclaration, VariableDeclarator, WhileStatement,
};
use oxc_ast_visit::{walk, Visit};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::operator::UnaryOperator;
use oxc_syntax::scope::ScopeFlags;
use rustc_hash::FxHashSet;

use crate::ast_helpers::{
    finalize_file_semantics, is_mutating_method, unwrap_type_name, RefDeduper, TypeEnv,
};
use crate::extract_ts_syntax::{
    check_arrow_pass_through, check_fn_body_pass_through, collect_ctor_fields, collect_ts_imports,
    expr_member_chain, extract_params, extract_prop_def, extract_return_type, infer_oxc_rhs_type,
    prop_key_name, simple_target_member_chain, span_text, target_member_chain, ts_type_name_str,
    TsImportsOut,
};
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::{count_lines, LineLocator};
use crate::semantic_types::{FieldAccessSite, FileSemantics, SymbolDef, SymbolRef};

const MAX_AST_DEPTH: usize = 256;

struct OxcTsVisitor<'a> {
    rel_path: &'a str,
    src: &'a str,
    locator: &'a LineLocator,
    block_exports: FxHashSet<String>,
    imports: Vec<RawImportData>,
    seen_import_sites: FxHashSet<(String, usize)>,
    smells: Vec<CodeSmellData>,
    sem: FileSemantics,
    types: TypeEnv,
    seen_refs: RefDeduper,
    pub_s: usize,
    priv_s: usize,
    abst_s: usize,
    conc_s: usize,
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    cur_scope: i32,
    cur_caller: String,
    cur_owner: String,
    cur_method_mutates: bool,
    depth: usize,
}

impl<'a> OxcTsVisitor<'a> {
    fn line_of(&self, span: Span) -> usize {
        self.locator.line_at(span.start as usize)
    }

    fn span_lines(&self, span: Span) -> usize {
        let s = self.locator.line_at(span.start as usize);
        let e = self.locator.line_at(span.end.saturating_sub(1) as usize);
        e.saturating_sub(s) + 1
    }

    fn add_cc(&mut self) {
        self.total_cc += 1;
        if self.cur_scope >= 0 {
            self.fn_scope_cc[self.cur_scope as usize] += 1;
        }
    }

    fn record_ref(&mut self, qual: &str, callee: &str, kind: &str, line: usize) {
        if self.cur_caller.is_empty() || callee.is_empty() {
            return;
        }
        if self.seen_refs.insert(&self.cur_caller, qual, callee) {
            self.sem.symbol_refs.push(SymbolRef {
                caller: self.cur_caller.clone(),
                qualifier: qual.to_string(),
                callee: callee.to_string(),
                ref_kind: kind.to_string(),
                line,
            });
        }
    }

    fn check_high_arity(&mut self, count: usize, name: &str, line: usize) {
        if count > self.max_params {
            self.max_params = count;
        }
        if count >= 6 {
            self.smells.push(CodeSmellData {
                kind: "high-arity-cop".to_string(),
                file: self.rel_path.to_string(),
                line,
                symbol: name.to_string(),
                detail: format!("`{name}` takes {count} parameters (Connascence of Position); pass a typed options/config object."),
                connascence_level: "static".to_string(),
            });
        }
    }

    fn push_fn_sym(
        &mut self,
        name: &str,
        is_pub: bool,
        f: &Function<'a>,
        span: Span,
    ) -> usize {
        let (params, rest) = extract_params(self.src, &f.params);
        let pnames: FxHashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
        let pt = if is_pub {
            f.body.as_deref().and_then(|b| check_fn_body_pass_through(b, &pnames, rest.as_deref(), false))
        } else {
            None
        };
        let idx = self.sem.symbols.len();
        self.sem.symbols.push(SymbolDef {
            name: name.to_string(),
            kind: "fn".to_string(),
            is_public: is_pub,
            is_pass_through: pt.is_some(),
            delegate_target: pt.unwrap_or_default(),
            return_type: extract_return_type(self.src, f.return_type.as_deref()),
            param_count: params.len(),
            line: self.line_of(span),
            complexity: 1,
            body_lines: self.span_lines(f.span),
            ..SymbolDef::default()
        });
        idx
    }

    fn extract_top_decl(&mut self, decl: &Declaration<'a>, explicit_export: bool) {
        match decl {
            Declaration::FunctionDeclaration(f) => {
                let name = f.id.as_ref().map(|i| i.name.as_str()).unwrap_or("<anonymous>");
                let is_pub = explicit_export || self.block_exports.contains(name);
                if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
                self.conc_s += 1;
                let idx = self.push_fn_sym(name, is_pub, f, f.span);
                self.walk_fn_with_symbol(f, name, Some(idx), false);
            }
            Declaration::ClassDeclaration(c) => self.extract_class(c, explicit_export),
            Declaration::TSInterfaceDeclaration(it) => self.extract_interface(it, explicit_export),
            Declaration::TSTypeAliasDeclaration(ta) => {
                let name = ta.id.name.as_str();
                let is_pub = explicit_export || self.block_exports.contains(name);
                if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
                self.abst_s += 1;
                self.sem.symbols.push(SymbolDef {
                    name: name.to_string(), kind: "type_alias".to_string(),
                    is_public: is_pub, is_abstract: true, is_dto: true,
                    line: self.line_of(ta.span), complexity: 1, ..SymbolDef::default()
                });
                let prev = std::mem::replace(&mut self.cur_caller, name.to_string());
                walk::walk_ts_type_alias_declaration(self, ta);
                self.cur_caller = prev;
            }
            Declaration::TSEnumDeclaration(en) => {
                let name = en.id.name.as_str();
                let is_pub = explicit_export || self.block_exports.contains(name);
                if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
                self.sem.symbols.push(SymbolDef {
                    name: name.to_string(), kind: "enum".to_string(),
                    is_public: is_pub, is_dto: true, line: self.line_of(en.span),
                    complexity: 1, ..SymbolDef::default()
                });
            }
            Declaration::VariableDeclaration(vd) => self.extract_top_var_decl(vd, explicit_export),
            _ => walk::walk_declaration(self, decl),
        }
    }

    fn extract_interface(&mut self, it: &TSInterfaceDeclaration<'a>, explicit_export: bool) {
        let name = it.id.name.as_str();
        let is_pub = explicit_export || self.block_exports.contains(name);
        if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        self.abst_s += 1;
        self.sem.symbols.push(SymbolDef {
            name: name.to_string(), kind: "interface".to_string(),
            is_public: is_pub, is_abstract: true, is_dto: true,
            line: self.line_of(it.span), complexity: 1, ..SymbolDef::default()
        });
        let prev = std::mem::replace(&mut self.cur_caller, name.to_string());
        for ext in &it.extends {
            let base = unwrap_type_name(&ts_type_name_str(self.src, &ext.type_name));
            if !base.is_empty() {
                let (q, c) = split_dot_qual(&base);
                self.record_ref(q, c, "inherit", self.line_of(ext.span));
            }
        }
        walk::walk_ts_interface_declaration(self, it);
        self.cur_caller = prev;
    }

    fn extract_top_var_decl(&mut self, vd: &VariableDeclaration<'a>, explicit_export: bool) {
        for d in &vd.declarations {
            let BindingPattern::BindingIdentifier(id) = &d.id else {
                self.visit_variable_declarator(d);
                continue;
            };
            let name = id.name.as_str();
            let is_pub = explicit_export || self.block_exports.contains(name);
            match &d.init {
                Some(Expression::ArrowFunctionExpression(af)) => {
                    if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
                    self.conc_s += 1;
                    let (params, rest) = extract_params(self.src, &af.params);
                    let pnames: FxHashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
                    let pt = is_pub.then(|| check_arrow_pass_through(&af.body, &pnames, rest.as_deref())).flatten();
                    let idx = self.sem.symbols.len();
                    self.sem.symbols.push(SymbolDef {
                        name: name.to_string(), kind: "fn".to_string(), is_public: is_pub,
                        is_pass_through: pt.is_some(), delegate_target: pt.unwrap_or_default(),
                        return_type: extract_return_type(self.src, af.return_type.as_deref()),
                        param_count: params.len(), line: self.line_of(d.span),
                        complexity: 1, body_lines: self.span_lines(af.span), ..SymbolDef::default()
                    });
                    self.walk_arrow_with_symbol(af, name, Some(idx));
                }
                Some(Expression::FunctionExpression(fe)) => {
                    if is_pub { self.pub_s += 1; } else { self.priv_s += 1; }
                    self.conc_s += 1;
                    let idx = self.push_fn_sym(name, is_pub, fe, d.span);
                    self.walk_fn_with_symbol(fe, name, Some(idx), false);
                }
                _ => {
                    if is_pub {
                        self.pub_s += 1;
                        self.sem.symbols.push(SymbolDef {
                            name: name.to_string(), kind: "const".to_string(),
                            is_public: true, is_dto: true, line: self.line_of(d.span),
                            complexity: 1, ..SymbolDef::default()
                        });
                    }
                    self.visit_variable_declarator(d);
                }
            }
        }
    }

    fn extract_class(&mut self, cls: &Class<'a>, explicit_export: bool) {
        let is_abs = cls.r#abstract;
        let cls_name = cls.id.as_ref().map(|i| i.name.as_str()).unwrap_or("default");
        let cls_pub = explicit_export || self.block_exports.contains(cls_name);
        if cls_pub { self.pub_s += 1; } else { self.priv_s += 1; }
        if is_abs { self.abst_s += 1; } else { self.conc_s += 1; }

        let (mut fields, mut field_set) = (Vec::new(), FxHashSet::default());
        let (mut field_types, mut ftype_set) = (Vec::new(), FxHashSet::default());
        let mut behavioral = 0usize;

        let cls_sym_idx = self.sem.symbols.len();
        self.sem.symbols.push(SymbolDef {
            name: cls_name.to_string(), kind: "class".to_string(),
            is_public: cls_pub, is_abstract: is_abs, line: self.line_of(cls.span),
            complexity: 1, body_lines: self.span_lines(cls.span), ..SymbolDef::default()
        });

        let prev_owner = std::mem::replace(&mut self.cur_owner, cls_name.to_string());
        let prev_caller = std::mem::replace(&mut self.cur_caller, cls_name.to_string());
        if let Some(her) = &cls.heritage {
            let base = unwrap_type_name(span_text(self.src, her.expression.span()));
            if !base.is_empty() {
                let (q, c) = split_dot_qual(&base);
                self.record_ref(q, c, "inherit", self.line_of(her.expression.span()));
            }
        }
        for imp in &cls.implements {
            let base = unwrap_type_name(&ts_type_name_str(self.src, &imp.expression));
            if !base.is_empty() {
                let (q, c) = split_dot_qual(&base);
                self.record_ref(q, c, "inherit", self.line_of(imp.span));
            }
        }
        for el in &cls.body.body {
            match el {
                ClassElement::PropertyDefinition(pd) => {
                    extract_prop_def(self.src, pd, (&mut field_set, &mut fields), (&mut ftype_set, &mut field_types));
                    walk::walk_property_definition(self, pd);
                }
                ClassElement::MethodDefinition(md) => {
                    self.extract_method_def(
                        md, (cls_name, cls_pub, is_abs), &mut behavioral,
                        (&mut field_set, &mut fields), (&mut ftype_set, &mut field_types),
                    );
                }
                _ => walk::walk_class_element(self, el),
            }
        }

        let cls_sym = &mut self.sem.symbols[cls_sym_idx];
        cls_sym.is_dto = !is_abs && behavioral == 0;
        cls_sym.is_stateful = !is_abs && behavioral > 0;
        cls_sym.fields = fields;
        cls_sym.field_types = field_types;
        self.cur_owner = prev_owner;
        self.cur_caller = prev_caller;
    }

    fn extract_method_def(
        &mut self,
        md: &MethodDefinition<'a>,
        cls_meta: (&str, bool, bool),
        behavioral: &mut usize,
        fields_out: (&mut FxHashSet<String>, &mut Vec<String>),
        ftypes_out: (&mut FxHashSet<String>, &mut Vec<(String, String)>),
    ) {
        let (cls_name, cls_pub, is_abs) = cls_meta;
        let Some(mname) = prop_key_name(&md.key) else { return };
        if md.kind == MethodDefinitionKind::Constructor || mname == "constructor" {
            collect_ctor_fields(self.src, &md.value, fields_out, ftypes_out);
            self.walk_fn_with_symbol(&md.value, "constructor", None, false);
            return;
        }
        let is_acc = matches!(md.kind, MethodDefinitionKind::Get | MethodDefinitionKind::Set);
        let is_priv = matches!(md.accessibility, Some(TSAccessibility::Private | TSAccessibility::Protected))
            || matches!(&md.key, oxc_ast::ast::PropertyKey::PrivateIdentifier(_))
            || mname.starts_with('_');
        let m_pub = cls_pub && !is_priv;
        if !is_acc { *behavioral += 1; }
        let (params, rest) = extract_params(self.src, &md.value.params);
        let pnames: FxHashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
        let pt = if m_pub && !is_acc && !is_abs {
            md.value.body.as_deref().and_then(|b| check_fn_body_pass_through(b, &pnames, rest.as_deref(), true))
        } else {
            None
        };
        let sym_idx = self.sem.symbols.len();
        self.sem.symbols.push(SymbolDef {
            name: mname.to_string(), kind: "method".to_string(), owner: cls_name.to_string(),
            is_public: m_pub, is_pass_through: pt.is_some(), delegate_target: pt.unwrap_or_default(),
            return_type: extract_return_type(self.src, md.value.return_type.as_deref()),
            mutates_self: md.value.body.as_ref().map(|_| false),
            param_count: params.len(), line: self.line_of(md.span),
            complexity: 1, body_lines: self.span_lines(md.span), ..SymbolDef::default()
        });
        self.walk_fn_with_symbol(&md.value, mname, Some(sym_idx), true);
    }

    fn walk_fn_with_symbol(&mut self, f: &Function<'a>, fn_name: &str, sym_idx: Option<usize>, is_method: bool) {
        let (params, _) = extract_params(self.src, &f.params);
        self.check_high_arity(params.len(), fn_name, self.line_of(f.span));
        let mark = self.types.mark();
        for (nm, ty) in params {
            if !nm.is_empty() && !ty.is_empty() { self.types.insert(nm, ty); }
        }
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let prev_scope = std::mem::replace(&mut self.cur_scope, new_scope);
        let next_caller = if !self.cur_owner.is_empty() && fn_name != "<anonymous>" {
            format!("{}.{fn_name}", self.cur_owner)
        } else {
            fn_name.to_string()
        };
        let prev_caller = std::mem::replace(&mut self.cur_caller, next_caller);
        let prev_mut = std::mem::replace(&mut self.cur_method_mutates, false);

        walk::walk_formal_parameters(self, &f.params);
        if let Some(rt) = &f.return_type { walk::walk_ts_type_annotation(self, rt); }
        if let Some(body) = &f.body { walk::walk_function_body(self, body); }

        let did_mut = self.cur_method_mutates;
        let own_cc = self.fn_scope_cc[new_scope as usize];
        self.cur_method_mutates = prev_mut;
        self.cur_caller = prev_caller;
        self.cur_scope = prev_scope;
        self.types.rollback(mark);

        if let Some(idx) = sym_idx {
            let sym = &mut self.sem.symbols[idx];
            sym.complexity = own_cc;
            if is_method && sym.mutates_self.is_some() { sym.mutates_self = Some(did_mut); }
            if own_cc > 1 { sym.is_pass_through = false; sym.delegate_target.clear(); }
        }
    }

    fn walk_arrow_with_symbol(&mut self, af: &ArrowFunctionExpression<'a>, fn_name: &str, sym_idx: Option<usize>) {
        let (params, _) = extract_params(self.src, &af.params);
        self.check_high_arity(params.len(), fn_name, self.line_of(af.span));
        let mark = self.types.mark();
        for (nm, ty) in params {
            if !nm.is_empty() && !ty.is_empty() { self.types.insert(nm, ty); }
        }
        let new_scope = self.fn_scope_cc.len() as i32;
        self.fn_scope_cc.push(1);
        let prev_scope = std::mem::replace(&mut self.cur_scope, new_scope);
        let prev_caller = (fn_name != "<anonymous>")
            .then(|| std::mem::replace(&mut self.cur_caller, fn_name.to_string()));

        walk::walk_formal_parameters(self, &af.params);
        if let Some(rt) = &af.return_type { walk::walk_ts_type_annotation(self, rt); }
        match &af.body {
            ArrowFunctionBody::FunctionBody(fb) => walk::walk_function_body(self, fb),
            _ => {
                if let Some(expr) = af.body.as_expression() { self.visit_expression(expr); }
            }
        }
        let own_cc = self.fn_scope_cc[new_scope as usize];
        if let Some(pc) = prev_caller { self.cur_caller = pc; }
        self.cur_scope = prev_scope;
        self.types.rollback(mark);

        if let Some(idx) = sym_idx {
            let sym = &mut self.sem.symbols[idx];
            sym.complexity = own_cc;
            if own_cc > 1 { sym.is_pass_through = false; sym.delegate_target.clear(); }
        }
    }

    fn record_write_chain(&mut self, chain: Option<(String, Vec<String>)>, line: usize) {
        let Some((root, parts)) = chain else { return };
        if parts.is_empty() { return; }
        if root == "this" { self.cur_method_mutates = true; return; }
        if let Some(rty) = self.types.get(&root) {
            self.sem.field_accesses.push(FieldAccessSite {
                receiver: root, receiver_type: rty.to_string(),
                field: parts[0].clone(), chain: parts.join("."),
                access_kind: "write".to_string(),
                caller_symbol: self.cur_caller.clone(), caller_owner: self.cur_owner.clone(), line,
            });
        }
    }

    fn walk_program_body(&mut self, stmts: &[Statement<'a>]) {
        for stmt in stmts {
            match stmt {
                Statement::ImportDeclaration(_)
                | Statement::ExportFromDeclaration(_)
                | Statement::ExportAllDeclaration(_)
                | Statement::ExportNamedDeclaration(_) => {}
                Statement::ExportDeclaration(d) => self.extract_top_decl(&d.declaration, true),
                Statement::ExportDefaultDeclaration(d) => self.extract_export_default(d),
                _ => {
                    if let Some(decl) = stmt.as_declaration() {
                        self.extract_top_decl(decl, false);
                    } else {
                        self.visit_statement(stmt);
                    }
                }
            }
        }
    }

    fn extract_export_default(&mut self, d: &ExportDefaultDeclaration<'a>) {
        match &d.declaration {
            ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                let name = f.id.as_ref().map(|i| i.name.as_str()).unwrap_or("default");
                self.pub_s += 1;
                self.conc_s += 1;
                let idx = self.push_fn_sym(name, true, f, f.span);
                self.walk_fn_with_symbol(f, name, Some(idx), false);
            }
            ExportDefaultDeclarationKind::ClassDeclaration(c) => self.extract_class(c, true),
            ExportDefaultDeclarationKind::TSInterfaceDeclaration(it) => self.extract_interface(it, true),
            _ => {
                if let Some(expr) = d.declaration.as_expression() { self.visit_expression(expr); }
            }
        }
    }
}

impl<'a> Visit<'a> for OxcTsVisitor<'a> {
    fn visit_statement(&mut self, it: &Statement<'a>) {
        if self.depth > MAX_AST_DEPTH { return; }
        self.depth += 1;
        walk::walk_statement(self, it);
        self.depth -= 1;
    }
    fn visit_expression(&mut self, it: &Expression<'a>) {
        if self.depth > MAX_AST_DEPTH { return; }
        self.depth += 1;
        walk::walk_expression(self, it);
        self.depth -= 1;
    }
    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        if self.depth > MAX_AST_DEPTH { return; }
        let mark = self.types.mark();
        walk::walk_block_statement(self, it);
        self.types.rollback(mark);
    }
    fn visit_if_statement(&mut self, it: &IfStatement<'a>) { self.add_cc(); walk::walk_if_statement(self, it); }
    fn visit_for_statement(&mut self, it: &ForStatement<'a>) { self.add_cc(); walk::walk_for_statement(self, it); }
    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) { self.add_cc(); walk::walk_for_in_statement(self, it); }
    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) { self.add_cc(); walk::walk_for_of_statement(self, it); }
    fn visit_while_statement(&mut self, it: &WhileStatement<'a>) { self.add_cc(); walk::walk_while_statement(self, it); }
    fn visit_do_while_statement(&mut self, it: &DoWhileStatement<'a>) { self.add_cc(); walk::walk_do_while_statement(self, it); }
    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) { self.add_cc(); walk::walk_catch_clause(self, it); }
    fn visit_conditional_expression(&mut self, it: &ConditionalExpression<'a>) { self.add_cc(); walk::walk_conditional_expression(self, it); }
    fn visit_logical_expression(&mut self, it: &LogicalExpression<'a>) { self.add_cc(); walk::walk_logical_expression(self, it); }
    fn visit_switch_case(&mut self, it: &SwitchCase<'a>) {
        if it.test.is_some() { self.add_cc(); }
        walk::walk_switch_case(self, it);
    }
    fn visit_function(&mut self, it: &Function<'a>, _flags: ScopeFlags) {
        let nm = it.id.as_ref().map(|i| i.name.as_str()).unwrap_or("<anonymous>");
        self.walk_fn_with_symbol(it, nm, None, false);
    }
    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        self.walk_arrow_with_symbol(it, "<anonymous>", None);
    }
    fn visit_class(&mut self, it: &Class<'a>) {
        let prev = std::mem::replace(&mut self.cur_owner, it.id.as_ref().map(|i| i.name.as_str().to_string()).unwrap_or_default());
        walk::walk_class(self, it);
        self.cur_owner = prev;
    }
    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let BindingPattern::BindingIdentifier(id) = &it.id {
            let ty = it.type_annotation.as_deref()
                .map(|ta| unwrap_type_name(span_text(self.src, ta.type_annotation.span())))
                .filter(|t| !t.is_empty())
                .or_else(|| it.init.as_ref().and_then(|e| infer_oxc_rhs_type(self.src, e, &self.cur_owner, &self.types)));
            if let Some(t) = ty { self.types.insert(id.name.as_str().to_string(), t); }
        }
        walk::walk_variable_declarator(self, it);
    }
    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if let Expression::StringLiteral(lit) = &it.source {
            let raw_p = lit.value.as_str().unwrap_or("");
            let line = self.line_of(it.span);
            if !raw_p.is_empty() && self.seen_import_sites.insert((raw_p.to_string(), line)) {
                self.imports.push(RawImportData {
                    raw_target: raw_p.to_string(), line, kind: "import".to_string(),
                    is_wildcard: false, imported_names: Vec::new(),
                });
            }
        }
        walk::walk_import_expression(self, it);
    }
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let line = self.line_of(it.span);
        match &it.callee {
            Expression::Identifier(id) => {
                let nm = id.name.as_str();
                if nm == "require" {
                    if let Some(Argument::StringLiteral(lit)) = it.arguments.first() {
                        let raw_p = lit.value.as_str().unwrap_or("");
                        if !raw_p.is_empty() && self.seen_import_sites.insert((raw_p.to_string(), line)) {
                            self.imports.push(RawImportData {
                                raw_target: raw_p.to_string(), line, kind: "require".to_string(),
                                is_wildcard: false, imported_names: Vec::new(),
                            });
                        }
                    }
                } else {
                    self.record_ref("", nm, "call", line);
                }
            }
            _ => {
                if let Some((root, parts)) = expr_member_chain(&it.callee) {
                    if parts.len() == 1 {
                        let qual = self.types.get_concrete(&root).unwrap_or(&root).to_string();
                        self.record_ref(&qual, &parts[0], "call", line);
                    } else if parts.len() >= 2 && root == "this" {
                        if is_mutating_method("typescript", parts.last().map(String::as_str).unwrap_or("")) {
                            self.cur_method_mutates = true;
                        } else if !self.cur_owner.is_empty() && !self.cur_caller.is_empty() {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root, receiver_type: self.cur_owner.clone(),
                                field: parts[0].clone(), chain: parts.join("."),
                                access_kind: "self_field_call".to_string(),
                                caller_symbol: self.cur_caller.clone(), caller_owner: self.cur_owner.clone(), line,
                            });
                        }
                    } else if parts.len() >= 2 {
                        if let Some(rty) = self.types.get(&root) {
                            self.sem.field_accesses.push(FieldAccessSite {
                                receiver: root, receiver_type: rty.to_string(),
                                field: parts[0].clone(), chain: parts.join("."),
                                access_kind: "field_call".to_string(),
                                caller_symbol: self.cur_caller.clone(), caller_owner: self.cur_owner.clone(), line,
                            });
                        }
                    }
                }
            }
        }
        walk::walk_call_expression(self, it);
    }
    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        let raw = unwrap_type_name(span_text(self.src, it.callee.span()));
        if !raw.is_empty() {
            let (q, c) = split_dot_qual(&raw);
            self.record_ref(q, c, "call", self.line_of(it.span));
        }
        walk::walk_new_expression(self, it);
    }
    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
        self.record_write_chain(target_member_chain(&it.left), self.line_of(it.span));
        walk::walk_assignment_expression(self, it);
    }
    fn visit_update_expression(&mut self, it: &UpdateExpression<'a>) {
        self.record_write_chain(simple_target_member_chain(&it.argument), self.line_of(it.span));
        walk::walk_update_expression(self, it);
    }
    fn visit_unary_expression(&mut self, it: &UnaryExpression<'a>) {
        if it.operator == UnaryOperator::Delete {
            self.record_write_chain(expr_member_chain(&it.argument), self.line_of(it.span));
        }
        walk::walk_unary_expression(self, it);
    }
    fn visit_ts_type_reference(&mut self, it: &TSTypeReference<'a>) {
        if !self.cur_caller.is_empty() {
            let txt = ts_type_name_str(self.src, &it.type_name);
            let (q, c) = split_dot_qual(&txt);
            self.record_ref(q, c, "type_ref", self.line_of(it.span));
        }
        walk::walk_ts_type_reference(self, it);
    }
}

fn split_dot_qual(s: &str) -> (&str, &str) {
    match s.rsplit_once('.') {
        Some((q, c)) => (q, c),
        None => ("", s),
    }
}

fn source_type_for(rel_path: &str, language: &str) -> SourceType {
    if rel_path.ends_with(".tsx") {
        SourceType::tsx()
    } else if rel_path.ends_with(".jsx") {
        SourceType::jsx()
    } else if language == "javascript" {
        SourceType::mjs()
    } else {
        SourceType::ts()
    }
}

/// Extract imports, re-exports, symbols, AST complexity, and semantic facts from TS/TSX/JS via `oxc_parser`.
pub fn extract_ts_js_file(
    rel_path: &str,
    text: &str,
    module_id: &str,
    language: &str,
) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "//");
    let locator = LineLocator::new(text);
    let alloc = Allocator::default();
    let parsed = Parser::new(&alloc, text, source_type_for(rel_path, language)).parse();

    let TsImportsOut { block_exports, imports, seen_import_sites, smells, import_bindings, reexports } =
        collect_ts_imports(rel_path, &locator, &parsed.program.body);

    let mut vis = OxcTsVisitor {
        rel_path, src: text, locator: &locator,
        block_exports, imports, seen_import_sites, smells,
        sem: FileSemantics { has_ast_semantics: true, import_bindings, reexports, ..FileSemantics::default() },
        types: TypeEnv::default(), seen_refs: RefDeduper::default(),
        pub_s: 0, priv_s: 0, abst_s: 0, conc_s: 0,
        total_cc: 1, fn_scope_cc: Vec::new(), max_params: 0,
        cur_scope: -1, cur_caller: String::new(), cur_owner: String::new(),
        cur_method_mutates: false, depth: 0,
    };
    vis.walk_program_body(&parsed.program.body);

    let max_fn_cc = vis.fn_scope_cc.into_iter().max().unwrap_or(1).min(vis.total_cc);
    vis.smells.extend(check_god_file_smell(rel_path, loc, vis.total_cc, Some(max_fn_cc)));
    finalize_file_semantics(&mut vis.sem);

    ExtractedFileData {
        rel_path: rel_path.to_string(), language: language.to_string(), module_id: module_id.to_string(),
        loc, blank_lines: blank, comment_lines: comment,
        public_symbols: vis.pub_s, private_symbols: vis.priv_s,
        abstract_symbols: vis.abst_s, concrete_symbols: vis.conc_s,
        cyclomatic_complexity: vis.total_cc, max_function_complexity: max_fn_cc,
        max_param_count: vis.max_params, imports: vis.imports, smells: vis.smells,
        is_test: is_test_path(rel_path), semantics: vis.sem,
    }
}
