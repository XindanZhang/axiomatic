"""Tests for per-function cyclomatic complexity estimation in non-Python extractors."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from axiomatic.extractors import scan_repository
from axiomatic.extractors.common import estimate_branch_complexity, strip_c_style_comments, strip_hash_comments
from axiomatic.extractors.function_complexity import estimate_max_function_complexity
from axiomatic.extractors.go_lang import extract_go_file
from axiomatic.extractors.polyglot_lang import extract_polyglot_file
from axiomatic.extractors.rust_lang import extract_rust_file
from axiomatic.extractors.ts_js_lang import extract_ts_js_file


def _max_cc(code: str, language: str) -> int:
    if language == "ruby":
        cleaned = strip_hash_comments(code)
    else:
        cleaned = strip_c_style_comments(code, rust_lifetimes=(language == "rust"))
    return estimate_max_function_complexity(cleaned, language)


def _tiny_js_functions(n: int) -> str:
    return "".join(f"function f{i}(x) {{\n  if (x) {{ return {i}; }}\n  return 0;\n}}\n" for i in range(n))


class TestJavaScriptFunctionComplexity(unittest.TestCase):
    def test_forty_tiny_functions_repro(self) -> None:
        code = _tiny_js_functions(40)
        self.assertEqual(_max_cc(code, "javascript"), 2)
        sf = extract_ts_js_file("src/many.js", code, "many", "javascript")
        self.assertEqual(sf.max_function_complexity, 2)
        # File-level complexity is unchanged by the per-function estimator.
        self.assertEqual(sf.cyclomatic_complexity, 41)
        self.assertEqual(sf.cyclomatic_complexity, estimate_branch_complexity(strip_c_style_comments(code)))

    def test_one_complex_function_among_simple_ones(self) -> None:
        complex_fn = "function big(a, b) {\n" + "".join(f"  if (a > {i}) {{ b++; }}\n" for i in range(12)) + "}\n"
        code = _tiny_js_functions(5) + complex_fn + _tiny_js_functions(5).replace("function f", "function g")
        self.assertEqual(_max_cc(code, "javascript"), 13)

    def test_arrow_functions_class_methods_and_nested_functions(self) -> None:
        code = """
class Service extends Base {
  constructor(x) { if (x) { this.x = x; } }
  handle(a, b) {
    if (a) {}
    if (b) {}
    for (const k of a) {}
    while (a && b) {}
  }
  get value() { return this.x ? 1 : 2; }
}
const g = async (x) => { if (x) { return 1; } else if (x > 2) { return 2; } };
function outer(a) {
  if (a) {}
  function inner(b) { if (b) {} if (b) {} if (b) {} if (b) {} if (b) {} if (b) {} }
  [1, 2].map((v) => { if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} });
}
"""
        # handle: 4 ifs/for/while + && = 5 -> 6; inner/arrow callbacks are separate frames (7 and 8).
        self.assertEqual(_max_cc(code, "javascript"), 8)
        # Removing the nested callback, inner (6 ifs -> 7) is max; outer itself stays at 2.
        no_cb = code.replace("[1, 2].map((v) => { if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} if (v) {} });", "")
        self.assertEqual(_max_cc(no_cb, "javascript"), 7)

    def test_nested_function_branches_not_counted_in_outer(self) -> None:
        code = """
function outer(a) {
  if (a) {}
  const cb = function (b) { if (b) {} if (b) {} };
  return cb;
}
"""
        # outer: 1 branch -> 2; cb: 2 branches -> 3. If nested were folded in, outer would be 4.
        self.assertEqual(_max_cc(code, "javascript"), 3)

    def test_control_blocks_are_not_functions(self) -> None:
        code = """
