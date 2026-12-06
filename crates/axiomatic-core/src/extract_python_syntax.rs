//! Pure Python AST syntax helpers (annotations, decorators, pass-through, header branches, line lookup; Layer 1).

use std::collections::HashSet;

use ruff_python_ast::visitor::{walk_expr, Visitor};
use ruff_python_ast::{
    self as ast, Comprehension, Expr, ParameterWithDefault, Stmt, StmtClassDef, StmtFunctionDef,
};

use crate::ast_helpers::{unwrap_type_name, TypeEnv, CALL_TYPE_PREFIX};
use crate::line_scan::LineLocator;

/// Return true if `name` is a Python dunder (`__init__`, `__all__`).
#[inline]
pub fn is_dunder(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

/// Return true if `s` has at least one cased char and all cased chars are uppercase (`CONST_MAP`).
pub fn py_is_upper(s: &str) -> bool {
    let mut has_cased = false;
    for ch in s.chars() {
        if ch.is_lowercase() {
            return false;
        }
        if ch.is_uppercase() {
            has_cased = true;
        }
    }
    has_cased
}

/// Return true if `name` is a Python built-in function/type (excluded from symbol-graph calls).
pub fn is_py_builtin(name: &str) -> bool {
    matches!(
        name,
        "len" | "str" | "int" | "float" | "bool" | "bytes" | "list" | "dict" | "set" | "frozenset"
            | "tuple" | "sorted" | "reversed" | "enumerate" | "zip" | "map" | "filter" | "sum"
            | "min" | "max" | "abs" | "round" | "all" | "any" | "isinstance" | "issubclass"
            | "hasattr" | "getattr" | "setattr" | "delattr" | "repr" | "hash" | "iter" | "next"
            | "open" | "print" | "super" | "type" | "range" | "object" | "cast"
    )
}

/// Convert a Python `Name`/`Attribute`/`StringLiteral` expression to dotted text (`a.b.c`).
pub fn expr_to_dotted(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Name(n) => Some(n.id.as_str().to_string()),
        Expr::Attribute(a) => Some(format!("{}.{}", expr_to_dotted(&a.value)?, a.attr.as_str())),
        Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
        _ => None,
    }
}

/// Extract normalized type name from a Python type annotation expression (`Optional[pkg.Queue]`).
pub fn annotation_type_name(expr: &Expr) -> String {
    match expr {
        Expr::Name(n) => unwrap_type_name(n.id.as_str()),
        Expr::Attribute(a) => expr_to_dotted(expr)
            .map(|d| unwrap_type_name(&d))
            .unwrap_or_else(|| unwrap_type_name(a.attr.as_str())),
        Expr::StringLiteral(s) => unwrap_type_name(s.value.to_str()),
        Expr::BinOp(b) => {
            let l = annotation_type_name(&b.left);
            if !l.is_empty() { l } else { annotation_type_name(&b.right) }
        }
        Expr::Subscript(sub) => {
            let outer = expr_to_dotted(&sub.value).unwrap_or_default();
            let short = outer.rsplit('.').next().unwrap_or(&outer);
            if matches!(short, "Optional" | "Annotated" | "ClassVar" | "Final" | "Awaitable" | "Result") {
                match sub.slice.as_ref() {
                    Expr::Tuple(t) => t.elts.first().map(annotation_type_name).unwrap_or_default(),
                    other => annotation_type_name(other),
                }
            } else {
                unwrap_type_name(&outer)
            }
        }
        _ => String::new(),
    }
}

/// Decompose a Python attribute/subscript chain (`obj.items[k].buf`) into `(root, [field1, ...])`.
pub fn py_attr_chain(expr: &Expr) -> Option<(String, Vec<String>)> {
    let mut parts = Vec::new();
    let mut cur = expr;
    for _ in 0..16 {
        match cur {
            Expr::Attribute(a) => {
                parts.push(a.attr.as_str().to_string());
                cur = &a.value;
            }
            Expr::Subscript(s) => cur = &s.value,
            Expr::Name(n) => {
                parts.reverse();
                return Some((n.id.as_str().to_string(), parts));
            }
            _ => return None,
        }
    }
    None
}

