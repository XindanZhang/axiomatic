"""Per-function cyclomatic complexity estimation for brace languages (and Ruby def segments).

Python is measured exactly via its AST in `python_lang`; every other extractor uses
`estimate_max_function_complexity` on its comment-stripped source.
"""

from __future__ import annotations

import re
from typing import Dict, List, Set, Tuple

from axiomatic.extractors.common import BRANCH_TOKEN_RE

# String/char/template literals on already comment-stripped code (blanked, not removed).
_C_LITERAL_RE = re.compile(r"""\"(?:\\[\s\S]|[^"\\\n])*\"|'(?:\\[\s\S]|[^'\\\n])*'|`(?:\\[\s\S]|[^`\\])*`""")
# Rust: strings, raw strings (r#"..."#), byte/C variants and char literals; lifetimes ('a) never match.
# Every alternative starts with a literal char so `sre` can use its fast first-char prefix scan;
# the `(?<!\w.)` lookbehinds then require a non-word char before that first char.
_RUST_STR = r'"(?:\\[\s\S]|[^"\\])*"'
_RUST_CHAR = r"""'(?:[^'\\\n]|\\(?:['"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))'"""
_RUST_LITERAL_RE = re.compile(
    "|".join(
        (
            r'"(?<!\w")' + _RUST_STR[1:],
            r"'(?<!\w')" + _RUST_CHAR[1:],
            r'r(?<!\wr)(?P<h1>#*)"[\s\S]*?"(?P=h1)',
            r'b(?<!\wb)(?:r(?P<h2>#*)"[\s\S]*?"(?P=h2)|' + _RUST_STR + "|" + _RUST_CHAR + ")",
            r'c(?<!\wc)(?:r(?P<h3>#*)"[\s\S]*?"(?P=h3)|' + _RUST_STR + ")",
        )
    )
)
_HASH_LITERAL_RE = re.compile(
    r"""\"\"\"(?:\\[\s\S]|[^\\])*?\"\"\"|'''(?:\\[\s\S]|[^\\])*?'''|"(?:\\[\s\S]|[^"\\\n])*"|'(?:\\[\s\S]|[^'\\\n])*'"""
)
# Preprocessor / attribute lines (#if, #define, #region, PHP '#' comments) can hold unbalanced braces.
_PREPROC_LINE_RE = re.compile(r"(?m)^[ \t]*#[^\n]*")
# Rust tokens the shared branch regex would miscount: `#[attr(...)]` (e.g. rstest `#[case]`),
# `impl Trait for Type` / HRTB `for<'a>` (no loop), and `?Sized` bounds (not a ternary).
_RUST_NON_BRANCH_RE = re.compile(
    r"#!?\[[^\[\]\n]*(?:\[[^\[\]\n]*\][^\[\]\n]*)*\]"
    r"|(?P<keep>i(?<!\wi)mpl\b[^{};]*?)\bfor\b"
    r"|f(?<!\wf)or\b(?=\s*<)"
    r"|\?(?=\s*Sized\b)"
)
_RUST_SIZED_RE = re.compile(r"\?(?=\s*Sized\b)")
# `??`, `??=` (nullish) and `?.` (optional chaining) are never ternaries.
_NULLISH_RE = re.compile(r"\?\?=?|\?(?=\.\D)")
# Kotlin has no ternary operator: every `?` is a nullable type, safe call, or elvis.
_ANY_QMARK_RE = re.compile(r"\?")
# Swift: enum `case a, b(x: Int)` declarations (no `:` outside parens, unlike switch cases), and
# unspaced `?` (optionals / chaining; the Swift ternary requires whitespace before `?`).
# Literal-first alternatives (applied to "\n" + code) keep sre's fast prefix scan.
_SWIFT_NON_BRANCH_RE = re.compile(
    r"(?P<keep>\n[ \t]*(?:indirect[ \t]+)?)case\b(?=(?:[^\n:(]|\([^\n)]*\))*(?![^\n]))|\?(?<=\S\?)"
)
_NON_NEWLINE_RE = re.compile(r"[^\n]")
# Filler for blanked text. Deliberately NOT whitespace: long blank runs would make the shared
# ternary pattern `\?\s*[^:?]+\s*:` backtrack catastrophically (\s and [^:?] overlap).
_FILL = "_"
_STRUCT_TOKEN_RE = re.compile(r"[{}();,]")
_RUBY_DEF_RE = re.compile(r"(?m)^[ \t]*def\b")

