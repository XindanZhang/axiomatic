//! Rust integration tests for Phase 4 & Phase 5 tree-sitter AST extraction and cross-module semantic analysis:
//! - Single-hop return-type inference across Python, TypeScript, Rust, and Go
//! - Real AST `mutates_self` mutation analysis (custom mutators flagged, read-only `update()` exempt)
//! - Binary cache v6 warm-scan preservation of `return_type`, `mutates_self`, and `field_types`
//! - `field-leak`, `pass-through-wrapper`, `symbol-tangle`, semantic edge strength, and module depth.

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
    let dir = std::env::temp_dir().join(format!("axiomatic-sem-{tag}-{}-{nanos}", std::process::id()));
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

#[test]
fn symbol_tangle_distinguishes_false_file_cycle_true_cycle_and_intra_hairball() {
    // 1. False file-level cycle (a.f1 -> b.g1, b.g2 -> a.f2: NO symbol cycle!)
    let root = make_temp_dir("sym-tangle");
    write_file(&root, "a.py", "from b import g1\ndef f1(): return g1()\ndef f2(): return 1\n");
    write_file(&root, "b.py", "from a import f2\ndef g1(): return 2\ndef g2(): return f2()\n");
    let res = run_full_scan(&root, &default_file_cfg()).expect("scan");
    assert_eq!(res.summary.scc_count, 1);
    assert!(
        res.smells.iter().all(|s| s.kind != "symbol-tangle"),
        "file-only false cycle must not emit symbol-tangle: {:?}",
        res.smells
    );

    // 2. True cross-file symbol cycle (a.f1 <-> b.g1)
    write_file(&root, "b.py", "from a import f1\ndef g1(): return f1()\n");
    let res2 = run_full_scan(&root, &default_file_cfg()).expect("scan2");
    assert!(
        res2.smells.iter().any(|s| s.kind == "symbol-tangle"),
        "true cross-file symbol cycle must emit symbol-tangle: {:?}",
        res2.smells
    );

    // 3. Small 2-fn intra-module mutual recursion is NOT flagged; 8-fn hairball IS flagged
    let root3 = make_temp_dir("intra-tangle");
    write_file(&root3, "small.py", "def ping(n): return pong(n-1) if n > 0 else 0\ndef pong(n): return ping(n-1) if n > 0 else 1\n");
    let mut hairball = String::new();
    for i in 0..8 {
        hairball.push_str(&format!("def h{i}(n): return h{}(n-1) if n > 0 else {i}\n", (i + 1) % 8));
    }
    write_file(&root3, "hairball.py", &hairball);
    let res3 = run_full_scan(&root3, &default_file_cfg()).expect("scan3");
    assert!(res3.smells.iter().any(|s| s.kind == "symbol-tangle" && s.file == "hairball.py"));
    assert!(!res3.smells.iter().any(|s| s.kind == "symbol-tangle" && s.file == "small.py"));

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&root3);
}