/// Find the 1-based line of `def`/`async`/`class` after any preceding decorators.
pub fn def_keyword_line(
    range_start: usize,
    name_start: usize,
    last_dec_end: Option<usize>,
    text: &str,
    locator: &LineLocator,
) -> usize {
    let Some(after_dec) = last_dec_end else {
        return locator.line_at(range_start);
    };
    if after_dec < name_start && name_start <= text.len() {
        let bytes = text.as_bytes();
        let mut i = after_dec;
        while i < name_start {
            match bytes[i] {
                b' ' | b'\t' | b'\r' | b'\n' | b'\\' => i += 1,
                b'#' => {
                    while i < name_start && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                _ => return locator.line_at(i),
            }
        }
    }
    locator.line_at(name_start)
}

/// Count positional parameters excluding leading `self`/`cls`.
pub fn positional_param_count(fn_def: &StmtFunctionDef) -> usize {
    let params = &fn_def.parameters;
    let total = params.posonlyargs.len() + params.args.len();
    if total == 0 {
        return 0;
    }
    let first_name = params
        .posonlyargs
        .first()
        .or_else(|| params.args.first())
        .map(|p| p.parameter.name.as_str());
    if matches!(first_name, Some("self" | "cls")) {
        total.saturating_sub(1)
    } else {
        total
    }
}

/// Expression/pattern branch counter used for non-body headers (decorators, params, match patterns).
pub struct ExprBranchCounter {
    pub count: usize,
}

impl<'a> Visitor<'a> for ExprBranchCounter {
    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::If(_) => self.count += 1,
            Expr::BoolOp(b) => self.count += b.values.len().saturating_sub(1),
            _ => {}
        }
        walk_expr(self, expr);
    }

    fn visit_comprehension(&mut self, comprehension: &'a Comprehension) {
        self.count += 1;
        ast::visitor::walk_comprehension(self, comprehension);
    }
}

/// Return true if a Python function/method carries decorator `target`.
pub fn has_py_decorator(f: &StmtFunctionDef, target: &str) -> bool {
    for dec in &f.decorator_list {
        match &dec.expression {
            Expr::Name(n) if n.id.as_str() == target => return true,
            Expr::Attribute(a) if a.attr.as_str() == target => return true,
            Expr::Call(c) => match c.func.as_ref() {
                Expr::Name(n) if n.id.as_str() == target => return true,
                Expr::Attribute(a) if a.attr.as_str() == target => return true,
                _ => {}
            },
            _ => {}
        }
    }
    false
}

/// Return true if a Python function/method carries property/abstract/overload decorators.
pub fn is_exempt_py_decorator(f: &StmtFunctionDef) -> bool {
    has_py_decorator(f, "property")
        || has_py_decorator(f, "abstractmethod")
        || has_py_decorator(f, "overload")
        || has_py_decorator(f, "setter")
        || has_py_decorator(f, "deleter")
}

/// Return true if a Python method body is an abstract stub (`pass`, `...`, or `raise NotImplementedError`).
pub fn py_method_is_stub(f: &StmtFunctionDef) -> bool {
    let mut stmts: &[Stmt] = &f.body;
    if let Some(Stmt::Expr(e)) = stmts.first() {
        if matches!(e.value.as_ref(), Expr::StringLiteral(_)) {
            stmts = &stmts[1..];
        }
    }
    if stmts.is_empty() {
        return true;
    }
    if stmts.len() == 1 {
        return match &stmts[0] {
            Stmt::Pass(_) | Stmt::Raise(_) => true,
            Stmt::Expr(e) => matches!(e.value.as_ref(), Expr::EllipsisLiteral(_)),
            _ => false,
        };
    }
    false
}

