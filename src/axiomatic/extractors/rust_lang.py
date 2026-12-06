"""Rust source extractor and Cargo/module-tree resolver."""

from __future__ import annotations

import os
import re
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Tuple

from axiomatic.extractors.common import (
    IGNORED_DIRS,
    check_god_file_smell,
    count_lines,
    estimate_branch_complexity,
    is_test_path,
    line_locator,
    strip_c_style_comments,
)
from axiomatic.extractors.function_complexity import estimate_max_function_complexity
from axiomatic.models import CodeSmell, RawImport, SourceFile

_USE_STMT_RE = re.compile(r"""(?ms)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?use\s+(?P<tree>[^;]+);""")
_CFG_TEST_ATTR_RE = re.compile(r"""#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]""")
_PUB_ITEM_RE = re.compile(
    r"""(?m)^[ \t]*pub(?:\([^)]*\))?[ \t]+(?:async[ \t]+)?(?:unsafe[ \t]+)?(?:fn|struct|enum|trait|type|const|static)[ \t]+([a-zA-Z_]\w*)"""
)
_PRIV_ITEM_RE = re.compile(
    r"""(?m)^[ \t]*(?!pub\b)(?:async[ \t]+)?(?:unsafe[ \t]+)?(?:fn|struct|enum|trait|type)[ \t]+([a-zA-Z_]\w*)"""
)
_TRAIT_RE = re.compile(r"""(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:unsafe[ \t]+)?trait[ \t]+([a-zA-Z_]\w*)""")
_CONCRETE_RE = re.compile(
    r"""(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?(?:fn|struct|enum)[ \t]+([a-zA-Z_]\w*)"""
)
_FN_PARAMS_RE = re.compile(
    r"""(?m)^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?(?:async[ \t]+)?(?:unsafe[ \t]+)?fn[ \t]+([a-zA-Z_]\w*)[ \t]*(?:<[^>\n]*>)?[ \t]*\(([^)]{0,400})\)"""
)


_BRACE_COMMA_RE = re.compile(r"[{},]")
_PARAM_NEST_COMMA_RE = re.compile(r"[<(\[>)\],]")
_WHITESPACE_RUN_RE = re.compile(r"\s+")


def _split_depth0_commas(text: str, splitter: re.Pattern[str], openers: str) -> List[str]:
    """Split `text` at commas outside any nesting tracked by `splitter` (raw, unstripped segments).

    Only the structural characters are visited (C-level regex scan), not every character.
    """
    segments: List[str] = []
    start = 0
    depth = 0
    for m in splitter.finditer(text):
        ch = m.group()
        if ch == ",":
            if depth == 0:
                segments.append(text[start : m.start()])
                start = m.end()
        elif ch in openers:
            depth += 1
        elif depth:
            depth -= 1
    segments.append(text[start:])
    return segments


def _split_top_level_commas(text: str) -> List[str]:
    """Non-empty stripped segments of `text` split at commas outside `{...}`."""
    return [seg for seg in (raw.strip() for raw in _split_depth0_commas(text, _BRACE_COMMA_RE, "{")) if seg]


def _expand_use_tree(tree: str) -> List[str]:
    """Expand Rust grouped use syntax like `crate::{foo::{bar, baz}, qux}` into flat paths."""
    s = _WHITESPACE_RUN_RE.sub(" ", tree.strip())
    if not s:
        return []

    top_parts = _split_top_level_commas(s)
    if not top_parts:  # e.g. `use ,;` (macro fragments): nothing to import, and no IndexError below
        return []
    if len(top_parts) > 1:
        results: List[str] = []
        for seg in top_parts:
            results.extend(_expand_use_tree(seg))
        return results

    s = top_parts[0]
    if "{" not in s:
        base = s.split(" as ")[0].strip()
        return [base] if base else []

    idx = s.find("{")
    prefix = s[:idx].strip().rstrip(":")
    depth = 0
    end = -1
    for i in range(idx, len(s)):
        if s[i] == "{":
            depth += 1
        elif s[i] == "}":
            depth -= 1
            if depth == 0:
                end = i
                break
    if end == -1:
        return [prefix] if prefix else []

    inner = s[idx + 1 : end]
    results = []
    for part in _split_top_level_commas(inner):
        if part == "self" or part.startswith("self as "):
            if prefix:
                results.append(prefix)
        else:
            for sub in _expand_use_tree(part):
                full = f"{prefix}::{sub}" if prefix else sub
                results.append(full)
    return results


_RUST_INLINE_CHAR_RE = re.compile(
    r"'(?:[^'\\\n]|\\(?:['\"\\nrt0]|x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}))'"
)