#[test]
fn semantic_edge_strength_contract_vs_model_vs_intrusive_and_dto_depth() {
    let root = make_temp_dir("strength-depth");
    write_file(
        &root,
        "contracts.py",
        concat!(
            "from dataclasses import dataclass\nfrom typing import Protocol\n",
            "class Store(Protocol):\n    def get(self, k: str) -> str: ...\n",
            "@dataclass(frozen=True)\nclass Event:\n    id: int\n    kind: str\n",
            "@dataclass(frozen=True)\nclass Item:\n    name: str\n",
            "@dataclass(frozen=True)\nclass Meta:\n    tag: str\n",
            "@dataclass(frozen=True)\nclass Page:\n    n: int\n",
            "@dataclass(frozen=True)\nclass Row:\n    v: int\n",
            "@dataclass(frozen=True)\nclass Col:\n    v: int\n",
            "@dataclass(frozen=True)\nclass Key:\n    v: int\n",
            "@dataclass(frozen=True)\nclass Val:\n    v: int\n",
        ),
    );
    write_file(
        &root,
        "engine.py",
        "class Engine:\n    def __init__(self):\n        self.state = []\n    def step(self, x):\n        self.state.append(x)\n",
    );
    write_file(
        &root,
        "clean_client.py",
        "from contracts import Store, Event\ndef handle(s: Store, e: Event): return s.get(e.kind)\n",
    );
    write_file(
        &root,
        "leaky_client.py",
        "from engine import Engine\ndef break_it(e: Engine):\n    e.state.append(99)\n",
    );
    write_file(
        &root,
        "dto_writer.py",
        "from contracts import Event\ndef touch(e: Event):\n    return e.id\n",
    );

    let res = run_full_scan(&root, &default_file_cfg()).expect("scan");
    // Pure schema/DTO file with 9 public types must NOT be flagged shallow!
    assert_eq!(res.summary.shallow_modules, 0, "schema module falsely flagged shallow");
    let e_contract = res.edges.iter().find(|e| e.source == "clean_client" && e.target == "contracts").unwrap();
    assert_eq!(e_contract.strength, "contract");
    let e_intrusive = res.edges.iter().find(|e| e.source == "leaky_client" && e.target == "engine").unwrap();
    assert_eq!(e_intrusive.strength, "intrusive");
    assert!(res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.state"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phase5_single_hop_return_type_field_leak_across_python_ts_rust_and_go() {
    // 1. Python: bare factory + method factory returning Optional[TaskQueue]
    let py = make_temp_dir("p5-ret-py");
    write_file(
        &py,
        "models.py",
        "class TaskQueue:\n    def __init__(self):\n        self.items = []\n    def enqueue(self, x):\n        self.items.append(x)\n",
    );
    write_file(
        &py,
        "factory.py",
        concat!(
            "from typing import Optional\nfrom models import TaskQueue\n",
            "def get_queue() -> Optional[TaskQueue]:\n    return TaskQueue()\n",
            "class QueueService:\n",
            "    def get_queue(self) -> TaskQueue | None:\n        return TaskQueue()\n",
        ),
    );
    write_file(
        &py,
        "caller.py",
        concat!(
            "from factory import get_queue, QueueService\n",
            "def leak_bare():\n    q = get_queue()\n    q.items.append(1)\n",
            "def leak_method(svc: QueueService):\n    q2 = svc.get_queue()\n    q2.items.append(2)\n",
        ),
    );
    let r_py = run_full_scan(&py, &default_file_cfg()).expect("py scan");
    let py_leaks: Vec<_> = r_py.smells.iter().filter(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items").collect();
    assert_eq!(py_leaks.len(), 2, "expected 2 single-hop Python field-leaks: {:?}", r_py.smells);
    let _ = fs::remove_dir_all(&py);

    // 2. TypeScript: bare factory + async method factory returning Promise<TaskQueue | null>
    let ts = make_temp_dir("p5-ret-ts");
    write_file(
        &ts,
        "queue.ts",
        "export class TaskQueue {\n  items: number[] = [];\n  enqueue(x: number) { this.items.push(x); }\n}\n",
    );
    write_file(
        &ts,
        "factory.ts",
        concat!(
            "import { TaskQueue } from './queue';\n",
            "export function getQueue(): TaskQueue | undefined { return new TaskQueue(); }\n",
            "export class Service {\n",
            "  async getQueue(): Promise<TaskQueue | null> { return new TaskQueue(); }\n",
            "}\n",
        ),
    );
    write_file(
        &ts,
        "app.ts",
        concat!(
            "import { getQueue, Service } from './factory';\n",
            "export async function run(svc: Service) {\n",
            "  const q1 = getQueue();\n  q1.items.push(1);\n",
            "  const q2 = await svc.getQueue();\n  q2.items.push(2);\n",
            "}\n",
        ),
    );
    let r_ts = run_full_scan(&ts, &default_file_cfg()).expect("ts scan");
    let ts_leaks: Vec<_> = r_ts.smells.iter().filter(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items").collect();
    assert_eq!(ts_leaks.len(), 2, "expected 2 single-hop TS field-leaks: {:?}", r_ts.smells);
    let _ = fs::remove_dir_all(&ts);

    // 3. Rust: bare factory Result<TaskQueue, String> + method factory Option<Box<TaskQueue>>
    let rs = make_temp_dir("p5-ret-rs");
    write_file(&rs, "Cargo.toml", "[package]\nname = \"p5demo\"\nversion = \"0.1.0\"\n");
    write_file(&rs, "src/lib.rs", "pub mod queue;\npub mod factory;\npub mod caller;\n");
    write_file(
        &rs,
        "src/queue.rs",
        "pub struct TaskQueue { pub items: Vec<i32> }\nimpl TaskQueue { pub fn len(&self) -> usize { self.items.len() } }\n",
    );
    write_file(
        &rs,
        "src/factory.rs",
        concat!(
            "use crate::queue::TaskQueue;\n",
            "pub fn make_queue() -> Result<TaskQueue, String> { Ok(TaskQueue { items: Vec::new() }) }\n",
            "pub struct Service;\n",
            "impl Service { pub fn fetch(&self) -> Option<Box<TaskQueue>> { None } }\n",
        ),
    );
    write_file(
        &rs,
        "src/caller.rs",
        concat!(
            "use crate::factory::{make_queue, Service};\n",
            "pub fn hijack(svc: &Service) -> Result<(), String> {\n",
            "    let mut q1 = make_queue()?;\n    q1.items.push(1);\n",
            "    let mut q2 = svc.fetch().unwrap();\n    q2.items.push(2);\n",
            "    Ok(())\n}\n",
        ),
    );
    let r_rs = run_full_scan(&rs, &default_file_cfg()).expect("rs scan");
    let rs_leaks: Vec<_> = r_rs.smells.iter().filter(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items").collect();
    assert_eq!(rs_leaks.len(), 2, "expected 2 single-hop Rust field-leaks: {:?}", r_rs.smells);
    let _ = fs::remove_dir_all(&rs);

    // 4. Go: multi-return (*store.Pool, error) + method factory returning *store.Pool
    let go = make_temp_dir("p5-ret-go");
    write_file(&go, "go.mod", "module example.com/p5go\n\ngo 1.22\n");
    write_file(
        &go,
        "store/pool.go",
        "package store\ntype Pool struct { Items []int }\nfunc (p *Pool) Add(x int) { p.Items = append(p.Items, x) }\n",
    );
    write_file(
        &go,
        "factory/f.go",
        concat!(
            "package factory\nimport \"example.com/p5go/store\"\n",
            "func GetPool() (*store.Pool, error) { return &store.Pool{}, nil }\n",
            "type Svc struct{}\n",
            "func (s *Svc) Acquire() *store.Pool { return &store.Pool{} }\n",
        ),
    );
    write_file(
        &go,
        "api/handler.go",
        concat!(
            "package api\nimport \"example.com/p5go/factory\"\n",
            "func Leak(svc *factory.Svc) {\n",
            "    p1, _ := factory.GetPool()\n    p1.Items = nil\n",
            "    p2 := svc.Acquire()\n    p2.Items = nil\n",
            "}\n",
        ),
    );
    let r_go = run_full_scan(&go, &default_file_cfg()).expect("go scan");
    let go_leaks: Vec<_> = r_go.smells.iter().filter(|s| s.kind == "field-leak" && s.symbol == "Pool.Items").collect();
    assert_eq!(go_leaks.len(), 2, "expected 2 single-hop Go field-leaks: {:?}", r_go.smells);
    let _ = fs::remove_dir_all(&go);
}

#[test]
fn phase5_real_ast_mutation_custom_mutator_flagged_and_readonly_update_exempt() {
    // 1. Python: custom `commit_batch` mutator FLAGGED; pure read-only `update()` NOT flagged!
    let py = make_temp_dir("p5-mut-py");
    write_file(
        &py,
        "buf.py",
        concat!(
            "class RingBuf:\n",
            "    def __init__(self):\n        self.data = []\n",
            "    def commit_batch(self):\n        self.data = []\n",
            "class PureView:\n",
            "    def __init__(self, n: int):\n        self.n = n\n",
            "    def update(self, delta: int) -> int:\n        return self.n + delta\n",
        ),
    );
    write_file(
        &py,
        "queue.py",
        concat!(
            "from buf import RingBuf, PureView\n",
            "class Engine:\n",
            "    def __init__(self, view: PureView):\n",
            "        self.buf = RingBuf()\n",
            "        self.view = view\n",
            "    def tick(self) -> int:\n        return 1\n",
        ),
    );
    write_file(
        &py,
        "caller.py",
        concat!(
            "from queue import Engine\n",
            "def drive(e: Engine):\n",
            "    e.buf.commit_batch()\n",
            "    return e.view.update(1)\n",
        ),
    );
    let r_py = run_full_scan(&py, &default_file_cfg()).expect("py mut scan");
    assert!(
        r_py.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.buf"),
        "custom Python mutator commit_batch must be flagged: {:?}",
        r_py.smells
    );
    assert!(
        !r_py.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.view"),
        "read-only Python method named update() must NOT be flagged: {:?}",
        r_py.smells
    );
    let _ = fs::remove_dir_all(&py);

    // 2. TypeScript: custom `commitBatch` mutator FLAGGED; read-only `update()` NOT flagged!
    let ts = make_temp_dir("p5-mut-ts");
    write_file(
        &ts,
        "buf.ts",
        concat!(
            "export class RingBuf {\n  data: number[] = [];\n  commitBatch() { this.data = []; }\n}\n",
            "export class PureView {\n  n: number = 0;\n  update(d: number): number { return this.n + d; }\n}\n",
        ),
    );
    write_file(
        &ts,
        "engine.ts",
        concat!(
            "import { RingBuf, PureView } from './buf';\n",
            "export class Engine {\n  buf: RingBuf = new RingBuf();\n  view: PureView = new PureView();\n  tick() { return 1; }\n}\n",
        ),
    );
    write_file(
        &ts,
        "caller.ts",
        "import { Engine } from './engine';\nexport function drive(e: Engine) {\n  e.buf.commitBatch();\n  return e.view.update(1);\n}\n",
    );
    let r_ts = run_full_scan(&ts, &default_file_cfg()).expect("ts mut scan");
    assert!(
        r_ts.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.buf"),
        "custom TS mutator commitBatch must be flagged: {:?}",
        r_ts.smells
    );
    assert!(
        !r_ts.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.view"),
        "read-only TS method named update() must NOT be flagged: {:?}",
        r_ts.smells
    );
    let _ = fs::remove_dir_all(&ts);

    // 3. Rust: `&mut self` custom `commit_batch` AND `&self` interior `borrow_mut` FLAGGED; pure `&self` `update()` NOT flagged!
    let rs = make_temp_dir("p5-mut-rs");
    write_file(&rs, "Cargo.toml", "[package]\nname = \"p5mut\"\nversion = \"0.1.0\"\n");
    write_file(&rs, "src/lib.rs", "pub mod buf;\npub mod engine;\npub mod caller;\n");
    write_file(
        &rs,
        "src/buf.rs",
        concat!(
            "use std::cell::RefCell;\n",
            "pub struct RingBuf { data: Vec<u8> }\n",
            "impl RingBuf { pub fn commit_batch(&mut self) { self.data.clear(); } }\n",
            "pub struct CellBox { inner: RefCell<u8> }\n",
            "impl CellBox { pub fn poke(&self) { *self.inner.borrow_mut() += 1; } }\n",
            "pub struct PureView { n: usize }\n",
            "impl PureView { pub fn update(&self, d: usize) -> usize { self.n + d } }\n",
        ),
    );
    write_file(
        &rs,
        "src/engine.rs",
        concat!(
            "use crate::buf::{CellBox, PureView, RingBuf};\n",
            "pub struct Engine { pub buf: RingBuf, pub cell: CellBox, pub view: PureView }\n",
            "impl Engine { pub fn tick(&self) -> usize { 1 } }\n",
        ),
    );
    write_file(
        &rs,
        "src/caller.rs",
        concat!(
            "use crate::engine::Engine;\n",
            "pub fn drive(e: &mut Engine) -> usize {\n",
            "    e.buf.commit_batch();\n",
            "    e.cell.poke();\n",
            "    e.view.update(1)\n",
            "}\n",
        ),
    );
    let r_rs = run_full_scan(&rs, &default_file_cfg()).expect("rs mut scan");
    assert!(
        r_rs.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.buf"),
        "Rust &mut self custom mutator must be flagged: {:?}",
        r_rs.smells
    );
    assert!(
        r_rs.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.cell"),
        "Rust &self interior borrow_mut mutator must be flagged: {:?}",
        r_rs.smells
    );
    assert!(
        !r_rs.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.view"),
        "Rust pure &self update() must NOT be flagged: {:?}",
        r_rs.smells
    );
    let _ = fs::remove_dir_all(&rs);

    // 4. Go: pointer receiver custom `CommitBatch` FLAGGED; value receiver & read-only pointer `Update()` NOT flagged!
    let go = make_temp_dir("p5-mut-go");
    write_file(&go, "go.mod", "module example.com/p5mut\n\ngo 1.22\n");
    write_file(
        &go,
        "buf/buf.go",
        concat!(
            "package buf\n",
            "type RingBuf struct { Data []int }\n",
            "func (b *RingBuf) CommitBatch() { b.Data = nil }\n",
            "type ValueView struct { N int }\n",
            "func (v ValueView) Update(d int) int { return v.N + d }\n",
            "type ReadPtrView struct { N int }\n",
            "func (v *ReadPtrView) Update(d int) int { return v.N + d }\n",
        ),
    );
    write_file(
        &go,
        "engine/engine.go",
        concat!(
            "package engine\nimport \"example.com/p5mut/buf\"\n",
            "type Engine struct { Buf *buf.RingBuf; Val buf.ValueView; Ptr *buf.ReadPtrView }\n",
            "func (e *Engine) Tick() int { return 1 }\n",
        ),
    );
    write_file(
        &go,
        "caller/caller.go",
        concat!(
            "package caller\nimport \"example.com/p5mut/engine\"\n",
            "func Drive(e *engine.Engine) int {\n",
            "    e.Buf.CommitBatch()\n",
            "    return e.Val.Update(1) + e.Ptr.Update(2)\n",
            "}\n",
        ),
    );
    let r_go = run_full_scan(&go, &default_file_cfg()).expect("go mut scan");
    assert!(
        r_go.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.Buf"),
        "Go custom pointer-receiver mutator CommitBatch must be flagged: {:?}",
        r_go.smells
    );
    assert!(
        !r_go.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.Val"),
        "Go value-receiver Update() must NOT be flagged: {:?}",
        r_go.smells
    );
    assert!(
        !r_go.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.Ptr"),
        "Go read-only pointer-receiver Update() must NOT be flagged: {:?}",
        r_go.smells
    );
    let _ = fs::remove_dir_all(&go);
}

#[test]
fn phase5_cache_v6_preserves_field_leak_v2_on_warm_scan() {
    let root = make_temp_dir("p5-cache-v6");
    write_file(
        &root,
        "buf.py",
        concat!(
            "class RingBuf:\n    def __init__(self):\n        self.data = []\n    def commit_batch(self):\n        self.data = []\n",
            "class PureView:\n    def __init__(self):\n        self.v = 0\n    def update(self) -> int:\n        return self.v + 1\n",
        ),
    );
    write_file(
        &root,
        "factory.py",
        concat!(
            "from buf import RingBuf, PureView\n",
            "class Engine:\n    def __init__(self):\n        self.buf = RingBuf()\n        self.view = PureView()\n    def tick(self) -> int:\n        return 1\n",
            "def make_engine() -> Engine:\n    return Engine()\n",
        ),
    );
    write_file(
        &root,
        "caller.py",
        "from factory import make_engine\ndef run():\n    e = make_engine()\n    e.buf.commit_batch()\n    return e.view.update()\n",
    );
    let mut cfg = default_file_cfg();
    cfg.use_cache = true;

    let cold = run_full_scan(&root, &cfg).expect("cold scan");
    let warm = run_full_scan(&root, &cfg).expect("warm scan");
    for (label, res) in [("cold", &cold), ("warm", &warm)] {
        assert!(
            res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.buf"),
            "{label} scan missed field-leak on Engine.buf: {:?}",
            res.smells
        );
        assert!(
            !res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.view"),
            "{label} scan falsely flagged read-only Engine.view.update(): {:?}",
            res.smells
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phase5_transitive_self_field_mutation_and_parnas_encapsulation_exempt_from_pass_through() {
    // 1. Python: InnerRing.rotate_ring -> OuterBuf.flush_outer -> TaskQueue.buf (field-leak)
    //    AND OuterBuf.flush_outer + TaskQueue.commit must NOT be flagged pass-through-wrapper!
    let py = make_temp_dir("p5-prop-py");
    write_file(
        &py,
        "inner.py",
        "class InnerRing:\n    def __init__(self):\n        self.pos = 0\n    def rotate_ring(self):\n        self.pos += 1\n",
    );
    write_file(
        &py,
        "outer.py",
        concat!(
            "from inner import InnerRing\n",
            "class OuterBuf:\n",
            "    def __init__(self):\n        self.inner = InnerRing()\n",
            "    def flush_outer(self):\n        self.inner.rotate_ring()\n",
        ),
    );
    write_file(
        &py,
        "queue.py",
        concat!(
            "from outer import OuterBuf\n",
            "class TaskQueue:\n",
            "    def __init__(self):\n        self.buf = OuterBuf()\n",
            "    def commit(self):\n        self.buf.flush_outer()\n",
        ),
    );
    write_file(
        &py,
        "app.py",
        "from queue import TaskQueue\ndef leak(q: TaskQueue):\n    q.buf.flush_outer()\n",
    );
    let r_py = run_full_scan(&py, &default_file_cfg()).expect("py prop scan");
    assert!(
        r_py.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.buf"),
        "transitive self-field mutator OuterBuf.flush_outer must trigger field-leak: {:?}",
        r_py.smells
    );
    assert!(
        r_py.smells.iter().all(|s| s.kind != "pass-through-wrapper"),
        "Parnas encapsulation methods must NOT be flagged pass-through-wrapper: {:?}",
        r_py.smells
    );
    let _ = fs::remove_dir_all(&py);

    // 2. TypeScript: same 3-layer chain
    let ts = make_temp_dir("p5-prop-ts");
    write_file(&ts, "inner.ts", "export class InnerRing { pos = 0; rotateRing() { this.pos += 1; } }\n");
    write_file(
        &ts,
        "outer.ts",
        "import { InnerRing } from './inner';\nexport class OuterBuf { inner = new InnerRing(); flushOuter() { this.inner.rotateRing(); } }\n",
    );
    write_file(
        &ts,
        "queue.ts",
        "import { OuterBuf } from './outer';\nexport class TaskQueue { buf = new OuterBuf(); commit() { this.buf.flushOuter(); } }\n",
    );
    write_file(
        &ts,
        "app.ts",
        "import { TaskQueue } from './queue';\nexport function leak(q: TaskQueue) { q.buf.flushOuter(); }\n",
    );
    let r_ts = run_full_scan(&ts, &default_file_cfg()).expect("ts prop scan");
    assert!(
        r_ts.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.buf"),
        "TS transitive self-field mutator must trigger field-leak: {:?}",
        r_ts.smells
    );
    assert!(
        r_ts.smells.iter().all(|s| s.kind != "pass-through-wrapper"),
        "TS Parnas encapsulation must NOT trigger pass-through: {:?}",
        r_ts.smells
    );
    let _ = fs::remove_dir_all(&ts);

    // 3. Go: same 3-layer chain
    let go = make_temp_dir("p5-prop-go");
    write_file(&go, "go.mod", "module example.com/propgo\n\ngo 1.22\n");
    write_file(&go, "inner/ring.go", "package inner\ntype InnerRing struct { Pos int }\nfunc (r *InnerRing) RotateRing() { r.Pos++ }\n");
    write_file(
        &go,
        "outer/buf.go",
        "package outer\nimport \"example.com/propgo/inner\"\ntype OuterBuf struct { inner *inner.InnerRing }\nfunc (o *OuterBuf) FlushOuter() { o.inner.RotateRing() }\n",
    );
    write_file(
        &go,
        "queue/q.go",
        "package queue\nimport \"example.com/propgo/outer\"\ntype TaskQueue struct { Buf *outer.OuterBuf }\nfunc (q *TaskQueue) Commit() { q.Buf.FlushOuter() }\n",
    );
    write_file(
        &go,
        "app/app.go",
        "package app\nimport \"example.com/propgo/queue\"\nfunc Leak(q *queue.TaskQueue) { q.Buf.FlushOuter() }\n",
    );
    let r_go = run_full_scan(&go, &default_file_cfg()).expect("go prop scan");
    assert!(
        r_go.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.Buf"),
        "Go transitive self-field mutator must trigger field-leak: {:?}",
        r_go.smells
    );
    assert!(
        r_go.smells.iter().all(|s| s.kind != "pass-through-wrapper"),
        "Go Parnas encapsulation must NOT trigger pass-through: {:?}",
        r_go.smells
    );
    let _ = fs::remove_dir_all(&go);
}

#[test]
fn phase5_constructor_and_factory_initialized_receiver_getters_rust_go_py_ts() {
    // 1. Rust: let s = Service::new(); let mut q = s.fetch().unwrap(); q.items.push(3);
    let rs = make_temp_dir("p5-ctor-rs");
    write_file(&rs, "Cargo.toml", "[package]\nname = \"ctorrs\"\nversion = \"0.1.0\"\n");
    write_file(&rs, "src/lib.rs", "pub mod queue;\npub mod factory;\npub mod caller;\n");
    write_file(
        &rs,
        "src/queue.rs",
        "pub struct TaskQueue { pub items: Vec<i32> }\nimpl TaskQueue { pub fn len(&self) -> usize { self.items.len() } }\n",
    );
    write_file(
        &rs,
        "src/factory.rs",
        concat!(
            "use crate::queue::TaskQueue;\n",
            "pub struct Service;\n",
            "impl Service {\n",
            "    pub fn new() -> Self { Service }\n",
            "    pub fn fetch(&self) -> Option<TaskQueue> { None }\n",
            "}\n",
        ),
    );
    write_file(
        &rs,
        "src/caller.rs",
        concat!(
            "use crate::factory::Service;\n",
            "pub fn hijack() {\n",
            "    let s = Service::new();\n",
            "    let mut q = s.fetch().unwrap();\n",
            "    q.items.push(3);\n",
            "}\n",
        ),
    );
    let r_rs = run_full_scan(&rs, &default_file_cfg()).expect("rs ctor scan");
    assert!(
        r_rs.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items"),
        "Rust Service::new() -> s.fetch() must trigger field-leak: {:?}",
        r_rs.smells
    );
    let _ = fs::remove_dir_all(&rs);

    // 2. Go: s := factory.NewSvc(); p := s.Acquire(); p.Items = append(p.Items, 1)
    let go = make_temp_dir("p5-ctor-go");
    write_file(&go, "go.mod", "module example.com/ctorgo\n\ngo 1.22\n");
    write_file(
        &go,
        "store/pool.go",
        "package store\ntype Pool struct { Items []int }\nfunc (p *Pool) Add(x int) { p.Items = append(p.Items, x) }\n",
    );
    write_file(
        &go,
        "factory/f.go",
        concat!(
            "package factory\nimport \"example.com/ctorgo/store\"\n",
            "type Svc struct{}\n",
            "func NewSvc() *Svc { return &Svc{} }\n",
            "func (s *Svc) Acquire() *store.Pool { return &store.Pool{} }\n",
        ),
    );
    write_file(
        &go,
        "api/handler.go",
        concat!(
            "package api\nimport \"example.com/ctorgo/factory\"\n",
            "func Leak() {\n",
            "    s := factory.NewSvc()\n",
            "    p := s.Acquire()\n",
            "    p.Items = append(p.Items, 1)\n",
            "}\n",
        ),
    );
    let r_go = run_full_scan(&go, &default_file_cfg()).expect("go ctor scan");
    assert!(
        r_go.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Pool.Items"),
        "Go factory.NewSvc() -> s.Acquire() must trigger field-leak: {:?}",
        r_go.smells
    );
    let _ = fs::remove_dir_all(&go);

    // 3. Python: s = get_service(); q = s.get_queue(); q.items.append(1)
    let py = make_temp_dir("p5-ctor-py");
    write_file(&py, "models.py", "class TaskQueue:\n    def __init__(self):\n        self.items = []\n    def enqueue(self, x):\n        self.items.append(x)\n");
    write_file(
        &py,
        "factory.py",
        "from models import TaskQueue\nclass QueueService:\n    def get_queue(self) -> TaskQueue:\n        return TaskQueue()\ndef get_service() -> QueueService:\n    return QueueService()\n",
    );
    write_file(
        &py,
        "caller.py",
        "from factory import get_service\ndef leak():\n    s = get_service()\n    q = s.get_queue()\n    q.items.append(1)\n",
    );
    let r_py = run_full_scan(&py, &default_file_cfg()).expect("py factory recv scan");
    assert!(
        r_py.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items"),
        "Python get_service() -> s.get_queue() must trigger field-leak: {:?}",
        r_py.smells
    );
    let _ = fs::remove_dir_all(&py);

    // 4. TypeScript: const s = getService(); const q = await s.getQueue(); q.items.push(1)
    let ts = make_temp_dir("p5-ctor-ts");
    write_file(&ts, "queue.ts", "export class TaskQueue { items: number[] = []; enqueue(x: number) { this.items.push(x); } }\n");
    write_file(
        &ts,
        "factory.ts",
        "import { TaskQueue } from './queue';\nexport class Service { async getQueue(): Promise<TaskQueue> { return new TaskQueue(); } }\nexport function getService(): Service { return new Service(); }\n",
    );
    write_file(
        &ts,
        "caller.ts",
        "import { getService } from './factory';\nexport async function leak() {\n  const s = getService();\n  const q = await s.getQueue();\n  q.items.push(1);\n}\n",
    );
    let r_ts = run_full_scan(&ts, &default_file_cfg()).expect("ts factory recv scan");
    assert!(
        r_ts.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "TaskQueue.items"),
        "TS getService() -> s.getQueue() must trigger field-leak: {:?}",
        r_ts.smells
    );
    let _ = fs::remove_dir_all(&ts);
}

#[test]
fn phase6_oxc_ts_tsx_js_edge_cases() {
    let root = make_temp_dir("p6-oxc-edges");
    write_file(
        &root,
        "store.ts",
        concat!(
            "export class Store {\n",
            "  constructor(private items: number[], public count: number) {}\n",
            "  add(x: number) { this.items.push(x); }\n",
            "}\n",
        ),
    );
    write_file(
        &root,
        "widget.tsx",
        concat!(
            "import { Store } from './store';\n",
            "export function Widget({ s }: { s: Store }) {\n",
            "  s.count++;\n",
            "  return <div onClick={() => import('./helper')}>{s.count}</div>;\n",
            "}\n",
        ),
    );
    write_file(
        &root,
        "helper.js",
        "const st = require('./store');\nexport function run() { return st ? 1 : 0; }\n",
    );
    let res = run_full_scan(&root, &default_file_cfg()).expect("oxc edge scan");
    assert_eq!(res.summary.total_files, 3);
    assert!(
        res.edges.iter().any(|e| e.source == "widget" && e.target == "helper"),
        "TSX dynamic import('./helper') must produce edge: {:?}",
        res.edges
    );
    assert!(
        res.edges.iter().any(|e| e.source == "helper" && e.target == "store"),
        "JS CJS require('./store') must produce edge: {:?}",
        res.edges
    );
    assert!(
        res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Store.count"),
        "TSX s.count++ on ctor-param-property field must trigger field-leak: {:?}",
        res.smells
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phase6_oxc_pass_through_parity_self_zero_arg_and_recv_param() {
    let root = make_temp_dir("p6-oxc-pt-parity");
    write_file(
        &root,
        "svc.ts",
        concat!(
            "export class Svc {\n",
            "  exec(x: number): number { return x > 0 ? x + 1 : 0; }\n",
            "}\n",
        ),
    );
    write_file(
        &root,
        "entry.ts",
        concat!(
            "import { Svc } from './svc';\n",
            "function initDb() { return 1; }\n",
            "export function bootstrap() { initDb(); }\n",
            "export const start = () => initDb();\n",
            "export class Parser {\n",
            "  private state: number = 0;\n",
            "  parse(input: string): number { return this._parseInternal(input); }\n",
            "  run(): void { this._reset(); }\n",
            "  private _parseInternal(s: string): number { return s.length > 0 ? 1 : 0; }\n",
            "  private _reset(): void { this.state = 0; }\n",
            "}\n",
            "export function forwardSvc(svc: Svc, x: number): number { return svc.exec(x); }\n",
            "export function forwardDup(svc: Svc, _x: number): number { return svc.exec(svc as unknown as number); }\n",
        ),
    );
    let res = run_full_scan(&root, &default_file_cfg()).expect("oxc pt parity scan");
    let pt_syms: Vec<&str> = res
        .smells
        .iter()
        .filter(|s| s.kind == "pass-through-wrapper")
        .map(|s| s.symbol.as_str())
        .collect();
    assert!(
        pt_syms.contains(&"forwardSvc"),
        "receiver-param forwarding `svc.exec(x)` must be flagged: {pt_syms:?}"
    );
    for forbidden in ["bootstrap", "start", "Parser.parse", "Parser.run", "forwardDup"] {
        assert!(
            !pt_syms.contains(&forbidden),
            "`{forbidden}` must NOT be flagged as pass-through-wrapper: {pt_syms:?}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phase7_pure_rust_and_go_edge_cases() {
    let root = make_temp_dir("p7-pure-rs-go-edge");
    // Rust: if!(a||b), |&&c| closure, match guard, macro_rules!, 1 + f(x).len() non-pass-through, turbofish, malformed tail
    write_file(
        &root,
        "Cargo.toml",
        "[package]\nname = \"p7edge\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &root,
        "src/lib.rs",
        concat!(
            "macro_rules! skip_me { ($x:expr) => { if $x { 1 } else { 2 } }; }\n",
            "pub fn not_pt(s: &str) -> usize { 1 + helper(s).len() }\n",
            "fn helper(s: &str) -> Vec<u8> { s.as_bytes().iter().filter(|&&b| b != 0).copied().collect() }\n",
            "pub fn conds(a: bool, b: bool, opt: Option<i32>) -> i32 {\n",
            "    if !(a || b) { return 0; }\n",
            "    match opt { Some(v) if v > 0 && a => v, _ => 1 }\n",
            "}\n",
            "#[cfg(test)]\nmod tests { use super::*; #[test] fn t() { if true && false {} } }\n",
        ),
    );
    write_file(
        &root,
        "go.mod",
        "module example.com/p7edge\n\ngo 1.22\n",
    );
    write_file(
        &root,
        "pkg/store.go",
        concat!(
            "package pkg\n",
            "import (\n",
            "  \"fmt\"\n",
            ")\n",
            "const RawDoc = `if a && b { return }`\n",
            "type Store struct { items map[string]int; count int }\n",
            "func (s *Store) Drop(k string) { delete(s.items, k) }\n",
            "func (s *Store) Reset() { *s = Store{} }\n",
            "func (s Store) ReadOnly(x int) int { if x > 0 { return s.count }; return 0 }\n",
            "func UseAnon(x int) int {\n",
            "  f := func(y int) int { if y > 0 && y < 10 { return y }; return 0 }\n",
            "  _ = fmt.Sprint(x)\n",
            "  return f(x)\n",
            "}\n",
        ),
    );
    let res = run_full_scan(&root, &default_file_cfg()).expect("p7 pure rs/go edge scan");
    assert!(
        !res.smells.iter().any(|s| s.kind == "pass-through-wrapper" && s.symbol == "not_pt"),
        "`1 + helper(s).len()` must not be flagged as pass-through: {:?}",
        res.smells
    );
    let rs_mod = &res.modules["src/lib"];
    // conds: 1 + if(1) + ||(1) + match(1) + &&(1) = 5; helper: 1 (|&&b| is NOT &&); not_pt: 1 -> total_cc = 5
    assert_eq!(rs_mod.cyclomatic_complexity, 5, "Rust CC mismatch: {rs_mod:?}");
    let go_mod = &res.modules["pkg/store"];
    // ReadOnly: +1 (if); UseAnon anon func: +1 (if), +1 (&&); RawDoc backtick ignored -> total_cc = 4
    assert_eq!(go_mod.cyclomatic_complexity, 4, "Go CC mismatch: {go_mod:?}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn phase7_rust_deref_self_or_pattern_and_go_func_type_parity() {
    let root = make_temp_dir("p7-r1-parity");
    write_file(
        &root,
        "Cargo.toml",
        "[package]\nname = \"p7r1\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &root,
        "src/ptrbox.rs",
        concat!(
            "pub struct PtrBox { pub ptr: *mut i32 }\n",
            "impl PtrBox {\n",
            "    pub fn write_deref(&self) { unsafe { *self.ptr = 1; } }\n",
            "}\n",
            "pub struct Engine { pub box_ptr: PtrBox }\n",
            "impl Engine { pub fn tick(&mut self) { self.box_ptr.write_deref(); } }\n",
        ),
    );
    write_file(
        &root,
        "src/caller.rs",
        concat!(
            "use crate::ptrbox::Engine;\n",
            "pub enum Opt { A, B, C }\n",
            "pub fn leak_and_or(e: &Engine, x: Opt, flag: bool) -> i32 {\n",
            "    e.box_ptr.write_deref();\n",
            "    if let | Opt::A | Opt::B = x {\n",
            "        if flag { return 1; }\n",
            "    }\n",
            "    if let (| Opt::A | Opt::B) = x {\n",
            "        if !flag { return 2; }\n",
            "    }\n",
            "    0\n",
            "}\n",
        ),
    );
    write_file(&root, "go.mod", "module example.com/p7r1\n\ngo 1.22\n");
    write_file(
        &root,
        "pkg/dispatch.go",
        concat!(
            "package pkg\n",
            "func isOk(fn func(int) error) bool { return fn != nil }\n",
            "func Dispatch(v any, x int) int {\n",
            "    if x > 0 { x++ }\n",
            "    if isOk(v.(func(int) error)) {\n",
            "        if x == 1 { return 1 }\n",
            "        if x == 2 { return 2 }\n",
            "        if x == 3 { return 3 }\n",
            "    }\n",
            "    return x\n",
            "}\n",
        ),
    );
    let res = run_full_scan(&root, &default_file_cfg()).expect("p7 r1 parity scan");
    assert!(
        res.smells.iter().any(|s| s.kind == "field-leak" && s.symbol == "Engine.box_ptr"),
        "Rust &self *self.ptr = 1 must mark write_deref mutating and flag Engine.box_ptr field-leak: {:?}",
        res.smells
    );
    // leak_and_or: base 1 + 4 `if`s = 5 (neither `if let | Opt::A | Opt::B` nor `if let (| Opt::A | Opt::B)` splits scope!)
    assert_eq!(res.modules["src/caller"].max_function_complexity, 5);
    // Dispatch: base 1 + 5 `if`s = 6 (func(int) error type assertion must NOT steal if body!)
    assert_eq!(res.modules["pkg/dispatch"].max_function_complexity, 6);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn foreign_type_newtype_adapters_are_not_pass_through_but_module_forwarders_are() {
    let root = make_temp_dir("pt-foreign-adapter");
    write_file(
        &root,
        "src/fs.rs",
        concat!(
            "pub struct DirEntry {\n",
            "    std: std::fs::DirEntry,\n",
            "}\n",
            "impl DirEntry {\n",
            "    pub fn path(&self) -> std::path::PathBuf { self.std.path() }\n",
            "    pub fn file_name(&self) -> std::ffi::OsString { self.std.file_name() }\n",
            "}\n",
        ),
    );
    write_file(&root, "src/engine.rs", "pub fn run(x: u32) -> u32 { if x > 1 { x * 2 } else { x } }\n");
    write_file(
        &root,
        "src/api.rs",
        concat!(
            "use crate::engine;\n",
            "pub fn run(x: u32) -> u32 { engine::run(x) }\n",
        ),
    );
    let res = run_full_scan(&root, &default_file_cfg()).expect("scan succeeds");
    let pts: Vec<&str> = res
        .smells
        .iter()
        .filter(|s| s.kind == "pass-through-wrapper")
        .map(|s| s.symbol.as_str())
        .collect();
    assert!(
        !pts.iter().any(|s| s.starts_with("DirEntry.")),
        "newtype over std type hides the dependency (adapter), not a pass-through: {pts:?}"
    );
    assert!(pts.contains(&"run"), "module-level forwarder must still be flagged: {pts:?}");
    let _ = fs::remove_dir_all(&root);
}
