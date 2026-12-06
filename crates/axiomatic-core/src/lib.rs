//! Pure-Rust core engine for Axiomatic (zero Python/PyO3 dependencies).
//!
//! Structured as a strict lower-triangular module DAG shared by both `axiomatic-py`
//! (`axiomatic._native`) and the standalone native CLI (`axiomatic-cli`).

pub mod allowlist;
pub mod ast_helpers;
pub mod axiomatic_math;
pub mod bitset;
pub mod blank_literals;
pub mod branches;
pub mod cache_store;
pub mod comments;
pub mod csr;
pub mod cut_plan;
pub mod deslop;
pub mod dsm_eval;
pub mod dsm_types;
pub mod extract_batch;
pub mod extract_go;
pub mod extract_go_syntax;
pub mod extract_polyglot;
pub mod extract_python;
pub mod extract_python_sem;
pub mod extract_python_syntax;
pub mod extract_rust;
pub mod extract_rust_syntax;
pub mod extract_ts_decls;
pub mod extract_ts_js;
pub mod extract_ts_syntax;
pub mod extract_types;
pub mod fn_complexity;
pub mod frdp_spec;
pub mod frdp_types;
pub mod json_writer;
pub mod line_scan;
pub mod optimizer;
pub mod optimizer_smells;
pub mod path_match;
pub mod pipeline;
pub mod render_html;
pub mod render_terminal;
pub mod replay;
pub mod repo_scanner;
pub mod resolve_py_go;
pub mod resolve_rust_poly;
pub mod resolve_ts_js;
pub mod rounding;
pub mod scan_types;
pub mod scc;
pub mod semantic_checks;
pub mod semantic_index;
pub mod semantic_types;
pub mod symbol_graph;
