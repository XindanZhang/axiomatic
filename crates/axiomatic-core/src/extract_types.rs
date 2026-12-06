//! Shared plain-Rust data types for static file extraction (Layer 0).

use serde::{Deserialize, Serialize};

use crate::semantic_types::FileSemantics;

/// An unresolved import/use statement extracted from a source file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawImportData {
    pub raw_target: String,
    pub line: usize,
    pub kind: String,
    pub is_wildcard: bool,
    pub imported_names: Vec<String>,
}

/// A localized structural or Connascence code smell inside a source file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSmellData {
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub detail: String,
    pub connascence_level: String,
}

/// Static summary of one extracted source file (mirrors `axiomatic.models.SourceFile`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedFileData {
    pub rel_path: String,
    pub language: String,
    pub module_id: String,
    pub loc: usize,
    pub blank_lines: usize,
    pub comment_lines: usize,
    pub public_symbols: usize,
    pub private_symbols: usize,
    pub abstract_symbols: usize,
    pub concrete_symbols: usize,
    pub cyclomatic_complexity: usize,
    pub max_function_complexity: usize,
    pub max_param_count: usize,
    pub imports: Vec<RawImportData>,
    pub smells: Vec<CodeSmellData>,
    pub is_test: bool,
    #[serde(default)]
    pub semantics: FileSemantics,
}

/// One file read + extracted in batch mode: `(rel_path, mtime_ns, size, data)`.
#[derive(Clone, Debug)]
pub struct ExtractedBatchItem {
    pub rel_path: String,
    pub mtime_ns: i64,
    pub size: u64,
    pub file: ExtractedFileData,
}

/// Return true if a relative POSIX path belongs to tests or fixtures (exact match with `common.is_test_path`).
pub fn is_test_path(rel_path: &str) -> bool {
    let mut parts = rel_path.split('/');
    let Some(mut prev) = parts.next() else {
        return false;
    };
    for part in parts {
        if is_test_dir(prev) {
            return true;
        }
        prev = part;
    }
    is_test_filename(prev)
}

fn is_test_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "test"
            | "tests"
            | "__tests__"
            | "spec"
            | "specs"
            | "fixtures"
            | "testdata"
            | "e2e"
            | "__mocks__"
    )
}

fn is_test_filename(name: &str) -> bool {
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    let ext = &name[dot + 1..];
    if ext.is_empty() || !ext.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return false;
    }
    let stem = &name[..dot];
    if name.starts_with("test_")
        || stem == "test"
        || stem == "tests"
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
    {
        return true;
    }
    if ext == "rb" && stem.ends_with("_spec") {
        return true;
    }
    matches!(ext, "java" | "kt" | "cs" | "swift")
        && (stem.ends_with("Test") || stem.ends_with("Tests"))
}

/// File basename matching `Path(rel_path).name`.
pub fn file_basename(rel_path: &str) -> &str {
    rel_path.rsplit('/').next().unwrap_or(rel_path)
}

/// Emit `god-file` / `complex-function` / `high-complexity-file` smells matching `common.check_god_file_smell`.
pub fn check_god_file_smell(
    rel_path: &str,
    loc: usize,
    complexity: usize,
    max_fn_complexity: Option<usize>,
) -> Vec<CodeSmellData> {
    let mut smells = Vec::new();
    let sym = file_basename(rel_path);
    if loc >= 700 {
        smells.push(CodeSmellData {
            kind: "god-file".to_string(),
            file: rel_path.to_string(),
            line: 1,
            symbol: sym.to_string(),
            detail: format!("{loc} non-blank lines (threshold: 700); likely aggregates multiple FRs."),
            connascence_level: "structural".to_string(),
        });
    }
    if let Some(mfc) = max_fn_complexity {
        if mfc >= 30 {
            smells.push(CodeSmellData {
                kind: "complex-function".to_string(),
                file: rel_path.to_string(),
                line: 1,
                symbol: sym.to_string(),
                detail: format!(
                    "Single function reaches cyclomatic complexity {mfc} (threshold: 30); extract sub-operations."
                ),
                connascence_level: "structural".to_string(),
            });
        }
    } else if complexity >= 200 {
        smells.push(CodeSmellData {
            kind: "high-complexity-file".to_string(),
            file: rel_path.to_string(),
            line: 1,
            symbol: sym.to_string(),
            detail: format!("Estimated file cyclomatic complexity {complexity} (threshold: 200)."),
            connascence_level: "structural".to_string(),
        });
    }
    smells
}
