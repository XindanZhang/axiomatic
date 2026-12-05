"""Go source extractor and go.mod-aware package resolver."""

from __future__ import annotations

import os
import posixpath
import re
from pathlib import Path
from typing import Dict, List, Optional, Sequence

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

_SINGLE_IMPORT_CLEAN_RE = re.compile(
    r"""(?m)^[ \t]*import[ \t]+(?:(?P<alias>[._\w]+)[ \t]+)?(?:"(?P<path>[^"]+)"|`(?P<raw_path>[^`]+)`)"""
)
_IMPORT_BLOCK_RE = re.compile(r"""(?ms)^[ \t]*import[ \t]*\((?P<body>.*?)\)""")
_IMPORT_LINE_CLEAN_RE = re.compile(
    r"""(?m)(?:(?P<alias>[._\w]+)[ \t]+)?(?:"(?P<path>[^"]+)"|`(?P<raw_path>[^`]+)`)"""
)

_GO_FUNC_RE = re.compile(r"""(?m)^[ \t]*func[ \t]+(?:\([^)]*\)[ \t]*)?([A-Za-z_]\w*)[ \t]*(?:\[[^\]\n]*\])?[ \t]*\(([^)]{0,400})\)""")
_GO_TYPE_RE = re.compile(r"""(?m)^[ \t]*type[ \t]+([A-Za-z_]\w*)[ \t]+(interface|struct|func|\w+)""")
_GO_TYPE_BLOCK_RE = re.compile(r"""(?ms)^[ \t]*type[ \t]*\((?P<body>.*?)\)""")
_GO_TYPE_ENTRY_RE = re.compile(r"""(?m)^[ \t]*([A-Za-z_]\w*)[ \t]+(interface|struct|func|\w+)""")
_GOMOD_MODULE_RE = re.compile(r"""^[ \t]*module[ \t]+(?:"([^"]+)"|(\S+))""")