def _strip_cfg_test_items(cleaned: str) -> str:
    """Blank out `#[cfg(test)]` annotated items/modules while preserving exact line numbers."""
    chars = list(cleaned)
    n = len(chars)
    pos = 0
    while pos < n:
        m = _CFG_TEST_ATTR_RE.search(cleaned, pos)
        if not m:
            break
        start = m.start()
        i = m.end()
        # Advance past whitespace and any stacked `#[...]` attributes to the annotated item
        while i < n:
            while i < n and chars[i].isspace():
                i += 1
            if i < n and chars[i] == "#":
                # Skip attribute `#[...]`
                i += 1
                if i < n and chars[i] == "[":
                    b_depth = 1
                    i += 1
                    while i < n and b_depth > 0:
                        if chars[i] == "[":
                            b_depth += 1
                        elif chars[i] == "]":
                            b_depth -= 1
                        i += 1
                    continue
            break

        # Scan item until either `;` (at brace depth 0) or the matching `}` of its `{ ... }` body
        brace_depth = 0
        in_str = False
        end = i
        while end < n:
            ch = cleaned[end]
            if in_str:
                if ch == "\\" and end + 1 < n:
                    end += 2
                    continue
                if ch == '"':
                    in_str = False
                end += 1
                continue
            if ch == '"':
                in_str = True
                end += 1
                continue
            if ch == "'":
                cm = _RUST_INLINE_CHAR_RE.match(cleaned, end)
                if cm:
                    end = cm.end()
                    continue
                end += 1
                continue
            if ch == "{":
                brace_depth += 1
                end += 1
                continue
            if ch == "}":
                brace_depth -= 1
                end += 1
                if brace_depth <= 0:
                    break
                continue
            if ch == ";" and brace_depth == 0:
                end += 1
                break
            end += 1

        for k in range(start, min(end, n)):
            if chars[k] != "\n":
                chars[k] = ""
        pos = max(end, m.end())
    return "".join(chars)


def extract_rust_file(
    rel_path: str,
    text: str,
    module_id: str,
    *,
    include_tests: bool = False,
) -> SourceFile:
    """Extract Rust `use` dependencies, pub/private items, traits, and complexity.

    Note: Pure `mod child;` declarations attach child files to the module tree and are NOT
    treated as usage dependencies (matching Rust semantics and `deslop-please`). Inline
    `#[cfg(test)]` blocks are stripped unless `include_tests=True`.
    """
    loc, blank, comment = count_lines(text, comment_prefix="//")
    cleaned = strip_c_style_comments(text, rust_lifetimes=True)
    if not include_tests:
        cleaned = _strip_cfg_test_items(cleaned)
    line_at = line_locator(cleaned)
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []

    for m in _USE_STMT_RE.finditer(cleaned):
        line = line_at(m.start())
        expanded = _expand_use_tree(m.group("tree"))
        for path in expanded:
            is_wild = path.endswith("::*") or path == "*"
            imports.append(RawImport(raw_target=path, line=line, kind="use", is_wildcard=is_wild))
            if is_wild:
                smells.append(
                    CodeSmell(
                        kind="wildcard-import",
                        file=rel_path,
                        line=line,
                        symbol=path,
                        detail=f"Glob import `use {path};` obscures symbol provenance.",
                        connascence_level="static",
                    )
                )

    public_symbols = len(_PUB_ITEM_RE.findall(cleaned))
    private_symbols = len(_PRIV_ITEM_RE.findall(cleaned))
    abstract_symbols = len(_TRAIT_RE.findall(cleaned))
    concrete_symbols = len(_CONCRETE_RE.findall(cleaned))

    max_params = 0
    for m in _FN_PARAMS_RE.finditer(cleaned):
        fn_name = m.group(1)
        raw_p = m.group(2).strip()
        if not raw_p:
            continue
        # Count top-level comma-separated params excluding &self / self
        parts = [seg.strip() for seg in _split_depth0_commas(raw_p, _PARAM_NEST_COMMA_RE, "<([")]
        pcount = sum(1 for p in parts if p and "self" not in p.split(":")[0])
        max_params = max(max_params, pcount)
        if pcount >= 6:
            smells.append(
                CodeSmell(
                    kind="high-arity-cop",
                    file=rel_path,
                    line=line_at(m.start()),
                    symbol=fn_name,
                    detail=f"Function `{fn_name}` takes {pcount} parameters (Connascence of Position); pass a config struct.",
                    connascence_level="static",
                )
            )

    complexity = estimate_branch_complexity(cleaned)
    max_fn_cc = min(complexity, estimate_max_function_complexity(cleaned, "rust"))
    smells.extend(check_god_file_smell(rel_path, loc, complexity, max_fn_complexity=max_fn_cc))

    return SourceFile(
        rel_path=rel_path,
        language="rust",
        module_id=module_id,
        loc=loc,
        blank_lines=blank,
        comment_lines=comment,
        public_symbols=public_symbols,
        private_symbols=private_symbols,
        abstract_symbols=abstract_symbols,
        concrete_symbols=concrete_symbols,
        cyclomatic_complexity=complexity,
        max_function_complexity=max_fn_cc,
        max_param_count=max_params,
        imports=tuple(imports),
        smells=tuple(smells),
        is_test=is_test_path(rel_path),
    )


