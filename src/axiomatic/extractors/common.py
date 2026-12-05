"""Shared parsing utilities for language extractors (no upward dependencies)."""

from __future__ import annotations

import fnmatch
import os
import re
from bisect import bisect_right
from itertools import accumulate
from pathlib import Path
from typing import Callable, Dict, Iterable, List, Optional, Set, Tuple

from axiomatic.models import CodeSmell

IGNORED_DIRS: Set[str] = {
    ".git",
    ".hg",
    ".svn",
    ".idea",
    ".vscode",
    ".vs",
    "node_modules",
    "bower_components",
    "vendor",
    "third_party",
    "3rdparty",
    "venv",
    ".venv",
    "env",
    ".env",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    "dist",
    "build",
    "out",
    "target",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".cache",
    "coverage",
    "htmlcov",
    "site-packages",
    ".eggs",
    "pods",
    "Pods",
    ".gradle",
    "bin",
    "obj",
}

EXTENSION_LANGUAGE: Dict[str, str] = {
    ".py": "python",
    ".pyi": "python",
    ".ts": "typescript",
    ".tsx": "typescript",
    ".mts": "typescript",
    ".cts": "typescript",
    ".js": "javascript",
    ".jsx": "javascript",
    ".mjs": "javascript",
    ".cjs": "javascript",
    ".go": "go",
    ".rs": "rust",
    ".java": "java",
    ".kt": "kotlin",
    ".kts": "kotlin",
    ".cs": "csharp",
    ".c": "c",
    ".h": "c",
    ".cc": "cpp",
    ".cpp": "cpp",
    ".cxx": "cpp",
    ".hpp": "cpp",
    ".hh": "cpp",
    ".swift": "swift",
    ".rb": "ruby",
    ".php": "php",
}

LANGUAGE_ALIASES: Dict[str, Set[str]] = {
    "python": {"python"},
    "py": {"python"},
    "typescript": {"typescript", "javascript"},
    "ts": {"typescript", "javascript"},
    "javascript": {"javascript"},
    "js": {"javascript"},
    "go": {"go"},
    "golang": {"go"},
    "rust": {"rust"},
    "rs": {"rust"},
    "java": {"java"},
    "kotlin": {"kotlin"},
    "kt": {"kotlin"},
    "csharp": {"csharp"},
    "cs": {"csharp"},
    "c": {"c"},
    "cpp": {"cpp", "c"},
    "swift": {"swift"},
    "ruby": {"ruby"},
    "rb": {"ruby"},
    "php": {"php"},
}

TEST_DIR_NAMES: Set[str] = {
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
    "fixtures",
    "testdata",
    "e2e",
    "__mocks__",
}

_TEST_FILE_PATTERNS: Tuple[re.Pattern[str], ...] = (
    re.compile(r"^test_.*\.\w+$"),
    re.compile(r"^tests?\.\w+$"),
    re.compile(r".*_tests?\.\w+$"),
    re.compile(r".*\.test\.\w+$"),
    re.compile(r".*\.spec\.\w+$"),
    re.compile(r".*Test\.(java|kt|cs|swift)$"),
    re.compile(r".*Tests\.(java|kt|cs|swift)$"),
    re.compile(r".*_spec\.rb$"),
)

# Same matches as `\b(if|else\s+if|elif|for|while|case|catch|except|when|match|guard)\b|&&|\|\||\?\s*[^:?]+\s*:`,
# rewritten so every alternative starts with a literal character (`c(?<!\wc)` == `\bc` for a word
# char `c`): sre can then skip ahead with its first-character prefix scan (~2x faster).
BRANCH_TOKEN_RE = re.compile(
    r"i(?<!\wi)f\b|e(?<!\we)(?:lse\s+if|lif|xcept)\b|f(?<!\wf)or\b|w(?<!\ww)(?:hile|hen)\b"
    r"|c(?<!\wc)a(?:se|tch)\b|m(?<!\wm)atch\b|g(?<!\wg)uard\b|&&|\|\||\?\s*[^:?]+\s*:"
)


def is_test_path(rel_path: str) -> bool:
    """Return True if a relative POSIX path belongs to tests or fixtures."""
    parts = rel_path.split("/")
    for part in parts[:-1]:
        if part.lower() in TEST_DIR_NAMES:
            return True
    name = parts[-1]
    return any(pat.match(name) for pat in _TEST_FILE_PATTERNS)