def extract_go_file(rel_path: str, text: str, module_id: str) -> SourceFile:
    """Extract imports, exported/unexported symbols, interfaces, and complexity from Go."""
    loc, blank, comment = count_lines(text, comment_prefix="//")
    cleaned = strip_c_style_comments(text)
    line_at = line_locator(cleaned)
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []

    for m in _SINGLE_IMPORT_CLEAN_RE.finditer(cleaned):
        alias = m.group("alias") or ""
        path = m.group("path") or m.group("raw_path") or ""
        if not path:
            continue
        line = line_at(m.start())
        is_wild = alias == "."
        imports.append(RawImport(raw_target=path, line=line, kind="import", is_wildcard=is_wild))
        if is_wild:
            smells.append(
                CodeSmell(
                    kind="wildcard-import",
                    file=rel_path,
                    line=line,
                    symbol=path,
                    detail=f'Dot import `. "{path}"` leaks package namespace.',
                    connascence_level="static",
                )
            )

    for bm in _IMPORT_BLOCK_RE.finditer(cleaned):
        body = bm.group("body")
        block_offset = bm.start("body")
        for lm in _IMPORT_LINE_CLEAN_RE.finditer(body):
            alias = lm.group("alias") or ""
            path = lm.group("path") or lm.group("raw_path") or ""
            if not path:
                continue
            line = line_at(block_offset + lm.start())
            is_wild = alias == "."
            imports.append(RawImport(raw_target=path, line=line, kind="import", is_wildcard=is_wild))
            if is_wild:
                smells.append(
                    CodeSmell(
                        kind="wildcard-import",
                        file=rel_path,
                        line=line,
                        symbol=path,
                        detail=f'Dot import `. "{path}"` leaks package namespace.',
                        connascence_level="static",
                    )
                )

    public_symbols = 0
    private_symbols = 0
    abstract_symbols = 0
    concrete_symbols = 0
    max_params = 0

    for m in _GO_FUNC_RE.finditer(cleaned):
        name = m.group(1)
        params = m.group(2).strip()
        if name[0].isupper():
            public_symbols += 1
        else:
            private_symbols += 1
        concrete_symbols += 1
        if params:
            pcount = params.count(",") + 1
            max_params = max(max_params, pcount)
            if pcount >= 6:
                smells.append(
                    CodeSmell(
                        kind="high-arity-cop",
                        file=rel_path,
                        line=line_at(m.start()),
                        symbol=name,
                        detail=f"Function `{name}` takes {pcount} parameters (Connascence of Position); consider an Options struct.",
                        connascence_level="static",
                    )
                )

    for m in _GO_TYPE_RE.finditer(cleaned):
        name, kind = m.group(1), m.group(2)
        if name[0].isupper():
            public_symbols += 1
        else:
            private_symbols += 1
        if kind == "interface":
            abstract_symbols += 1
        else:
            concrete_symbols += 1

    for tb in _GO_TYPE_BLOCK_RE.finditer(cleaned):
        for tm in _GO_TYPE_ENTRY_RE.finditer(tb.group("body")):
            name, kind = tm.group(1), tm.group(2)
            if name[0].isupper():
                public_symbols += 1
            else:
                private_symbols += 1
            if kind == "interface":
                abstract_symbols += 1
            else:
                concrete_symbols += 1

    complexity = estimate_branch_complexity(cleaned)
    max_fn_cc = min(complexity, estimate_max_function_complexity(cleaned, "go"))
    smells.extend(check_god_file_smell(rel_path, loc, complexity, max_fn_complexity=max_fn_cc))

    return SourceFile(
        rel_path=rel_path,
        language="go",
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


def load_go_modules(repo_root: Path, manifests: Optional[Sequence[Path]] = None) -> Dict[str, str]:
    """Map go.mod module path -> relative directory prefix inside repo_root, pruning IGNORED_DIRS."""
    mods: Dict[str, str] = {}
    if manifests is None:
        found_manifests: List[Path] = []
        for dirpath, dirnames, filenames in os.walk(repo_root):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS and not d.startswith("."))
            if "go.mod" in filenames:
                found_manifests.append(Path(dirpath) / "go.mod")
    else:
        found_manifests = list(manifests)

    found_manifests.sort(key=lambda p: (len(p.relative_to(repo_root).parts), p.as_posix()))
    for gomod in found_manifests:
        rel_dir = gomod.parent.relative_to(repo_root).as_posix()
        if rel_dir == ".":
            rel_dir = ""
        try:
            for line in gomod.read_text(encoding="utf-8", errors="ignore").splitlines():
                m = _GOMOD_MODULE_RE.match(line)
                if m:
                    mod_name = m.group(1) or m.group(2)
                    if mod_name:
                        mods.setdefault(mod_name, rel_dir)
                    break
        except OSError:
            continue
    return mods


def build_go_dir_index(go_files: List[str]) -> Dict[str, str]:
    """Map package directory POSIX path -> representative Go file (preferring non-test files)."""
    idx: Dict[str, str] = {}
    # Sort non-test files before *_test.go so production imports never map to test files
    for rel in sorted(go_files, key=lambda r: (r.endswith("_test.go"), r)):
        parent = Path(rel).parent.as_posix()
        if parent == ".":
            parent = ""
        idx.setdefault(parent, rel)
    return idx


def resolve_go_import(
    source_rel: str,
    raw_imp: RawImport,
    go_modules: Dict[str, str],
    go_dir_index: Dict[str, str],
) -> List[str]:
    """Resolve an internal Go package import to a representative target file."""
    target = raw_imp.raw_target
    src_dir = posixpath.dirname(source_rel)  # == Path(source_rel).parent.as_posix(), with "." as ""

    # Match longest go.mod prefix first
    for mod_name, rel_root in sorted(go_modules.items(), key=lambda kv: -len(kv[0])):
        if target == mod_name or target.startswith(mod_name + "/"):
            sub = target[len(mod_name) :].lstrip("/")
            pkg_dir = f"{rel_root}/{sub}".strip("/") if rel_root else sub
            if pkg_dir != src_dir and pkg_dir in go_dir_index:
                return [go_dir_index[pkg_dir]]
    return []
