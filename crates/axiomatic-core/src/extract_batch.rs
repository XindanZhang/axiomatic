//! Parallel batch file reader and language-dispatching extractor using Rayon.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};

use crate::extract_go::extract_go_file;
use crate::extract_polyglot::extract_polyglot_file;
use crate::extract_python::extract_python_file;
use crate::extract_rust::extract_rust_file;
use crate::extract_ts_js::extract_ts_js_file;
use crate::extract_types::{ExtractedBatchItem, ExtractedFileData};
use crate::line_scan::decode_utf8_ignore_and_normalize_owned;

/// Extract one in-memory source string for any supported language.
pub fn extract_single_text(
    rel_path: &str,
    text: &str,
    module_id: &str,
    language: &str,
    include_tests: bool,
) -> ExtractedFileData {
    match language {
        "python" => extract_python_file(rel_path, text, module_id),
        "typescript" | "javascript" => extract_ts_js_file(rel_path, text, module_id, language),
        "go" => extract_go_file(rel_path, text, module_id),
        "rust" => extract_rust_file(rel_path, text, module_id, include_tests),
        _ => extract_polyglot_file(rel_path, text, module_id, language),
    }
}

fn read_source_file(full_path: &Path) -> Option<(String, i64, u64)> {
    let mut fh = File::open(full_path).ok()?;
    let meta = fh.metadata().ok()?;
    let size = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    let mut raw = Vec::with_capacity((size as usize).saturating_add(1));
    fh.read_to_end(&mut raw).ok()?;
    let text = decode_utf8_ignore_and_normalize_owned(raw);
    Some((text, mtime_ns, size))
}

/// Extract a batch of `(rel_path, language, module_id)` tasks from `root` in parallel, preserving order.
pub fn extract_files_batch(
    root: &Path,
    include_tests: bool,
    tasks: &[(String, String, String)],
) -> Vec<ExtractedBatchItem> {
    if tasks.len() < 16 {
        return tasks
            .iter()
            .filter_map(|(rel, lang, mod_id)| extract_one_from_disk(root, include_tests, rel, lang, mod_id))
            .collect();
    }
    tasks
        .par_iter()
        .filter_map(|(rel, lang, mod_id)| extract_one_from_disk(root, include_tests, rel, lang, mod_id))
        .collect()
}

fn extract_one_from_disk(
    root: &Path,
    include_tests: bool,
    rel: &str,
    lang: &str,
    mod_id: &str,
) -> Option<ExtractedBatchItem> {
    let (text, mtime_ns, size) = read_source_file(&root.join(rel))?;
    let file = extract_single_text(rel, &text, mod_id, lang, include_tests);
    Some(ExtractedBatchItem {
        rel_path: rel.to_string(),
        mtime_ns,
        size,
        file,
    })
}
