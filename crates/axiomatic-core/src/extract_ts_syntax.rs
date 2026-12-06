//! Pure-Rust `oxc_ast` syntax helpers for TypeScript, TSX, and JavaScript (Layer 2).

use oxc_ast::ast::{
    Argument, ArrowFunctionBody, AssignmentTarget, BindingPattern, ExportAllDeclaration,
    ExportDefaultDeclarationKind, ExportFromDeclaration, Expression, FormalParameters, Function,
    FunctionBody, ImportDeclaration, ImportDeclarationSpecifier, ModuleExportName,
    PropertyDefinition, PropertyKey, SimpleAssignmentTarget, Statement, TSTypeAnnotation,
    TSTypeName,
};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_helpers::{
    format_method_call_type, is_mutating_method, is_readonly_method, unwrap_type_name, TypeEnv,
    CALL_TYPE_PREFIX,
};
use crate::extract_types::{CodeSmellData, RawImportData};
use crate::line_scan::LineLocator;
use crate::semantic_types::{ImportBinding, ReExportSpec};

#[inline]
pub fn span_text(src: &str, span: Span) -> &str {
    let s = span.start as usize;
    let e = span.end as usize;
    if s <= e && e <= src.len() {
        &src[s..e]
    } else {
        ""
    }
}

pub fn module_export_name<'a>(nm: &'a ModuleExportName<'a>) -> &'a str {
    match nm {
        ModuleExportName::IdentifierName(id) => id.name.as_str(),
        ModuleExportName::IdentifierReference(id) => id.name.as_str(),
        ModuleExportName::StringLiteral(lit) => lit.value.as_str().unwrap_or(""),
    }
}

pub fn prop_key_name<'a>(key: &'a PropertyKey<'a>) -> Option<&'a str> {
    match key {
        PropertyKey::StaticIdentifier(id) => Some(id.name.as_str()),
        PropertyKey::PrivateIdentifier(id) => Some(id.name.as_str()),
        PropertyKey::StaticStringLiteral(lit) => lit.value.as_str(),
        _ => None,
    }
}

pub fn ts_type_name_str(src: &str, ty: &TSTypeName<'_>) -> String {
    match ty {
        TSTypeName::IdentifierReference(id) => id.name.as_str().to_string(),
        TSTypeName::QualifiedName(q) => span_text(src, q.span).trim().to_string(),
        TSTypeName::ThisExpression(_) => "this".to_string(),
    }
}

/// Extract `(root_ident_or_this, [field_or_method_segments])` from a TS/JS expression chain.
pub fn expr_member_chain(mut expr: &Expression<'_>) -> Option<(String, Vec<String>)> {
    let mut parts: Vec<String> = Vec::new();
    let mut steps = 0usize;
    while steps < 32 {
        steps += 1;
        match expr {
            Expression::StaticMemberExpression(m) => {
                parts.push(m.property.name.as_str().to_string());
                expr = &m.object;
            }
            Expression::PrivateFieldExpression(m) => {
                parts.push(m.field.name.as_str().to_string());
                expr = &m.object;
            }
            Expression::ComputedMemberExpression(m) => expr = &m.object,
            Expression::ChainExpression(ch) => match &ch.expression {
                oxc_ast::ast::ChainElement::StaticMemberExpression(m) => {
                    parts.push(m.property.name.as_str().to_string());
                    expr = &m.object;
                }
                oxc_ast::ast::ChainElement::PrivateFieldExpression(m) => {
                    parts.push(m.field.name.as_str().to_string());
                    expr = &m.object;
                }
                oxc_ast::ast::ChainElement::ComputedMemberExpression(m) => expr = &m.object,
                oxc_ast::ast::ChainElement::TSNonNullExpression(n) => expr = &n.expression,
                _ => return None,
            },
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::TSNonNullExpression(n) => expr = &n.expression,
            Expression::TSAsExpression(a) => expr = &a.expression,
            Expression::TSSatisfiesExpression(s) => expr = &s.expression,
            Expression::TSTypeAssertion(t) => expr = &t.expression,
            Expression::ThisExpression(_) => {
                parts.reverse();
                return Some(("this".to_string(), parts));
            }
            Expression::Identifier(id) => {
                parts.reverse();
                return Some((id.name.as_str().to_string(), parts));
            }
            _ => return None,
        }
    }
    None
}