/// Count cyclomatic branches in function decorators, parameters, return annotation, and type params.
pub fn count_fn_header_branches(f: &StmtFunctionDef) -> usize {
    let mut c = ExprBranchCounter { count: 0 };
    for dec in &f.decorator_list {
        c.visit_expr(&dec.expression);
    }
    ast::visitor::walk_parameters(&mut c, &f.parameters);
    if let Some(ret) = &f.returns {
        c.visit_expr(ret);
    }
    if let Some(tp) = &f.type_params {
        ast::visitor::walk_type_params(&mut c, tp);
    }
    c.count
}

/// Count cyclomatic branches in class decorators, base arguments, and type params.
pub fn count_cls_header_branches(cls: &StmtClassDef) -> usize {
    let mut c = ExprBranchCounter { count: 0 };
    for dec in &cls.decorator_list {
        c.visit_expr(&dec.expression);
    }
    if let Some(args) = &cls.arguments {
        ast::visitor::walk_arguments(&mut c, args);
    }
    if let Some(tp) = &cls.type_params {
        ast::visitor::walk_type_params(&mut c, tp);
    }
    c.count
}

/// Infer concrete constructor type or `@call:<target>` sentinel from a Python RHS expression.
pub fn infer_py_value_type(
    value: &Expr,
    owner: &str,
    types: &TypeEnv,
    allow_call_sentinel: bool,
) -> Option<String> {
    let inner = match value {
        Expr::Await(a) => a.value.as_ref(),
        other => other,
    };
    let Expr::Call(call) = inner else {
        return None;
    };
    let dotted = expr_to_dotted(&call.func)?;
    let last = dotted.rsplit('.').next().unwrap_or(&dotted);
    if is_py_builtin(last) {
        return None;
    }
    if last.starts_with(|c: char| c.is_uppercase()) {
        let ty = unwrap_type_name(&dotted);
        return if ty.is_empty() { None } else { Some(ty) };
    }
    if !allow_call_sentinel {
        return None;
    }
    if let Some((root, parts)) = py_attr_chain(&call.func) {
        if parts.len() == 1 {
            let qual = if matches!(root.as_str(), "self" | "cls") && !owner.is_empty() {
                owner
            } else {
                types.get_concrete(&root).unwrap_or(&root)
            };
            return Some(format!("{CALL_TYPE_PREFIX}{qual}.{}", parts[0]));
        }
    }
    Some(format!("{CALL_TYPE_PREFIX}{dotted}"))
}

/// Infer local variable type from constructor or single-hop function/method call RHS.
pub fn infer_py_assign_types(targets: &[Expr], value: &Expr, owner: &str, types: &mut TypeEnv) {
    let Some(ty) = infer_py_value_type(value, owner, types, true) else {
        return;
    };
    for t in targets {
        if let Expr::Name(n) = t {
            types.insert(n.id.as_str().to_string(), ty.clone());
        }
    }
}

