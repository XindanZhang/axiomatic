"""Shared parsing utilities for language extractors (no upward dependencies)."""

from __future__ import annotations

import fnmatch
import re
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

from axiomatic.models import CodeSmell, tree_distance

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


_C_STYLE_TOKEN_RE = re.compile(
    r"""(?P<str>"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'|`(?:\\[\s\S]|[^`\\])*`)|(?P<line>//[^\n]*)|(?P<block>/\*[\s\S]*?\*/)"""
)
_RUST_TOKEN_RE = re.compile(
    r"""(?P<str>\b[bc]?r(#*)"[\s\S]*?"\2|\b[bc]?"(?:\\[\s\S]|[^"\\])*"|\bb?'(?:[^'\\\n]|\\(?:['"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))')|(?P<line>//[^\n]*)|(?P<block>/\*[\s\S]*?\*/)"""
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


def strip_c_style_comments(code: str, *, rust_lifetimes: bool = False) -> str:
    """Strip // and /* */ comments via single-pass C-engine regex while preserving line breaks & strings.

    When `rust_lifetimes=True`, natively preserves Rust raw strings (`r#"..."#`), byte strings,
    and single-line char literals while leaving lifetimes (`'static`, `'a`) untouched.
    """
    pat = _RUST_TOKEN_RE if rust_lifetimes else _C_STYLE_TOKEN_RE
    return pat.sub(_keep_newlines, code)


def strip_hash_comments(code: str) -> str:
    """Strip # line comments via single-pass C-engine regex while preserving single and triple-quoted strings."""
    return _HASH_TOKEN_RE.sub(lambda m: m.group(0) if m.group("str") is not None else "", code)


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