pub fn simple_target_member_chain(target: &SimpleAssignmentTarget<'_>) -> Option<(String, Vec<String>)> {
    match target {
        SimpleAssignmentTarget::StaticMemberExpression(m) => {
            let mut parts = vec![m.property.name.as_str().to_string()];
            let (root, mut base) = expr_member_chain(&m.object)?;
            base.append(&mut parts);
            Some((root, base))
        }
        SimpleAssignmentTarget::PrivateFieldExpression(m) => {
            let mut parts = vec![m.field.name.as_str().to_string()];
            let (root, mut base) = expr_member_chain(&m.object)?;
            base.append(&mut parts);
            Some((root, base))
        }
        SimpleAssignmentTarget::ComputedMemberExpression(m) => expr_member_chain(&m.object),
        SimpleAssignmentTarget::TSNonNullExpression(n) => expr_member_chain(&n.expression),
        SimpleAssignmentTarget::TSAsExpression(a) => expr_member_chain(&a.expression),
        SimpleAssignmentTarget::TSSatisfiesExpression(s) => expr_member_chain(&s.expression),
        SimpleAssignmentTarget::TSTypeAssertion(t) => expr_member_chain(&t.expression),
        SimpleAssignmentTarget::AssignmentTargetIdentifier(_) => None,
    }
}

pub fn target_member_chain(target: &AssignmentTarget<'_>) -> Option<(String, Vec<String>)> {
    target.as_simple_assignment_target().and_then(simple_target_member_chain)
}

/// Extract `(param_name, unwrapped_type)` pairs and optional rest param name from `FormalParameters`.
pub fn extract_params(src: &str, params: &FormalParameters<'_>) -> (Vec<(String, String)>, Option<String>) {
    let mut out = Vec::with_capacity(params.items.len() + usize::from(params.rest.is_some()));
    for p in &params.items {
        let ty_ann = p.type_annotation.as_deref();
        match &p.pattern {
            BindingPattern::BindingIdentifier(id) => {
                let ty = ty_ann
                    .map(|ta| unwrap_type_name(span_text(src, ta.type_annotation.span())))
                    .unwrap_or_default();
                out.push((id.name.as_str().to_string(), ty));
            }
            BindingPattern::ObjectPattern(obj) => {
                let mut prop_tys: FxHashMap<&str, String> = FxHashMap::default();
                if let Some(ta) = ty_ann {
                    if let oxc_ast::ast::TSType::TSTypeLiteral(lit) = &ta.type_annotation {
                        for mem in &lit.members {
                            if let oxc_ast::ast::TSSignature::TSPropertySignature(ps) = mem {
                                if let (Some(k), Some(mta)) = (prop_key_name(&ps.key), ps.type_annotation.as_deref()) {
                                    let t = unwrap_type_name(span_text(src, mta.type_annotation.span()));
                                    if !t.is_empty() {
                                        prop_tys.insert(k, t);
                                    }
                                }
                            }
                        }
                    }
                }
                for prop in &obj.properties {
                    if let (Some(k), BindingPattern::BindingIdentifier(id)) = (prop_key_name(&prop.key), &prop.value) {
                        let ty = prop_tys.get(k).cloned().unwrap_or_default();
                        out.push((id.name.as_str().to_string(), ty));
                    }
                }
            }
            _ => out.push((String::new(), String::new())),
        }
    }
    let mut rest_name = None;
    if let Some(rest) = &params.rest {
        let ty = rest
            .type_annotation
            .as_deref()
            .map(|ta| unwrap_type_name(span_text(src, ta.type_annotation.span())))
            .unwrap_or_default();
        let nm = match &rest.rest.argument {
            BindingPattern::BindingIdentifier(id) => {
                rest_name = Some(id.name.as_str().to_string());
                id.name.as_str().to_string()
            }
            _ => String::new(),
        };
        out.push((nm, ty));
    }
    (out, rest_name)
}

pub fn extract_return_type(src: &str, rt: Option<&TSTypeAnnotation<'_>>) -> String {
    rt.map(|ta| unwrap_type_name(span_text(src, ta.type_annotation.span())))
        .unwrap_or_default()
}