def load_rust_crates(repo_root: Path, manifests: Optional[Sequence[Path]] = None) -> Dict[str, str]:
    """Map Rust crate name (normalized with _) -> relative src/ directory prefix, pruning IGNORED_DIRS."""
    crates: Dict[str, str] = {}
    pkg_hdr_re = re.compile(r"""(?m)^\s*\[package\]\s*$""")
    next_sec_re = re.compile(r"""(?m)^\s*\[""")
    name_re = re.compile(r"""(?m)^\s*name\s*=\s*"([^"]+)"\s*$""")

    if manifests is None:
        found_manifests: List[Path] = []
        for dirpath, dirnames, filenames in os.walk(repo_root):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS and not d.startswith("."))
            if "Cargo.toml" in filenames:
                found_manifests.append(Path(dirpath) / "Cargo.toml")
    else:
        found_manifests = list(manifests)

    # Sort shallowest manifests first so root/workspace crates can never be overwritten by nested copies
    found_manifests.sort(key=lambda p: (len(p.relative_to(repo_root).parts), p.as_posix()))
    for cargo in found_manifests:
        try:
            text = cargo.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        hm = pkg_hdr_re.search(text)
        if not hm:
            continue
        section_start = hm.end()
        nm_sec = next_sec_re.search(text, section_start)
        pkg_body = text[section_start : nm_sec.start()] if nm_sec else text[section_start:]
        m = name_re.search(pkg_body)
        if not m:
            continue
        crate_name = m.group(1).replace("-", "_")
        src_dir = cargo.parent / "src"
        rel_src = (
            src_dir.relative_to(repo_root).as_posix()
            if src_dir.is_dir()
            else cargo.parent.relative_to(repo_root).as_posix()
        )
        crates.setdefault(crate_name, "" if rel_src == "." else rel_src)
    return crates


def build_rust_index(rs_files: List[str], crates: Dict[str, str]) -> Tuple[Dict[str, str], Dict[str, str]]:
    """Return (crate_path -> rel_path, file_rel_path -> crate_name)."""
    mod_index: Dict[str, str] = {}
    file_to_crate: Dict[str, str] = {}

    # Sort crates by longest non-empty src prefix first; empty prefix acts only as last fallback
    sorted_crates = sorted(crates.items(), key=lambda kv: (kv[1] == "", -len(kv[1]), kv[0]))
    for rel in rs_files:
        matched_crate = "crate"
        rel_in_crate = rel
        for cname, src_prefix in sorted_crates:
            if not src_prefix:
                if "/" not in rel or rel.split("/")[0] not in ("crates", "tests", "examples", "benches"):
                    matched_crate = cname
                    rel_in_crate = rel
                    break
                continue
            if rel.startswith(src_prefix + "/"):
                matched_crate = cname
                rel_in_crate = rel[len(src_prefix) + 1 :]
                break
        file_to_crate[rel] = matched_crate
        p = Path(rel_in_crate)
        parts = list(p.with_suffix("").parts)
        if not parts:
            continue
        if parts[0] in ("bin", "tests", "examples", "benches"):
            continue
        if len(parts) == 1 and parts[0] in ("lib", "main"):
            mod_key = matched_crate
        elif parts[-1] == "mod":
            mod_key = "::".join([matched_crate] + parts[:-1])
        else:
            mod_key = "::".join([matched_crate] + parts)
        mod_index.setdefault(mod_key, rel)
    return mod_index, file_to_crate


def build_rust_file_mod_keys(mod_index: Dict[str, str]) -> Dict[str, str]:
    """Invert `mod_index` (rel_path -> its first module key) for O(1) source-module lookups."""
    file_mod_keys: Dict[str, str] = {}
    for key, rel in mod_index.items():
        file_mod_keys.setdefault(rel, key)
    return file_mod_keys


def resolve_rust_import(
    source_rel: str,
    raw_imp: RawImport,
    mod_index: Dict[str, str],
    file_to_crate: Dict[str, str],
    file_mod_keys: Dict[str, str],
) -> List[str]:
    """Resolve Rust use/mod paths to target repo files (`file_mod_keys` from `build_rust_file_mod_keys`)."""
    target = raw_imp.raw_target.lstrip(":")
    if not target:
        return []
    crate_name = file_to_crate.get(source_rel, "crate")

    # Find source module key
    src_mod_key = file_mod_keys.get(source_rel, crate_name)

    parts = [p for p in target.split("::") if p and p != "*"]
    if not parts:
        return []

    if parts[0] == "crate":
        full_parts = [crate_name] + parts[1:]
    elif parts[0] == "self":
        full_parts = src_mod_key.split("::") + parts[1:]
    elif parts[0] == "super":
        up = 0
        while up < len(parts) and parts[up] == "super":
            up += 1
        base = src_mod_key.split("::")
        climbed = base[: max(1, len(base) - up)]
        full_parts = climbed + parts[up:]
    else:
        full_parts = parts

    # Longest prefix match in mod_index
    for end in range(len(full_parts), 0, -1):
        cand = "::".join(full_parts[:end])
        if cand in mod_index and mod_index[cand] != source_rel:
            return [mod_index[cand]]
    return []