_FIRST_WORD_RE = re.compile(r"\s*([A-Za-z_]\w*)")
_RUST_CLOSURE_TAIL_RE = re.compile(r"\|\s*(?:->[^|]*)?$")
# TS signature/generic context that may open an inline object type: `):`, `function`, or `<`.
_TS_TYPE_START_RE = re.compile(r"\)\s*:|\bfunction\b|<")
_TS_TYPE_TAIL_CHARS = frozenset(":<|&,")
_TYPE_DECL_RE = re.compile(
    r"\b(?:class|struct|interface|enum|trait|impl|object|namespace|record|union|extension|protocol|module|package|mod)\b\s*[<A-Za-z_]"
)
_C_STRUCT_RETURN_RE = re.compile(r"\b(?:struct|enum|union)\s+\w+[\s*&]+\w+\s*$")
_EMBEDDABLE_CONTROL = ("if", "for", "foreach", "while", "switch", "match", "when", "loop", "unsafe", "catch", "elseif")

_COMMON_CONTROL = frozenset(
    {"if", "else", "for", "while", "do", "switch", "case", "default", "catch", "try", "finally", "return", "new", "throw"}
)
_LANG_CONTROL_EXTRA: Dict[str, Set[str]] = {
    "javascript": {"with", "await", "yield", "typeof"},
    "typescript": {"with", "await", "yield", "typeof"},
    "go": {"go", "defer", "select"},
    "rust": {"match", "loop", "unsafe"},
    "java": {"synchronized"},
    "kotlin": {"when"},
    "csharp": {"foreach", "using", "lock", "fixed", "checked", "unchecked", "await", "yield", "typeof", "sizeof"},
    "c": {"sizeof"},
    "cpp": {"sizeof"},
    "swift": {"guard", "defer", "repeat"},
    "php": {"foreach", "elseif"},
}
_ALL_CONTROL = frozenset(_COMMON_CONTROL.union(*_LANG_CONTROL_EXTRA.values(), {"elif", "unless", "until"}))
_LANG_FN_KEYWORD_RE: Dict[str, re.Pattern[str]] = {
    "javascript": re.compile(r"\bfunction\b"),
    "typescript": re.compile(r"\bfunction\b"),
    "go": re.compile(r"\bfunc\b"),
    "rust": re.compile(r"\bfn\b"),
    "kotlin": re.compile(r"\bfun\b"),
    "swift": re.compile(r"\bfunc\b"),
    "php": re.compile(r"\bfunction\b"),
    "csharp": re.compile(r"\bdelegate\b"),
}
_ANY_FN_KEYWORD_RE = re.compile(r"\b(?:function|func|fn|fun|def)\b")
# Arrow that introduces a block-bodied lambda; any other trailing arrow is a match/when/case arm.
_LANG_LAMBDA_ARROW: Dict[str, str] = {"javascript": "=>", "typescript": "=>", "csharp": "=>", "java": "->"}


_CONTROL_CACHE: Dict[str, Tuple[frozenset, re.Pattern[str]]] = {}


def _control_config(language: str) -> Tuple[frozenset, re.Pattern[str]]:
    """Return (header-leading control keywords, regex for expression-position control keywords)."""
    cfg = _CONTROL_CACHE.get(language)
    if cfg is None:
        extra = _LANG_CONTROL_EXTRA.get(language)
        control = frozenset(_COMMON_CONTROL | extra) if extra is not None else _ALL_CONTROL
        words = [w for w in _EMBEDDABLE_CONTROL if w in control]
        cfg = (control, re.compile(r"\b(?:" + "|".join(words) + r")\b"))
        _CONTROL_CACHE[language] = cfg
    return cfg


def _blank_match(m: re.Match[str]) -> str:
    s = m.group(0)
    return _NON_NEWLINE_RE.sub(_FILL, s) if "\n" in s else _FILL * len(s)