/// Infer a TS/JS variable initializer's concrete constructor type or `@call:<target>` sentinel.
pub fn infer_oxc_rhs_type(
    src: &str,
    mut expr: &Expression<'_>,
    owner: &str,
    types: &TypeEnv,
) -> Option<String> {
    for _ in 0..8 {
        match expr {
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::AwaitExpression(a) => expr = &a.argument,
            Expression::TSAsExpression(a) => {
                let ty = unwrap_type_name(span_text(src, a.type_annotation.span()));
                if !ty.is_empty() {
                    return Some(ty);
                }
                expr = &a.expression;
            }
            Expression::TSNonNullExpression(n) => expr = &n.expression,
            Expression::TSSatisfiesExpression(s) => expr = &s.expression,
            Expression::NewExpression(ne) => {
                let ty = unwrap_type_name(span_text(src, ne.callee.span()));
                return (!ty.is_empty()).then_some(ty);
            }
            Expression::CallExpression(ce) => match &ce.callee {
                Expression::Identifier(id) => {
                    let nm = id.name.as_str();
                    return (!nm.is_empty()).then(|| format!("{CALL_TYPE_PREFIX}{nm}"));
                }
                _ => {
                    let (root, parts) = expr_member_chain(&ce.callee)?;
                    if parts.len() == 1 {
                        let own_ov = (root == "this").then_some(owner);
                        return format_method_call_type(types, &root, own_ov, (".", &parts[0]));
                    }
                    return None;
                }
            },
            _ => return None,
        }
    }
    None
}

fn check_call_expr_pass_through(
    mut expr: &Expression<'_>,
    pnames: &FxHashSet<String>,
    rest: Option<&str>,
    is_method: bool,
) -> Option<String> {
    loop {
        match expr {
            Expression::AwaitExpression(a) => expr = &a.argument,
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            _ => break,
        }
    }
    let Expression::CallExpression(ce) = expr else { return None };
    let mut is_this_field = false;
    let mut recv_param: Option<String> = None;
    let target = match &ce.callee {
        Expression::Identifier(id) => id.name.as_str().to_string(),
        _ => {
            let (root, parts) = expr_member_chain(&ce.callee)?;
            if root == "this" {
                if !is_method || parts.len() < 2 {
                    return None;
                }
                let last = parts.last().map(String::as_str).unwrap_or("");
                if is_mutating_method("typescript", last) || is_readonly_method(last) {
                    return None;
                }
                is_this_field = true;
            } else if parts.len() == 1 && pnames.contains(&root) {
                recv_param = Some(root.clone());
            }
            if parts.is_empty() {
                root
            } else {
                format!("{root}.{}", parts.join("."))
            }
        }
    };
    let mut forwarded: FxHashSet<String> = FxHashSet::default();
    let mut total_args = 0usize;
    if let Some(rp) = recv_param {
        forwarded.insert(rp);
        total_args += 1;
    }
    let mut saw_spread = false;
    for arg in &ce.arguments {
        match arg {
            Argument::SpreadElement(sp) => {
                let Expression::Identifier(id) = &sp.argument else { return None };
                if rest == Some(id.name.as_str()) && forwarded.insert(id.name.as_str().to_string()) {
                    saw_spread = true;
                    total_args += 1;
                } else {
                    return None;
                }
            }
            Argument::Identifier(id) => {
                if !pnames.contains(id.name.as_str()) || !forwarded.insert(id.name.as_str().to_string()) {
                    return None;
                }
                total_args += 1;
            }
            _ => return None,
        }
    }
    let expected = pnames.len();
    if (expected == 0 && !is_this_field) || total_args != expected || forwarded.len() != expected {
        return None;
    }
    if rest.is_some() && !saw_spread {
        return None;
    }
    Some(target)
}

pub fn check_fn_body_pass_through(
    body: &FunctionBody<'_>,
    pnames: &FxHashSet<String>,
    rest: Option<&str>,
    is_method: bool,
) -> Option<String> {
    if body.statements.len() != 1 {
        return None;
    }
    let expr = match &body.statements[0] {
        Statement::ReturnStatement(r) => r.argument.as_ref()?,
        Statement::ExpressionStatement(e) => &e.expression,
        _ => return None,
    };
    check_call_expr_pass_through(expr, pnames, rest, is_method)
}