# Strings ("..", '..', `..`), // line and /* block */ comments. The leading character class lets sre
# prefix-scan for the four start characters; each lookbehind re-selects the alternative that the
# grouped form `(?P<str>"..|'..|`..)|(?P<line>//..)|(?P<block>/*..*/)` would have tried.
_C_STYLE_TOKEN_RE = re.compile(
    r"""["'`/](?:(?<=")(?:\\[\s\S]|[^"\\\n])*"|(?<=')(?:\\[\s\S]|[^'\\\n])*'|(?<=`)(?:\\[\s\S]|[^`\\])*`"""
    r"""|(?<=/)/[^\n]*|(?<=/)\*[\s\S]*?\*/)"""
)
_RUST_TOKEN_RE = re.compile(
    r"""(?P<str>(?<!\w)[bc]?r(#*)"[\s\S]*?"\2|(?<!\w)[bc]?"(?:\\[\s\S]|[^"\\])*"|(?<!\w)b?'(?:[^'\\\n]|\\(?:['"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))')|(?P<line>//[^\n]*)|(?P<block>/\*[\s\S]*?\*/)"""
)
_HASH_TOKEN_RE = re.compile(
    r"""(?P<str>\"\"\"(?:\\[\s\S]|[^\\])*?\"\"\"|'''(?:\\[\s\S]|[^\\])*?'''|"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*')|(?P<comment>#[^\n]*)"""
)


def _keep_newlines(m: re.Match[str]) -> str:
    if m.group("str") is not None:
        return m.group(0)
    txt = m.group(0)
    nl = txt.count("\n")
    return "\n" * nl if nl else ""


def _keep_c_strings(m: re.Match[str]) -> str:
    txt = m.group(0)
    if txt[0] != "/":  # string literal: keep verbatim
        return txt
    nl = txt.count("\n")
    return "\n" * nl if nl else ""


def strip_c_style_comments(code: str, *, rust_lifetimes: bool = False) -> str:
    """Strip // and /* */ comments via single-pass C-engine regex while preserving line breaks & strings.

    When `rust_lifetimes=True`, natively preserves Rust raw strings (`r#"..."#`), byte strings,
    and single-line char literals while leaving lifetimes (`'static`, `'a`) untouched.
    """
    if rust_lifetimes:
        return _RUST_TOKEN_RE.sub(_keep_newlines, code)
    return _C_STYLE_TOKEN_RE.sub(_keep_c_strings, code)


def strip_hash_comments(code: str) -> str:
    """Strip # line comments via single-pass C-engine regex while preserving single and triple-quoted strings."""
    return _HASH_TOKEN_RE.sub(lambda m: m.group(0) if m.group("str") is not None else "", code)


def count_lines(raw_text: str, comment_prefix: str = "//") -> Tuple[int, int, int]:
    """Return (code_loc, blank_lines, comment_lines)."""
    lines = [ln.strip() for ln in raw_text.splitlines()]
    blank = lines.count("")
    c_style = comment_prefix == "//"
    if not c_style or "/*" not in raw_text:
        # No block comment can open: each non-blank line is a comment or code by its prefix alone.
        prefixes = ("//", "*") if c_style else (comment_prefix,)
        comment = sum(1 for s in lines if s and s.startswith(prefixes))
        return len(lines) - blank - comment, blank, comment
    loc = 0
    comment = 0
    in_block = False
    for s in lines:
        if not s:
            continue
        if in_block:
            comment += 1
            if "*/" in s:
                in_block = False
            continue
        if s.startswith("/*"):
            comment += 1
            if "*/" not in s:
                in_block = True
            continue
        if s.startswith(("//", "*")):
            comment += 1
            continue
        loc += 1
    return loc, blank, comment


def estimate_branch_complexity(cleaned_code: str) -> int:
    """Estimate file-level cyclomatic complexity from branch tokens."""
    return 1 + len(BRANCH_TOKEN_RE.findall(cleaned_code))


def line_locator(text: str) -> Callable[[int], int]:
    """Return an O(log n) `offset -> 1-based line` lookup (line = count of "\n" before offset, plus 1).

    Precomputes line-end offsets once, so N lookups cost O(len(text) + N log lines) instead of
    the O(N * len(text)) of repeated `str.count` scans on large files.
    """
    line_ends = list(accumulate(len(ln) + 1 for ln in text.split("\n")))
    return lambda offset: bisect_right(line_ends, offset) + 1


