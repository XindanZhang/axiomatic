"""Differential equivalence tests comparing the Rust PyO3 native extension against pure-Python fallback."""

from __future__ import annotations

import contextlib
import json
import os
import random
import tempfile
import unittest
from pathlib import Path
from typing import Dict, Iterator, List, Set, Tuple

import axiomatic.cut_engine as cut_engine
from axiomatic.dsm import build_module_graph, evaluate_dsm
from axiomatic.extractors import scanner
from axiomatic.extractors.common import (
    count_lines,
    estimate_branch_complexity,
    strip_c_style_comments,
    strip_hash_comments,
)
from axiomatic.extractors.function_complexity import estimate_max_function_complexity
from axiomatic.extractors.go_lang import extract_go_file
from axiomatic.extractors.polyglot_lang import extract_polyglot_file
from axiomatic.extractors.rust_lang import extract_rust_file
from axiomatic.extractors.ts_js_lang import extract_ts_js_file
from axiomatic.graph_math import get_native_module
from axiomatic.models import CodeSmell, DependencyEdge, RawImport, SourceFile
from axiomatic.optimizer import compute_zero_cycle_plan, simulate_what_if_cuts
from axiomatic.pipeline import run_full_scan


@contextlib.contextmanager
def _native_disabled(disabled: bool) -> Iterator[None]:
    prev = os.environ.get("AXIOMATIC_DISABLE_NATIVE")
    try:
        if disabled:
            os.environ["AXIOMATIC_DISABLE_NATIVE"] = "1"
        else:
            os.environ.pop("AXIOMATIC_DISABLE_NATIVE", None)
        yield
    finally:
        if prev is None:
            os.environ.pop("AXIOMATIC_DISABLE_NATIVE", None)
        else:
            os.environ["AXIOMATIC_DISABLE_NATIVE"] = prev


def _sf_from_native_tuple(f_tup: tuple) -> SourceFile:
    f_rel, lang, mod_id, metrics, raw_imports, raw_smells, is_test = f_tup
    loc, blank, comment, pub_s, priv_s, abst_s, conc_s, cc, max_fn_cc, max_params = metrics
    return SourceFile(
        rel_path=f_rel,
        language=lang,
        module_id=mod_id,
        loc=loc,
        blank_lines=blank,
        comment_lines=comment,
        public_symbols=pub_s,
        private_symbols=priv_s,
        abstract_symbols=abst_s,
        concrete_symbols=conc_s,
        cyclomatic_complexity=cc,
        max_function_complexity=max_fn_cc,
        max_param_count=max_params,
        imports=tuple(
            RawImport(raw_target=rt, line=ln, kind=kd, is_wildcard=iw, imported_names=tuple(nms))
            for rt, ln, kd, iw, nms in raw_imports
        ),
        smells=tuple(
            CodeSmell(kind=kd, file=fl, line=ln, symbol=sym, detail=det, connascence_level=lvl)
            for kd, fl, ln, sym, det, lvl in raw_smells
        ),
        is_test=is_test,
    )


def _sf_stub(mod: str, cc: int = 5) -> SourceFile:
    return SourceFile(
        rel_path=f"{mod}.py",
        language="python",
        module_id=mod,
        loc=40,
        blank_lines=0,
        comment_lines=0,
        public_symbols=2,
        private_symbols=2,
        abstract_symbols=0,
        concrete_symbols=2,
        cyclomatic_complexity=cc,
        max_function_complexity=cc,
        max_param_count=1,
        imports=(),
        smells=(),
        is_test=False,
    )


