//! Python class, field, and import declaration helpers (Layer 2 — called inside single-pass `extract_python`).

use std::collections::{HashMap, HashSet};

use ruff_python_ast::{self as ast, Expr, Stmt, StmtClassDef, StmtFunctionDef, StmtImportFrom};

use crate::ast_helpers::TypeEnv;
use crate::extract_python_syntax::{
    annotation_type_name, has_py_decorator, infer_py_value_type, is_dunder, py_attr_chain,
};
use crate::extract_types::{CodeSmellData, RawImportData};
use crate::semantic_types::{ImportBinding, ReExportSpec};

/// Accumulator for Python class fields and their declared/inferred type names.
#[derive(Default)]
pub struct PyFieldAcc {
    pub fields: Vec<String>,
    pub field_types: Vec<(String, String)>,
    field_set: HashSet<String>,
    ftype_set: HashSet<String>,
}

impl PyFieldAcc {
    pub fn record(&mut self, name: &str, ty: Option<&str>) {
        if self.field_set.insert(name.to_string()) {
            self.fields.push(name.to_string());
        }
        if let Some(t) = ty.filter(|t| !t.is_empty()) {
            if self.ftype_set.insert(name.to_string()) {
                self.field_types.push((name.to_string(), t.to_string()));
            }
        }
    }

    /// Collect field names declared in `__slots__ = (...)`.
    pub fn record_slots(&mut self, a: &ast::StmtAssign) {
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
                self.record(s.value.to_str(), None);
            }
        }
    }
}

/// Classification flags extracted from a Python class definition.
pub struct PyClassFlags {
    pub is_dc: bool,
    pub is_frozen_dc: bool,
    pub is_abstract: bool,
    pub is_abstract_metric: bool,
    pub is_dto_base: bool,
    pub bases: Vec<String>,
}

/// Classify a Python class's dataclass, abstract, DTO-base flags, and base type names.
pub fn classify_py_class(cls: &StmtClassDef) -> PyClassFlags {
    let mut is_dc = false;
    let mut is_frozen = false;
    for dec in &cls.decorator_list {
        match &dec.expression {
            Expr::Name(n) if n.id.as_str() == "dataclass" => is_dc = true,
            Expr::Attribute(a) if a.attr.as_str() == "dataclass" => is_dc = true,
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
    let mut is_abs_metric = false;
    let mut is_dto_b = false;
    let mut bases = Vec::new();
    if let Some(args) = &cls.arguments {
        for base in &args.args {
            let bname = annotation_type_name(base);
            let short = bname.rsplit('.').next().unwrap_or(&bname);
            if matches!(short, "ABC" | "ABCMeta" | "Protocol" | "Generic" | "Interface") {
                is_abs = true;
                is_abs_metric = true;
            }
            if matches!(short, "TypedDict" | "NamedTuple") {
                is_abs_metric = true;
                is_dto_b = true;
            } else if matches!(
                short,
                "Enum" | "IntEnum" | "StrEnum" | "Flag" | "IntFlag" | "Exception" | "BaseException"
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
                    is_abs_metric = true;
                }
            }
        }
    }
    for stmt in &cls.body {
        if let Stmt::FunctionDef(f) = stmt {
            if has_py_decorator(f, "abstractmethod") {
                is_abs = true;
                is_abs_metric = true;
            }
        }
    }
    PyClassFlags {
        is_dc,
        is_frozen_dc: is_frozen,
        is_abstract: is_abs,
        is_abstract_metric: is_abs_metric,
        is_dto_base: is_dto_b,
        bases,
    }
}

/// Collect `self.<field>` declarations and inferred/annotated field types inside a Python method.
pub fn collect_self_fields_and_types(fn_def: &StmtFunctionDef, acc: &mut PyFieldAcc) {
    let mut param_types: HashMap<&str, String> = HashMap::new();
    let params = &fn_def.parameters;
    for p in params.posonlyargs.iter().chain(&params.args).chain(&params.kwonlyargs) {
        if let Some(ann) = p.parameter.annotation.as_deref() {
            let ty = annotation_type_name(ann);
            if !ty.is_empty() {
                param_types.insert(p.parameter.name.as_str(), ty);
            }
        }
    }
    collect_self_stmts(&fn_def.body, &param_types, acc);
}

fn collect_self_stmts(
    stmts: &[Stmt],
    param_types: &HashMap<&str, String>,
    acc: &mut PyFieldAcc,
) {
    let empty_env = TypeEnv::default();
    for s in stmts {
        match s {
            Stmt::Assign(a) => {
                let rhs_ty = match a.value.as_ref() {
                    Expr::Name(n) => param_types.get(n.id.as_str()).cloned(),
                    val => infer_py_value_type(val, "", &empty_env, false),
                };
                for t in &a.targets {
                    if let Some((root, parts)) = py_attr_chain(t) {
                        if root == "self" && parts.len() == 1 {
                            acc.record(&parts[0], rhs_ty.as_deref());
                        }
                    }
                }
            }
            Stmt::AnnAssign(a) => {
                if let Some((root, parts)) = py_attr_chain(&a.target) {
                    if root == "self" && parts.len() == 1 {
                        let ty = annotation_type_name(&a.annotation);
                        acc.record(&parts[0], Some(&ty));
                    }
                }
            }
            Stmt::If(i) => {
                collect_self_stmts(&i.body, param_types, acc);
                for c in &i.elif_else_clauses {
                    collect_self_stmts(&c.body, param_types, acc);
                }
            }
            _ => {}
        }
    }
}

/// Output buffers updated while recording Python `import` and `from ... import ...` statements.
pub struct PyImportSink<'a> {
    pub rel_path: &'a str,
    pub is_init: bool,
    pub all_names: &'a HashSet<String>,
    pub imports: &'a mut Vec<RawImportData>,
    pub smells: &'a mut Vec<CodeSmellData>,
    pub bindings: &'a mut Vec<ImportBinding>,
    pub reexports: &'a mut Vec<ReExportSpec>,
}

