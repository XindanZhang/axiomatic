"""Equivalence tests for the extraction-stage performance rewrites (results must not change)."""

from __future__ import annotations

import ast
import fnmatch
import json
import random
import re
import tempfile
import unittest
from dataclasses import asdict
from pathlib import Path
from typing import List

from axiomatic.extractors import scanner
from axiomatic.extractors.cache import _source_file_to_dict
from axiomatic.extractors.common import (
    BRANCH_TOKEN_RE,
    compile_path_matcher,
    count_lines,
    line_locator,
    strip_c_style_comments,
)
from axiomatic.extractors.python_lang import extract_python_file
from axiomatic.extractors.rust_lang import build_rust_file_mod_keys, extract_rust_file, resolve_rust_import
from axiomatic.extractors.ts_js_lang import (
    _count_top_level_params,
    _extract_balanced_parens,
    _try_resolve_candidate,
    make_candidate_resolver,
)
from axiomatic.models import RawImport

# The pre-optimisation patterns, kept here as the behavioural reference.
_ORIGINAL_BRANCH_RE = re.compile(
    r"\b(if|else\s+if|elif|for|while|case|catch|except|when|match|guard)\b|&&|\|\||\?\s*[^:?]+\s*:"
)
_ORIGINAL_C_STYLE_RE = re.compile(
    r"""(?P<str>"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'|`(?:\\[\s\S]|[^`\\])*`)|(?P<line>//[^\n]*)|(?P<block>/\*[\s\S]*?\*/)"""
)



def line_number_at(text: str, offset: int) -> int:
    """Reference: original O(offset) line lookup."""
    return text.count("\n", 0, offset) + 1


def matches_any_pattern(rel_posix: str, patterns: List[str]) -> bool:
    """Reference: original per-path fnmatch loop."""
    parts = rel_posix.split("/")
    prefixes = ["/".join(parts[:i]) for i in range(1, len(parts) + 1)]
    for pat in patterns:
        anchored = pat.startswith("/")
        clean = pat.lstrip("/")
        if "/" in clean:
            if any(fnmatch.fnmatch(pref, clean) for pref in prefixes):
                return True
            if not anchored:
                for start in range(1, len(parts)):
                    sub_parts = parts[start:]
                    for end in range(1, len(sub_parts) + 1):
                        if fnmatch.fnmatch("/".join(sub_parts[:end]), clean):
                            return True
        elif anchored:
            if fnmatch.fnmatch(parts[0], clean):
                return True
        elif any(fnmatch.fnmatch(p, clean) for p in parts):
            return True
    return False

def _original_strip(code: str) -> str:
    def keep(m: "re.Match[str]") -> str:
        if m.group("str") is not None:
            return m.group(0)
        nl = m.group(0).count("\n")
        return "\n" * nl

    return _ORIGINAL_C_STYLE_RE.sub(keep, code)


def _original_count_lines(raw_text: str, comment_prefix: str = "//") -> tuple:
    loc = blank = comment = 0
    in_block = False
    for line in raw_text.splitlines():
        s = line.strip()
        if not s:
            blank += 1
            continue
        if in_block:
            comment += 1
            if "*/" in s:
                in_block = False
            continue
        if comment_prefix == "//" and s.startswith("/*"):
            comment += 1
            if "*/" not in s:
                in_block = True
            continue
        if s.startswith(comment_prefix) or (comment_prefix == "//" and s.startswith("*")):
            comment += 1
            continue
        loc += 1
    return loc, blank, comment


def _random_text(rnd: random.Random, alphabet: List[str], max_tokens: int) -> str:
    return "".join(rnd.choice(alphabet) for _ in range(rnd.randint(0, max_tokens)))


