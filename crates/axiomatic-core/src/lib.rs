//! Pure-Rust core engine for Axiomatic (zero Python/PyO3 dependencies).
//!
//! Structured as a strict lower-triangular module DAG so both `axiomatic-py` (Phase 2)
//! and a future standalone Rust CLI (Phase 3) share the exact same engine.

pub mod bitset;
pub mod blank_literals;
pub mod branches;
pub mod comments;
pub mod csr;
pub mod cut_plan;
pub mod extract_batch;
pub mod extract_go_rust;
pub mod extract_polyglot;
pub mod extract_ts_js;
pub mod extract_types;
pub mod fn_complexity;
pub mod line_scan;
pub mod replay;
pub mod scc;