function run(a, items) {
  if (a) { a = 1; } else if (a > 1) { a = 2; } else { a = 3; }
  for (let i = 0; i < items.length; i++) { if (items[i]) { a++; } }
  switch (a) { case 1: { break; } case 2: break; default: {} }
  try { a(); } catch (e) { if (e) { throw e; } } finally { }
  while (a) { do { a--; } while (a > 5); }
  return { key: a, nested: { deep: true } };
}
"""
        # if, else if, for, if, case, case, catch, if, while, while = 10 branches -> 11
        self.assertEqual(_max_cc(code, "javascript"), 11)

    def test_braces_and_keywords_inside_strings_and_templates_ignored(self) -> None:
        code = """
function a(x) {
  const s = "} if (x) { function q() {";
  const t = 'if { while';
  const u = `} if ${x} { for`;
  if (x) { return s + t + u; }
}
function b(y) { if (y) {} if (y) {} }
"""
        self.assertEqual(_max_cc(code, "javascript"), 3)

    def test_semicolon_free_code_and_object_methods(self) -> None:
        code = """
const x = compute(1)
if (x) { console.log(x) }
const api = {
  name: 'svc',
  fetch(id) { if (id) { return 1 } if (!id) { return 2 } },
  other: function () { return 0 },
}
"""
        # Top-level: 1 branch -> 2; fetch: 2 branches -> 3.
        self.assertEqual(_max_cc(code, "javascript"), 3)

    def test_top_level_script_without_functions(self) -> None:
        code = "const a = 1;\nif (a) { console.log(a); }\nfor (const k of [1]) { if (k) {} }\n"
        self.assertEqual(_max_cc(code, "javascript"), 4)
        self.assertEqual(_max_cc("", "javascript"), 1)
        self.assertEqual(_max_cc("const a = 1;\n", "javascript"), 1)


class TestTypeScriptFunctionComplexity(unittest.TestCase):
    def test_method_with_return_type_annotations(self) -> None:
        code = """
export class Repo implements IRepo {
  private cache: Map<string, User> = new Map();
  async find(id: string, opts?: Options): Promise<User | undefined> {
    if (!id) { return undefined; }
    if (opts && opts.fresh) { return this.load(id); }
    return this.cache.get(id);
  }
  shape(x: number): { a: number; b: string } {
    if (x) { return { a: 1, b: 'x' }; }
    if (x > 1) {}
    if (x > 2) {}
    if (x > 3) {}
    return { a: 0, b: '' };
  }
  other(x: number): { z: number } {
    if (x) { return { z: 1 }; }
    return { z: 0 };
  }
}
export function generic<T extends { id: string }>(items: T[]): Array<{ id: string }> {
  if (items.length) {}
  return items;
}
"""
        # shape: 4 ifs -> 5. If the inline `{ a: number; b: string }` return type stole the function
        # frame, both bodies would fall into the class-level frame (4 + 1 ifs -> 6).
        self.assertEqual(_max_cc(code, "typescript"), 5)

    def test_interface_and_enum_blocks(self) -> None:
        code = """
interface Opts { a?: string; b: number }
enum Color { Red, Green }
export const handler = (e: Event): void => { if (e) {} if (e.target) {} };
"""
        self.assertEqual(_max_cc(code, "typescript"), 3)


class TestGoFunctionComplexity(unittest.TestCase):
    def test_receiver_and_multiple_returns(self) -> None:
        code = """package svc

type Server struct { name string }

func (s *Server) Handle(a int, b string) (int, error) {
\tif a > 0 {
\t\treturn 1, nil
\t}
\tfor i := 0; i < a; i++ {
\t\tif i%2 == 0 && b != "}" {
\t\t\tcontinue
\t\t}
\t}
\tswitch b {
\tcase "x":
\t\treturn 2, nil
\t}
\treturn 0, nil
}

func helper(x int) int {
\tif x > 0 { return 1 }
\treturn 0
}

