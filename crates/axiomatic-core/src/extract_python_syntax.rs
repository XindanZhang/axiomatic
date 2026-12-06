//! Pure Python AST semantic syntax helpers (annotations, decorators, class flags, pass-through; Layer 1).

use std::collections::HashSet;

use ruff_python_ast::{Expr, ParameterWithDefault, Stmt, StmtClassDef, StmtFunctionDef};

use crate::ast_helpers::unwrap_type_name;

/// Return true if `name` is a Python built-in function/type (excluded from symbol-graph calls).
pub fn is_py_builtin(name: &str) -> bool {
    matches!(
        name,
        "len"
            | "str"
            | "int"
            | "float"
            | "bool"
            | "bytes"
            | "list"
            | "dict"
            | "set"
            | "frozenset"
            | "tuple"
            | "sorted"
            | "reversed"
            | "enumerate"
            | "zip"
            | "map"
            | "filter"
            | "sum"
            | "min"
            | "max"
            | "abs"
            | "round"
            | "all"
            | "any"
            | "isinstance"
            | "issubclass"
            | "hasattr"
            | "getattr"
            | "setattr"
            | "delattr"
            | "repr"
            | "hash"
            | "iter"
            | "next"
            | "open"
            | "print"
            | "super"
            | "type"
            | "range"
            | "object"
            | "cast"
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
            if matches!(short, "Optional" | "Annotated" | "ClassVar" | "Final") {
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

fn has_decorator(f: &StmtFunctionDef, target: &str) -> bool {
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
    has_decorator(f, "property")
        || has_decorator(f, "abstractmethod")
        || has_decorator(f, "overload")
        || has_decorator(f, "setter")
        || has_decorator(f, "deleter")
}

/// Classify a Python class's `(is_dc, is_frozen_dc, is_abstract, is_dto_base, base_names)`.
pub fn classify_py_class(cls: &StmtClassDef) -> (bool, bool, bool, bool, Vec<String>) {
    let mut is_dc = false;
    let mut is_frozen = false;
    for dec in &cls.decorator_list {
        match &dec.expression {
            Expr::Name(n) if n.id.as_str() == "dataclass" => is_dc = true,
            Expr::Call(call) => {
                let matched = match call.func.as_ref() {
                    Expr::Name(n) => n.id.as_str() == "dataclass",
                    Expr::Attribute(a) => a.attr.as_str() == "dataclass",
                    _ => false,
                };
                if matched {
                    is_dc = true;
                    for kw in &call.arguments.keywords {
                        if kw.arg.as_ref().is_some_and(|a| a.as_str() == "frozen") {
                            if let Expr::BooleanLiteral(b) = &kw.value {
                                is_frozen = b.value;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let mut is_abs = false;
    let mut is_dto_b = false;
    let mut bases = Vec::new();
    if let Some(args) = &cls.arguments {
        for base in &args.args {
            let bname = annotation_type_name(base);
            let short = bname.rsplit('.').next().unwrap_or(&bname);
            if matches!(short, "ABC" | "ABCMeta" | "Protocol" | "Generic" | "Interface") {
                is_abs = true;
            }
            if matches!(
                short,
                "TypedDict"
                    | "NamedTuple"
                    | "Enum"
                    | "IntEnum"
                    | "StrEnum"
                    | "Flag"
                    | "IntFlag"
                    | "Exception"
                    | "BaseException"
            ) {
                is_dto_b = true;
            }
            if !bname.is_empty() {
                bases.push(bname);
            }
        }
        for kw in &args.keywords {
            if kw.arg.as_ref().is_some_and(|id| id.as_str() == "metaclass") {
                let mname = annotation_type_name(&kw.value);
                let short = mname.rsplit('.').next().unwrap_or(&mname);
                if matches!(short, "ABC" | "ABCMeta" | "Protocol" | "Generic" | "Interface") {
                    is_abs = true;
                }
            }
        }
    }
    for stmt in &cls.body {
        if let Stmt::FunctionDef(f) = stmt {
            if has_decorator(f, "abstractmethod") {
                is_abs = true;
            }
        }
    }
    (is_dc, is_frozen, is_abs, is_dto_b, bases)
}

/// Extract `(params, vararg, kwarg)` and detect trivial 1:1 Python pass-through wrappers.
pub fn inspect_py_fn_signature(
    fn_def: &StmtFunctionDef,
    is_method: bool,
    check_pass_through: bool,
) -> (Vec<(String, String)>, Option<String>) {
    let params = &fn_def.parameters;
    let mut out = Vec::new();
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
    call: &'a ruff_python_ast::ExprCall,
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
    if is_py_builtin(last_seg) || (last_seg.starts_with("__") && last_seg.ends_with("__")) {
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
