//! Rust integration tests for Phase 4 tree-sitter AST extraction and cross-module semantic analysis.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use axiomatic_core::extract_batch::extract_single_text;
use axiomatic_core::pipeline::run_full_scan;
use axiomatic_core::scan_types::ScanConfig;

fn make_temp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("axiomatic-p4-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).expect("create parent dirs");
    }
    fs::write(full, content).expect("write file");
}

fn default_file_cfg() -> ScanConfig {
    ScanConfig {
        level: "file".to_string(),
        languages: None,
        include_tests: false,
        exclude_patterns: Vec::new(),
        with_deslop: "off".to_string(),
        allowlist_path: None,
        use_cache: false,
    }
}

#[test]
fn ts_local_aliased_exports_subpaths_and_nested_types() {
    let root = make_temp_dir("ts-alias");
    write_file(&root, "package.json", r#"{"name":"mono","private":true,"workspaces":["packages/*"]}"#);
    write_file(
        &root,
        "packages/core/package.json",
        r#"{"name":"@demo/core","exports":{"./q":{"import":"./dist/provider.js"}}}"#,
    );
    write_file(
        &root,
        "packages/core/src/provider.ts",
        "class InternalQueue {\n  items: number[] = [];\n  enqueue(x: number) { this.items.push(x); }\n}\nexport { InternalQueue as PublicQueue };\n",
    );
    write_file(
        &root,
        "apps/web/app.ts",
        "import { PublicQueue } from \"@demo/core/q\";\nexport function hijack(q: PublicQueue) { q.items.push(1); }\n",
    );

    let res = run_full_scan(&root, &default_file_cfg()).expect("scan succeeds");
    assert!(
        res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "InternalQueue.items"),
        "expected field-leak through aliased block export + package.json subpath: {:?}",
        res.smells
    );
    assert!(
        res.smells.iter().all(|s| s.kind != "pass-through-wrapper"),
        "Parnas enqueue encapsulation must not be flagged pass-through: {:?}",
        res.smells
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn go_qualified_type_avoids_false_same_package_edge_and_detects_real_same_pkg() {
    let root = make_temp_dir("go-qtype");
    write_file(&root, "go.mod", "module example.com/demo\n\ngo 1.22\n");
    write_file(&root, "other/cfg.go", "package other\ntype Config struct { Port int }\n");
    write_file(&root, "app/local_cfg.go", "package app\ntype Config struct { Host string }\n");
    write_file(&root, "app/helper.go", "package app\nfunc Helper() int { return 7 }\n");
    write_file(
        &root,
        "app/run.go",
        "package app\nimport \"example.com/demo/other\"\nfunc Run() int { var c other.Config; return c.Port + Helper() }\n",
    );

    let res = run_full_scan(&root, &default_file_cfg()).expect("scan succeeds");
    let has_edge = |s: &str, t: &str| res.edges.iter().any(|e| e.source == s && e.target == t);
    assert!(has_edge("app/run", "other/cfg"));
    assert!(has_edge("app/run", "app/helper"));
    assert!(!has_edge("app/run", "app/local_cfg"), "false same_package edge emitted!");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn field_leak_isolates_languages_and_external_imports() {
    let root = make_temp_dir("fl-iso");
    write_file(&root, "Cargo.toml", "[package]\nname = \"demo\"\n");
    write_file(
        &root,
        "src/lib.rs",
        "pub struct Cache { pub entries: Vec<String> }\nimpl Cache { pub fn put(&mut self, s: String) { self.entries.push(s); } }\n",
    );
    write_file(
        &root,
        "web.ts",
        "import { Cache } from \"external-lib\";\nexport function go(c: Cache) { c.entries.push(\"x\"); }\n",
    );
    write_file(
        &root,
        "internal.py",
        "class Session:\n    def __init__(self):\n        self.headers = {}\n    def set(self, k, v):\n        self.headers[k] = v\n",
    );
    write_file(
        &root,
        "caller.py",
        "from requests import Session\ndef go(s: Session):\n    s.headers.update({'a': '1'})\n",
    );

    let res = run_full_scan(&root, &default_file_cfg()).expect("scan succeeds");
    assert!(
        res.smells.iter().all(|s| s.kind != "field-leak"),
        "unexpected cross-language or external field-leak: {:?}",
        res.smells
    );
    assert!(
        res.smells.iter().all(|s| s.kind != "pass-through-wrapper"),
        "unexpected pass-through on Rust Cache::put: {:?}",
        res.smells
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pass_through_rejects_duplicate_and_dropped_args_and_decorated_lines_match() {
    let root = make_temp_dir("pt-deco");
    write_file(
        &root,
        "ops.py",
        concat!(
            "def mul(a, b): return a * b\n",
            "def square(x): return mul(x, x)\n",
            "def ignore_second(a, b): return mul(a, a)\n",
            "class Svc:\n",
            "    def __init__(self, inner):\n",
            "        self.inner = inner\n",
            "    def drop_arg(self, a, b): return self.inner.run(a)\n",
            "    def delegate(self, a, b): return self.inner.run(a, b)\n",
        ),
    );
    write_file(
        &root,
        "dec.py",
        concat!(
            "import ops\n",
            "def deco(fn): return fn\n\n",
            "@deco\n",
            "def wrapped(a, b):\n",
            "    return ops.mul(a, b)\n",
        ),
    );

    let res = run_full_scan(&root, &default_file_cfg()).expect("scan succeeds");
    let pts: Vec<(&str, usize)> = res
        .smells
        .iter()
        .filter(|s| s.kind == "pass-through-wrapper")
        .map(|s| (s.symbol.as_str(), s.line))
        .collect();
    assert!(pts.contains(&("Svc.delegate", 8)), "pts={pts:?}");
    assert!(pts.contains(&("wrapped", 5)), "decorated def line must be keyword line 5: pts={pts:?}");
    assert!(!pts.iter().any(|(s, _)| matches!(*s, "square" | "ignore_second" | "Svc.drop_arg")));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn malformed_deeply_nested_inputs_never_panic_across_all_grammars() {
    let deep = format!("{}{}", "{ ".repeat(400), " }".repeat(400));
    for (rel, lang, body) in [
        ("bad.ts", "typescript", format!("export function f( {{ \0 {deep}")),
        ("bad.tsx", "typescript", format!("export const C = () => <div a={{ {deep}")),
        ("bad.js", "javascript", format!("import {{ from 'bad\0\n{deep}")),
        ("bad.rs", "rust", format!("pub fn f( -> {{ \0 {deep}")),
        ("bad.go", "go", format!("package \0\nfunc f( {{ {deep}")),
        ("bad.py", "python", format!("def f(:\n  x = \0 {}", "(".repeat(300))),
    ] {
        let sf = extract_single_text(rel, &body, "m", lang, false);
        assert!(sf.cyclomatic_complexity >= 1);
    }
}