/// Record a Python `import a, b as c` statement into `sink`.
pub fn record_py_import(
    sink: &mut PyImportSink<'_>,
    imp: &ast::StmtImport,
    line: usize,
    is_type_only: bool,
) {
    for alias in &imp.names {
        let raw = alias.name.as_str();
        let local = alias
            .asname
            .as_ref()
            .map(|a| a.as_str())
            .unwrap_or_else(|| raw.split('.').next().unwrap_or(raw));
        sink.imports.push(RawImportData {
            raw_target: raw.to_string(),
            line,
            kind: "import".to_string(),
            is_wildcard: false,
            imported_names: Vec::new(),
        });
        sink.bindings.push(ImportBinding {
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

/// Record a Python `from pkg import a as b` statement, re-exports, and import smells into `sink`.
pub fn record_py_import_from(
    sink: &mut PyImportSink<'_>,
    imp: &StmtImportFrom,
    line: usize,
    flags: (bool, bool),
) {
    let (is_type_only, can_reexport) = flags;
    let mut full_target = ".".repeat(imp.level as usize);
    if let Some(m) = &imp.module {
        full_target.push_str(m.as_str());
    }
    let mut names = Vec::with_capacity(imp.names.len());
    let mut is_wild = false;
    for alias in &imp.names {
        let orig = alias.name.as_str();
        let wild = orig == "*";
        is_wild |= wild;
        names.push(orig.to_string());
        let local = alias.asname.as_ref().map(|a| a.as_str()).unwrap_or(orig);
        sink.bindings.push(ImportBinding {
            raw_target: full_target.clone(),
            orig_name: orig.to_string(),
            local_name: local.to_string(),
            is_namespace: false,
            is_type_only,
            is_wildcard: wild,
            line,
        });
        if can_reexport && (sink.is_init || sink.all_names.contains(local)) {
            sink.reexports.push(ReExportSpec {
                raw_target: full_target.clone(),
                orig_name: orig.to_string(),
                exported_name: local.to_string(),
                is_wildcard: wild,
                is_type_only,
                line,
            });
        }
    }
    if is_wild {
        let sym = if full_target.is_empty() { "*".to_string() } else { full_target.clone() };
        sink.smells.push(CodeSmellData {
            kind: "wildcard-import".to_string(),
            file: sink.rel_path.to_string(),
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
            sink.smells.push(CodeSmellData {
                kind: "private-import".to_string(),
                file: sink.rel_path.to_string(),
                line,
                symbol: format!("{full_target}.{nm}"),
                detail: format!(
                    "Imports private symbol `{nm}` across module boundary (intrusive coupling / secret leak)."
                ),
                connascence_level: "static".to_string(),
            });
        }
    }
    sink.imports.push(RawImportData {
        raw_target: full_target,
        line,
        kind: "from_import".to_string(),
        is_wildcard: is_wild,
        imported_names: names,
    });
}

/// Emit `mutable-global` smells for top-level non-uppercase mutable containers (`dict`/`list`/`set`).
pub fn check_py_mutable_global(
    a: &ast::StmtAssign,
    rel_path: &str,
    line: usize,
    smells: &mut Vec<CodeSmellData>,
) {
    if !matches!(a.value.as_ref(), Expr::Dict(_) | Expr::List(_) | Expr::Set(_)) {
        return;
    }
    for target in &a.targets {
        if let Expr::Name(n) = target {
            let id = n.id.as_str();
            if !crate::extract_python_syntax::py_is_upper(id) && id != "__all__" {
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
