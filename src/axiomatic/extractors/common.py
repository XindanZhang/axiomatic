"""Shared parsing utilities for language extractors (no upward dependencies)."""

from __future__ import annotations

import fnmatch
import re
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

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

_BRANCH_TOKEN_RE = re.compile(
    r"\b(if|else\s+if|elif|for|while|case|catch|except|when|match|guard)\b|&&|\|\||\?\s*[^:?]+\s*:"
)


def is_test_path(rel_path: str) -> bool:
    """Return True if a relative POSIX path belongs to tests or fixtures."""
    parts = rel_path.split("/")
    for part in parts[:-1]:
        if part.lower() in TEST_DIR_NAMES:
            return True
    name = parts[-1]
    return any(pat.match(name) for pat in _TEST_FILE_PATTERNS)


_RUST_CHAR_LIT_RE = re.compile(
    r"'(?:[^'\\\n]|\\(?:['\"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))'"
)


def strip_c_style_comments(code: str, *, rust_lifetimes: bool = False) -> str:
    """Strip // and /* */ comments while preserving line breaks and string literals.

    When `rust_lifetimes=True`, single quotes only open char literals when matching a valid
    Rust char literal on the same line, preventing lifetimes like `'static` or `'a` from
    being misparsed as unclosed strings.
    """
    out: List[str] = []
    i = 0
    n = len(code)
    in_str: Optional[str] = None
    while i < n:
        ch = code[i]
        nxt = code[i + 1] if i + 1 < n else ""
        if in_str is not None:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(nxt)
                i += 2
                continue
            if ch == in_str:
                in_str = None
            i += 1
            continue
        if rust_lifetimes and ch == "'":
            cm = _RUST_CHAR_LIT_RE.match(code, i)
            if cm:
                out.append(cm.group(0))
                i = cm.end()
            else:
                out.append(ch)
                i += 1
            continue
        if ch in ("'", '"', "`"):
            in_str = ch
            out.append(ch)
            i += 1
            continue
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and code[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            i += 2
            while i + 1 < n and not (code[i] == "*" and code[i + 1] == "/"):
                if code[i] == "\n":
                    out.append("\n")
                i += 1
            i = min(n, i + 2)
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_hash_comments(code: str) -> str:
    """Strip # line comments while preserving newlines, single/double, and triple-quoted strings."""
    out: List[str] = []
    i = 0
    n = len(code)
    in_str: Optional[str] = None
    while i < n:
        ch = code[i]
        if in_str is not None:
            if len(in_str) == 3 and code[i : i + 3] == in_str:
                out.append(in_str)
                in_str = None
                i += 3
                continue
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(code[i + 1])
                i += 2
                continue
            if len(in_str) == 1 and ch == in_str:
                in_str = None
            i += 1
            continue
        if code[i : i + 3] in ('"""', "'''"):
            in_str = code[i : i + 3]
            out.append(in_str)
            i += 3
            continue
        if ch in ("'", '"'):
            in_str = ch
            out.append(ch)
            i += 1
            continue
        if ch == "#":
            while i < n and code[i] != "\n":
                i += 1
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def count_lines(raw_text: str, comment_prefix: str = "//") -> Tuple[int, int, int]:
    """Return (code_loc, blank_lines, comment_lines)."""
    loc = 0
    blank = 0
    comment = 0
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


def estimate_branch_complexity(cleaned_code: str) -> int:
    """Estimate file-level cyclomatic complexity from branch tokens."""
    return 1 + len(_BRANCH_TOKEN_RE.findall(cleaned_code))


def line_number_at(text: str, offset: int) -> int:
    """Return 1-based line number for a character offset."""
    return text.count("\n", 0, offset) + 1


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


def matches_any_pattern(rel_posix: str, patterns: Iterable[str]) -> bool:
    """Return True if a POSIX relative path matches any glob/gitignore pattern."""
    parts = rel_posix.split("/")
    prefixes = ["/".join(parts[:i]) for i in range(1, len(parts) + 1)]
    for pat in patterns:
        anchored = pat.startswith("/")
        clean = pat.lstrip("/")
        if "/" in clean:
            if any(fnmatch.fnmatch(pref, clean) for pref in prefixes):
                return True
            if not anchored:
                # Match unanchored multi-segment patterns at any subpath depth
                for start in range(1, len(parts)):
                    sub_parts = parts[start:]
                    for end in range(1, len(sub_parts) + 1):
                        if fnmatch.fnmatch("/".join(sub_parts[:end]), clean):
                            return True
        else:
            if anchored:
                if fnmatch.fnmatch(parts[0], clean):
                    return True
            elif any(fnmatch.fnmatch(p, clean) for p in parts):
                return True
    return False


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


def tree_distance(mod_a: str, mod_b: str) -> int:
    """Compute structural hierarchy distance between two module identifiers."""
    if mod_a == mod_b:
        return 0
    parts_a = [p for p in re.split(r"[/::.]+", mod_a) if p]
    parts_b = [p for p in re.split(r"[/::.]+", mod_b) if p]
    common = 0
    for a, b in zip(parts_a, parts_b):
        if a == b:
            common += 1
        else:
            break
    return max(1, (len(parts_a) - common) + (len(parts_b) - common))