def load_gitignore_patterns(repo_root: Path) -> List[str]:
    """Read top-level .gitignore patterns for lightweight path filtering."""
    gi = repo_root / ".gitignore"
    if not gi.is_file():
        return []
    patterns: List[str] = []
    try:
        for raw in gi.read_text(encoding="utf-8", errors="ignore").splitlines():
            line = raw.strip()
            if not line or line.startswith("#") or line.startswith("!"):
                continue
            patterns.append(line.rstrip("/"))
    except OSError:
        return []
    return patterns


def _alternation(regexes: List[str]) -> Optional[Callable[[str], Optional[re.Match[str]]]]:
    return re.compile("|".join(regexes)).match if regexes else None


def compile_path_matcher(patterns: Iterable[str]) -> Callable[[str, bool], bool]:
    """Precompile glob/gitignore patterns into `matches(rel, parent_checked)`.

    A path matches when any pattern matches: bare names against any component (anchored `/name`: first
    component only), multi-segment patterns against leading (anchored) or any contiguous component runs.

    `fnmatch` re-normalizes and re-looks-up every pattern on every call (O(paths x patterns x
    segments) Python-level work); here each pattern family becomes one alternation regex built
    from the exact `fnmatch.translate` output, so a path check is a few C-level regex matches.
    With `parent_checked=True` the caller guarantees the parent directory was already tested and
    did not match (as in a pruning walk), so only component runs ending at the last one are tried.
    """
    segment: List[str] = []  # unanchored single segment: any path component
    first: List[str] = []  # anchored single segment: first component only
    prefix: List[str] = []  # anchored multi-segment: leading component runs
    anywhere: List[str] = []  # unanchored multi-segment: any contiguous component run
    for pat in patterns:
        clean = pat.lstrip("/")
        family = (prefix if pat.startswith("/") else anywhere) if "/" in clean else (first if pat.startswith("/") else segment)
        family.append(fnmatch.translate(os.path.normcase(clean)))
    seg_m, first_m, prefix_m, any_m = (_alternation(f) for f in (segment, first, prefix, anywhere))
    norm = os.path.normcase

    def matches(rel_posix: str, parent_checked: bool = False) -> bool:
        parts = rel_posix.split("/")
        n = len(parts)
        lo = n - 1 if parent_checked else 0
        if seg_m is not None and any(seg_m(norm(p)) for p in parts[lo:]):
            return True
        if first_m is not None and lo == 0 and first_m(norm(parts[0])):
            return True
        if prefix_m is not None and any(prefix_m(norm("/".join(parts[:e]))) for e in range(lo + 1, n + 1)):
            return True
        return any_m is not None and any(
            any_m(norm("/".join(parts[s:e]))) for e in range(lo + 1, n + 1) for s in range(e)
        )

    return matches


def check_god_file_smell(
    rel_path: str,
    loc: int,
    complexity: int,
    max_fn_complexity: Optional[int] = None,
) -> List[CodeSmell]:
    """Flag excessively large files or overly complex single functions (Axiom 2 cognitive overload)."""
    smells: List[CodeSmell] = []
    if loc >= 700:
        smells.append(
            CodeSmell(
                kind="god-file",
                file=rel_path,
                line=1,
                symbol=Path(rel_path).name,
                detail=f"{loc} non-blank lines (threshold: 700); likely aggregates multiple FRs.",
                connascence_level="structural",
            )
        )
    if max_fn_complexity is not None and max_fn_complexity >= 30:
        smells.append(
            CodeSmell(
                kind="complex-function",
                file=rel_path,
                line=1,
                symbol=Path(rel_path).name,
                detail=f"Single function reaches cyclomatic complexity {max_fn_complexity} (threshold: 30); extract sub-operations.",
                connascence_level="structural",
            )
        )
    elif max_fn_complexity is None and complexity >= 200:
        smells.append(
            CodeSmell(
                kind="high-complexity-file",
                file=rel_path,
                line=1,
                symbol=Path(rel_path).name,
                detail=f"Estimated file cyclomatic complexity {complexity} (threshold: 200).",
                connascence_level="structural",
            )
        )
    return smells