def _blank_keep_prefix(m: re.Match[str]) -> str:
    keep = m.group("keep") or ""
    return keep + _FILL * (len(m.group(0)) - len(keep))


def _blank_rust_non_branch(m: re.Match[str]) -> str:
    keep = m.group("keep")
    if keep is None:
        return _blank_match(m)
    # `impl<T: ?Sized> Tr for X`: blank `for`, and any `?Sized` inside the kept impl prefix.
    return _RUST_SIZED_RE.sub(_FILL, keep) + _FILL * (len(m.group(0)) - len(keep))


_PREPROC_LANGS = frozenset({"c", "cpp", "csharp", "swift", "php"})
_NULLISH_LANGS = frozenset({"javascript", "typescript", "csharp", "php", "swift", "kotlin"})


def _blank_literals(code: str, language: str) -> str:
    """Blank (same length, newlines kept) string/char literals and tokens that only look like branches.

    Braces and keywords inside literals must not affect frame detection; non-branch `?`/`for`/`case`
    tokens are removed so they cannot accumulate as false branches in a frame.
    """
    if language == "rust":
        return _RUST_NON_BRANCH_RE.sub(_blank_rust_non_branch, _RUST_LITERAL_RE.sub(_blank_match, code))
    if language == "ruby":
        return _HASH_LITERAL_RE.sub(_blank_match, code)
    out = _C_LITERAL_RE.sub(_blank_match, code)
    if language in _PREPROC_LANGS:
        out = _PREPROC_LINE_RE.sub(_blank_match, out)
    if language in _NULLISH_LANGS:
        out = _NULLISH_RE.sub(_blank_match, out)
    if language == "kotlin":
        out = _ANY_QMARK_RE.sub(_FILL, out)
    elif language == "swift":
        out = _SWIFT_NON_BRANCH_RE.sub(_blank_keep_prefix, "\n" + out)[1:]
    return out


def _is_ts_type_context(h: str) -> bool:
    """True if a TS header ends where a type is expected after a signature/generic (linear time)."""
    if h[-1] not in _TS_TYPE_TAIL_CHARS and not (h.endswith("extends") and (len(h) == 7 or not (h[-8].isalnum() or h[-8] == "_"))):
        return False
    cut = max(h.rfind("{"), h.rfind("}"), h.rfind(";"), h.rfind("="))
    return _TS_TYPE_START_RE.search(h, cut + 1) is not None


def _is_function_header(
    header: str, language: str, control: frozenset, embedded: re.Pattern[str]
) -> Tuple[bool, bool]:
    """Classify the top-level header text before '{'. Returns (is_function, is_ts_type_literal)."""
    h = header.strip()
    if not h:
        return False, False
    fw_m = _FIRST_WORD_RE.match(h)
    first = fw_m.group(1) if fw_m else ""
    if language == "typescript" and first not in ("case", "default") and _is_ts_type_context(h):
        # `foo(): {` / `foo(): Promise<{` / `function f<T extends {` -> inline object type, not a body
        return False, True
    if h.endswith("=>") or h.endswith("->"):
        arrow = _LANG_LAMBDA_ARROW.get(language)
        return (arrow is not None and h.endswith(arrow) and first not in ("case", "default")), False
    if language == "rust" and first not in control and _RUST_CLOSURE_TAIL_RE.search(h):
        return True, False
    fn_re = _LANG_FN_KEYWORD_RE.get(language)
    if fn_re is None and language not in _LANG_CONTROL_EXTRA:
        fn_re = _ANY_FN_KEYWORD_RE
    if fn_re is not None and fn_re.search(h):
        return True, False
    paren_at = h.find("()")
    if paren_at < 0 or first in control or embedded.search(h):
        return False, False
    pre = h[:paren_at]
    if _TYPE_DECL_RE.search(pre) and not (language in ("c", "cpp") and _C_STRUCT_RETURN_RE.search(pre)):
        return False, False
    return True, False


