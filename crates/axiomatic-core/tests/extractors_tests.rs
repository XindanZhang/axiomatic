//! Comprehensive multi-language static extractor, per-function complexity,
//! path matching, and incremental cache integration tests.

use std::fs;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axiomatic_core::cache_store::ExtractionCache;
use axiomatic_core::extract_batch::extract_single_text;
use axiomatic_core::fn_complexity::estimate_max_function_complexity;
use axiomatic_core::path_match::{resolve_granularity, walk_repository};
use axiomatic_core::pipeline::run_full_scan;
use axiomatic_core::scan_types::ScanConfig;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let d = std::env::temp_dir().join(format!("axiomatic-ext-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&d).expect("mkdir");
    d
}

fn write_f(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(par) = p.parent() {
        fs::create_dir_all(par).expect("mkdir parent");
    }
    fs::write(p, body).expect("write");
}

fn scan_cfg(level: &str, use_cache: bool, include_tests: bool) -> ScanConfig {
    ScanConfig {
        level: level.to_string(),
        languages: None,
        include_tests,
        exclude_patterns: Vec::new(),
        with_deslop: "off".to_string(),
        allowlist_path: None,
        use_cache,
    }
}

#[test]
fn python_single_pass_ast_matches_scope_cc_symbols_smells_and_fallback() {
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
    class Local:
        y = 1 if a else 0
        def method(self, z):
            return 1 if z else 2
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
    let sf = extract_single_text("pkg/mod.py", code, "pkg/mod", "python", false);
    assert_eq!(sf.public_symbols, 3);
    assert_eq!(sf.abstract_symbols, 1);
    assert_eq!(sf.concrete_symbols, 1);
    assert_eq!(sf.max_param_count, 6);
    // File CC: 1 + Local.y(1) + Local.method(1) + inner(2) + match(2) + listcomp(1) = 8
    assert_eq!(sf.cyclomatic_complexity, 8);
    // outer's own CC: 1 + match(2) + listcomp(1) = 4 (Local.y, Local.method, inner excluded!)
    assert_eq!(sf.max_function_complexity, 4);
    assert!(sf.smells.iter().any(|s| s.kind == "mutable-global" && s.symbol == "shared_cache"));
    assert!(!sf.smells.iter().any(|s| s.symbol == "CONST_MAP"));
    assert!(sf.smells.iter().any(|s| s.kind == "wildcard-import"));
    assert!(sf.smells.iter().any(|s| s.kind == "private-import"));
    assert!(sf.smells.iter().any(|s| s.kind == "high-arity-cop" && s.symbol == "outer"));

    // Syntax error & NUL byte fallback
    let bad = extract_single_text("bad.py", "def broken(:\n    pass\n", "bad", "python", false);
    assert_eq!(bad.cyclomatic_complexity, 1);
    let nul = extract_single_text("nul.py", "x = 1\0\n", "nul", "python", false);
    assert_eq!(nul.cyclomatic_complexity, 1);
}

#[test]
fn ts_nested_tsconfig_aliases_and_per_function_cc_many_tiny_vs_one_big() {
    let dir = temp_dir("ts-multi");
    write_f(
        &dir,
        "packages/a/tsconfig.json",
        r#"{"compilerOptions":{"baseUrl":".","paths":{"@a/*":["src/*"]}}}"#,
    );
    write_f(&dir, "packages/a/src/util.ts", "export function add(a: number, b: number) { return a + b; }\n");
    write_f(
        &dir,
        "packages/a/src/main.ts",
        "import { add } from '@a/util'\nexport const run = (x: number) => x > 0 ? add(x, 1) : 0\n",
    );
    let res = run_full_scan(&dir, &scan_cfg("file", false, false)).expect("scan");
    assert!(
        res.edges.iter().any(|e| e.source.ends_with("main") && e.target.ends_with("util")),
        "expected nested tsconfig alias resolution: {:?}",
        res.edges
    );

    // 40 tiny TS functions (each CC=2) must have high file CC (>40) but max_function_complexity == 2
    let mut tiny = String::new();
    for i in 0..40 {
        tiny.push_str(&format!("export function f{i}(x: number): number {{ if (x > {i}) return 1; return 0; }}\n"));
    }
    let sf = extract_single_text("tiny.ts", &tiny, "tiny", "typescript", false);
    assert!(sf.cyclomatic_complexity >= 41);
    assert_eq!(sf.max_function_complexity, 2);
    assert!(sf.smells.iter().all(|s| s.kind != "complex-function"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rust_cfg_test_filtering_grouped_uses_and_raw_strings() {
    let code = r##"
use crate::alpha::{one, two as duo};
use crate::beta::three;

pub fn prod<'a>(s: &'a str) -> &'a str {
    let _raw = r#"if a && b || c { for x in y {} }"#;
    if s.is_empty() { "empty" } else { s }
}

#[cfg(test)]
mod tests {
    use crate::test_only::secret;
    #[test]
    fn t() {
        if true && false || true {
            let _ = secret();
        }
    }
}
"##;
    let prod = extract_single_text("src/lib.rs", code, "lib", "rust", false);
    assert_eq!(prod.imports.len(), 3);
    assert!(!prod.imports.iter().any(|i| i.raw_target.contains("test_only")));
    assert_eq!(prod.cyclomatic_complexity, 2);
    assert_eq!(prod.max_function_complexity, 2);

    let with_tests = extract_single_text("src/lib.rs", code, "lib", "rust", true);
    assert!(with_tests.imports.iter().any(|i| i.raw_target.contains("test_only")));
    assert!(with_tests.cyclomatic_complexity > prod.cyclomatic_complexity);
}

#[test]
fn rust_items_inside_brace_macros_are_extracted() {
    let code = r##"
cfg_rt! {
    pub use crate::runtime::task::{JoinHandle, Id};

    pub(crate) fn spawn(x: bool) -> i32 {
        if x { 1 } else { 0 }
    }
}

macro_rules! cfg_rt {
    ($($item:item)*) => { use crate::never_imported; $( $item )* };
}

pub struct S;
impl S {
    cfg_trace! {
        pub fn traced(&self, a: bool, b: bool) -> bool { a && b }
    }
}

#[cfg(test)]
cfg_rt! {
    use crate::test_only::helper;
}
"##;
    let sf = extract_single_text("src/task/mod.rs", code, "task", "rust", false);
    let targets: Vec<&str> = sf.imports.iter().map(|i| i.raw_target.as_str()).collect();
    assert!(targets.contains(&"crate::runtime::task::JoinHandle"), "{targets:?}");
    assert!(targets.contains(&"crate::runtime::task::Id"), "{targets:?}");
    assert!(!targets.iter().any(|t| t.contains("never_imported")), "macro_rules bodies are templates");
    assert!(!targets.iter().any(|t| t.contains("test_only")), "#[cfg(test)] macros stay excluded");
    assert!(sf.semantics.symbols.iter().any(|s| s.name == "spawn"));
    assert!(sf.semantics.symbols.iter().any(|s| s.name.ends_with("traced")));
    assert_eq!(sf.cyclomatic_complexity, 3); // 1 + `if` + `&&`
}

#[test]
fn go_grouped_params_dot_imports_and_module_resolution() {
    let dir = temp_dir("go-mod");
    write_f(&dir, "go.mod", "module example.com/svc\n\ngo 1.22\n");
    write_f(&dir, "core/math.go", "package core\nfunc Add(a, b int) int { return a + b }\n");
    write_f(
        &dir,
        "cmd/main.go",
        "package main\nimport . \"example.com/svc/core\"\nfunc Run(a, b, c, d, e, f int) int { return Add(a, b) }\n",
    );
    let res = run_full_scan(&dir, &scan_cfg("file", false, false)).expect("scan");
    assert!(res.edges.iter().any(|e| e.source == "cmd/main" && e.target == "core/math"));
    assert!(res.smells.iter().any(|s| s.kind == "wildcard-import"));
    assert!(res.smells.iter().any(|s| s.kind == "high-arity-cop"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn polyglot_languages_imports_and_per_function_complexity() {
    // Java
    let java = "import com.acme.core.*;\npublic class A {\n  public int f(int x) { if (x > 0 && x < 10) return 1; return 0; }\n  public int g(int y) { return y > 0 ? 1 : 0; }\n}\n";
    let sj = extract_single_text("A.java", java, "A", "java", false);
    assert_eq!(sj.imports.len(), 1);
    assert!(sj.smells.iter().any(|s| s.kind == "wildcard-import"));
    assert_eq!(sj.max_function_complexity, 3);

    // Kotlin: nullable `?`, safe-call `?.`, Elvis `?:` must NOT inflate CC
    let kt = "import com.acme.Repo\nfun read(x: String?): Int {\n  val n = x?.length ?: 0\n  return if (n > 0) n else 1\n}\n";
    let sk = extract_single_text("Read.kt", kt, "Read", "kotlin", false);
    assert_eq!(sk.max_function_complexity, 2);

    // Swift: enum cases and optional types must NOT inflate CC, real switch cases DO
    let swift = "import Foundation\nenum Mode {\n  case fast\n  case slow(Int)\n}\nfunc pick(x: Int?) -> Int {\n  switch x {\n  case .some(let v): return v > 0 ? v : 0\n  case .none: return 0\n  }\n}\n";
    let ss = extract_single_text("Pick.swift", swift, "Pick", "swift", false);
    assert_eq!(ss.imports[0].raw_target, "Foundation");
    assert!(ss.max_function_complexity <= 4, "swift enum cases inflated CC: {}", ss.max_function_complexity);

    // C/C++: preprocessor `#ifdef` blanked, struct return type still recognized as function
    let c_code = "#include \"util.h\"\n#ifdef DEBUG\n#if 1\n#endif\n#endif\nstruct Node *make(int x) {\n  if (x > 0) return 0;\n  return 0;\n}\n";
    let sc = extract_single_text("make.c", c_code, "make", "c", false);
    assert_eq!(sc.imports[0].raw_target, "util.h");
    assert_eq!(sc.max_function_complexity, 2);

    // C# and PHP nullish operators (`??`, `?->`)
    let cs = "using Acme.Core;\npublic class S { public int F(int? x) { var y = x ?? 0; return y > 0 ? 1 : 0; } }\n";
    let scs = extract_single_text("S.cs", cs, "S", "csharp", false);
    assert_eq!(scs.imports[0].raw_target, "Acme.Core");
    assert_eq!(scs.max_function_complexity, 2);

    let php = "<?php\nuse Acme\\Core;\nfunction f($x) { $y = $x?->val ?? 0; if ($y > 0) { return 1; } return 0; }\n";
    let sphp = extract_single_text("f.php", php, "f", "php", false);
    assert_eq!(sphp.imports[0].raw_target, "Acme\\Core");
    assert_eq!(sphp.max_function_complexity, 2);

    // Ruby `def` segmentation + `#` comments
    let rb = "require_relative 'helper'\n# if while for\ndef a(x)\n  return 1 if x > 0\nend\ndef b(y)\n  return 2 if y > 0\nend\n";
    let srb = extract_single_text("app.rb", rb, "app", "ruby", false);
    assert_eq!(srb.imports[0].raw_target, "helper");
    assert_eq!(srb.max_function_complexity, 2);

    // Backtracking guard on huge minified string literal
    let huge = format!("void f() {{ const char *s = \"{}\"; if (1) {{}} }}\n", "a".repeat(100_000));
    let t0 = Instant::now();
    let cc = estimate_max_function_complexity(&huge, "c");
    assert_eq!(cc, 2);
    assert!(t0.elapsed().as_secs_f64() < 1.0, "backtracking slowdown on 100k literal!");
}

#[test]
fn gitignore_granularity_and_incremental_cache_invalidation() {
    let dir = temp_dir("cache-walk");
    write_f(&dir, ".gitignore", "generated/\n*.gen.py\n");
    write_f(&dir, "pkg/a.py", "from .b import x\ndef fa(): return x()\n");
    write_f(&dir, "pkg/b.py", "def x(): return 1\n");
    write_f(&dir, "generated/skip.py", "def bad(): return 0\n");
    write_f(&dir, "pkg/ignored.gen.py", "def bad2(): return 0\n");

    let walk = walk_repository(&dir, None, false, &[], true);
    let rels: Vec<&str> = walk.source_files.iter().map(|d| d.rel_path.as_str()).collect();
    assert_eq!(rels, vec!["pkg/a.py", "pkg/b.py"]);

    let paths: Vec<String> = rels.iter().map(|s| (*s).to_string()).collect();
    let (g_file, m_file) = resolve_granularity(&paths, "file");
    assert_eq!(g_file, "file");
    assert_eq!(m_file["pkg/a.py"], "a");
    let (g_dir, m_dir) = resolve_granularity(&paths, "dir");
    assert_eq!(g_dir, "dir");
    assert_eq!(m_dir["pkg/a.py"], "a");

    // Cache hit, invalidation on edit, and corruption recovery
    let mut cache = ExtractionCache::open(&dir, true);
    let sf = extract_single_text("pkg/a.py", "from .b import x\n", "a", "python", false);
    cache.put("pkg/a.py", 100, 17, false, sf);
    cache.save();

    let cache2 = ExtractionCache::open(&dir, true);
    assert!(cache2.get("pkg/a.py", 100, 17, false, "a").is_some());
    assert!(cache2.get("pkg/a.py", 200, 17, false, "a").is_none()); // mtime changed -> miss
    assert!(cache2.get("pkg/a.py", 100, 99, false, "a").is_none()); // size changed -> miss

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn non_utf8_bytes_extract_and_scan_cleanly() {
    let dir = temp_dir("non-utf8");
    fs::write(dir.join("bin_py.py"), b"# \xff\xfe bad bytes\ndef ok(x):\n    return 1 if x else 0\n").unwrap();
    fs::write(dir.join("bin_rs.rs"), b"// \xff\xfe\npub fn ok(x: bool) -> i32 { if x { 1 } else { 0 } }\n").unwrap();

    let res = run_full_scan(&dir, &scan_cfg("file", false, false)).expect("scan with non-utf8");
    assert_eq!(res.summary.total_files, 2);
    assert_eq!(res.modules["bin_py"].cyclomatic_complexity, 2);
    assert_eq!(res.modules["bin_rs"].cyclomatic_complexity, 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn python_from_package_import_counts_each_site_for_its_own_submodule_only() {
    let dir = temp_dir("from-pkg-sites");
    write_f(&dir, "pkg/__init__.py", "");
    for m in ["a", "b", "c"] {
        write_f(&dir, &format!("pkg/{m}.py"), "X = 1\n");
    }
    write_f(&dir, "main.py", "from pkg import a\nfrom pkg import b\nfrom pkg import c, a\n");

    let res = run_full_scan(&dir, &scan_cfg("file", false, false)).expect("scan");
    let mut sites: Vec<(String, Vec<usize>)> = res
        .edges
        .iter()
        .filter(|e| e.source == "main")
        .map(|e| (e.target.clone(), e.evidences.iter().map(|ev| ev.line).collect()))
        .collect();
    sites.sort();
    // Each line is evidence only for the submodules it names (line 3 names both `c` and `a`).
    assert_eq!(
        sites,
        vec![
            ("pkg/a".to_string(), vec![1, 3]),
            ("pkg/b".to_string(), vec![2]),
            ("pkg/c".to_string(), vec![3]),
        ]
    );
    for e in res.edges.iter().filter(|e| e.source == "main") {
        assert_eq!(e.weight, e.evidences.len());
    }

    let _ = fs::remove_dir_all(&dir);
}
