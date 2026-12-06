"""Tests for multi-language static extractors, workspace/tsconfig resolvers, and incremental cache."""

from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path

from axiomatic.extractors import scan_repository
from axiomatic.extractors.common import strip_c_style_comments, strip_hash_comments
from axiomatic.pipeline import run_full_scan


class TestExtractors(unittest.TestCase):
    def test_typescript_with_tsconfig_alias_and_comments(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tsconfig.json").write_text(
                json.dumps({"compilerOptions": {"baseUrl": ".", "paths": {"@/*": ["src/*"]}}}),
                encoding="utf-8",
            )
            (root / "src").mkdir()
            (root / "src" / "types.ts").write_text(
                "export interface User { id: string; }\nexport type Role = 'admin' | 'guest';\n",
                encoding="utf-8",
            )
            (root / "src" / "service.ts").write_text(
                "// import { ghost } from './nonexistent';\n"
                "import type { User } from '@/types';\n"
                "export function greet(u: User) { return u.id; }\n",
                encoding="utf-8",
            )
            _, sfs, edges = scan_repository(root, level="file", use_cache=False)
            self.assertEqual(len(sfs), 2)
            self.assertEqual(len(edges), 1)
            self.assertEqual((edges[0].source, edges[0].target), ("service", "types"))
            self.assertEqual(edges[0].strength, "contract")

    def test_rust_grouped_use_and_cycle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "Cargo.toml").write_text('[package]\nname = "demo-app"\nversion = "0.1.0"\n', encoding="utf-8")
            (root / "src").mkdir()
            (root / "src" / "lib.rs").write_text("pub mod a;\npub mod b;\n", encoding="utf-8")
            (root / "src" / "a.rs").write_text(
                "use crate::{b::helper};\npub trait Runner { fn run(&self); }\npub fn start() { helper(); }\n",
                encoding="utf-8",
            )
            (root / "src" / "b.rs").write_text(
                "use super::a::start;\npub fn helper() { start(); }\n",
                encoding="utf-8",
            )
            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            self.assertEqual(res.summary.matrix_classification, "COUPLED")
            self.assertEqual(res.summary.scc_count, 1)
            self.assertEqual(set(res.coupled_blocks[0].modules), {"a", "b"})

    def test_go_gomod_imports(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "go.mod").write_text("module example.com/myproj\n\ngo 1.22\n", encoding="utf-8")
            (root / "store").mkdir()
            (root / "app").mkdir()
            (root / "store" / "store.go").write_text(
                "package store\ntype Repo interface { Get(id string) string }\n", encoding="utf-8"
            )
            (root / "app" / "app.go").write_text(
                'package app\nimport (\n\t"fmt"\n\t"example.com/myproj/store"\n)\nfunc Run(r store.Repo) { fmt.Println(r) }\n',
                encoding="utf-8",
            )
            res = run_full_scan(root, level="dir", with_deslop="off", use_cache=False)
            self.assertEqual(res.summary.matrix_classification, "DECOUPLED")
            self.assertEqual(len(res.edges), 1)
            self.assertEqual((res.edges[0].source, res.edges[0].target), ("app", "store"))

    def test_python_relative_submodule_and_nested_cc(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "pkg"
            pkg.mkdir()
            (pkg / "__init__.py").write_text("", encoding="utf-8")
            (pkg / "b.py").write_text("def helper(): return 1\n", encoding="utf-8")
            (pkg / "a.py").write_text(
                "from . import b\n"
                "def outer(x):\n"
                "    def inner(y):\n"
                "        return 1 if y else 0\n"
                "    return inner(x) if x else b.helper()\n",
                encoding="utf-8",
            )
            _, sfs, edges = scan_repository(root, level="file", use_cache=False)
            edge_pairs = {(e.source, e.target) for e in edges}
            self.assertIn(("a", "b"), edge_pairs)
            a_sf = next(f for f in sfs if f.rel_path.endswith("a.py"))
            self.assertEqual(a_sf.cyclomatic_complexity, 3)
            self.assertEqual(a_sf.max_function_complexity, 2)

    def test_tsconfig_schema_url_and_rust_nested_use(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tsconfig.json").write_text(
                '{\n  // comment\n  "$schema": "https://json.schemastore.org/tsconfig",\n'
                '  "compilerOptions": {"baseUrl": ".", "paths": {"@/*": ["src/*"]}}\n}\n',
                encoding="utf-8",
            )
            (root / "src").mkdir()
            (root / "src" / "x.ts").write_text("export const X = 1;\n", encoding="utf-8")
            (root / "src" / "y.ts").write_text(
                "import { X } from '@/x';\n"
                "export function f(cb: (v: number) => void, a: number, b: number, c: number, d: number, e: number) { return X; }\n",
                encoding="utf-8",
            )
            _, sfs, edges = scan_repository(root, level="file", languages=["ts"], use_cache=False)
            self.assertEqual(len(edges), 1)
            y_sf = next(f for f in sfs if f.rel_path.endswith("y.ts"))
            self.assertEqual(y_sf.max_param_count, 6)

            rs_root = Path(tmp) / "rsproj"
            (rs_root / "src" / "foo").mkdir(parents=True)
            (rs_root / "Cargo.toml").write_text('[package]\nname = "rsproj"\n\n[[bin]]\nname = "wrong"\n', encoding="utf-8")
            (rs_root / "src" / "lib.rs").write_text("pub mod foo;\npub mod qux;\npub mod entry;\n", encoding="utf-8")
            (rs_root / "src" / "foo" / "mod.rs").write_text("pub mod bar;\n", encoding="utf-8")
            (rs_root / "src" / "foo" / "bar.rs").write_text("pub fn b() {}\n", encoding="utf-8")
            (rs_root / "src" / "qux.rs").write_text("pub fn q() {}\n", encoding="utf-8")
            (rs_root / "src" / "entry.rs").write_text("use crate::{foo::{bar}, qux};\n", encoding="utf-8")
            _, _, rs_edges = scan_repository(rs_root, level="file", languages=["rust"], use_cache=False)
            rs_pairs = {(e.source, e.target) for e in rs_edges}
            self.assertIn(("entry", "foo/bar"), rs_pairs)
            self.assertIn(("entry", "qux"), rs_pairs)

    def test_rust_lifetimes_target_dir_and_ts_semicolon_free(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            rs_root = Path(tmp) / "rs_life"
            (rs_root / "src").mkdir(parents=True)
            (rs_root / "target" / "package" / "my-app-0.1.0").mkdir(parents=True)
            (rs_root / "Cargo.toml").write_text('[package]\nname = "my-app"\n', encoding="utf-8")
            (rs_root / "target" / "package" / "my-app-0.1.0" / "Cargo.toml").write_text(
                '[package]\nname = "my-app"\n', encoding="utf-8"
            )
            (rs_root / "src" / "lib.rs").write_text("pub mod a;\npub mod b;\n", encoding="utf-8")
            (rs_root / "src" / "b.rs").write_text("pub fn hi() {}\n", encoding="utf-8")
            (rs_root / "src" / "a.rs").write_text(
                'pub const VER: &\'static str = "1.0";\n'
                "/*\nuse crate::ghost;\npub fn fake() {}\n*/\n"
                "use my_app::b::hi;\n"
                "pub fn real() { hi(); }\n",
                encoding="utf-8",
            )
            _, rs_sfs, rs_edges = scan_repository(rs_root, level="file", languages=["rust"], use_cache=False)
            rs_pairs = {(e.source, e.target) for e in rs_edges}
            self.assertIn(("a", "b"), rs_pairs)
            a_sf = next(f for f in rs_sfs if f.rel_path.endswith("a.rs"))
            self.assertEqual(a_sf.public_symbols, 2)
            self.assertFalse(any("ghost" in i.raw_target for i in a_sf.imports))

            ts_root = Path(tmp) / "ts_semi"
            ts_root.mkdir()
            (ts_root / "user.ts").write_text("export interface User { id: string }\n", encoding="utf-8")
            (ts_root / "util.ts").write_text("export const x = 1\n", encoding="utf-8")
            (ts_root / "app.ts").write_text(
                "export const answer = 42\n"
                'import type { User } from "./user"\n'
                "export const other = 99\n"
                'import * as util from "./util"\n'
                "export function log() {\n"
                '  return `loaded from "./fake_in_template"`\n'
                "}\n",
                encoding="utf-8",
            )
            _, ts_sfs, _ = scan_repository(ts_root, level="file", languages=["ts"], use_cache=False)
            app_sf = next(f for f in ts_sfs if f.rel_path == "app.ts")
            imp_map = {i.raw_target: i for i in app_sf.imports}
            self.assertEqual(set(imp_map.keys()), {"./user", "./util"})
            self.assertEqual((imp_map["./user"].line, imp_map["./user"].kind), (2, "type_import"))
            self.assertEqual((imp_map["./util"].line, imp_map["./util"].is_wildcard), (4, True))

    def test_rust_mod_tree_and_cfg_test_ignored_in_prod_scan(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "Cargo.toml").write_text('[package]\nname = "clean-rs"\n', encoding="utf-8")
            (root / "src" / "lib.rs").write_text(
                "pub mod child;\npub struct RootErr;\n", encoding="utf-8"
            )
            (root / "src" / "other.rs").write_text("pub struct Helper;\n", encoding="utf-8")
            (root / "src" / "tests.rs").write_text("use crate::child;\n", encoding="utf-8")
            (root / "src" / "child.rs").write_text(
                "use crate::RootErr;\n"
                "pub fn work() -> Result<(), RootErr> { Ok(()) }\n"
                "#[cfg(test)]\n"
                "mod tests {\n"
                "    use crate::other::Helper;\n"
                "}\n",
                encoding="utf-8",
            )
            res = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            self.assertEqual(res.summary.matrix_classification, "DECOUPLED")
            self.assertEqual(res.summary.scc_count, 0)
            self.assertNotIn("tests", res.ordered_modules)
            edge_pairs = {(e.source, e.target) for e in res.edges}
            self.assertEqual(edge_pairs, {("child", "lib")})

    def test_c_regex_comment_stripping_rust_raw_strings_and_hash_triples(self) -> None:
        rust_src = (
            'const A: &str = r#"// keep me "quoted" /* still string */"#;\n'
            'const B: &[u8] = br##"/* keep # raw */"##; // strip line comment\n'
            "/* block\ncomment */\n"
            "pub fn f<'a>(x: &'a str) -> char { '/' }\n"
        )
        stripped = strip_c_style_comments(rust_src, rust_lifetimes=True)
        self.assertIn('// keep me "quoted" /* still string */', stripped)
        self.assertIn("/* keep # raw */", stripped)
        self.assertNotIn("strip line comment", stripped)
        self.assertNotIn("block", stripped)
        self.assertIn("pub fn f<'a>(x: &'a str) -> char { '/' }", stripped)
        self.assertEqual(stripped.count("\n"), rust_src.count("\n"))

        # Plain strings after a non-word char (`= "..."`, `("...")`) must be seen as strings, so `//` / `/*`
        # inside them never start a comment and real comments between strings are still stripped.
        rust_plain = (
            'let url = "http://example.com"; if a { b(); }\n'
            'f("/* no */", b"//", c"//"); let q = \'"\'; // gone 1\n'
            'let s = "esc \\" // still"; x /* gone 2 */ y\n'
        )
        stripped = strip_c_style_comments(rust_plain, rust_lifetimes=True)
        self.assertIn('let url = "http://example.com"; if a { b(); }', stripped)
        self.assertIn('f("/* no */", b"//", c"//"); let q = \'"\';', stripped)
        self.assertIn('let s = "esc \\" // still"; x  y', stripped)
        self.assertNotIn("gone", stripped)

        hash_src = (
            'DOC = """\n# keep inside triple double\n"""\n'
            "S = '''# keep inside triple single''' # strip trailing\n"
            "# full line comment\n"
            "x = 1\n"
        )
        h_stripped = strip_hash_comments(hash_src)
        self.assertIn("# keep inside triple double", h_stripped)
        self.assertIn("# keep inside triple single", h_stripped)
        self.assertNotIn("strip trailing", h_stripped)
        self.assertNotIn("full line comment", h_stripped)
        self.assertEqual(h_stripped.count("\n"), hash_src.count("\n"))

    def test_ts_js_monorepo_workspace_and_nested_tsconfig_resolution(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "package.json").write_text(
                '{"name": "mono", "private": true, "workspaces": ["packages/*", "apps/*"]}\n',
                encoding="utf-8",
            )
            (root / "tsconfig.base.json").write_text(
                '{"compilerOptions": {"strict": true}}\n',
                encoding="utf-8",
            )
            # 1. Shared workspace package `@demo/core`
            (root / "packages" / "core" / "src").mkdir(parents=True)
            (root / "packages" / "core" / "package.json").write_text(
                '{"name": "@demo/core", "exports": {".": {"import": "./dist/index.js"}}}\n',
                encoding="utf-8",
            )
            (root / "packages" / "core" / "src" / "index.ts").write_text(
                "export const CORE_ID = 1;\n", encoding="utf-8"
            )
            (root / "packages" / "core" / "src" / "utils.ts").write_text(
                "export function fmt(x: number) { return String(x); }\n", encoding="utf-8"
            )

            # 2. Sub-app `apps/web` with its OWN nested `tsconfig.json` mapping `@/*` -> `./*`
            (root / "apps" / "web" / "lib").mkdir(parents=True)
            (root / "apps" / "web" / "app").mkdir(parents=True)
            (root / "apps" / "web" / "tsconfig.json").write_text(
                '{"extends": "../../tsconfig.base.json", "compilerOptions": {"paths": {"@/*": ["./*"]}}}\n',
                encoding="utf-8",
            )
            (root / "apps" / "web" / "lib" / "cn.ts").write_text(
                "export function cn(a: string) { return a; }\n", encoding="utf-8"
            )
            (root / "apps" / "web" / "app" / "page.tsx").write_text(
                'import { CORE_ID } from "@demo/core";\n'
                'import { fmt } from "@demo/core/utils";\n'
                'import { cn } from "@/lib/cn";\n'
                "export const view = cn(fmt(CORE_ID));\n",
                encoding="utf-8",
            )

            _, _, edges = scan_repository(root, level="file", languages=["ts"], use_cache=False)
            pairs = {(e.source, e.target): e.weight for e in edges}
            self.assertEqual(
                pairs,
                {
                    ("apps/web/app/page", "packages/core/src"): 1,
                    ("apps/web/app/page", "packages/core/src/utils"): 1,
                    ("apps/web/app/page", "apps/web/lib/cn"): 1,
                },
            )

    def test_incremental_extraction_cache_hit_invalidation_and_bypass(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "repo"
            cache_dir = Path(tmp) / "cache"
            root.mkdir()
            (root / "a.py").write_text("def fa(): return 1\n", encoding="utf-8")
            (root / "b.py").write_text("def fb(): return 2\n", encoding="utf-8")

            prev_env = os.environ.get("AXIOMATIC_CACHE_DIR")
            os.environ["AXIOMATIC_CACHE_DIR"] = str(cache_dir)
            try:
                _, _, e0 = scan_repository(root, level="file", use_cache=False)
                self.assertEqual(e0, [])
                self.assertFalse(cache_dir.exists())

                _, _, e1 = scan_repository(root, level="file", use_cache=True)
                self.assertEqual(e1, [])
                cache_files = list(cache_dir.glob("extract-native-v*.bin")) + list(cache_dir.glob("extract-v*.json"))
                self.assertEqual(len(cache_files), 1)
                _, _, e2 = scan_repository(root, level="file", use_cache=True)
                self.assertEqual(e2, [])

                (root / "a.py").write_text("import b\ndef fa(): return b.fb() + 10\n", encoding="utf-8")
                _, _, e3 = scan_repository(root, level="file", use_cache=True)
                self.assertEqual({(e.source, e.target) for e in e3}, {("a", "b")})
            finally:
                if prev_env is None:
                    os.environ.pop("AXIOMATIC_CACHE_DIR", None)
                else:
                    os.environ["AXIOMATIC_CACHE_DIR"] = prev_env


if __name__ == "__main__":
    unittest.main()