class TestTextHelpers(unittest.TestCase):
    def test_line_locator_matches_line_number_at(self) -> None:
        rnd = random.Random(1)
        for _ in range(300):
            text = _random_text(rnd, ["a", "\n", "bc", "\n\n", " "], 40)
            locate = line_locator(text)
            for offset in range(len(text) + 1):
                self.assertEqual(locate(offset), line_number_at(text, offset))

    def test_branch_regex_rewrite_keeps_every_match_span(self) -> None:
        rnd = random.Random(2)
        tokens = ["if", "else if", "elif", "for", "while", "case", "catch", "except", "when", "match", "guard",
                  "&&", "||", "? a : b", "?", ":", " ", "\n", "x", "_", "é", "Xif", "_for", "élse if", "(", "1"]
        for _ in range(3000):
            text = _random_text(rnd, tokens, 30)
            self.assertEqual(
                [m.span() for m in BRANCH_TOKEN_RE.finditer(text)],
                [m.span() for m in _ORIGINAL_BRANCH_RE.finditer(text)],
                text,
            )

    def test_c_style_strip_rewrite_matches_grouped_regex(self) -> None:
        rnd = random.Random(3)
        tokens = ['"', "'", "`", "/", "*", "//", "/*", "*/", "\\", "\n", "a", " ", "${x}", "\\n", "é"]
        for _ in range(5000):
            text = _random_text(rnd, tokens, 30)
            self.assertEqual(strip_c_style_comments(text), _original_strip(text), text)

    def test_count_lines_fast_path_matches_reference(self) -> None:
        rnd = random.Random(4)
        tokens = ["/*", "*/", "//", "*", "#", "\n", "\r\n", "\r", " ", "\t", "x", "\x0c", " ", "\x85", "/"]
        for _ in range(5000):
            text = _random_text(rnd, tokens, 30)
            for prefix in ("//", "#", ""):
                self.assertEqual(count_lines(text, prefix), _original_count_lines(text, prefix), (text, prefix))


class TestPathMatcher(unittest.TestCase):
    PATTERNS = ["*.py", "a", "/a", "src/*", "/src/lib", "b/x.py", "*/x.py", "a/*/c", "*.log", "/b", "build",
                "[ab]", "?", "s*c/l*", "**/x.py", "a.b.*", "/*.ts", "lib/x.py", "x", "", "a/b", "[!a]*", "dist/*.py"]
    SEGMENTS = ["a", "b", "src", "lib", "x.py", "y.ts", "build", "out.log", "a.b.c", "[x]", "dist", "c"]

    def test_compiled_matcher_equals_fnmatch_loop(self) -> None:
        rnd = random.Random(5)
        for _ in range(3000):
            patterns = rnd.sample(self.PATTERNS, rnd.randint(0, 6))
            matcher = compile_path_matcher(patterns)
            for _ in range(5):
                parts = [rnd.choice(self.SEGMENTS) for _ in range(rnd.randint(1, 5))]
                rel = "/".join(parts)
                expected = matches_any_pattern(rel, patterns)
                self.assertEqual(matcher(rel, False), expected, (rel, patterns))
                parents_clear = not any(matches_any_pattern("/".join(parts[:k]), patterns) for k in range(1, len(parts)))
                if parents_clear:
                    self.assertEqual(matcher(rel, True), expected, (rel, patterns))

    def test_walk_prunes_gitignored_dirs_and_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / ".gitignore").write_text("generated/\n/top_only.py\n*.gen.ts\nlegacy/old\n", encoding="utf-8")
            for rel in ("a.py", "top_only.py", "pkg/top_only.py", "pkg/generated/x.py", "pkg/y.gen.ts", "pkg/y.ts",
                        "legacy/old/z.py", "legacy/new/z.py", "deep/legacy/old/q.py"):
                (root / rel).parent.mkdir(parents=True, exist_ok=True)
                (root / rel).write_text("x = 1\n", encoding="utf-8")
            walk = scanner._walk_repository(root, exclude_patterns=["deep"])
            self.assertEqual(
                [rel for rel, _ in walk.source_files],
                ["a.py", "legacy/new/z.py", "pkg/top_only.py", "pkg/y.ts"],
            )


