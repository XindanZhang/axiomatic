//! Thin PyO3 bridge exposing `axiomatic-core`'s multi-threaded static extractors and semantic scanner.

use std::path::PathBuf;

use axiomatic_core::branches::estimate_branch_complexity as core_branch_complexity;
use axiomatic_core::comments::{
    strip_c_style_comments as core_strip_c_style, strip_hash_comments as core_strip_hash,
};
use axiomatic_core::extract_batch::{
    extract_files_batch as core_extract_files_batch,
    extract_single_text as core_extract_single_text,
};
use axiomatic_core::extract_types::ExtractedFileData;
use axiomatic_core::fn_complexity::estimate_max_function_complexity as core_max_fn_cc;
use axiomatic_core::line_scan::count_lines as core_count_lines;
use axiomatic_core::repo_scanner::scan_repository as core_scan_repository;
use axiomatic_core::scan_types::ScanConfig;
use pyo3::prelude::{pyfunction, wrap_pyfunction, Bound, PyModule, PyModuleMethods, PyResult, Python};

type RawImportTuple = (String, usize, String, bool, Vec<String>);
type CodeSmellTuple = (String, String, usize, String, String, String);
type FileMetricsTuple = (usize, usize, usize, usize, usize, usize, usize, usize, usize, usize);
type ExtractedFileTuple = (
    String,
    String,
    String,
    FileMetricsTuple,
    Vec<RawImportTuple>,
    Vec<CodeSmellTuple>,
    bool,
);
type ExtractedBatchTuple = (String, i64, u64, ExtractedFileTuple);
type FileSemSummaryTuple = (bool, Option<usize>, usize, usize, bool);
type NativeFileTuple = (ExtractedFileTuple, FileSemSummaryTuple);
type EvidenceTuple = (String, String, usize, String, String);
type NativeEdgeTuple = (String, String, usize, Vec<EvidenceTuple>, String, usize);
type SymbolCycleTuple = (Vec<String>, Vec<String>, Vec<String>);
type NativeSemanticReportTuple = (
    Vec<SymbolCycleTuple>,
    Vec<String>,
    Vec<(String, String)>,
    Vec<(String, usize)>,
);
type ScanOptsTuple = (String, Option<Vec<String>>, bool, Vec<String>, bool);
type NativeScanRepoTuple = (
    String,
    Vec<NativeFileTuple>,
    Vec<NativeEdgeTuple>,
    NativeSemanticReportTuple,
);

fn file_to_tuple(f: ExtractedFileData) -> (ExtractedFileTuple, FileSemSummaryTuple) {
    let pub_fn_count = if f.semantics.has_ast_semantics {
        f.semantics
            .symbols
            .iter()
            .filter(|s| s.is_public && matches!(s.kind.as_str(), "fn" | "method"))
            .count()
    } else {
        0
    };
    let sem_summary = (
        f.semantics.has_ast_semantics,
        f.semantics.op_public_symbols,
        pub_fn_count,
        f.semantics.pass_through_count,
        f.semantics.is_schema_file,
    );
    let imports = f
        .imports
        .into_iter()
        .map(|i| (i.raw_target, i.line, i.kind, i.is_wildcard, i.imported_names))
        .collect();
    let smells = f
        .smells
        .into_iter()
        .map(|s| (s.kind, s.file, s.line, s.symbol, s.detail, s.connascence_level))
        .collect();
    let metrics = (
        f.loc,
        f.blank_lines,
        f.comment_lines,
        f.public_symbols,
        f.private_symbols,
        f.abstract_symbols,
        f.concrete_symbols,
        f.cyclomatic_complexity,
        f.max_function_complexity,
        f.max_param_count,
    );
    (
        (f.rel_path, f.language, f.module_id, metrics, imports, smells, f.is_test),
        sem_summary,
    )
}

#[pyfunction]
fn scan_repository_native(
    py: Python<'_>,
    root_str: &str,
    opts: ScanOptsTuple,
) -> NativeScanRepoTuple {
    let (level, languages, include_tests, exclude_patterns, use_cache) = opts;
    let root = PathBuf::from(root_str);
    let cfg = ScanConfig {
        level,
        languages,
        include_tests,
        exclude_patterns,
        with_deslop: "off".to_string(),
        allowlist_path: None,
        use_cache,
    };
    let (granularity, files, edges, report) = py.detach(|| core_scan_repository(&root, &cfg));
    let py_files = files.into_iter().map(file_to_tuple).collect();
    let py_edges = edges
        .into_iter()
        .map(|e| {
            let evs = e
                .evidences
                .into_iter()
                .map(|ev| (ev.source_file, ev.target_file, ev.line, ev.raw_import, ev.kind))
                .collect();
            (e.source, e.target, e.weight, evs, e.strength, e.distance)
        })
        .collect();
    let py_report = (
        report.symbol_cycles,
        report.covered_modules.into_iter().collect(),
        report.field_leak_edges.into_iter().collect(),
        report.module_pass_throughs.into_iter().collect(),
    );
    (granularity, py_files, py_edges, py_report)
}

#[pyfunction]
fn extract_files_batch(
    py: Python<'_>,
    root_str: &str,
    include_tests: bool,
    tasks: Vec<(String, String, String)>,
) -> Vec<ExtractedBatchTuple> {
    let root = PathBuf::from(root_str);
    let items = py.detach(|| core_extract_files_batch(&root, include_tests, &tasks));
    items
        .into_iter()
        .map(|item| (item.rel_path, item.mtime_ns, item.size, file_to_tuple(item.file).0))
        .collect()
}

#[pyfunction]
fn extract_single_text(
    py: Python<'_>,
    text: &str,
    meta: (&str, &str, &str, bool),
) -> ExtractedFileTuple {
    let (rel_path, module_id, language, include_tests) = meta;
    let data = py.detach(|| core_extract_single_text(rel_path, text, module_id, language, include_tests));
    file_to_tuple(data).0
}

#[pyfunction]
fn strip_c_style_comments(py: Python<'_>, code: &str, rust_lifetimes: bool) -> String {
    py.detach(|| core_strip_c_style(code, rust_lifetimes))
}

#[pyfunction]
fn strip_hash_comments(py: Python<'_>, code: &str) -> String {
    py.detach(|| core_strip_hash(code))
}

#[pyfunction]
fn count_lines(py: Python<'_>, raw_text: &str, comment_prefix: &str) -> (usize, usize, usize) {
    py.detach(|| core_count_lines(raw_text, comment_prefix))
}

#[pyfunction]
fn estimate_branch_complexity(py: Python<'_>, cleaned_code: &str) -> usize {
    py.detach(|| core_branch_complexity(cleaned_code))
}

#[pyfunction]
fn estimate_max_function_complexity(py: Python<'_>, cleaned_code: &str, language: &str) -> usize {
    py.detach(|| core_max_fn_cc(cleaned_code, language))
}

pub fn register_extract_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(scan_repository_native, m)?)?;
    m.add_function(wrap_pyfunction!(extract_files_batch, m)?)?;
    m.add_function(wrap_pyfunction!(extract_single_text, m)?)?;
    m.add_function(wrap_pyfunction!(strip_c_style_comments, m)?)?;
    m.add_function(wrap_pyfunction!(strip_hash_comments, m)?)?;
    m.add_function(wrap_pyfunction!(count_lines, m)?)?;
    m.add_function(wrap_pyfunction!(estimate_branch_complexity, m)?)?;
    m.add_function(wrap_pyfunction!(estimate_max_function_complexity, m)?)?;
    Ok(())
}