pub fn check_arrow_pass_through(
    body: &ArrowFunctionBody<'_>,
    pnames: &FxHashSet<String>,
    rest: Option<&str>,
) -> Option<String> {
    match body {
        ArrowFunctionBody::FunctionBody(fb) => check_fn_body_pass_through(fb, pnames, rest, false),
        _ => body
            .as_expression()
            .and_then(|e| check_call_expr_pass_through(e, pnames, rest, false)),
    }
}

/// Extract fields & field types from TS constructor parameter properties and `this.<f> = ...` writes.
pub fn collect_ctor_fields(
    src: &str,
    ctor: &Function<'_>,
    fields_out: (&mut FxHashSet<String>, &mut Vec<String>),
    ftypes_out: (&mut FxHashSet<String>, &mut Vec<(String, String)>),
) {
    let (field_set, fields) = fields_out;
    let (ftype_set, field_types) = ftypes_out;
    let mut param_types: FxHashMap<String, String> = FxHashMap::default();
    for p in &ctor.params.items {
        let BindingPattern::BindingIdentifier(id) = &p.pattern else { continue };
        let nm = id.name.as_str();
        let ty = p
            .type_annotation
            .as_deref()
            .map(|ta| unwrap_type_name(span_text(src, ta.type_annotation.span())))
            .unwrap_or_default();
        if !ty.is_empty() {
            param_types.insert(nm.to_string(), ty.clone());
        }
        if p.accessibility.is_some() || p.readonly {
            if field_set.insert(nm.to_string()) {
                fields.push(nm.to_string());
            }
            if !ty.is_empty() && ftype_set.insert(nm.to_string()) {
                field_types.push((nm.to_string(), ty));
            }
        }
    }
    let Some(body) = &ctor.body else { return };
    for stmt in &body.statements {
        collect_ctor_stmt_fields(src, stmt, &param_types, (field_set, fields), (ftype_set, field_types));
    }
}

fn collect_ctor_stmt_fields(
    src: &str,
    stmt: &Statement<'_>,
    param_types: &FxHashMap<String, String>,
    fields_out: (&mut FxHashSet<String>, &mut Vec<String>),
    ftypes_out: (&mut FxHashSet<String>, &mut Vec<(String, String)>),
) {
    let Statement::ExpressionStatement(es) = stmt else { return };
    let Expression::AssignmentExpression(ae) = &es.expression else { return };
    let Some((root, parts)) = target_member_chain(&ae.left) else { return };
    if root != "this" || parts.len() != 1 {
        return;
    }
    let fname = &parts[0];
    if fields_out.0.insert(fname.clone()) {
        fields_out.1.push(fname.clone());
    }
    let rhs_ty = match &ae.right {
        Expression::NewExpression(ne) => {
            let t = unwrap_type_name(span_text(src, ne.callee.span()));
            (!t.is_empty()).then_some(t)
        }
        Expression::Identifier(id) => param_types.get(id.name.as_str()).cloned(),
        _ => None,
    };
    if let Some(ty) = rhs_ty {
        if ftypes_out.0.insert(fname.clone()) {
            ftypes_out.1.push((fname.clone(), ty));
        }
    }
}

/// Extract a class property definition's field name and declared/constructed type.
pub fn extract_prop_def(
    src: &str,
    pd: &PropertyDefinition<'_>,
    fields_out: (&mut FxHashSet<String>, &mut Vec<String>),
    ftypes_out: (&mut FxHashSet<String>, &mut Vec<(String, String)>),
) {
    let Some(raw_nm) = prop_key_name(&pd.key) else { return };
    let fname = raw_nm.trim_start_matches('#');
    if fname.is_empty() {
        return;
    }
    if fields_out.0.insert(fname.to_string()) {
        fields_out.1.push(fname.to_string());
    }
    let fty = pd
        .type_annotation
        .as_deref()
        .map(|ta| unwrap_type_name(span_text(src, ta.type_annotation.span())))
        .filter(|t| !t.is_empty())
        .or_else(|| {
            pd.value.as_ref().and_then(|v| {
                if let Expression::NewExpression(ne) = v {
                    let t = unwrap_type_name(span_text(src, ne.callee.span()));
                    (!t.is_empty()).then_some(t)
                } else {
                    None
                }
            })
        });
    if let Some(ty) = fty {
        if ftypes_out.0.insert(fname.to_string()) {
            ftypes_out.1.push((fname.to_string(), ty));
        }
    }
}