func spawn() {
\tgo func() {
\t\tif true {}
\t\tif false {}
\t\tif true {}
\t\tif false {}
\t\tif true {}
\t}()
}
"""
        # Handle: if, for, if, &&, case = 5 -> 6. goroutine closure: 5 ifs -> 6.
        self.assertEqual(_max_cc(code, "go"), 6)
        sf = extract_go_file("svc/svc.go", code, "svc")
        self.assertEqual(sf.max_function_complexity, 6)
        self.assertEqual(sf.cyclomatic_complexity, estimate_branch_complexity(strip_c_style_comments(code)))

    def test_go_many_small_funcs(self) -> None:
        code = "package p\n" + "".join(f"func F{i}(x int) int {{\n\tif x > {i} {{ return 1 }}\n\treturn 0\n}}\n" for i in range(30))
        self.assertEqual(_max_cc(code, "go"), 2)


class TestRustFunctionComplexity(unittest.TestCase):
    def test_fn_result_where_closures_lifetimes_match(self) -> None:
        code = r"""
use std::fmt::Debug;

pub struct Parser<'a> { input: &'a str }

impl<'a> Parser<'a> {
    pub fn parse<T>(&self, x: T) -> Result<Vec<&'a str>, String>
    where
        T: Debug + Clone,
    {
        let brace = '{';
        let raw = r#"} if { fn x() {"#;
        match self.input.len() {
            0 => { return Err("empty".to_string()); }
            1 => { if brace == '{' { return Ok(vec![]); } }
            _ => {}
        }
        let v: Vec<&'a str> = self.input.split(',').map(|s| {
            if s.is_empty() { "" } else { s }
        }).collect();
        if v.is_empty() || raw.is_empty() { return Ok(v); }
        Ok(v)
    }

    fn tiny(&self) -> bool { self.input.is_empty() }
}

fn closure_heavy() {
    let f = |x: i32| -> i32 {
        if x > 0 { 1 } else if x < 0 { -1 } else { 0 }
    };
    let _ = f(1);
}
"""
        # parse: match, if, if, || = 4 -> 5 (closure's `if` belongs to the closure frame).
        self.assertEqual(_max_cc(code, "rust"), 5)
        sf = extract_rust_file("src/parser.rs", code, "parser")
        self.assertEqual(sf.max_function_complexity, 5)

    def test_rust_match_arms_are_not_functions(self) -> None:
        code = """
fn route(x: Option<i32>) -> i32 {
    match x {
        Some(v) if v > 10 => { if v > 100 { 3 } else { 2 } }
        Some(v) => { if v > 0 { 1 } else { 0 } }
        None => { -1 }
    }
}
"""
        # match, if(guard), if, if = 4 -> 5 (arms with `=> {` and `Some(v)` stay in `route`).
        self.assertEqual(_max_cc(code, "rust"), 5)


class TestPolyglotFunctionComplexity(unittest.TestCase):
    def test_java_methods_and_for_headers(self) -> None:
        code = """
package com.example;

public class Worker implements Runnable {
    private static final String S = "{ if";
    @Override
    public void run() {
        for (;;) {
            if (done) { break; }
        }
    }
    public int score(Object object, Record record) throws IOException, SQLException {
        int s = 0;
        for (int i = 0; i < 10; i++) { if (i > 3 && i < 8) { s++; } }
        switch (s) { case 1 -> { s++; } default -> { s--; } }
        items.forEach(x -> { if (x != null) { s++; } });
        return s > 5 ? s : 0;
    }
}
"""
        # score: for, if, &&, case, ternary = 5 -> 6. The lambda body is its own frame.
        self.assertEqual(_max_cc(code, "java"), 6)
        sf = extract_polyglot_file("src/Worker.java", code, "Worker", "java")
        self.assertEqual(sf.max_function_complexity, 6)

    def test_csharp_methods_and_lambdas(self) -> None:
        code = """