def _max_frame_branches(blanked: str, cp_pos: List[int], cp_frame: List[int], n_frames: int) -> int:
    """Attribute each branch token (by start offset) to the frame active there; return max count."""
    counts = [0] * n_frames
    n_cp = len(cp_pos)
    j = 0
    nxt = cp_pos[1] if n_cp > 1 else -1
    frame = cp_frame[0]
    for m in BRANCH_TOKEN_RE.finditer(blanked):
        s = m.start()
        while nxt != -1 and nxt <= s:
            j += 1
            frame = cp_frame[j]
            nxt = cp_pos[j + 1] if j + 1 < n_cp else -1
        counts[frame] += 1
    return max(counts) if counts else 0


_Span = Tuple[int, int]
_ParenLevel = Tuple[int, List[_Span], int]  # (header start, collapsed child groups, '(' offset)
_BraceFrame = Tuple[int, List[_ParenLevel], int, List[_Span], bool]


def _header_text(text: str, hs: int, end: int, excl: List[_Span]) -> str:
    """Header text from `hs` to `end` with completed child (...) groups collapsed to "()"."""
    if not excl:
        return text[hs:end]
    parts = []
    s = hs
    for a, b in excl:
        parts.append(text[s:a])
        parts.append("()")
        s = b
    parts.append(text[s:end])
    return "".join(parts)


def _function_change_points(text: str, language: str) -> Tuple[List[int], List[int], int]:
    """Single forward pass over `{ } ( ) ; ,` returning (offsets, frame ids, frame count).

    Frame 0 is the implicit top level; from `cp_pos[i]` onward branches belong to `cp_frame[i]`.
    """
    control, embedded = _control_config(language)
    cp_pos: List[int] = [0]
    cp_frame: List[int] = [0]
    n_frames = 1
    cur_fn = 0
    hs = 0
    excl: List[_Span] = []
    lvl_stack: List[_ParenLevel] = []
    brace_stack: List[_BraceFrame] = []

    for m in _STRUCT_TOKEN_RE.finditer(text):
        p = m.start()
        c = text[p]
        if c == "(":
            lvl_stack.append((hs, excl, p))
            hs = p + 1
            excl = []
        elif c == ")":
            if lvl_stack:
                hs, excl, open_pos = lvl_stack.pop()
                excl.append((open_pos, p + 1))
        elif c == "{":
            is_fn, is_type = _is_function_header(_header_text(text, hs, p, excl), language, control, embedded)
            brace_stack.append((cur_fn, lvl_stack, hs, excl, is_type))
            lvl_stack = []
            hs = p + 1
            excl = []
            if is_fn:
                cur_fn = n_frames
                n_frames += 1
                cp_pos.append(p)
                cp_frame.append(cur_fn)
        elif c == "}":
            if brace_stack:
                prev_fn, lvl_stack, saved_hs, saved_excl, was_type = brace_stack.pop()
                if prev_fn != cur_fn:
                    cur_fn = prev_fn
                    cp_pos.append(p)
                    cp_frame.append(cur_fn)
                if was_type:
                    # Inline object type: the enclosing declaration header continues past it.
                    hs, excl = saved_hs, saved_excl
                    continue
            hs = p + 1
            excl = []
        elif c == ";" or lvl_stack:
            # ';' always ends a header; ',' only separates arguments inside (...).
            hs = p + 1
            excl = []
    return cp_pos, cp_frame, n_frames


def estimate_max_function_complexity(cleaned_code: str, language: str) -> int:
    """Estimate the maximum per-function cyclomatic complexity of comment-stripped source.

    Single linear pass over structural tokens ``{ } ( ) ; ,`` classifies every ``{`` as a function
    body or a plain block from its header text; each branch token (same semantics as
    `estimate_branch_complexity`) is attributed to the innermost enclosing function frame, with
    code outside any function forming one implicit top-level frame. Ruby is approximated by
    ``def``-delimited segments. Returns ``1 + max(branches per frame)`` (at least 1).
    """
    text = _blank_literals(cleaned_code, language)
    if language == "ruby":
        seg_starts = [0]
        seg_starts.extend(m.start() for m in _RUBY_DEF_RE.finditer(text))
        return 1 + _max_frame_branches(text, seg_starts, list(range(len(seg_starts))), len(seg_starts))
    cp_pos, cp_frame, n_frames = _function_change_points(text, language)
    return 1 + _max_frame_branches(text, cp_pos, cp_frame, n_frames)
