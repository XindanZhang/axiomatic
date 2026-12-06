//! Shared Layer-0 semantic AST data types for cross-module analysis (zero internal dependencies).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// A symbol (function, method, class, struct, trait, interface, type alias) extracted from an AST.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolDef {
    pub name: String,
    /// `"fn" | "method" | "class" | "struct" | "enum" | "interface" | "trait" | "type_alias" | "const"`
    pub kind: String,
    /// Enclosing class/struct/trait name for methods; empty for top-level declarations.
    pub owner: String,
    pub is_public: bool,
    pub is_abstract: bool,
    /// Pure immutable/data DTO type exempt from `field-leak` and operational shallow-API width.
    pub is_dto: bool,
    /// Owned stateful type with behavioral methods (eligible for cross-module `field-leak` checks).
    pub is_stateful: bool,
    /// Candidate trivial 1:1 forwarding pass-through wrapper.
    pub is_pass_through: bool,
    /// Forwarding callee expression (e.g. `inner.run` or `core_fn`), empty if not pass-through.
    pub delegate_target: String,
    /// Declared instance/struct field names on types.
    pub fields: Vec<String>,
    /// Declared return type name on functions/methods (unwrapped), empty if none/primitive.
    #[serde(default)]
    pub return_type: String,
    /// AST-derived receiver mutation analysis for methods (`Some(true)` mutates, `Some(false)` read-only, `None` unknown/non-method).
    #[serde(default)]
    pub mutates_self: Option<bool>,
    /// Declared field `(field_name, unwrapped_type)` pairs on class/struct types.
    #[serde(default)]
    pub field_types: Vec<(String, String)>,
    pub param_count: usize,
    pub line: usize,
    pub complexity: usize,
    pub body_lines: usize,
}

/// An explicit symbol or namespace import binding extracted from an AST.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportBinding {
    pub raw_target: String,
    pub orig_name: String,
    pub local_name: String,
    pub is_namespace: bool,
    pub is_type_only: bool,
    pub is_wildcard: bool,
    pub line: usize,
}

/// A barrel re-export (`export { a as b } from ...`, `export * from ...`, Python package re-export).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReExportSpec {
    pub raw_target: String,
    pub orig_name: String,
    pub exported_name: String,
    pub is_wildcard: bool,
    pub is_type_only: bool,
    pub line: usize,
}

/// A candidate cross-module field write, mutable borrow, mutating call, or interior reach-in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldAccessSite {
    pub receiver: String,
    pub receiver_type: String,
    pub field: String,
    pub chain: String,
    /// `"write" | "mutate_call" | "mut_borrow" | "deep_chain" | "private_read"`
    pub access_kind: String,
    pub caller_symbol: String,
    pub caller_owner: String,
    pub line: usize,
}

/// A symbol-to-symbol call, type reference, or inheritance reference inside a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolRef {
    pub caller: String,
    pub qualifier: String,
    pub callee: String,
    /// `"call" | "type_ref" | "inherit"`
    pub ref_kind: String,
    pub line: usize,
}

/// Per-file AST semantic inventory extracted in a single pass and persisted in the incremental cache.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSemantics {
    pub package_name: String,
    pub has_ast_semantics: bool,
    pub symbols: Vec<SymbolDef>,
    pub import_bindings: Vec<ImportBinding>,
    pub reexports: Vec<ReExportSpec>,
    pub field_accesses: Vec<FieldAccessSite>,
    pub symbol_refs: Vec<SymbolRef>,
    /// Public operational symbols (excluding pure DTOs, interfaces/traits, type aliases, enums, consts).
    pub op_public_symbols: Option<usize>,
    /// Confirmed public pass-through wrapper functions/methods in this file.
    pub pass_through_count: usize,
    /// True when the file is purely schemas/DTOs/types/interfaces with no operational API.
    pub is_schema_file: bool,
}

/// Cross-module semantic analysis results consumed by `dsm_eval` and `optimizer`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticReport {
    /// Cross-module symbol-level SCCs: `(modules, files, symbol_labels)`.
    pub symbol_cycles: Vec<(Vec<String>, Vec<String>, Vec<String>)>,
    /// Modules whose files are all covered by AST semantic extraction (Python/TS/JS/Rust/Go).
    pub covered_modules: BTreeSet<String>,
    /// Module pairs `(src_mod, dst_mod)` carrying a cross-module `field-leak`.
    pub field_leak_edges: BTreeSet<(String, String)>,
    /// Per-module confirmed pass-through wrapper counts.
    pub module_pass_throughs: BTreeMap<String, usize>,
}