/// Collected top-level TS/JS imports, re-exports, block-exported names, and import smells.
pub struct TsImportsOut {
    pub block_exports: FxHashSet<String>,
    pub imports: Vec<RawImportData>,
    pub seen_import_sites: FxHashSet<(String, usize)>,
    pub smells: Vec<CodeSmellData>,
    pub import_bindings: Vec<ImportBinding>,
    pub reexports: Vec<ReExportSpec>,
}

fn push_import_smells(out: &mut TsImportsOut, rel_path: &str, raw_p: &str, line: usize, is_wild: bool) {
    if is_wild {
        out.smells.push(CodeSmellData {
            kind: "wildcard-import".to_string(),
            file: rel_path.to_string(),
            line,
            symbol: raw_p.to_string(),
            detail: format!("Wildcard import/re-export `{raw_p}` widens module interface."),
            connascence_level: "static".to_string(),
        });
    }
    if raw_p.matches("../").count() >= 3 {
        out.smells.push(CodeSmellData {
            kind: "deep-relative-import".to_string(),
            file: rel_path.to_string(),
            line,
            symbol: raw_p.to_string(),
            detail: format!("Deep traversal `{raw_p}` reaches across multiple module boundaries."),
            connascence_level: "structural".to_string(),
        });
    }
}

fn collect_import_decl(out: &mut TsImportsOut, rel_path: &str, loc: &LineLocator, decl: &ImportDeclaration<'_>) {
    let raw_p = decl.source.value.as_str().unwrap_or("");
    if raw_p.is_empty() { return; }
    let line = loc.line_at(decl.span.start as usize);
    let stmt_ty = decl.import_kind.is_type();
    let (mut is_wild, mut has_val, mut has_any) = (false, false, false);
    let mut names = Vec::new();
    if let Some(specs) = &decl.specifiers {
        for sp in specs {
            match sp {
                ImportDeclarationSpecifier::ImportDefaultSpecifier(d) => {
                    let local = d.local.name.as_str().to_string();
                    has_any = true;
                    has_val |= !stmt_ty;
                    names.push(local.clone());
                    out.import_bindings.push(ImportBinding {
                        raw_target: raw_p.to_string(), orig_name: "default".to_string(),
                        local_name: local, is_namespace: false, is_type_only: stmt_ty,
                        is_wildcard: false, line,
                    });
                }
                ImportDeclarationSpecifier::ImportNamespaceSpecifier(ns) => {
                    is_wild = true;
                    has_any = true;
                    has_val |= !stmt_ty;
                    out.import_bindings.push(ImportBinding {
                        raw_target: raw_p.to_string(), orig_name: "*".to_string(),
                        local_name: ns.local.name.as_str().to_string(), is_namespace: true,
                        is_type_only: stmt_ty, is_wildcard: true, line,
                    });
                }
                ImportDeclarationSpecifier::ImportSpecifier(s) => {
                    let orig = module_export_name(&s.imported).to_string();
                    let local = s.local.name.as_str().to_string();
                    let is_ty = stmt_ty || s.import_kind.is_type();
                    has_any = true;
                    has_val |= !is_ty;
                    names.push(orig.clone());
                    out.import_bindings.push(ImportBinding {
                        raw_target: raw_p.to_string(), orig_name: orig, local_name: local,
                        is_namespace: false, is_type_only: is_ty, is_wildcard: false, line,
                    });
                }
            }
        }
    }
    let kind = if stmt_ty || (has_any && !has_val && !is_wild) { "type_import" } else { "import" };
    if out.seen_import_sites.insert((raw_p.to_string(), line)) {
        out.imports.push(RawImportData {
            raw_target: raw_p.to_string(), line, kind: kind.to_string(),
            is_wildcard: is_wild, imported_names: names,
        });
    }
    push_import_smells(out, rel_path, raw_p, line, is_wild);
}

