"""Comprehensive Phase 4 tests: Tree-sitter ASTs, field-leak, symbol-tangle, semantic strength & depth, parity, fuzz."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional

from axiomatic.dsm import evaluate_dsm, get_native_module
from axiomatic.extractors import scan_repository
from axiomatic.models import DependencyEdge, SourceFile
from axiomatic.optimizer import simulate_what_if_cuts
from axiomatic.pipeline import run_full_scan

REPO_ROOT = Path(__file__).resolve().parents[1]
NATIVE_BIN = REPO_ROOT / "target" / "release" / "axiomatic"


def _native_unavailable() -> bool:
    return get_native_module() is None


def _run_cli(args: List[str], *, mode: str, cwd: Path, env_extra: Optional[Dict[str, str]] = None) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["NO_COLOR"] = "1"
    env["PYTHONPATH"] = str(REPO_ROOT / "src")
    if mode == "native":
        cmd = [str(NATIVE_BIN), *args]
    elif mode == "py_native":
        env.pop("AXIOMATIC_DISABLE_NATIVE", None)
        cmd = [sys.executable, "-m", "axiomatic", *args]
    elif mode == "py_fallback":
        env["AXIOMATIC_DISABLE_NATIVE"] = "1"
        cmd = [sys.executable, "-m", "axiomatic", *args]
    else:
        raise ValueError(mode)
    if env_extra:
        env.update(env_extra)
    return subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True, env=env, check=False)


def _scan_json(repo: Path, extra: List[str], *, mode: str, env_extra: Optional[Dict[str, str]] = None) -> Dict[str, Any]:
    with tempfile.TemporaryDirectory() as out_dir:
        out_path = Path(out_dir) / "out.json"
        p = _run_cli(
            ["scan", str(repo), "--with-deslop", "off", "--no-color", "--json-out", str(out_path), *extra],
            mode=mode,
            cwd=repo,
            env_extra=env_extra,
        )
        assert p.returncode == 0, f"{mode} failed ({p.returncode}): {p.stderr}"
        data: Dict[str, Any] = json.loads(out_path.read_text(encoding="utf-8"))
        data.pop("timestamp", None)
        return data


@unittest.skipIf(_native_unavailable(), "Tree-sitter TS/Go/Rust AST extraction requires native extension")
class TestPhase4TreeSitterAndResolution(unittest.TestCase):
    def test_ts_block_exports_subpath_exports_and_ast_cc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "package.json").write_text('{"name":"mono","private":true,"workspaces":["packages/*"]}\n', encoding="utf-8")
            (root / "packages" / "core" / "src" / "sub").mkdir(parents=True)
            (root / "packages" / "core" / "package.json").write_text(
                json.dumps(
                    {
                        "name": "@demo/core",
                        "exports": {
                            ".": {"import": "./dist/index.js"},
                            "./utils": {"import": "./dist/helpers/utils.js"},
                            "./sub/*": {"import": "./dist/sub/*.js"},
                        },
                    }
                ),
                encoding="utf-8",
            )
            (root / "packages" / "core" / "src" / "helpers").mkdir(parents=True)
            (root / "packages" / "core" / "src" / "helpers" / "utils.ts").write_text(
                'function fmt(x: string): string { const fake = "if (a && b) while (c)"; return fake + x; }\nexport { fmt };\n',
                encoding="utf-8",
            )
            (root / "packages" / "core" / "src" / "sub" / "math.ts").write_text(
                "export function add(a: number, b: number): number { return a + b; }\n",
                encoding="utf-8",
            )
            (root / "packages" / "core" / "src" / "index.ts").write_text(
                'export { add } from "./sub/math";\n',
                encoding="utf-8",
            )
            (root / "apps" / "web").mkdir(parents=True)
            (root / "apps" / "web" / "app.ts").write_text(
                'import { fmt } from "@demo/core/utils";\n'
                'import { add } from "@demo/core/sub/math";\n'
                "export function run(s: string) { return fmt(s) + add(1, 2); }\n",
                encoding="utf-8",
            )

            _, files, edges = scan_repository(root, level="file", use_cache=False)
            by_path = {f.rel_path: f for f in files}
            utils = by_path["packages/core/src/helpers/utils.ts"]
            # Block export `export { fmt }` must count fmt as public, and string keywords must not inflate CC.
            self.assertEqual(utils.public_symbols, 1)
            self.assertEqual(utils.cyclomatic_complexity, 1)

            pairs = {(e.source, e.target) for e in edges}
            self.assertIn(("apps/web/app", "packages/core/src/helpers/utils"), pairs)
            self.assertIn(("apps/web/app", "packages/core/src/sub/math"), pairs)

    def test_go_same_package_cross_file_edges_and_grouped_params(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "go.mod").write_text("module example.com/demo\n\ngo 1.22\n", encoding="utf-8")
            pkg = root / "worker"
            pkg.mkdir()
            (pkg / "types.go").write_text(
                "package worker\n\ntype Job struct { ID int }\n",
                encoding="utf-8",
            )
            (pkg / "runner.go").write_text(
                "package worker\n\n"
                "func RunMany(a, b, c, d, e, f int) int {\n"
                "    j := Job{ID: a}\n"
                "    return j.ID + b + c + d + e + f\n"
                "}\n",
                encoding="utf-8",
            )
            _, files, edges = scan_repository(root, level="file", use_cache=False)
            by_mod = {f.module_id: f for f in files}
            self.assertEqual(by_mod["runner"].max_param_count, 6)
            self.assertTrue(any(s.kind == "high-arity-cop" for s in by_mod["runner"].smells))
            edge_map = {(e.source, e.target): e for e in edges}
            self.assertIn(("runner", "types"), edge_map)
            self.assertEqual(edge_map[("runner", "types")].evidences[0].kind, "same_package")

    def test_rust_cfg_test_ast_filtering_and_grouped_uses(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text('[package]\nname = "demo"\n', encoding="utf-8")
            src = root / "src"
            src.mkdir()
            (src / "lib.rs").write_text("pub mod a;\npub mod b;\npub mod c;\n", encoding="utf-8")
            (src / "b.rs").write_text("pub fn helper() -> i32 { 1 }\n", encoding="utf-8")
            (src / "c.rs").write_text("pub fn test_only() -> i32 { 2 }\n", encoding="utf-8")
            (src / "a.rs").write_text(
                'use crate::{b::{self, helper as h}};\n'
                'pub fn run() -> i32 {\n'
                '    let _s = r#"#[cfg(test)] mod fake { use crate::c::test_only; }"#;\n'
                '    h() + b::helper()\n'
                '}\n'
                '#[cfg(test)]\n'
                '#[allow(dead_code)]\n'
                'mod tests {\n'
                '    use crate::c::test_only;\n'
                '    #[test]\n'
                '    fn t() { let _ = test_only(); }\n'
                '}\n',
                encoding="utf-8",
            )
            _, _, edges_no_tests = scan_repository(root, level="file", include_tests=False, use_cache=False)
            pairs_no = {(e.source, e.target) for e in edges_no_tests}
            self.assertIn(("a", "b"), pairs_no)
            self.assertNotIn(("a", "c"), pairs_no)

            _, _, edges_with_tests = scan_repository(root, level="file", include_tests=True, use_cache=False)
            pairs_yes = {(e.source, e.target) for e in edges_with_tests}
            self.assertIn(("a", "c"), pairs_yes)


class TestPhase4FieldLeak(unittest.TestCase):
    def test_field_leak_python_positive_and_exemptions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "models.py").write_text(
                "from dataclasses import dataclass\n\n"
                "@dataclass(frozen=True)\n"
                "class OrderDto:\n"
                "    items: list\n\n"
                "class TaskQueue:\n"
                "    def __init__(self) -> None:\n"
                "        self.items: list = []\n"
                "        self.count: int = 0\n"
                "    def enqueue(self, item: str) -> None:\n"
                "        self.items.append(item)\n"
                "        self.count += 1\n",
                encoding="utf-8",
            )
            (root / "caller.py").write_text(
                "from models import OrderDto, TaskQueue\n\n"
                "class LocalBag:\n"
                "    def __init__(self) -> None:\n"
                "        self.items = []\n"
                "    def add(self, x) -> None:\n"
                "        self.items.append(x)\n\n"
                "def bad_mutate(q: TaskQueue) -> None:\n"
                "    q.items.append('hack')\n"
                "    q.count = 0\n\n"
                "def ok_readonly_and_dto(q: TaskQueue, dto: OrderDto) -> int:\n"
                "    bag = LocalBag()\n"
                "    bag.items.append('local')\n"
                "    dto.items.append('dto-exempt')\n"
                "    return len(q.items)\n",
                encoding="utf-8",
            )
            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            leaks = [s for s in res.smells if s.kind == "field-leak"]
            self.assertEqual(len(leaks), 2)
            self.assertEqual({s.symbol for s in leaks}, {"TaskQueue.items", "TaskQueue.count"})
            # Edge upgraded to intrusive because of field-leak
            edge = next(e for e in res.edges if e.source == "caller" and e.target == "models")
            self.assertEqual(edge.strength, "intrusive")
            # Holistic single action grouped by owning Type
            fl_actions = [a for a in res.actions if a.id == "field-leak:TaskQueue"]
            self.assertEqual(len(fl_actions), 1)
            self.assertIn("2 external site(s)", fl_actions[0].title)

    @unittest.skipIf(_native_unavailable(), "Tree-sitter TS/Go/Rust field-leak requires native extension")
    def test_field_leak_ts_through_barrel_and_rust_and_go(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # TS with barrel re-export
            (root / "queue.ts").write_text(
                "export class TaskQueue {\n"
                "  items: string[] = [];\n"
                "  enqueue(x: string): void { this.items.push(x); }\n"
                "}\n"
                "export interface ReadonlyCfg { tags: string[] }\n",
                encoding="utf-8",
            )
            (root / "index.ts").write_text('export { TaskQueue, type ReadonlyCfg } from "./queue";\n', encoding="utf-8")
            (root / "app.ts").write_text(
                'import { TaskQueue, type ReadonlyCfg } from "./index";\n'
                "export function hijack(q: TaskQueue, cfg: ReadonlyCfg): number {\n"
                '  q.items.push("x");\n'
                "  return cfg.tags.length;\n"
                "}\n",
                encoding="utf-8",
            )
            # Rust
            (root / "Cargo.toml").write_text('[package]\nname = "fl"\n', encoding="utf-8")
            (root / "src").mkdir()
            (root / "src" / "lib.rs").write_text("pub mod store;\npub mod svc;\n", encoding="utf-8")
            (root / "src" / "store.rs").write_text(
                "pub struct Cache { pub entries: Vec<String> }\n"
                "impl Cache { pub fn put(&mut self, s: String) { self.entries.push(s); } }\n"
                "pub struct PureDto { pub items: Vec<String> }\n",
                encoding="utf-8",
            )
            (root / "src" / "svc.rs").write_text(
                "use crate::store::{Cache, PureDto};\n"
                "pub fn poke(c: &mut Cache, d: &mut PureDto) {\n"
                '    c.entries.push("leak".to_string());\n'
                '    d.items.push("dto-ok".to_string());\n'
                "}\n",
                encoding="utf-8",
            )
            # Go (struct in store/types.go, method in store/ops.go, external leak in api/h.go)
            (root / "go.mod").write_text("module example.com/fl\n\ngo 1.22\n", encoding="utf-8")
            (root / "store").mkdir()
            (root / "api").mkdir()
            (root / "store" / "types.go").write_text("package store\ntype Pool struct { Items []int }\n", encoding="utf-8")
            (root / "store" / "ops.go").write_text("package store\nfunc (p *Pool) Add(x int) { p.Items = append(p.Items, x) }\n", encoding="utf-8")
            (root / "api" / "h.go").write_text(
                'package api\nimport "example.com/fl/store"\nfunc Bad(p *store.Pool) { p.Items = nil }\n',
                encoding="utf-8",
            )

            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            leak_syms = {s.symbol for s in res.smells if s.kind == "field-leak"}
            self.assertIn("TaskQueue.items", leak_syms)
            self.assertIn("Cache.entries", leak_syms)
            self.assertIn("Pool.Items", leak_syms)
            self.assertNotIn("PureDto.items", leak_syms)


class TestPhase4SymbolCyclesDepthAndStrength(unittest.TestCase):
    def test_false_file_cycle_vs_true_symbol_cycle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            # 1. File-only false cycle
            false_root = Path(tmp) / "false_cyc"
            false_root.mkdir()
            (false_root / "a.py").write_text(
                "import b\ndef fa(): return b.fb()\ndef helper_a(): return 1\n",
                encoding="utf-8",
            )
            (false_root / "b.py").write_text(
                "import a\ndef fb(): return 2\ndef run_b(): return a.helper_a()\n",
                encoding="utf-8",
            )
            r_false = run_full_scan(false_root, level="file", with_deslop="off", use_cache=False)
            self.assertEqual(r_false.summary.matrix_classification, "COUPLED")
            self.assertEqual([s for s in r_false.smells if s.kind == "symbol-tangle"], [])
            cyc_act = next(a for a in r_false.actions if a.id.startswith("dsm-cycle:"))
            self.assertIn("File-only false cycle", cyc_act.why)
            self.assertIn("no Dependency Inversion is needed", cyc_act.how)

            # 2. True symbol-level cycle
            true_root = Path(tmp) / "true_cyc"
            true_root.mkdir()
            (true_root / "a.py").write_text(
                "import b\ndef fa(n): return b.fb(n - 1) if n > 0 else 0\n",
                encoding="utf-8",
            )
            (true_root / "b.py").write_text(
                "import a\ndef fb(n): return a.fa(n - 1) if n > 0 else 1\n",
                encoding="utf-8",
            )
            r_true = run_full_scan(true_root, level="file", with_deslop="off", use_cache=False)
            tangles = [s for s in r_true.smells if s.kind == "symbol-tangle"]
            self.assertEqual(len(tangles), 1)
            cyc_true = next(a for a in r_true.actions if a.id.startswith("dsm-cycle:"))
            self.assertIn("True symbol-level cycle confirmed", cyc_true.why)

    def test_intra_module_small_recursion_exempt_vs_large_tangle_flagged(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "ok.py").write_text(
                "def is_even(n): return True if n == 0 else is_odd(n - 1)\n"
                "def is_odd(n): return False if n == 0 else is_even(n - 1)\n",
                encoding="utf-8",
            )
            ring = "\n".join(f"def f{i}(x): return f{(i + 1) % 8}(x) + 1" for i in range(8)) + "\n"
            (root / "hairball.py").write_text(ring, encoding="utf-8")
            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            tangles = [s for s in res.smells if s.kind == "symbol-tangle"]
            self.assertEqual(len(tangles), 1)
            self.assertEqual(tangles[0].file, "hairball.py")

    def test_semantic_strength_and_dto_vs_pass_through_depth(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Pure schema/DTO file with 10 frozen dataclasses -> MUST NOT be shallow!
            schemas = ["from dataclasses import dataclass\nfrom typing import Protocol\n"]
            for i in range(10):
                schemas.append(f"@dataclass(frozen=True)\nclass Dto{i}:\n    x: int\n")
            schemas.append("class StorePort(Protocol):\n    def save(self, x: int) -> None: ...\n")
            (root / "schemas.py").write_text("\n".join(schemas), encoding="utf-8")

            # Concrete worker module
            (root / "core.py").write_text(
                "def compute_a(x: int) -> int:\n    return x * 2 + 1\n\n"
                "def compute_b(x: int) -> int:\n    return x * 3 + 2\n\n"
                "def compute_c(x: int) -> int:\n    return x * 4 + 3\n",
                encoding="utf-8",
            )
            # Shallow pass-through wrapper facade
            (root / "wrapper.py").write_text(
                "from core import compute_a, compute_b, compute_c\n\n"
                "def wrap_a(x: int) -> int:\n    return compute_a(x)\n\n"
                "def wrap_b(x: int) -> int:\n    return compute_b(x)\n\n"
                "def wrap_c(x: int) -> int:\n    return compute_c(x)\n",
                encoding="utf-8",
            )
            # Consumer importing only abstract contract/DTO from schemas (contract) and 1 concrete fn from core (model!)
            (root / "app.py").write_text(
                "from schemas import StorePort, Dto0\n"
                "from core import compute_a\n\n"
                "def run(p: StorePort, d: Dto0) -> int:\n"
                "    v = compute_a(d.x)\n"
                "    p.save(v)\n"
                "    return v\n",
                encoding="utf-8",
            )

            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            # schemas.py MUST NOT be flagged shallow; wrapper.py MUST be flagged shallow!
            shallow_ids = [a.id for a in res.actions if a.id.startswith("shallow:")]
            self.assertNotIn("shallow:schemas", shallow_ids)
            self.assertIn("shallow:wrapper", shallow_ids)
            self.assertGreaterEqual(res.modules["schemas"].depth_score, 60.0)
            pt_smells = [s for s in res.smells if s.kind == "pass-through-wrapper"]
            self.assertEqual({s.symbol for s in pt_smells}, {"wrap_a", "wrap_b", "wrap_c"})

            # Semantic edge strength: app -> schemas is contract, app -> core (weight 1!) is model!
            edge_map = {(e.source, e.target): e for e in res.edges}
            self.assertEqual(edge_map[("app", "schemas")].strength, "contract")
            self.assertEqual(edge_map[("app", "core")].strength, "model")

    def test_what_if_cap_above_35_cycle_edges(self) -> None:
        # 42-node cycle graph where the unique weight-1 cut sits past index 35 by source-name sort if weight were equal,
        # or 45 edges of equal weight where a higher-leverage bridge sits at rank > 35!
        n = 40
        files = [
            SourceFile(
                rel_path=f"m{i:02d}.py",
                language="python",
                module_id=f"m{i:02d}",
                loc=20,
                blank_lines=0,
                comment_lines=0,
                public_symbols=1,
                private_symbols=0,
                abstract_symbols=0,
                concrete_symbols=1,
                cyclomatic_complexity=2,
                max_function_complexity=2,
                max_param_count=1,
            )
            for i in range(n)
        ]
        # Two triangles joined by a single return edge from m39 -> m00 (plus forward edges m00->m01->...->m39)
        edges = [DependencyEdge(source=f"m{i:02d}", target=f"m{(i + 1) % n:02d}", weight=1) for i in range(n)]
        # Add 6 extra chord edges so total cycle edges = 46 > 35, keeping m39->m00 as the sole bridge freeing all 40 nodes
        for i in range(0, 6):
            edges.append(DependencyEdge(source=f"m{i:02d}", target=f"m{i + 2:02d}", weight=1))
        ev = evaluate_dsm(files, edges, "file")
        cuts = simulate_what_if_cuts(ev, max_candidates=5)
        self.assertTrue(cuts)
        self.assertEqual(cuts[0].modules_in_cycles_after, 0)


class TestPhase4ParityCacheAndFuzz(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not NATIVE_BIN.is_file():
            raise unittest.SkipTest(f"Release native CLI binary not built: {NATIVE_BIN}")

    def test_three_way_python_parity_and_cache_invariance(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            cache_dir = Path(tmp) / "cache"
            root.mkdir()
            (root / "store.py").write_text(
                "class Queue:\n"
                "    def __init__(self) -> None:\n"
                "        self.items = []\n"
                "    def push(self, x: int) -> None:\n"
                "        self.items.append(x)\n",
                encoding="utf-8",
            )
            (root / "worker.py").write_text(
                "from store import Queue\n"
                "def bad(q: Queue) -> None:\n"
                "    q.items.append(1)\n"
                "def forward(q: Queue) -> None:\n"
                "    return bad(q)\n",
                encoding="utf-8",
            )
            env_c = {"AXIOMATIC_CACHE_DIR": str(cache_dir)}
            d_native_nocache = _scan_json(root, ["--no-cache", "--level", "file"], mode="native")
            d_native_cold = _scan_json(root, ["--level", "file"], mode="native", env_extra=env_c)
            d_native_warm = _scan_json(root, ["--level", "file"], mode="native", env_extra=env_c)
            d_py_native = _scan_json(root, ["--no-cache", "--level", "file"], mode="py_native")
            d_py_fallback_cold = _scan_json(root, ["--level", "file"], mode="py_fallback", env_extra=env_c)
            d_py_fallback_warm = _scan_json(root, ["--level", "file"], mode="py_fallback", env_extra=env_c)

            self.assertEqual(d_native_nocache, d_native_cold)
            self.assertEqual(d_native_cold, d_native_warm)
            self.assertEqual(d_native_nocache, d_py_native)
            self.assertEqual(d_native_nocache, d_py_fallback_cold)
            self.assertEqual(d_py_fallback_cold, d_py_fallback_warm)

            # Mutating owner file to frozen dataclass must invalidate cache and clear field-leak!
            (root / "store.py").write_text(
                "from dataclasses import dataclass\n\n"
                "@dataclass(frozen=True)\n"
                "class Queue:\n"
                "    items: list\n",
                encoding="utf-8",
            )
            d_after_native = _scan_json(root, ["--level", "file"], mode="native", env_extra=env_c)
            d_after_fallback = _scan_json(root, ["--level", "file"], mode="py_fallback", env_extra=env_c)
            self.assertEqual([s for s in d_after_native["smells"] if s["kind"] == "field-leak"], [])
            self.assertEqual(d_after_native, d_after_fallback)

    def test_malformed_deeply_nested_nul_and_non_utf8_inputs_never_panic(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "fuzz"
            root.mkdir()
            deep = "(" * 320 + "1" + ")" * 320
            deep_braces = "{ " * 320 + "x" + " }" * 320
            (root / "bad.py").write_bytes(b"def broken(:\n  x = \xff\xfe\x00\n" + deep.encode())
            (root / "bad.ts").write_bytes(b"export function f( { \x00\xff " + deep_braces.encode())
            (root / "bad.tsx").write_bytes(b"export const C = () => <div attr={ \xff " + deep.encode())
            (root / "bad.js").write_bytes(b"import { from 'unterminated\x00\n" + deep_braces.encode())
            (root / "bad.rs").write_bytes(b"pub fn broken( -> { \x00\xff " + deep_braces.encode())
            (root / "bad.go").write_bytes(b"package \x00\nfunc broken( { " + deep_braces.encode())
            (root / "empty.ts").write_text("", encoding="utf-8")
            (root / "empty.rs").write_text("", encoding="utf-8")
            (root / "empty.go").write_text("", encoding="utf-8")

            for mode in ("native", "py_native", "py_fallback"):
                p = _run_cli(["scan", str(root), "--no-cache", "--with-deslop", "off", "--no-color"], mode=mode, cwd=root)
                self.assertEqual(p.returncode, 0, f"{mode} failed: {p.stderr}")
                self.assertNotIn("panicked at", p.stderr)

    def test_review_round1_regressions_encapsulation_external_imports_decorated_lines_go_ts_aliases(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            # 1. Python: Parnas field encapsulation + duplicate/dropped args + external import non-fallthrough + decorated line parity
            py_root = Path(tmp) / "py_reg"
            py_root.mkdir()
            (py_root / "task_queue.py").write_text(
                "class Session:\n"
                "    def __init__(self) -> None:\n"
                "        self.headers: dict = {}\n"
                "    def set_hdr(self, k: str, v: str) -> None:\n"
                "        self.headers[k] = v\n\n"
                "class TaskQueue:\n"
                "    def __init__(self) -> None:\n"
                "        self._items: list = []\n"
                "    def enqueue(self, x: str) -> None:\n"
                "        self._items.append(x)\n"
                "    def clear(self) -> None:\n"
                "        self._items.clear()\n\n"
                "def mul(a: int, b: int) -> int:\n"
                "    return a * b\n\n"
                "def square(x: int) -> int:\n"
                "    return mul(x, x)\n\n"
                "def ignore_second(a: int, b: int) -> int:\n"
                "    return mul(a, a)\n",
                encoding="utf-8",
            )
            (py_root / "ext_caller.py").write_text(
                "from requests import Session\n"
                "def update_ext(s: Session) -> None:\n"
                "    s.headers.update({'a': '1'})\n",
                encoding="utf-8",
            )
            (py_root / "deco_a.py").write_text(
                "import deco_b\n"
                "def deco(fn):\n"
                "    return fn\n\n"
                "@deco\n"
                "def wrap_fn(x: int) -> int:\n"
                "    return deco_b.fb(x)\n\n"
                "@deco\n"
                "def fa(n: int) -> int:\n"
                "    return deco_b.fb(n - 1) if n > 0 else 0\n",
                encoding="utf-8",
            )
            (py_root / "deco_b.py").write_text(
                "import deco_a\n"
                "def fb(n: int) -> int:\n"
                "    return deco_a.fa(n - 1) if n > 0 else 1\n",
                encoding="utf-8",
            )

            d_nat = _scan_json(py_root, ["--no-cache", "--level", "file"], mode="native")
            d_fb = _scan_json(py_root, ["--no-cache", "--level", "file"], mode="py_fallback")
            self.assertEqual(d_nat, d_fb)
            # Zero field-leak against external `requests.Session`
            self.assertEqual([s for s in d_nat["smells"] if s["kind"] == "field-leak"], [])
            # Only wrap_fn is a pass-through (NOT enqueue, clear, square, ignore_second!)
            pt_syms = {s["symbol"] for s in d_nat["smells"] if s["kind"] == "pass-through-wrapper"}
            self.assertEqual(pt_syms, {"wrap_fn"})
            wrap_smell = next(s for s in d_nat["smells"] if s["kind"] == "pass-through-wrapper")
            self.assertEqual(wrap_smell["line"], 6)
            tangle = next(s for s in d_nat["smells"] if s["kind"] == "symbol-tangle")
            self.assertEqual(tangle["line"], 10)

            # 2. Polyglot native: cross-language TS/Rust isolation, TS aliased block export, Go qualified_type
            poly = Path(tmp) / "poly_reg"
            poly.mkdir()
            (poly / "Cargo.toml").write_text('[package]\nname = "reg"\n', encoding="utf-8")
            (poly / "src").mkdir()
            (poly / "src" / "lib.rs").write_text(
                "pub struct Cache { pub entries: Vec<String> }\n"
                "impl Cache { pub fn put(&mut self, s: String) { self.entries.push(s); } }\n",
                encoding="utf-8",
            )
            (poly / "ext_ts.ts").write_text(
                'import { Cache } from "external-lib";\n'
                'export function run(c: Cache) { c.entries.push("x"); }\n',
                encoding="utf-8",
            )
            (poly / "provider.ts").write_text(
                "class InternalQueue {\n"
                "  items: number[] = [];\n"
                "  enqueue(x: number) { this.items.push(x); }\n"
                "}\n"
                "export { InternalQueue as PublicQueue };\n",
                encoding="utf-8",
            )
            (poly / "consumer.ts").write_text(
                'import { PublicQueue } from "./provider";\n'
                "export function hijack(q: PublicQueue) { q.items.push(1); }\n",
                encoding="utf-8",
            )
            (poly / "go.mod").write_text("module example.com/reg\n\ngo 1.22\n", encoding="utf-8")
            (poly / "other").mkdir()
            (poly / "app").mkdir()
            (poly / "other" / "cfg.go").write_text("package other\ntype Config struct { Port int }\n", encoding="utf-8")
            (poly / "app" / "local_cfg.go").write_text("package app\ntype Config struct { Host string }\n", encoding="utf-8")
            (poly / "app" / "run.go").write_text(
                'package app\nimport "example.com/reg/other"\n'
                "func Run() int { var c other.Config; return c.Port }\n",
                encoding="utf-8",
            )

            dp = _scan_json(poly, ["--no-cache", "--level", "file"], mode="native")
            leaks = {s["symbol"] for s in dp["smells"] if s["kind"] == "field-leak"}
            self.assertIn("InternalQueue.items", leaks)
            self.assertNotIn("Cache.entries", leaks)
            # Zero false pass-through on Rust Cache.put / TS InternalQueue.enqueue
            self.assertEqual([s for s in dp["smells"] if s["kind"] == "pass-through-wrapper"], [])
            # Go `var c other.Config` must NOT emit false same_package edge `app/run -> app/local_cfg`
            edge_pairs = {(e["source"], e["target"]) for e in dp["edges"]}
            self.assertIn(("app/run", "other/cfg"), edge_pairs)
            self.assertNotIn(("app/run", "app/local_cfg"), edge_pairs)


if __name__ == "__main__":
    unittest.main()
