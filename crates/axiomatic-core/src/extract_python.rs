//! Native Rust Python AST extractor using `ruff_python_parser` (100% parity with `python_lang.py`).

use std::collections::VecDeque;

use ruff_python_ast::visitor::{walk_expr, walk_parameters, walk_pattern, Visitor};
use ruff_python_ast::{
    self as ast, Comprehension, Decorator, ElifElseClause, ExceptHandler, Expr, MatchCase, Stmt,
    StmtClassDef, StmtFunctionDef, StmtImportFrom,
};
use ruff_python_parser::parse_module;

use crate::extract_python_sem::extract_python_semantics;
use crate::extract_types::{
    check_god_file_smell, is_test_path, CodeSmellData, ExtractedFileData, RawImportData,
};
use crate::line_scan::{count_lines, LineLocator};
use crate::semantic_types::FileSemantics;

fn is_abstract_base_name(name: &str) -> bool {
    matches!(
        name,
        "ABC" | "ABCMeta" | "Protocol" | "Generic" | "Interface" | "TypedDict" | "NamedTuple"
    )
}

fn py_is_upper(s: &str) -> bool {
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

fn is_dunder(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

fn is_data_contract_class(cls: &StmtClassDef) -> bool {
    for dec in &cls.decorator_list {
        match &dec.expression {
            Expr::Name(n) if n.id.as_str() == "dataclass" => return true,
            Expr::Call(call) => match call.func.as_ref() {
                Expr::Name(n) if n.id.as_str() == "dataclass" => return true,
                Expr::Attribute(attr) if attr.attr.as_str() == "dataclass" => return true,
                _ => {}
            },
            _ => {}
        }
    }
    false
}

fn expr_matches_abstract_base(expr: &Expr) -> bool {
    match expr {
        Expr::Name(n) => is_abstract_base_name(n.id.as_str()),
        Expr::Attribute(a) => is_abstract_base_name(a.attr.as_str()),
        Expr::Subscript(sub) => match sub.value.as_ref() {
            Expr::Name(n) => is_abstract_base_name(n.id.as_str()),
            Expr::Attribute(a) => is_abstract_base_name(a.attr.as_str()),
            _ => false,
        },
        _ => false,
    }
}

fn is_abstract_class(cls: &StmtClassDef) -> bool {
    if let Some(args) = &cls.arguments {
        for base in &args.args {
            if expr_matches_abstract_base(base) {
                return true;
            }
        }
        for kw in &args.keywords {
            if kw.arg.as_ref().is_some_and(|id| id.as_str() == "metaclass") {
                match &kw.value {
                    Expr::Name(n) if is_abstract_base_name(n.id.as_str()) => return true,
                    Expr::Attribute(a) if is_abstract_base_name(a.attr.as_str()) => return true,
                    _ => {}
                }
            }
        }
    }
    for stmt in &cls.body {
        if let Stmt::FunctionDef(fn_def) = stmt {
            for dec in &fn_def.decorator_list {
                match &dec.expression {
                    Expr::Name(n) if n.id.as_str() == "abstractmethod" => return true,
                    Expr::Attribute(a) if a.attr.as_str() == "abstractmethod" => return true,
                    _ => {}
                }
            }
        }
    }
    false
}

fn positional_param_count(fn_def: &StmtFunctionDef) -> usize {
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

/// Find the 1-based line number of the `def`/`async` keyword (matching CPython `FunctionDef.lineno`).
fn function_def_line(fn_def: &StmtFunctionDef, text: &str, locator: &LineLocator) -> usize {
    if fn_def.decorator_list.is_empty() {
        return locator.line_at(fn_def.range.start().to_usize());
    }
    let after_dec = fn_def
        .decorator_list
        .last()
        .map(|d| d.range.end().to_usize())
        .unwrap_or(fn_def.range.start().to_usize());
    let name_start = fn_def.name.range.start().to_usize();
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

fn collect_top_level_symbols(
    body: &[Stmt],
    rel_path: &str,
    locator: &LineLocator,
    smells: &mut Vec<CodeSmellData>,
) -> (usize, usize, usize, usize) {
    let mut pub_s = 0usize;
    let mut priv_s = 0usize;
    let mut abst_s = 0usize;
    let mut conc_s = 0usize;

    for stmt in body {
        match stmt {
            Stmt::FunctionDef(fn_def) => {
                if fn_def.name.as_str().starts_with('_') {
                    priv_s += 1;
                } else {
                    pub_s += 1;
                }
                conc_s += 1;
            }
            Stmt::ClassDef(cls) => {
                let is_dto = is_data_contract_class(cls);
                if !is_dto {
                    if cls.name.as_str().starts_with('_') {
                        priv_s += 1;
                    } else {
                        pub_s += 1;
                    }
                }
                if is_abstract_class(cls) {
                    abst_s += 1;
                } else if !is_dto {
                    conc_s += 1;
                }
                for item in &cls.body {
                    if let Stmt::FunctionDef(m) = item {
                        let mname = m.name.as_str();
                        if mname.starts_with('_') && !is_dunder(mname) {
                            priv_s += 1;
                        } else if !mname.starts_with("__") {
                            pub_s += 1;
                        }
                    }
                }
            }
            Stmt::Assign(assign)
                if matches!(
                    assign.value.as_ref(),
                    Expr::Dict(_) | Expr::List(_) | Expr::Set(_)
                ) =>
            {
                let line = locator.line_at(assign.range.start().to_usize());
                for target in &assign.targets {
                    if let Expr::Name(n) = target {
                        let id = n.id.as_str();
                        if !py_is_upper(id) && id != "__all__" {
                            smells.push(CodeSmellData {
                                kind: "mutable-global".to_string(),
                                file: rel_path.to_string(),
                                line,
                                symbol: id.to_string(),
                                detail: format!(
                                    "Module-level mutable container `{id}` creates hidden Connascence of Value."
                                ),
                                connascence_level: "dynamic".to_string(),
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (pub_s, priv_s, abst_s, conc_s)
}

fn collect_import_from(
    node: &StmtImportFrom,
    rel_path: &str,
    locator: &LineLocator,
    imports: &mut Vec<RawImportData>,
    smells: &mut Vec<CodeSmellData>,
) {
    let mut full_target = ".".repeat(node.level as usize);
    if let Some(m) = &node.module {
        full_target.push_str(m.as_str());
    }
    let names: Vec<String> = node.names.iter().map(|a| a.name.as_str().to_string()).collect();
    let is_wild = names.iter().any(|n| n == "*");
    let line = locator.line_at(node.range.start().to_usize());

    imports.push(RawImportData {
        raw_target: full_target.clone(),
        line,
        kind: "from_import".to_string(),
        is_wildcard: is_wild,
        imported_names: names.clone(),
    });
    if is_wild {
        let sym = if full_target.is_empty() {
            "*".to_string()
        } else {
            full_target.clone()
        };
        smells.push(CodeSmellData {
            kind: "wildcard-import".to_string(),
            file: rel_path.to_string(),
            line,
            symbol: sym,
            detail: format!(
                "Wildcard `from {full_target} import *` destroys interface boundaries (Connascence of Name)."
            ),
            connascence_level: "static".to_string(),
        });
    }
    for nm in &names {
        if nm.starts_with('_') && !is_dunder(nm) {
            smells.push(CodeSmellData {
                kind: "private-import".to_string(),
                file: rel_path.to_string(),
                line,
                symbol: format!("{full_target}.{nm}"),
                detail: format!(
                    "Imports private symbol `{nm}` across module boundary (intrusive coupling / secret leak)."
                ),
                connascence_level: "static".to_string(),
            });
        }
    }
}

struct ExprBranchCounter {
    count: usize,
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

fn count_expr_branches(expr: &Expr) -> usize {
    let mut counter = ExprBranchCounter { count: 0 };
    counter.visit_expr(expr);
    counter.count
}

fn count_decorators_branches(decs: &[Decorator]) -> usize {
    let mut counter = ExprBranchCounter { count: 0 };
    for dec in decs {
        counter.visit_expr(&dec.expression);
    }
    counter.count
}

fn count_stmt_expr_branches(stmt: &Stmt) -> usize {
    let mut c = ExprBranchCounter { count: 0 };
    match stmt {
        Stmt::FunctionDef(f) => {
            c.count += count_decorators_branches(&f.decorator_list);
            walk_parameters(&mut c, &f.parameters);
            if let Some(ret) = &f.returns {
                c.visit_expr(ret);
            }
            if let Some(tp) = &f.type_params {
                ast::visitor::walk_type_params(&mut c, tp);
            }
        }
        Stmt::ClassDef(cls) => {
            c.count += count_decorators_branches(&cls.decorator_list);
            if let Some(args) = &cls.arguments {
                ast::visitor::walk_arguments(&mut c, args);
            }
            if let Some(tp) = &cls.type_params {
                ast::visitor::walk_type_params(&mut c, tp);
            }
        }
        Stmt::Return(r) => {
            if let Some(v) = &r.value {
                c.visit_expr(v);
            }
        }
        Stmt::Delete(d) => {
            for t in &d.targets {
                c.visit_expr(t);
            }
        }
        Stmt::TypeAlias(ta) => {
            c.visit_expr(&ta.name);
            if let Some(tp) = &ta.type_params {
                ast::visitor::walk_type_params(&mut c, tp);
            }
            c.visit_expr(&ta.value);
        }
        Stmt::Assign(_)
        | Stmt::AugAssign(_)
        | Stmt::AnnAssign(_)
        | Stmt::For(_)
        | Stmt::While(_)
        | Stmt::If(_)
        | Stmt::With(_)
        | Stmt::Match(_)
        | Stmt::Raise(_)
        | Stmt::Assert(_)
        | Stmt::Expr(_) => visit_non_def_stmt_exprs(&mut c, stmt),
        Stmt::Try(_) | Stmt::Import(_) | Stmt::ImportFrom(_) | Stmt::Global(_) | Stmt::Nonlocal(_)
        | Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) | Stmt::IpyEscapeCommand(_) => {}
    }
    c.count
}

fn visit_non_def_stmt_exprs(c: &mut ExprBranchCounter, stmt: &Stmt) {
    match stmt {
        Stmt::Assign(a) => {
            a.targets.iter().for_each(|t| c.visit_expr(t));
            c.visit_expr(&a.value);
        }
        Stmt::AugAssign(a) => { c.visit_expr(&a.target); c.visit_expr(&a.value); }
        Stmt::AnnAssign(a) => {
            c.visit_expr(&a.target);
            c.visit_expr(&a.annotation);
            if let Some(v) = &a.value { c.visit_expr(v); }
        }
        Stmt::For(f) => { c.visit_expr(&f.target); c.visit_expr(&f.iter); }
        Stmt::While(w) => c.visit_expr(&w.test),
        Stmt::If(s) => c.visit_expr(&s.test),
        Stmt::With(w) => {
            for item in &w.items {
                c.visit_expr(&item.context_expr);
                if let Some(v) = &item.optional_vars { c.visit_expr(v); }
            }
        }
        Stmt::Match(m) => c.visit_expr(&m.subject),
        Stmt::Raise(r) => {
            if let Some(e) = &r.exc { c.visit_expr(e); }
            if let Some(cause) = &r.cause { c.visit_expr(cause); }
        }
        Stmt::Assert(a) => {
            c.visit_expr(&a.test);
            if let Some(msg) = &a.msg { c.visit_expr(msg); }
        }
        Stmt::Expr(e) => c.visit_expr(&e.value),
        _ => {}
    }
}

enum BfsItem<'a> {
    Stmt(&'a Stmt, i32),
    ElifChain(&'a [ElifElseClause], i32),
    ExceptHandler(&'a ExceptHandler, i32),
    MatchCase(&'a MatchCase, i32),
}

struct BfsWalkState {
    total_cc: usize,
    fn_scope_cc: Vec<usize>,
    max_params: usize,
    imports: Vec<RawImportData>,
    smells: Vec<CodeSmellData>,
}

impl BfsWalkState {
    fn add_cc(&mut self, inc: usize, scope: i32) {
        if inc > 0 {
            self.total_cc += inc;
            if scope >= 0 {
                self.fn_scope_cc[scope as usize] += inc;
            }
        }
    }
}

fn push_stmts<'a>(stmts: &'a [Stmt], scope: i32, queue: &mut VecDeque<BfsItem<'a>>) {
    for s in stmts {
        queue.push_back(BfsItem::Stmt(s, scope));
    }
}

fn push_if_tail<'a>(
    clauses: &'a [ElifElseClause],
    scope: i32,
    queue: &mut VecDeque<BfsItem<'a>>,
) {
    if let Some(first) = clauses.first() {
        if first.test.is_some() {
            queue.push_back(BfsItem::ElifChain(clauses, scope));
        } else {
            push_stmts(&first.body, scope, queue);
        }
    }
}

struct PyWalkCtx<'a> {
    rel_path: &'a str,
    text: &'a str,
    locator: &'a LineLocator,
}

fn process_bfs_stmt<'a>(
    ctx: &PyWalkCtx<'_>,
    stmt: &'a Stmt,
    scope: i32,
    state: &mut BfsWalkState,
    queue: &mut VecDeque<BfsItem<'a>>,
) {
    let stmt_inc = match stmt {
        Stmt::If(_) | Stmt::For(_) | Stmt::While(_) | Stmt::With(_) => 1,
        Stmt::Match(m) => m.cases.len().saturating_sub(1),
        _ => 0,
    };
    state.add_cc(stmt_inc, scope);

    let child_scope = match stmt {
        Stmt::FunctionDef(fn_def) => {
            let new_scope = state.fn_scope_cc.len() as i32;
            state.fn_scope_cc.push(1);
            let pcount = positional_param_count(fn_def);
            state.max_params = state.max_params.max(pcount);
            if pcount >= 6 {
                let name = fn_def.name.as_str();
                state.smells.push(CodeSmellData {
                    kind: "high-arity-cop".to_string(),
                    file: ctx.rel_path.to_string(),
                    line: function_def_line(fn_def, ctx.text, ctx.locator),
                    symbol: name.to_string(),
                    detail: format!(
                        "Function `{name}` takes {pcount} positional parameters (Connascence of Position); use `*` keyword-only params or a typed config object."
                    ),
                    connascence_level: "static".to_string(),
                });
            }
            new_scope
        }
        Stmt::ClassDef(_) => -1,
        _ => scope,
    };

    state.add_cc(count_stmt_expr_branches(stmt), child_scope);

    match stmt {
        Stmt::Import(imp) => {
            let line = ctx.locator.line_at(imp.range.start().to_usize());
            for alias in &imp.names {
                state.imports.push(RawImportData {
                    raw_target: alias.name.as_str().to_string(),
                    line,
                    kind: "import".to_string(),
                    is_wildcard: false,
                    imported_names: Vec::new(),
                });
            }
        }
        Stmt::ImportFrom(imp) => {
            collect_import_from(imp, ctx.rel_path, ctx.locator, &mut state.imports, &mut state.smells);
        }
        Stmt::FunctionDef(f) => push_stmts(&f.body, child_scope, queue),
        Stmt::ClassDef(cls) => push_stmts(&cls.body, child_scope, queue),
        Stmt::For(f) => {
            push_stmts(&f.body, child_scope, queue);
            push_stmts(&f.orelse, child_scope, queue);
        }
        Stmt::While(w) => {
            push_stmts(&w.body, child_scope, queue);
            push_stmts(&w.orelse, child_scope, queue);
        }
        Stmt::If(s) => {
            push_stmts(&s.body, child_scope, queue);
            push_if_tail(&s.elif_else_clauses, child_scope, queue);
        }
        Stmt::With(w) => push_stmts(&w.body, child_scope, queue),
        Stmt::Match(m) => {
            for case in &m.cases {
                queue.push_back(BfsItem::MatchCase(case, child_scope));
            }
        }
        Stmt::Try(t) => {
            push_stmts(&t.body, child_scope, queue);
            for h in &t.handlers {
                queue.push_back(BfsItem::ExceptHandler(h, child_scope));
            }
            push_stmts(&t.orelse, child_scope, queue);
            push_stmts(&t.finalbody, child_scope, queue);
        }
        _ => {}
    }
}

fn empty_fallback_file(
    rel_path: &str,
    module_id: &str,
    loc: usize,
    blank: usize,
    comment: usize,
) -> ExtractedFileData {
    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "python".to_string(),
        module_id: module_id.to_string(),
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
        smells: check_god_file_smell(rel_path, loc, 1, None),
        is_test: is_test_path(rel_path),
        semantics: FileSemantics::default(),
    }
}

/// Extract Python AST imports, symbols, cyclomatic complexity, and smells (`python_lang.extract_python_file`).
pub fn extract_python_file(rel_path: &str, text: &str, module_id: &str) -> ExtractedFileData {
    let (loc, blank, comment) = count_lines(text, "#");
    if text.contains('\0') {
        return empty_fallback_file(rel_path, module_id, loc, blank, comment);
    }
    let parsed = match parse_module(text) {
        Ok(p) => p,
        Err(_) => return empty_fallback_file(rel_path, module_id, loc, blank, comment),
    };

    let locator = LineLocator::new(text);
    let body = parsed.suite();
    let mut initial_smells = Vec::new();
    let (pub_s, priv_s, abst_s, conc_s) =
        collect_top_level_symbols(body, rel_path, &locator, &mut initial_smells);
    let semantics = extract_python_semantics(rel_path, text, body, &locator);

    let mut state = BfsWalkState {
        total_cc: 1,
        fn_scope_cc: Vec::new(),
        max_params: 0,
        imports: Vec::new(),
        smells: initial_smells,
    };
    let ctx = PyWalkCtx {
        rel_path,
        text,
        locator: &locator,
    };

    let mut queue: VecDeque<BfsItem<'_>> = VecDeque::with_capacity(body.len());
    for stmt in body {
        queue.push_back(BfsItem::Stmt(stmt, -1));
    }

    while let Some(item) = queue.pop_front() {
        match item {
            BfsItem::Stmt(stmt, scope) => {
                process_bfs_stmt(&ctx, stmt, scope, &mut state, &mut queue);
            }
            BfsItem::ElifChain(clauses, scope) => {
                if let Some((first, rest)) = clauses.split_first() {
                    state.add_cc(1, scope);
                    if let Some(test) = &first.test {
                        state.add_cc(count_expr_branches(test), scope);
                    }
                    for s in &first.body {
                        queue.push_back(BfsItem::Stmt(s, scope));
                    }
                    push_if_tail(rest, scope, &mut queue);
                }
            }
            BfsItem::ExceptHandler(ExceptHandler::ExceptHandler(h), scope) => {
                state.add_cc(1, scope);
                if let Some(ty) = &h.type_ {
                    state.add_cc(count_expr_branches(ty), scope);
                }
                for s in &h.body {
                    queue.push_back(BfsItem::Stmt(s, scope));
                }
            }
            BfsItem::MatchCase(case, scope) => {
                let mut c = ExprBranchCounter { count: 0 };
                walk_pattern(&mut c, &case.pattern);
                if let Some(g) = &case.guard {
                    c.visit_expr(g);
                }
                state.add_cc(c.count, scope);
                for s in &case.body {
                    queue.push_back(BfsItem::Stmt(s, scope));
                }
            }
        }
    }

    let max_fn_cc = state.fn_scope_cc.into_iter().max().unwrap_or(1);
    state
        .smells
        .extend(check_god_file_smell(rel_path, loc, state.total_cc, Some(max_fn_cc)));

    ExtractedFileData {
        rel_path: rel_path.to_string(),
        language: "python".to_string(),
        module_id: module_id.to_string(),
        loc,
        blank_lines: blank,
        comment_lines: comment,
        public_symbols: pub_s,
        private_symbols: priv_s,
        abstract_symbols: abst_s,
        concrete_symbols: conc_s,
        cyclomatic_complexity: state.total_cc,
        max_function_complexity: max_fn_cc,
        max_param_count: state.max_params,
        imports: state.imports,
        smells: state.smells,
        is_test: is_test_path(rel_path),
        semantics,
    }
}

#[cfg(test)]
mod tests {
    use super::extract_python_file;

    #[test]
    fn python_ast_extracts_symbols_cc_match_decorators_and_smells() {
        let code = r#"
from dataclasses import dataclass
from typing import Protocol
from . import helper
from pkg.sub import _secret
from pkg.wild import *

shared_cache = {}
CONST_MAP = {}

class Store(Protocol):
    def get(self, k): ...

@dataclass(frozen=True)
class Item:
    x: int

def outer(a, b, c, d, e, f, *, kw=1):
    def inner(y):
        return 1 if (y and a) else 0
    match a:
        case 1:
            return inner(b)
        case 2:
            return [i for i in range(3) if i > 0]
        case _:
            return 0
"#;
        let sf = extract_python_file("pkg/mod.py", code, "pkg/mod");
        assert_eq!(sf.public_symbols, 3);
        assert_eq!(sf.abstract_symbols, 1);
        assert_eq!(sf.concrete_symbols, 1);
        assert_eq!(sf.max_param_count, 6);
        assert_eq!(sf.cyclomatic_complexity, 6);
        assert_eq!(sf.max_function_complexity, 4);
        assert!(sf.smells.iter().any(|s| s.kind == "mutable-global" && s.symbol == "shared_cache"));
        assert!(!sf.smells.iter().any(|s| s.symbol == "CONST_MAP"));
        assert!(sf.smells.iter().any(|s| s.kind == "wildcard-import"));
        assert!(sf.smells.iter().any(|s| s.kind == "private-import"));
        assert!(sf.smells.iter().any(|s| s.kind == "high-arity-cop" && s.symbol == "outer"));
    }

    #[test]
    fn python_syntax_error_and_nul_fallback() {
        let bad = "def broken(:\n    pass\n";
        let sf = extract_python_file("bad.py", bad, "bad");
        assert_eq!(sf.cyclomatic_complexity, 1);
        assert_eq!(sf.imports.len(), 0);

        let nul = "x = 1\0\n";
        let sf2 = extract_python_file("nul.py", nul, "nul");
        assert_eq!(sf2.cyclomatic_complexity, 1);
    }
}