#if DEBUG
using System;
#endif
namespace App {
    public class Svc {
        public int Calc(int x) {
            using (var r = Open()) { if (x > 0) { return 1; } }
            foreach (var i in items) { if (i > 0) {} }
            lock (sync) { }
            return x;
        }
        public void Hook() { Action a = () => { if (a) {} if (b) {} if (c) {} }; }
    }
}
"""
        # Calc: if, for(each), if = 3 -> 4 (\\bfor\\b does not match foreach; same as file-level).
        self.assertEqual(_max_cc(code, "csharp"), 4)

    def test_c_and_cpp_functions(self) -> None:
        c_code = """
#include "util.h"
#if defined(FOO)
#define BEGIN {
#endif
struct point { int x; int y; };
static struct point *make_point(int x, int y) {
    if (x < 0) { return 0; }
    if (y < 0) { return 0; }
    for (;;) { if (x) break; }
    return 0;
}
int main(int argc, char **argv) {
    char c = '{';
    if (argc > 1) { return 1; }
    return 0;
}
"""
        # make_point: if, if, for, if = 4 -> 5
        self.assertEqual(_max_cc(c_code, "c"), 5)
        cpp_code = """
namespace ns {
class Widget : public Base {
public:
    Widget(int a) : a_(a), b_(make(a)) { if (a) {} }
    int run(int n) const {
        auto f = [&](int k) -> int { if (k) {} if (k > 1) {} if (k > 2) {} return k; };
        if (n) { return f(n); }
        return 0;
    }
};
}
"""
        # lambda: 3 ifs -> 4; run: 1 -> 2; ctor: 1 -> 2
        self.assertEqual(_max_cc(cpp_code, "cpp"), 4)

    def test_kotlin_fun_and_when_arms(self) -> None:
        code = """
class Repo(val db: Db) : Base(db) {
    fun find(id: Int): User? {
        return when (id) {
            0 -> { null }
            1 -> { if (cache) { cached } else { load(id) } }
            else -> load(id)
        }
    }
    fun tiny() = 1
}
"""
        # find: when, if = 2 -> 3
        self.assertEqual(_max_cc(code, "kotlin"), 3)

    def test_swift_func(self) -> None:
        code = """
import Foundation
struct Point { var x: Int }
extension Point {
    func describe(verbose: Bool) -> String {
        guard verbose else { return "" }
        if x > 0 { return "pos" }
        return "\\(x) {"
    }
    init(v: Int) { if v > 0 { self.x = v } else { self.x = 0 } }
}
"""
        # describe: guard, if = 2 -> 3
        self.assertEqual(_max_cc(code, "swift"), 3)

    def test_php_function(self) -> None:
        code = """<?php
namespace App;
use App\\Models\\User;
class Ctl {
    public function index($req) {
        if ($req) { return 1; }
        foreach ($req->items as $i) { if ($i) {} }
        return 0;
    }
    private function small() { return '{'; }
}
function free_fn($x) { if ($x) {} }
"""
        # index: if, if = 2 -> 3 (foreach is not counted by the shared branch regex)
        self.assertEqual(_max_cc(code, "php"), 3)

    def test_ruby_def_segments(self) -> None:
        code = """
require 'json'
class Foo
  VALUE = 1 if ENV['X']
  def bar(x)
    if x
      1
    elsif x == 2
      2
    end
    return 3 if x && y
  end

  def baz
    "if if if"
  end