class TestExtractionStage(unittest.TestCase):
    def test_read_source_equals_read_text(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "f.ts"
            rnd = random.Random(6)
            pieces = [b"a", b"\r", b"\n", b"\r\n", b"\xc3\xa9", b"\xff", b"\xe2\x82", b"\xef\xbb\xbf", b"x" * 40]
            for n in (0, 1, 50, 9000):
                path.write_bytes(b"".join(rnd.choice(pieces) for _ in range(n)))
                st = path.stat()
                expected = (path.read_text(encoding="utf-8", errors="ignore"), st.st_mtime_ns, st.st_size)
                self.assertEqual(scanner._read_source(str(path)), expected)
            self.assertIsNone(scanner._read_source(str(Path(tmp) / "missing.ts")))

    def test_plan_batches_covers_every_task_and_isolates_huge_files(self) -> None:
        tasks = [(f"f{i}.ts", "typescript", "m") for i in range(50)]
        sizes = [10] * 50
        sizes[7] = 100_000
        batches = scanner._plan_batches(tasks, sizes, workers=4)
        flat = [t for b in batches for t in b]
        self.assertEqual(sorted(flat), sorted(tasks))
        self.assertEqual(batches[0], [tasks[7]])
        unsized = scanner._plan_batches(tasks, None, workers=2)
        self.assertEqual([t for b in unsized for t in b], tasks)

    def test_parallel_and_serial_extraction_agree(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for i in range(12):
                (root / f"m{i}.py").write_text(f"import os\ndef f{i}(a):\n    return a if a else {i}\n", encoding="utf-8")
                (root / f"t{i}.ts").write_text(f"import {{ x }} from './t{(i + 1) % 12}';\nexport const v{i} = 1;\n",
                                               encoding="utf-8")
            tasks = [(p.name, "python" if p.suffix == ".py" else "typescript", "m") for p in sorted(root.iterdir())]
            serial = scanner._extract_batch_worker((str(root), False, tasks))
            saved = scanner._PARALLEL_MIN_WORK
            scanner._PARALLEL_MIN_WORK = 0
            try:
                parallel = scanner._run_extraction(str(root), False, tasks, None)
            finally:
                scanner._PARALLEL_MIN_WORK = saved
            self.assertEqual(sorted(parallel, key=lambda r: r[0]), sorted(serial, key=lambda r: r[0]))

    def test_cache_dict_matches_asdict_shape(self) -> None:
        sf = extract_python_file("pkg/mod.py", "from . import _x, y\nfrom z import *\nimport os\n", "pkg")
        expected = asdict(sf)
        del expected["module_id"]
        self.assertEqual(json.dumps(_source_file_to_dict(sf)), json.dumps(expected))


def _reference_python_complexity(text: str) -> tuple:
    """The former two-pass algorithm: ast.walk total + per-def re-walk skipping nested scopes."""

    def inc(node: ast.AST) -> int:
        if isinstance(node, (ast.If, ast.For, ast.AsyncFor, ast.While, ast.ExceptHandler, ast.With,
                             ast.AsyncWith, ast.IfExp, ast.comprehension)):
            return 1
        if isinstance(node, ast.BoolOp):
            return len(node.values) - 1
        return 0

    def own(fn: ast.AST) -> int:
        cc = 1
        stack = list(ast.iter_child_nodes(fn))
        while stack:
            cur = stack.pop()
            if isinstance(cur, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                continue
            cc += inc(cur)
            stack.extend(ast.iter_child_nodes(cur))
        return cc

    tree = ast.parse(text)
    total = 1 + sum(inc(n) for n in ast.walk(tree))
    fn_ccs = [own(n) for n in ast.walk(tree) if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef))]
    return total, max(fn_ccs, default=1)


class TestPythonSinglePass(unittest.TestCase):
    def test_scope_attribution_matches_two_pass_reference(self) -> None:
        source = '''
import os
from a import b
x = [i for i in range(3) if i]

def outer(a, b=1 if os else 2):
    if a and b or a:
        pass
    def inner(c):
        for _ in c:
            while c:
                break
        return lambda d: d if d else (1 if c else 2)
    class Local:
        y = 1 if a else 0
        def method(self):
            try:
                pass
            except ValueError:
                pass
            with open("f") as fh, open("g"):
                return [z for z in fh if z for w in z]
    return inner

class Top:
    if os:
        q = 1
    async def run(self):
        async for item in self:
            if item:
                yield item
'''
        sf = extract_python_file("m.py", source, "m")
        self.assertEqual((sf.cyclomatic_complexity, sf.max_function_complexity), _reference_python_complexity(source))
        self.assertEqual([i.raw_target for i in sf.imports], ["os", "a"])

    def test_nul_byte_source_does_not_crash(self) -> None:
        sf = extract_python_file("m.py", "x = 1\x00\n", "m")
        self.assertEqual(sf.cyclomatic_complexity, 1)


class TestResolutionIndexes(unittest.TestCase):
    def test_rust_reverse_index_matches_linear_scan(self) -> None:
        mod_index = {"crate": "src/lib.rs", "crate::a": "src/a.rs", "crate::b": "src/b/mod.rs", "crate::alias": "src/a.rs"}
        file_to_crate = {rel: "crate" for rel in mod_index.values()}
        keys = build_rust_file_mod_keys(mod_index)
        self.assertEqual(keys["src/a.rs"], "crate::a")
        for rel in set(mod_index.values()):  # reference: first key in index order (original linear scan)
            self.assertEqual(keys[rel], next(k for k, r in mod_index.items() if r == rel))
        cases = {
            ("src/a.rs", "crate::b::X"): ["src/b/mod.rs"],
            ("src/lib.rs", "super::b::Y"): ["src/b/mod.rs"],
            ("src/b/mod.rs", "self::x"): ["src/lib.rs"],  # own module skipped -> nearest other prefix
            ("src/lib.rs", "b::Z"): [],
        }
        for (src, target), expected in cases.items():
            imp = RawImport(raw_target=target, line=1, kind="use")
            self.assertEqual(resolve_rust_import(src, imp, mod_index, file_to_crate, keys), expected, (src, target))

    def test_rust_empty_use_tree_does_not_crash(self) -> None:
        sf = extract_rust_file("a.rs", "use ,;\nuse crate::x;\n", "m")
        self.assertEqual([i.raw_target for i in sf.imports], ["crate::x"])

    def test_ts_candidate_fast_path_and_memo_match_normpath(self) -> None:
        files = {"index.ts", "a/index.ts", "a/x.ts", "a/b/y.tsx", "src/c.mts", ".hid/x.ts", "a/x.js", "z.ts"}
        resolve = make_candidate_resolver(files)
        rnd = random.Random(7)
        segs = ["a", "b", ".", "..", "", "index", "x.js", "x", "y.ts", ".hid", "src", "c.mjs", "z"]
        for _ in range(3000):
            base = "/".join(rnd.choice(segs) for _ in range(rnd.randint(0, 4)))
            if rnd.random() < 0.1:
                base = "/" + base
            expected = _try_resolve_candidate(base, files)
            self.assertEqual(resolve(base), expected, base)
            self.assertEqual(resolve(base), expected, base)

    def test_ts_param_helpers(self) -> None:
        self.assertEqual(_count_top_level_params("a, b: Map<string, number>, c = f(1, 2), { d, e }"), 4)
        self.assertEqual(_count_top_level_params("a)), b"), 2)
        text = "f(a, ')', \"\\\")\", `(`, (b)) + 1"
        self.assertEqual(_extract_balanced_parens(text, 1), "a, ')', \"\\\")\", `(`, (b)")
        self.assertIsNone(_extract_balanced_parens("f(" + "x" * 2000 + ")", 1))


if __name__ == "__main__":
    unittest.main()