/// Collect string names listed in top-level `__all__ = [...]`.
pub fn collect_dunder_all(body: &[Stmt]) -> HashSet<String> {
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

/// Extract `(param_name, unwrapped_type)` pairs and detect trivial 1:1 Python pass-through wrappers.
pub fn inspect_py_fn_signature(
    fn_def: &StmtFunctionDef,
    is_method: bool,
    check_pass_through: bool,
) -> (Vec<(String, String)>, Option<String>) {
    let params = &fn_def.parameters;
    let mut out = Vec::with_capacity(
        params.posonlyargs.len() + params.args.len() + params.kwonlyargs.len(),
    );
    let push_p = |p: &ParameterWithDefault, out: &mut Vec<(String, String)>| {
        let nm = p.parameter.name.as_str().to_string();
        let ty = p.parameter.annotation.as_deref().map(annotation_type_name).unwrap_or_default();
        out.push((nm, ty));
    };
    for p in &params.posonlyargs { push_p(p, &mut out); }
    for p in &params.args { push_p(p, &mut out); }
    for p in &params.kwonlyargs { push_p(p, &mut out); }
    let vararg = params.vararg.as_ref().map(|v| v.name.as_str());
    let kwarg = params.kwarg.as_ref().map(|k| k.name.as_str());
    let pt = if check_pass_through {
        let pnames: HashSet<&str> = out
            .iter()
            .enumerate()
            .filter(|(i, (n, _))| !(*i == 0 && matches!(n.as_str(), "self" | "cls")))
            .map(|(_, (n, _))| n.as_str())
            .collect();
        detect_py_pass_through(fn_def, is_method, &pnames, (vararg, kwarg))
    } else {
        None
    };
    (out, pt)
}

fn collect_py_forwarded_args<'a>(
    call: &'a ast::ExprCall,
    param_names: &HashSet<&str>,
    variadics: (Option<&str>, Option<&str>),
    seen: &mut HashSet<&'a str>,
) -> Option<usize> {
    let (vararg, kwarg) = variadics;
    let mut count = 0usize;
    for arg in &call.arguments.args {
        let name = match arg {
            Expr::Name(n) if param_names.contains(n.id.as_str()) => n.id.as_str(),
            Expr::Starred(st) => match st.value.as_ref() {
                Expr::Name(n) if vararg == Some(n.id.as_str()) => n.id.as_str(),
                _ => return None,
            },
            _ => return None,
        };
        if !seen.insert(name) {
            return None;
        }
        count += 1;
    }
    for kw in &call.arguments.keywords {
        let name = match (&kw.arg, &kw.value) {
            (None, Expr::Name(n)) if kwarg == Some(n.id.as_str()) => n.id.as_str(),
            (Some(_), Expr::Name(n)) if param_names.contains(n.id.as_str()) => n.id.as_str(),
            _ => return None,
        };
        if !seen.insert(name) {
            return None;
        }
        count += 1;
    }
    Some(count)
}

fn detect_py_pass_through(
    fn_def: &StmtFunctionDef,
    is_method: bool,
    param_names: &HashSet<&str>,
    variadics: (Option<&str>, Option<&str>),
) -> Option<String> {
    let (vararg, kwarg) = variadics;
    let mut stmts: &[Stmt] = &fn_def.body;
    if let Some(Stmt::Expr(e)) = stmts.first() {
        if matches!(e.value.as_ref(), Expr::StringLiteral(_)) {
            stmts = &stmts[1..];
        }
    }
    if stmts.len() != 1 {
        return None;
    }
    let expr = match &stmts[0] {
        Stmt::Return(r) => r.value.as_deref()?,
        Stmt::Expr(e) => e.value.as_ref(),
        _ => return None,
    };
    let expr = match expr {
        Expr::Await(a) => a.value.as_ref(),
        other => other,
    };
    let Expr::Call(call) = expr else {
        return None;
    };
    let callee_str = expr_to_dotted(&call.func)?;
    let last_seg = callee_str.rsplit('.').next().unwrap_or(&callee_str);
    if is_py_builtin(last_seg) || is_dunder(last_seg) {
        return None;
    }
    let is_self_field = if is_method && callee_str.starts_with("self.") {
        if callee_str.split('.').count() < 3
            || crate::ast_helpers::is_mutating_method("python", last_seg)
            || crate::ast_helpers::is_readonly_method(last_seg)
        {
            return None;
        }
        true
    } else {
        false
    };
    if !callee_str.contains('.') && last_seg.starts_with(|c: char| c.is_uppercase()) {
        return None;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut total_args = 0usize;
    if !is_self_field && callee_str.split('.').count() == 2 {
        if let Some(rp) = callee_str.split('.').next().filter(|r| param_names.contains(r)) {
            seen.insert(rp);
            total_args += 1;
        }
    }
    total_args += collect_py_forwarded_args(call, param_names, variadics, &mut seen)?;
    let expected = param_names.len() + usize::from(vararg.is_some()) + usize::from(kwarg.is_some());
    if (expected == 0 && !is_self_field) || total_args != expected || seen.len() != expected {
        return None;
    }
    Some(callee_str)
}