end
"""
        # bar segment: if, if, && = 3 -> 4; header segment: 1 -> 2; string content ignored.
        self.assertEqual(_max_cc(code, "ruby"), 4)
        sf = extract_polyglot_file("lib/foo.rb", code, "foo", "ruby")
        self.assertEqual(sf.max_function_complexity, 4)

    def test_swift_enum_cases_and_optionals_are_not_branches(self) -> None:
        cases = "".join(f"    case c{i}\n" for i in range(40))
        code = (
            "enum Kind {\n" + cases + "    indirect case wrap(x: Kind)\n}\n"
            "struct Model {\n    var name: String?\n    var tag: Int? = nil\n    let k: Kind\n}\n"
            "func pick(_ k: Kind, s: String?) -> Int {\n"
            "    switch k {\n    case .c0: return s?.count ?? 0\n    case .c1: return 1\n    default: return k == .c2 ? 2 : 3\n    }\n}\n"
        )
        # pick: switch cases (2) + spaced ternary (1) = 3 -> 4; enum `case` lines and `String?` ignored.
        self.assertEqual(_max_cc(code, "swift"), 4)

    def test_kotlin_nullable_types_and_safe_calls_are_not_branches(self) -> None:
        props = "".join(f"    val p{i}: String? = null\n    val q{i}: Int = p{i}?.length ?: 0\n" for i in range(20))
        code = "class Holder {\n" + props + "    fun f(x: Int?) { if (x != null) {} }\n}\n"
        self.assertEqual(_max_cc(code, "kotlin"), 2)


class TestLiteralAndNonBranchBlanking(unittest.TestCase):
    def test_js_optional_chaining_and_nullish_are_not_ternaries(self) -> None:
        code = "function f(a, b) {\n  const x = a?.b ?? 1;\n  const y = b?.c?.d;\n  return { k: x, v: y };\n}\n"
        self.assertEqual(_max_cc(code, "javascript"), 1)
        self.assertEqual(_max_cc("function g(a) { return a ? 1 : 2; }", "javascript"), 2)

    def test_rust_impl_for_attributes_and_sized_bounds(self) -> None:
        impls = "".join(
            f"#[derive(Debug)]\nimpl<T: ?Sized> Tr{i} for W<T> where T: for<'a> Fn(&'a str) {{\n"
            f"    fn get(&self) -> u8 {{ {i} }}\n}}\n"
            for i in range(40)
        )
        tests = "".join('#[case(Kind::A, "if {")]\n' for i in range(40)) + "fn param(k: Kind) { for _ in 0..1 {} }\n"
        # No `for` loop, `case`, or ternary among the impls/attributes -> every frame stays at 1/2.
        self.assertEqual(_max_cc(impls + tests, "rust"), 2)

    def test_long_blanked_strings_do_not_cause_regex_backtracking(self) -> None:
        import time

        # Minified-style code: a `?` followed by huge string literals and no `:` used to backtrack
        # catastrophically when string contents were blanked to whitespace.
        big = "var a = x ?" + ("'" + "y" * 4000 + "' + ") * 40 + "1;\n" + "function f(z) { if (z) {} }\n"
        start = time.perf_counter()
        self.assertEqual(_max_cc(big, "javascript"), 2)
        self.assertLess(time.perf_counter() - start, 2.0)

    def test_per_function_never_exceeds_file_level(self) -> None:
        code = "function f(a) { if (a) {} }\nconst s = 'x ? y : z';\n"
        sf = extract_ts_js_file("src/x.js", code, "x", "javascript")
        self.assertLessEqual(sf.max_function_complexity, sf.cyclomatic_complexity)


class TestEndToEndScan(unittest.TestCase):
    def test_scanner_reports_per_function_complexity_for_js(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "src").mkdir()
            (root / "src" / "many.js").write_text(_tiny_js_functions(40), encoding="utf-8")
            big = "function big(a) {\n" + "".join(f"  if (a > {i}) {{ a++; }}\n" for i in range(31)) + "}\n"
            (root / "src" / "big.js").write_text(big, encoding="utf-8")
            _, sfs, _ = scan_repository(root, level="file", use_cache=False)
            by_name = {Path(sf.rel_path).name: sf for sf in sfs}
            many = by_name["many.js"]
            self.assertEqual(many.max_function_complexity, 2)
            self.assertEqual(many.cyclomatic_complexity, 41)
            self.assertFalse(any(s.kind == "complex-function" for s in many.smells))
            big_sf = by_name["big.js"]
            self.assertEqual(big_sf.max_function_complexity, 32)
            self.assertTrue(any(s.kind == "complex-function" for s in big_sf.smells))


if __name__ == "__main__":
    unittest.main()
