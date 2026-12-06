"""End-to-end subprocess parity tests comparing standalone Rust `axiomatic` CLI vs pure-Python CLI."""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

REPO_ROOT = Path(__file__).resolve().parents[1]
NATIVE_BIN = REPO_ROOT / "target" / "release" / "axiomatic"


def _run_cli(
    args: List[str],
    *,
    native: bool,
    cwd: Path,
    env_extra: Optional[Dict[str, str]] = None,
    use_py_native: bool = False,
) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    env["NO_COLOR"] = "1"
    if native:
        cmd = [str(NATIVE_BIN), *args]
    else:
        if use_py_native:
            env.pop("AXIOMATIC_DISABLE_NATIVE", None)
        else:
            env["AXIOMATIC_DISABLE_NATIVE"] = "1"
        env["PYTHONPATH"] = str(REPO_ROOT / "src")
        cmd = [sys.executable, "-m", "axiomatic", *args]
    if env_extra:
        env.update(env_extra)
    return subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True, env=env, check=False)


def _load_json_no_ts(path: Path) -> Dict[str, Any]:
    data: Dict[str, Any] = json.loads(path.read_text(encoding="utf-8"))
    data.pop("timestamp", None)
    return data


def _extract_html_data(html_text: str) -> Dict[str, Any]:
    m = re.search(r"const DATA = (\{.*?\});\n", html_text)
    assert m is not None, "DATA payload not found in HTML"
    payload: Dict[str, Any] = json.loads(m.group(1))
    if isinstance(payload.get("scan"), dict):
        payload["scan"].pop("timestamp", None)
    return payload


class TestNativeCliParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not NATIVE_BIN.is_file():
            raise unittest.SkipTest(f"Release native CLI binary not built: {NATIVE_BIN}")

    def _assert_both_scan_match(
        self,
        repo: Path,
        extra_args: List[str],
        *,
        expected_rc: Optional[int] = None,
        check_stdout: bool = True,
        env_extra: Optional[Dict[str, str]] = None,
        use_py_native: bool = False,
    ) -> Tuple[Dict[str, Any], subprocess.CompletedProcess[str]]:
        with tempfile.TemporaryDirectory() as out_dir:
            rs_json = Path(out_dir) / "rs.json"
            py_json = Path(out_dir) / "py.json"
            base = ["scan", str(repo), "--with-deslop", "off", "--no-color", *extra_args]
            rs_p = _run_cli([*base, "--json-out", str(rs_json)], native=True, cwd=repo, env_extra=env_extra)
            py_p = _run_cli(
                [*base, "--json-out", str(py_json)],
                native=False,
                cwd=repo,
                env_extra=env_extra,
                use_py_native=use_py_native,
            )
            self.assertEqual(rs_p.returncode, py_p.returncode, f"rc mismatch: rs={rs_p.stderr} py={py_p.stderr}")
            if expected_rc is not None:
                self.assertEqual(rs_p.returncode, expected_rc)
            if check_stdout:
                self.assertEqual(rs_p.stdout, py_p.stdout)
            rs_data = _load_json_no_ts(rs_json)
            py_data = _load_json_no_ts(py_json)
            self.assertEqual(rs_data, py_data)
            return rs_data, rs_p

    def test_version_and_self_audit_parity(self) -> None:
        rs_v = _run_cli(["--version"], native=True, cwd=REPO_ROOT)
        py_v = _run_cli(["--version"], native=False, cwd=REPO_ROOT)
        self.assertEqual(rs_v.returncode, 0)
        self.assertEqual(rs_v.stdout, py_v.stdout)

        # Full repo (Python + Rust): standalone Rust CLI == Python CLI + _native bit-exact, 100.0/100 A+
        data, _ = self._assert_both_scan_match(
            REPO_ROOT,
            ["--no-cache", "--level", "file", "--fail-on-coupled", "--min-health", "100"],
            expected_rc=0,
            use_py_native=True,
        )
        # Pure-Python subset of repo: standalone Rust CLI == zero-dep pure-Python fallback bit-exact!
        self._assert_both_scan_match(
            REPO_ROOT,
            ["--no-cache", "--level", "file", "--lang", "python", "--fail-on-coupled", "--min-health", "100"],
            expected_rc=0,
            use_py_native=False,
        )
        self.assertEqual(data["summary"]["matrix_classification"], "DECOUPLED")
        self.assertEqual(data["summary"]["health_score"], 100.0)
        self.assertEqual(data["summary"]["grade"], "A+")
        self.assertEqual(data["summary"]["upper_triangle_edges"], 0)
        self.assertEqual(data["summary"]["scc_count"], 0)
        self.assertEqual(data["summary"]["sdp_violations"], 0)
        self.assertEqual(data["summary"]["smell_count"], 0)

    def test_python_complex_syntax_smells_allowlist_and_no_matrices(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "pyrepo"
            pkg = root / "pkg"
            pkg.mkdir(parents=True)
            (root / ".gitignore").write_text("ignored_dir/\n*.gen.py\n", encoding="utf-8")
            (root / "ignored_dir").mkdir()
            (root / "ignored_dir" / "skip.py").write_text("import pkg\n", encoding="utf-8")
            (pkg / "skip.gen.py").write_text("import pkg\n", encoding="utf-8")
            (pkg / "__init__.py").write_text("", encoding="utf-8")
            (pkg / "a.py").write_text(
                "from dataclasses import dataclass\n"
                "from typing import Protocol\n"
                "from . import b\n"
                "from .b import _internal_helper\n"
                "shared_state = []\n"
                "CONST_LIST = []\n\n"
                "class Port(Protocol):\n"
                "    def run(self) -> int: ...\n\n"
                "@dataclass(frozen=True)\n"
                "class Dto:\n"
                "    v: int\n\n"
                "def dec(fn):\n"
                "    return fn\n\n"
                "@dec\n"
                "async def complex_fn(a, b1, c, d, e, f, *, kw=1):\n"
                "    def inner(x):\n"
                "        return 1 if (x and a) else 0\n"
                "    if a > 0:\n"
                "        pass\n"
                "    elif a < 0:\n"
                "        pass\n"
                "    else:\n"
                "        pass\n"
                "    match a:\n"
                "        case 1:\n"
                "            return [i for i in range(3) if i]\n"
                "        case 2:\n"
                "            return _internal_helper()\n"
                "        case _:\n"
                "            return inner(b.compute())\n",
                encoding="utf-8",
            )
            (pkg / "b.py").write_text(
                "from .a import *\n"
                "def _internal_helper(): return 1\n"
                "def compute(): return 2\n",
                encoding="utf-8",
            )

            # Full scan with cycle -> exit 1 on --fail-on-coupled
            data, _ = self._assert_both_scan_match(
                root,
                ["--no-cache", "--level", "file", "--fail-on-coupled"],
                expected_rc=1,
            )
            self.assertEqual(data["summary"]["matrix_classification"], "COUPLED")
            self.assertIn("matrix", data)
            self.assertIn("visibility_matrix", data)

            # --no-matrices omits dense arrays identically
            slim, _ = self._assert_both_scan_match(
                root,
                ["--no-cache", "--level", "file", "--no-matrices"],
                expected_rc=0,
            )
            self.assertNotIn("matrix", slim)
            self.assertNotIn("visibility_matrix", slim)
            self.assertEqual(slim["summary"], data["summary"])

            # --update-allow and --allow roundtrip parity
            rs_allow = Path(tmp) / "rs.allow.json"
            py_allow = Path(tmp) / "py.allow.json"
            r1 = _run_cli(
                ["scan", str(root), "--no-cache", "--with-deslop", "off", "--update-allow", str(rs_allow), "--no-color"],
                native=True,
                cwd=root,
            )
            p1 = _run_cli(
                ["scan", str(root), "--no-cache", "--with-deslop", "off", "--update-allow", str(py_allow), "--no-color"],
                native=False,
                cwd=root,
            )
            self.assertEqual(r1.returncode, 0)
            self.assertEqual(p1.returncode, 0)
            self.assertEqual(json.loads(rs_allow.read_text("utf-8")), json.loads(py_allow.read_text("utf-8")))

            # Second pass with --allow + --update-allow suppresses all actions and preserves IDs
            rs_j2 = Path(tmp) / "rs2.json"
            py_j2 = Path(tmp) / "py2.json"
            _run_cli(
                [
                    "scan", str(root), "--no-cache", "--with-deslop", "off",
                    "--allow", str(rs_allow), "--update-allow", str(rs_allow),
                    "--json-out", str(rs_j2), "--no-color",
                ],
                native=True,
                cwd=root,
            )
            _run_cli(
                [
                    "scan", str(root), "--no-cache", "--with-deslop", "off",
                    "--allow", str(py_allow), "--update-allow", str(py_allow),
                    "--json-out", str(py_j2), "--no-color",
                ],
                native=False,
                cwd=root,
            )
            self.assertEqual(_load_json_no_ts(rs_j2), _load_json_no_ts(py_j2))
            self.assertEqual(json.loads(rs_allow.read_text("utf-8"))["allowed_action_ids"],
                             json.loads(py_allow.read_text("utf-8"))["allowed_action_ids"])

    def test_multilanguage_repos_ts_go_rust_polyglot(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "poly"
            root.mkdir()
            # TypeScript monorepo with tsconfig extends + workspace package
            (root / "package.json").write_text('{"name":"mono","private":true,"workspaces":["packages/*"]}\n', encoding="utf-8")
            (root / "tsconfig.base.json").write_text('{"compilerOptions":{"baseUrl":"."}}\n', encoding="utf-8")
            (root / "packages" / "core" / "src").mkdir(parents=True)
            (root / "packages" / "core" / "package.json").write_text(
                '{"name":"@demo/core","exports":{".":{"import":"./dist/index.js"}}}\n', encoding="utf-8"
            )
            (root / "packages" / "core" / "src" / "index.ts").write_text("export interface Id { v: string }\n", encoding="utf-8")
            (root / "apps" / "web").mkdir(parents=True)
            (root / "apps" / "web" / "tsconfig.json").write_text(
                '// jsonc comment\n{"extends":"../../tsconfig.base.json","compilerOptions":{"paths":{"@/*":["./*"]}},}\n',
                encoding="utf-8",
            )
            (root / "apps" / "web" / "util.ts").write_text("export const x = 1;\n", encoding="utf-8")
            (root / "apps" / "web" / "app.ts").write_text(
                'import type { Id } from "@demo/core";\nimport { x } from "@/util";\nexport function go(i: Id) { return i.v + x; }\n',
                encoding="utf-8",
            )

            # Go module
            (root / "go_svc" / "store").mkdir(parents=True)
            (root / "go_svc" / "api").mkdir(parents=True)
            (root / "go_svc" / "go.mod").write_text("module example.com/svc\n\ngo 1.22\n", encoding="utf-8")
            (root / "go_svc" / "store" / "db.go").write_text("package store\ntype DB interface { Ping() }\n", encoding="utf-8")
            (root / "go_svc" / "api" / "srv.go").write_text(
                'package api\nimport . "example.com/svc/store"\nfunc Serve(d DB) { d.Ping() }\n', encoding="utf-8"
            )

            # Rust crate with cfg(test)
            (root / "rs_crate" / "src").mkdir(parents=True)
            (root / "rs_crate" / "Cargo.toml").write_text('[package]\nname = "demo-rs"\n', encoding="utf-8")
            (root / "rs_crate" / "src" / "lib.rs").write_text("pub mod a;\npub mod b;\n", encoding="utf-8")
            (root / "rs_crate" / "src" / "b.rs").write_text("pub fn helper() -> i32 { 1 }\n", encoding="utf-8")
            (root / "rs_crate" / "src" / "a.rs").write_text(
                "use crate::b::helper;\npub fn run() -> i32 { helper() }\n#[cfg(test)]\nmod tests { use super::*; }\n",
                encoding="utf-8",
            )

            # Polyglot: Java + C + Ruby
            (root / "jvm" / "com" / "acme").mkdir(parents=True)
            (root / "jvm" / "com" / "acme" / "Model.java").write_text("public class Model {}\n", encoding="utf-8")
            (root / "jvm" / "com" / "acme" / "App.java").write_text(
                "import com.acme.Model;\npublic class App { public void run() {} }\n", encoding="utf-8"
            )
            (root / "native_c").mkdir(parents=True)
            (root / "native_c" / "hdr.h").write_text("int add(int a, int b);\n", encoding="utf-8")
            (root / "native_c" / "impl.c").write_text('#include "hdr.h"\nint add(int a, int b) { return a + b; }\n', encoding="utf-8")
            (root / "rb" / "lib").mkdir(parents=True)
            (root / "rb" / "lib" / "core.rb").write_text("class Core; end\n", encoding="utf-8")
            (root / "rb" / "main.rb").write_text("require_relative 'lib/core'\n", encoding="utf-8")

            for lvl in ("auto", "file", "dir", "depth:2"):
                self._assert_both_scan_match(root, ["--no-cache", "--level", lvl], expected_rc=0, use_py_native=True)
            self._assert_both_scan_match(
                root,
                ["--no-cache", "--lang", "ts", "--lang", "rust", "--include-tests"],
                expected_rc=0,
                use_py_native=True,
            )

    def test_verify_skeleton_diff_report_and_init_agents_parity(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "app"
            root.mkdir()
            (root / "a.py").write_text("import b\ndef fa(): return b.fb()\n", encoding="utf-8")
            (root / "b.py").write_text("import a\ndef fb(): return a.fa()\n", encoding="utf-8")

            # 1. skeleton (file + stdout)
            rs_skel = Path(tmp) / "rs_skel.json"
            py_skel = Path(tmp) / "py_skel.json"
            r_s = _run_cli(["skeleton", str(root), "--no-cache", "--with-deslop", "off", "-o", str(rs_skel)], native=True, cwd=root)
            p_s = _run_cli(["skeleton", str(root), "--no-cache", "--with-deslop", "off", "-o", str(py_skel)], native=False, cwd=root)
            self.assertEqual((r_s.returncode, p_s.returncode), (0, 0))
            self.assertEqual(json.loads(rs_skel.read_text("utf-8")), json.loads(py_skel.read_text("utf-8")))

            r_so = _run_cli(["skeleton", str(root), "--no-cache", "--with-deslop", "off"], native=True, cwd=root)
            p_so = _run_cli(["skeleton", str(root), "--no-cache", "--with-deslop", "off"], native=False, cwd=root)
            self.assertEqual(json.loads(r_so.stdout), json.loads(p_so.stdout))

            # 2. verify (standalone conceptual + --repo code penetration + --json-out + --fail-on-coupled)
            rs_v1 = Path(tmp) / "rs_v1.json"
            py_v1 = Path(tmp) / "py_v1.json"
            rv = _run_cli(
                ["verify", str(rs_skel), "--repo", str(root), "--no-cache", "--fail-on-coupled", "--no-color", "--json-out", str(rs_v1)],
                native=True,
                cwd=root,
            )
            pv = _run_cli(
                ["verify", str(py_skel), "--repo", str(root), "--no-cache", "--fail-on-coupled", "--no-color", "--json-out", str(py_v1)],
                native=False,
                cwd=root,
            )
            self.assertEqual((rv.returncode, pv.returncode), (1, 1))
            self.assertEqual(rv.stdout, pv.stdout)
            self.assertEqual(json.loads(rs_v1.read_text("utf-8")), json.loads(py_v1.read_text("utf-8")))

            # Standalone verify without --repo (conceptual is UNCOUPLED -> exit 0)
            rv0 = _run_cli(["verify", str(rs_skel), "--fail-on-coupled", "--no-color"], native=True, cwd=root)
            pv0 = _run_cli(["verify", str(py_skel), "--fail-on-coupled", "--no-color"], native=False, cwd=root)
            self.assertEqual((rv0.returncode, pv0.returncode), (0, 0))
            self.assertEqual(rv0.stdout, pv0.stdout)

            # 3. report HTML parity (embedded DATA + no visibility_matrix + XSS safe)
            rs_html = Path(tmp) / "rs_report.html"
            py_html = Path(tmp) / "py_report.html"
            rr = _run_cli(
                ["report", str(root), "--no-cache", "--with-deslop", "off", "--matrix", str(rs_skel), "-o", str(rs_html)],
                native=True,
                cwd=root,
            )
            pr = _run_cli(
                ["report", str(root), "--no-cache", "--with-deslop", "off", "--matrix", str(py_skel), "-o", str(py_html)],
                native=False,
                cwd=root,
            )
            self.assertEqual((rr.returncode, pr.returncode), (0, 0))
            rs_htxt = rs_html.read_text("utf-8")
            py_htxt = py_html.read_text("utf-8")
            self.assertEqual(_extract_html_data(rs_htxt), _extract_html_data(py_htxt))
            self.assertNotIn('"visibility_matrix"', rs_htxt)

            # 4. diff (IMPROVED, REGRESSED with --fail-on-regression, UNCHANGED)
            before_j = Path(tmp) / "before.json"
            after_j = Path(tmp) / "after.json"
            _run_cli(["scan", str(root), "--no-cache", "--with-deslop", "off", "--json-out", str(before_j)], native=True, cwd=root)
            (root / "b.py").write_text("def fb(): return 42\n", encoding="utf-8")
            _run_cli(["scan", str(root), "--no-cache", "--with-deslop", "off", "--json-out", str(after_j)], native=True, cwd=root)

            for args, exp_rc in (
                (["diff", str(before_j), str(after_j), "--fail-on-regression", "--no-color"], 0),
                (["diff", str(after_j), str(before_j), "--fail-on-regression", "--no-color"], 1),
                (["diff", str(after_j), str(after_j), "--fail-on-regression", "--no-color"], 0),
            ):
                rd = _run_cli(args, native=True, cwd=root)
                pd = _run_cli(args, native=False, cwd=root)
                self.assertEqual((rd.returncode, pd.returncode), (exp_rc, exp_rc))
                self.assertEqual(rd.stdout, pd.stdout)

            # 5. init-agents (stdout and --append)
            ri = _run_cli(["init-agents"], native=True, cwd=root)
            pi = _run_cli(["init-agents"], native=False, cwd=root)
            self.assertEqual((ri.returncode, pi.returncode), (0, 0))
            self.assertEqual(ri.stdout, pi.stdout)

            rs_ag = Path(tmp) / "RS_AGENTS.md"
            py_ag = Path(tmp) / "PY_AGENTS.md"
            rs_ag.write_text("# Existing\n", encoding="utf-8")
            py_ag.write_text("# Existing\n", encoding="utf-8")
            _run_cli(["init-agents", "--append", str(rs_ag)], native=True, cwd=root)
            _run_cli(["init-agents", "--append", str(py_ag)], native=False, cwd=root)
            self.assertEqual(rs_ag.read_text("utf-8"), py_ag.read_text("utf-8"))

    def test_cache_invalidation_corruption_and_malformed_inputs_never_panic(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            cache_dir = Path(tmp) / "cache"
            root.mkdir()
            # Empty repo parity
            self._assert_both_scan_match(root, ["--no-cache"], expected_rc=0)

            # Non-UTF8, NUL bytes, syntax error files
            (root / "bad_py.py").write_bytes(b"def broken(:\n  x = \xff\xfe\x00\n")
            (root / "a.py").write_text("def fa(): return 1\n", encoding="utf-8")
            (root / "b.py").write_text("def fb(): return 2\n", encoding="utf-8")

            env_c = {"AXIOMATIC_CACHE_DIR": str(cache_dir)}
            # Cold -> warm -> edit invalidation
            self._assert_both_scan_match(root, ["--level", "file"], expected_rc=0, env_extra=env_c)
            native_caches = list(cache_dir.glob("extract-native-v*.bin"))
            self.assertEqual(len(native_caches), 1)
            self._assert_both_scan_match(root, ["--level", "file"], expected_rc=0, env_extra=env_c)

            # Corrupt the binary cache file and verify native CLI silently recovers
            native_caches[0].write_bytes(b"AXMC\x04\x00\x00\x00\xff\xff\xff\xfftruncated")
            self._assert_both_scan_match(root, ["--level", "file"], expected_rc=0, env_extra=env_c)

            # Edit file -> cache invalidates cleanly
            (root / "a.py").write_text("import b\ndef fa(): return b.fb() + 99\n", encoding="utf-8")
            d_edit, _ = self._assert_both_scan_match(root, ["--level", "file"], expected_rc=0, env_extra=env_c)
            self.assertEqual(len(d_edit["edges"]), 1)

            # Error handling (all exit 2, zero panics)
            bad_json = Path(tmp) / "bad.json"
            bad_json.write_text("{not json", encoding="utf-8")
            empty_obj = Path(tmp) / "empty.json"
            empty_obj.write_text("{}", encoding="utf-8")
            for bad_args in (
                ["scan", str(Path(tmp) / "missing_dir"), "--no-cache", "--with-deslop", "off"],
                ["scan", str(root), "--no-cache", "--with-deslop", "off", "--allow", str(Path(tmp) / "nope.json")],
                ["scan", str(root), "--no-cache", "--with-deslop", "off", "--allow", str(bad_json)],
                ["verify", str(bad_json)],
                ["verify", str(Path(tmp) / "missing.json")],
                ["diff", str(bad_json), str(empty_obj)],
                ["diff", str(empty_obj), str(empty_obj)],
                ["scan", "--bogus-unknown-flag"],
            ):
                rp = _run_cli(bad_args, native=True, cwd=root)
                self.assertEqual(rp.returncode, 2, f"expected rc=2 for {bad_args}, got {rp.returncode}: {rp.stderr}")
                self.assertNotIn("panicked at", rp.stderr)

    def test_review_regressions_deslop_pipe_globs_min_health_and_paths(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "reg"
            root.mkdir()
            # 1. Glob bracket operators (&, ~) and reversed range [z-a] must not poison *.gen.py
            (root / "&.py").write_text("x = 1\n", encoding="utf-8")
            (root / "~.py").write_text("x = 2\n", encoding="utf-8")
            (root / "skip.gen.py").write_text("x = 3\n", encoding="utf-8")
            (root / "keep.py").write_text("def ok(): return 1\n", encoding="utf-8")

            # 2. C leading-slash #include "/hdr.h" in sub/impl.c must resolve to root hdr.h, not sub/hdr.h
            (root / "hdr.h").write_text("int root_fn(void);\n", encoding="utf-8")
            (root / "sub").mkdir()
            (root / "sub" / "hdr.h").write_text("int sub_fn(void);\n", encoding="utf-8")
            (root / "sub" / "impl.c").write_text('#include "/hdr.h"\nint f(void) { return 0; }\n', encoding="utf-8")

            # 3. TS multi-segment dotfile "./.js" must NOT resolve to "sub/.ts"
            (root / "sub" / ".ts").write_text("export const hidden = 1;\n", encoding="utf-8")
            (root / "sub" / "entry.ts").write_text('import { hidden } from "./.js";\nexport const v = hidden;\n', encoding="utf-8")

            data, _ = self._assert_both_scan_match(
                root,
                [
                    "--no-cache",
                    "--level",
                    "file",
                    "--exclude",
                    "[a&&b].py",
                    "--exclude",
                    "[a~~b].py",
                    "--exclude",
                    "[z-a].py",
                    "--exclude",
                    "*.gen.py",
                    "--min-health",
                    "-1.0",
                ],
                expected_rc=0,
                use_py_native=True,
            )
            self.assertNotIn("&", data["ordered_modules"])
            self.assertNotIn("~", data["ordered_modules"])
            self.assertNotIn("skip.gen", data["ordered_modules"])
            self.assertIn("keep", data["ordered_modules"])
            edge_pairs = {(e["source"], e["target"]) for e in data["edges"]}
            self.assertIn(("sub/impl", "hdr"), edge_pairs)
            self.assertNotIn(("sub/impl", "sub/hdr"), edge_pairs)
            self.assertNotIn(("sub/entry", "sub/.ts"), edge_pairs)

            # 4. Large deslop-please output (>140 KiB) must NOT deadlock OS pipe buffers
            bin_dir = Path(tmp) / "fake_bin"
            bin_dir.mkdir()
            fake_deslop = bin_dir / "deslop-please"
            fake_deslop.write_text(
                "#!/usr/bin/env python3\n"
                "import sys\n"
                "pad = 'x' * 140\n"
                "for i in range(1100):\n"
                "    sys.stdout.write(f'error[field-leak]: msg {i} {pad}\\n  --> keep.py:{i+1}\\n')\n"
                "    sys.stderr.write(f'warning[tangle]: warn {i} {pad}\\n')\n",
                encoding="utf-8",
            )
            fake_deslop.chmod(0o755)
            path_env = {"PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}"}
            rs_j = Path(tmp) / "deslop_rs.json"
            py_j = Path(tmp) / "deslop_py.json"
            base = ["scan", str(root), "--no-cache", "--level", "file", "--with-deslop", "on", "--no-color"]
            rp = _run_cli([*base, "--json-out", str(rs_j)], native=True, cwd=root, env_extra=path_env)
            pp = _run_cli([*base, "--json-out", str(py_j)], native=False, cwd=root, env_extra=path_env, use_py_native=True)
            self.assertEqual((rp.returncode, pp.returncode), (0, 0), f"rs={rp.stderr} py={pp.stderr}")
            self.assertEqual(_load_json_no_ts(rs_j), _load_json_no_ts(py_j))
            self.assertGreaterEqual(len(_load_json_no_ts(rs_j)["external_findings"]), 1100)


if __name__ == "__main__":
    unittest.main()