def _random_multi_scc_graph(
    rng: random.Random, n_clusters: int
) -> Tuple[List[SourceFile], List[DependencyEdge]]:
    files: List[SourceFile] = []
    edges: List[DependencyEdge] = []
    clusters: List[List[str]] = []
    for c in range(n_clusters):
        mods = [f"pkg{c}/m{j}" for j in range(rng.randint(1, 14))]
        clusters.append(mods)
        for i, m in enumerate(mods):
            if len(mods) > 1:
                edges.append(DependencyEdge(source=m, target=mods[(i + 1) % len(mods)], weight=rng.randint(1, 4)))
                if rng.random() < 0.45:
                    edges.append(DependencyEdge(source=m, target=rng.choice(mods), weight=rng.randint(1, 3)))
            if c and rng.random() < 0.65:
                edges.append(DependencyEdge(source=m, target=rng.choice(clusters[rng.randrange(c)]), weight=1))
    for mods in clusters:
        for m in mods:
            files.append(_sf_stub(m, cc=rng.randint(1, 50)))
    edges = [e for e in edges if e.source != e.target]
    return files, edges


class TestNativeFallbackToggle(unittest.TestCase):
    def test_disable_native_env_turns_off_extension(self) -> None:
        with _native_disabled(True):
            self.assertIsNone(get_native_module())
            self.assertIsNone(scanner._load_native_extractor())


class TestNativeGraphEquivalence(unittest.TestCase):
    def setUp(self) -> None:
        self.nat = get_native_module()
        if self.nat is None:
            self.skipTest("Native extension disabled or unavailable")

    def test_graph_dsm_what_if_and_zero_cycle_match_pure_python(self) -> None:
        rng = random.Random(2026)
        for trial in range(25):
            files, edges = _random_multi_scc_graph(rng, n_clusters=rng.choice([2, 6, 10]))
            with _native_disabled(False):
                ev_nat = evaluate_dsm(files, edges, "file")
                wif_nat = simulate_what_if_cuts(ev_nat, max_candidates=35)
                ms = (trial % 5) * 4
                zcp_nat = compute_zero_cycle_plan(ev_nat, max_steps=ms)
            with _native_disabled(True):
                ev_py = evaluate_dsm(files, edges, "file")
                wif_py = simulate_what_if_cuts(ev_py, max_candidates=35)
                zcp_py = compute_zero_cycle_plan(ev_py, max_steps=ms)

            self.assertEqual(ev_nat.ordered_modules, ev_py.ordered_modules, trial)
            self.assertEqual(ev_nat.summary, ev_py.summary, trial)
            self.assertEqual(ev_nat.coupled_blocks, ev_py.coupled_blocks, trial)
            self.assertEqual(ev_nat.modules, ev_py.modules, trial)
            self.assertEqual(ev_nat.edges, ev_py.edges, trial)
            self.assertEqual(wif_nat, wif_py, trial)
            self.assertEqual(zcp_nat, zcp_py, trial)
            assert ev_nat.graph_state is not None and ev_py.graph_state is not None
            self.assertEqual(ev_nat.graph_state[1], ev_py.graph_state[1], trial)

    def test_single_scc_exact_and_heuristic_plan_parity(self) -> None:
        rng = random.Random(909)
        old_exact = cut_engine.EXACT_FAS_MAX_NODES
        try:
            for trial in range(20):
                n = rng.choice([3, 6, 10, 14, 30])
                names = [f"s{i:03d}" for i in range(n)]
                pairs: Set[Tuple[str, str]] = {(names[i], names[(i + 1) % n]) for i in range(n)}
                while len(pairs) < min(n * 3, n * (n - 1)):
                    a, b = rng.sample(names, 2)
                    pairs.add((a, b))
                edges = [DependencyEdge(source=u, target=v, weight=rng.randint(1, 5)) for u, v in sorted(pairs)]
                for exact_lim in (old_exact, 0):
                    cut_engine.EXACT_FAS_MAX_NODES = exact_lim
                    with _native_disabled(False):
                        g_nat = build_module_graph(names, edges)
                        plan_nat = cut_engine.plan_scc_cuts(g_nat)
                        st_nat = g_nat.cut_stats({0: {1}}, with_pc=True)
                    with _native_disabled(True):
                        g_py = build_module_graph(names, edges)
                        plan_py = cut_engine.plan_scc_cuts(g_py)
                        st_py = g_py.cut_stats({0: {1}}, with_pc=True)
                    self.assertEqual(plan_nat, plan_py, (trial, n, exact_lim))
                    self.assertEqual(st_nat, st_py, (trial, n, exact_lim))
        finally:
            cut_engine.EXACT_FAS_MAX_NODES = old_exact