fn collect_export_from(out: &mut TsImportsOut, rel_path: &str, loc: &LineLocator, decl: &ExportFromDeclaration<'_>) {
    let raw_p = decl.source.value.as_str().unwrap_or("");
    if raw_p.is_empty() { return; }
    let line = loc.line_at(decl.span.start as usize);
    let stmt_ty = decl.export_kind.is_type();
    let mut names = Vec::with_capacity(decl.specifiers.len());
    let mut has_val = false;
    for spec in &decl.specifiers {
        let orig = module_export_name(&spec.local).to_string();
        let exp = module_export_name(&spec.exported).to_string();
        let is_ty = stmt_ty || spec.export_kind.is_type();
        has_val |= !is_ty;
        names.push(orig.clone());
        out.reexports.push(ReExportSpec {
            raw_target: raw_p.to_string(), orig_name: orig, exported_name: exp,
            is_wildcard: false, is_type_only: is_ty, line,
        });
    }
    let kind = if stmt_ty || (!decl.specifiers.is_empty() && !has_val) { "type_import" } else { "import" };
    if out.seen_import_sites.insert((raw_p.to_string(), line)) {
        out.imports.push(RawImportData {
            raw_target: raw_p.to_string(), line, kind: kind.to_string(),
            is_wildcard: false, imported_names: names,
        });
    }
    push_import_smells(out, rel_path, raw_p, line, false);
}

fn collect_export_all(out: &mut TsImportsOut, rel_path: &str, loc: &LineLocator, decl: &ExportAllDeclaration<'_>) {
    let raw_p = decl.source.value.as_str().unwrap_or("");
    if raw_p.is_empty() { return; }
    let line = loc.line_at(decl.span.start as usize);
    let is_ty = decl.export_kind.is_type();
    let exp = decl.exported.as_ref().map(|e| module_export_name(e).to_string()).unwrap_or_else(|| "*".to_string());
    out.reexports.push(ReExportSpec {
        raw_target: raw_p.to_string(), orig_name: "*".to_string(), exported_name: exp,
        is_wildcard: decl.exported.is_none(), is_type_only: is_ty, line,
    });
    if out.seen_import_sites.insert((raw_p.to_string(), line)) {
        out.imports.push(RawImportData {
            raw_target: raw_p.to_string(), line,
            kind: if is_ty { "type_import" } else { "import" }.to_string(),
            is_wildcard: true, imported_names: Vec::new(),
        });
    }
    push_import_smells(out, rel_path, raw_p, line, true);
}

/// Collect all top-level TS/JS imports, re-exports, and local block-export aliases in one pass.
pub fn collect_ts_imports(rel_path: &str, loc: &LineLocator, stmts: &[Statement<'_>]) -> TsImportsOut {
    let mut out = TsImportsOut {
        block_exports: FxHashSet::default(),
        imports: Vec::new(),
        seen_import_sites: FxHashSet::default(),
        smells: Vec::new(),
        import_bindings: Vec::new(),
        reexports: Vec::new(),
    };
    for stmt in stmts {
        match stmt {
            Statement::ImportDeclaration(d) => collect_import_decl(&mut out, rel_path, loc, d),
            Statement::ExportFromDeclaration(d) => collect_export_from(&mut out, rel_path, loc, d),
            Statement::ExportAllDeclaration(d) => collect_export_all(&mut out, rel_path, loc, d),
            Statement::ExportNamedDeclaration(decl) => {
                for spec in &decl.specifiers {
                    let orig = module_export_name(&spec.local).to_string();
                    let exp = module_export_name(&spec.exported).to_string();
                    out.block_exports.insert(orig.clone());
                    if !exp.is_empty() && exp != orig {
                        out.reexports.push(ReExportSpec {
                            raw_target: String::new(), orig_name: orig, exported_name: exp,
                            is_wildcard: false,
                            is_type_only: decl.export_kind.is_type() || spec.export_kind.is_type(),
                            line: loc.line_at(spec.span.start as usize),
                        });
                    }
                }
            }
            Statement::ExportDefaultDeclaration(decl) => {
                if let ExportDefaultDeclarationKind::Identifier(id) = &decl.declaration {
                    out.block_exports.insert(id.name.as_str().to_string());
                }
            }
            _ => {}
        }
    }
    out
}