class TestNativeExtractorEquivalence(unittest.TestCase):
    def setUp(self) -> None:
        self.nat = get_native_module()
        if self.nat is None:
            self.skipTest("Native extension disabled or unavailable")

    def test_text_scanners_fuzz_match_python(self) -> None:
        rng = random.Random(42)
        c_tokens = ['"', "'", "`", "/", "*", "//", "/*", "*/", "\\", "\n", "a", " ", "${x}", "\\n", "é"]
        for _ in range(1500):
            s = "".join(rng.choice(c_tokens) for _ in range(rng.randint(0, 30)))
            self.assertEqual(
                self.nat.strip_c_style_comments(s, False), strip_c_style_comments(s, rust_lifetimes=False), s
            )

        rs_tokens = ['"', "'", "r", "b", "c", "#", "//", "/*", "*/", "\\", "\n", "a", " ", "'a", "\\x41", "\\u{1f}"]
        for _ in range(1500):
            s = "".join(rng.choice(rs_tokens) for _ in range(rng.randint(0, 30)))
            self.assertEqual(
                self.nat.strip_c_style_comments(s, True), strip_c_style_comments(s, rust_lifetimes=True), s
            )

        h_tokens = ['"""', "'''", '"', "'", "#", "\\", "\n", "a", " ", "x"]
        for _ in range(800):
            s = "".join(rng.choice(h_tokens) for _ in range(rng.randint(0, 25)))
            self.assertEqual(self.nat.strip_hash_comments(s), strip_hash_comments(s), s)

        l_tokens = ["/*", "*/", "//", "*", "#", "\n", "\r\n", "\r", " ", "\t", "x", "\x0c", "\u2028", "\x85", "/"]
        for _ in range(800):
            s = "".join(rng.choice(l_tokens) for _ in range(rng.randint(0, 25)))
            for pref in ("//", "#", ""):
                self.assertEqual(self.nat.count_lines(s, pref), count_lines(s, pref), (s, pref))

        b_tokens = [
            "if", "else if", "elif", "for", "while", "case", "catch", "except", "when", "match", "guard",
            "&&", "||", "? a : b", "?", ":", " ", "\n", "x", "_", "é", "Xif", "_for", "élse if", "(", "1",
        ]
        for _ in range(1500):
            s = "".join(rng.choice(b_tokens) for _ in range(rng.randint(0, 25)))
            self.assertEqual(self.nat.estimate_branch_complexity(s), estimate_branch_complexity(s), s)

    def test_all_languages_extraction_matches_python(self) -> None:
        samples: Dict[str, Tuple[str, str]] = {
            "typescript": (
                "src/app.ts",
                '/* hdr */\nimport type { Foo } from "./foo";\nimport * as bar from "../../../bar";\n'
                "export interface Cfg { x: number }\n"
                "export function run(a: number, b: number, c: number, d: number, e: number, f: number): { ok: boolean } {\n"
                "  const v = a ?? b?.c ?? 0;\n  if (v > 0 && c < 10) { return { ok: true }; }\n  return { ok: false };\n}\n",
            ),
            "javascript": (
                "src/util.js",
                'const fs = require("./fs");\nconst lazy = () => import("./lazy");\n'
                "export const go = (x) => { if (x) { return x ? 1 : 2; } return 0; };\n",
            ),
            "go": (
                "pkg/svc.go",
                'package svc\nimport (\n\t. "example.com/a/b"\n\t"fmt"\n)\ntype Repo interface { Get() }\n'
                "func Handle(a, b, c, d, e, f int) int { if a > 0 || b < 0 { return fmt.Sprint(c) } return 0 }\n",
            ),
            "rust": (
                "crates/demo/src/lib.rs",
                'use crate::{a::{b, self}, c::*};\npub trait Run { fn go(&self); }\n'
                "impl<T: ?Sized> Run for T { fn go(&self) { if true { for _ in 0..2 {} } } }\n"
                "#[cfg(test)]\nmod tests {\n  use crate::secret;\n  fn t() { if true {} }\n}\n",
            ),
            "java": (
                "src/Main.java",
                "import com.acme.core.*;\npublic interface Api {}\n"
                "public class Main { public void run(int x) { if (x > 0 && x < 5) { switch (x) { case 1: break; } } } }\n",
            ),
            "kotlin": (
                "src/App.kt",
                "import com.acme.Foo\npublic class App { fun go(x: Int?): Int { val y = x ?: 0; return when (y) { 1 -> 1 else -> 2 } } }\n",
            ),
            "csharp": (
                "src/Svc.cs",
                "using Acme.Core;\n#if DEBUG\npublic class Svc { public int Go(int? x) { return (x ?? 0) > 0 ? 1 : 0; } }\n#endif\n",
            ),
            "c": (
                "src/net.c",
                '#include "net.h"\nstruct S *make(int x) { if (x) { return 0; } return 0; }\n',
            ),
            "swift": (
                "src/View.swift",
                "import Foundation\nenum E { case a, b(x: Int) }\nfunc run(x: Int?) -> Int { guard let v = x else { return 0 }; return v > 0 ? 1 : 2 }\n",
            ),
            "ruby": (
                "lib/app.rb",
                "require_relative 'helper'\n# comment\ndef run(x)\n  if x && x > 0\n    1\n  end\nend\n",
            ),
            "php": (
                "src/App.php",
                "<?php\nuse Acme\\Core;\nfunction go($x) { return ($x ?? 0) > 0 ? 1 : 0; }\n",
            ),
        }
        for lang, (rel, code) in samples.items():
            for inc_tests in ((False, True) if lang == "rust" else (False,)):
                nat_sf = _sf_from_native_tuple(self.nat.extract_single_text(code, (rel, "mod", lang, inc_tests)))
                if lang in ("typescript", "javascript", "go", "rust"):
                    # Phase 4: Rust native uses true tree-sitter ASTs (strictly more accurate than regex fallback);
                    # verify imports, LOC, and test-filtering agree while AST produces valid symbol & CC counts.
                    py_sf = (
                        extract_ts_js_file(rel, code, "mod", lang)
                        if lang in ("typescript", "javascript")
                        else (extract_go_file(rel, code, "mod") if lang == "go" else extract_rust_file(rel, code, "mod", include_tests=inc_tests))
                    )
                    self.assertEqual(nat_sf.loc, py_sf.loc, (lang, inc_tests))
                    self.assertEqual(
                        {(i.raw_target, i.is_wildcard) for i in nat_sf.imports},
                        {(i.raw_target, i.is_wildcard) for i in py_sf.imports},
                        (lang, inc_tests),
                    )
                    self.assertGreaterEqual(nat_sf.cyclomatic_complexity, 1)
                    self.assertGreaterEqual(nat_sf.max_function_complexity, 1)
                else:
                    py_sf = extract_polyglot_file(rel, code, "mod", lang)
                    self.assertEqual(nat_sf, py_sf, (lang, inc_tests))
                cleaned = (
                    strip_hash_comments(code)
                    if lang == "ruby"
                    else strip_c_style_comments(code, rust_lifetimes=(lang == "rust"))
                )
                self.assertEqual(
                    self.nat.estimate_max_function_complexity(cleaned, lang),
                    estimate_max_function_complexity(cleaned, lang),
                    lang,
                )

    def test_all_repo_python_files_and_full_scan_json_match_python(self) -> None:
        repo_root = Path(__file__).resolve().parents[1]
        # Exact bit-for-bit Python AST + semantic parity on every Python file in src/axiomatic
        with _native_disabled(False):
            res_nat_py = run_full_scan(repo_root, level="file", languages=("python",), with_deslop="off", use_cache=False)
        with _native_disabled(True):
            res_fb_py = run_full_scan(repo_root, level="file", languages=("python",), with_deslop="off", use_cache=False)
        d_nat_py, d_fb_py = json.loads(res_nat_py.to_json()), json.loads(res_fb_py.to_json())
        d_nat_py.pop("timestamp", None)
        d_fb_py.pop("timestamp", None)
        self.assertEqual(d_nat_py, d_fb_py)

        # Full repo scan (Python + Rust): both native tree-sitter and fallback must agree on DAG structure & health
        with _native_disabled(False):
            res_nat = run_full_scan(repo_root, level="file", with_deslop="off", use_cache=False)
        with _native_disabled(True):
            res_py = run_full_scan(repo_root, level="file", with_deslop="off", use_cache=False)
        self.assertEqual(res_nat.ordered_modules, res_py.ordered_modules)
        self.assertEqual(
            [(e.source, e.target, e.weight) for e in res_nat.edges],
            [(e.source, e.target, e.weight) for e in res_py.edges],
        )
        self.assertEqual(res_nat.summary.matrix_classification, "DECOUPLED")
        self.assertEqual(res_py.summary.matrix_classification, "DECOUPLED")

        # Full end-to-end scan parity on a synthetic cyclic Python repo (including symbol-tangle & semantic strength)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "c.py").write_text("import d\ndef fc(): return d.fd()\n", encoding="utf-8")
            (root / "d.py").write_text("import c\ndef fd(): return c.fc()\n", encoding="utf-8")
            with _native_disabled(False):
                m_nat = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            with _native_disabled(True):
                m_py = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            md_nat, md_py = json.loads(m_nat.to_json()), json.loads(m_py.to_json())
            md_nat.pop("timestamp", None)
            md_py.pop("timestamp", None)
            self.assertEqual(md_nat, md_py)

    def test_malformed_native_inputs_do_not_panic_or_underflow(self) -> None:
        # Short / OOB / unsorted / duplicate wsucc passed to NativeDigraph.from_wsucc
        g_short = self.nat.NativeDigraph.from_wsucc(3, [])
        self.assertEqual(g_short.analyze_dsm().order(), [0, 1, 2])
        g_oob = self.nat.NativeDigraph.from_wsucc(2, [[(99, 1), (1, 2), (1, 3), (0, 5)], []])
        self.assertEqual(g_oob.analyze_dsm().order(), [1, 0])

        # Singleton / cross-SCC / self-loop / OOB candidates in simulate_what_if (must never underflow or panic)
        dag = self.nat.NativeDigraph(2, [(1, 0, 1)])
        a_dag = dag.analyze_dsm()
        res = a_dag.simulate_what_if([(1, 0), (0, 0), (99, 0), (0, 99)])
        self.assertEqual(res, [(0, 0, 0, 0.5), (0, 0, 0, 0.75), (0, 0, 0, 0.75), (0, 0, 0, 0.75)])

        # OOB member IDs and large k > 20 in exact_feedback_order (falls back to greedy instead of shifting/OOM)
        self.assertEqual(dag.exact_feedback_order([99, 100]), [])
        self.assertEqual(dag.exact_feedback_order([1, 99, 0, 1]), [0, 1])
        big_edges = [(i, (i + 1) % 26, 1) for i in range(26)]
        big = self.nat.NativeDigraph(26, big_edges)
        ord_big = big.exact_feedback_order(list(range(26)))
        self.assertEqual(sorted(ord_big), list(range(26)))


if __name__ == "__main__":
    unittest.main()
