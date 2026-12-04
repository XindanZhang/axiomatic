"""Unified multi-language codebase scanner and DP dependency graph builder."""

from __future__ import annotations

import os
from collections import defaultdict
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.extractors.common import (
    EXTENSION_LANGUAGE,
    IGNORED_DIRS,
    LANGUAGE_ALIASES,
    is_test_path,
    load_gitignore_patterns,
    matches_any_pattern,
    tree_distance,
)
from axiomatic.extractors.go_lang import (
    build_go_dir_index,
    extract_go_file,
    load_go_modules,
    resolve_go_import,
)
from axiomatic.extractors.polyglot_lang import (
    build_polyglot_index,
    extract_polyglot_file,
    resolve_polyglot_import,
)
from axiomatic.extractors.python_lang import (
    build_python_index,
    extract_python_file,
    resolve_python_import,
)
from axiomatic.extractors.rust_lang import (
    build_rust_index,
    extract_rust_file,
    load_rust_crates,
    resolve_rust_import,
)
from axiomatic.extractors.ts_js_lang import (
    extract_ts_js_file,
    load_tsconfig_aliases,
    resolve_ts_js_import,
)
from axiomatic.models import DependencyEdge, DependencyEvidence, SourceFile

_SOURCE_ROOT_MARKERS = {"src", "lib", "app", "pkg", "internal", "cmd", "packages", "apps", "services"}


def discover_source_files(
    repo_root: Path,
    languages: Optional[Sequence[str]] = None,
    include_tests: bool = False,
    exclude_patterns: Sequence[str] = (),
) -> List[Tuple[str, str]]:
    """Walk repo_root and return sorted [(rel_posix_path, language), ...]."""
    allowed_langs: Optional[Set[str]] = None
    if languages:
        allowed_langs = set()
        for lang in languages:
            key = lang.lower().strip()
            allowed_langs.update(LANGUAGE_ALIASES.get(key, {key}))

    gi_patterns = load_gitignore_patterns(repo_root)
    all_excludes = list(gi_patterns) + list(exclude_patterns)
    found: List[Tuple[str, str]] = []

    for dirpath, dirnames, filenames in os.walk(repo_root):
        rel_dir = Path(dirpath).relative_to(repo_root).as_posix()
        # Prune ignored directories in-place
        kept_dirs: List[str] = []
        for d in sorted(dirnames):
            if d in IGNORED_DIRS or d.startswith("."):
                continue
            cand_rel = d if rel_dir == "." else f"{rel_dir}/{d}"
            if matches_any_pattern(cand_rel, all_excludes):
                continue
            kept_dirs.append(d)
        dirnames[:] = kept_dirs

        for fname in sorted(filenames):
            ext = Path(fname).suffix.lower()
            lang = EXTENSION_LANGUAGE.get(ext)
            if not lang:
                continue
            if allowed_langs is not None and lang not in allowed_langs:
                continue
            rel = fname if rel_dir == "." else f"{rel_dir}/{fname}"
            if matches_any_pattern(rel, all_excludes):
                continue
            if not include_tests and is_test_path(rel):
                continue
            found.append((rel, lang))

    return found


def _strip_common_root(rel_path: str, common_prefix: List[str]) -> List[str]:
    parts = rel_path.split("/")
    if common_prefix and parts[: len(common_prefix)] == common_prefix:
        trimmed = parts[len(common_prefix) :]
        if trimmed:
            return trimmed
    return parts


def _detect_common_source_prefix(paths: List[str]) -> List[str]:
    """Find a common wrapper prefix like `src/mypkg` when all files share it."""
    if not paths:
        return []
    split_dirs = [p.split("/")[:-1] for p in paths]
    if not all(split_dirs):
        return []
    prefix: List[str] = []
    for col in zip(*split_dirs):
        if len(set(col)) == 1:
            prefix.append(col[0])
        else:
            break
    # Keep at most 2 wrapper segments (e.g., src/axiomatic) so module names stay clean
    return prefix[:2]


def _assign_module_id(
    rel_path: str,
    common_prefix: List[str],
    mode: str,
    depth: int,
    has_subdirs: bool = True,
) -> str:
    parts = _strip_common_root(rel_path, common_prefix)
    stem = Path(parts[-1]).stem
    dirs = parts[:-1]

    if mode == "file":
        if stem in ("__init__", "index", "mod") and dirs:
            return "/".join(dirs)
        return "/".join(dirs + [stem]) if dirs else stem

    # Directory / package granularity at given depth:
    # Keep root files under `(root)` when subdirectories exist so root `utils.py` never collides with `utils/`
    if not dirs:
        if has_subdirs:
            return "(root)"
        return stem if stem not in ("__init__", "index", "mod") else "(root)"
    if len(dirs) <= depth:
        return "/".join(dirs)
    return "/".join(dirs[:depth])


def resolve_granularity(paths: List[str], level: str) -> Tuple[str, Dict[str, str]]:
    """Assign each rel_path to a logical DP/module_id and return (resolved_level_label, mapping)."""
    common_prefix = _detect_common_source_prefix(paths)
    has_subdirs = any(len(_strip_common_root(p, common_prefix)) > 1 for p in paths)

    if level == "file":
        return "file", {p: _assign_module_id(p, common_prefix, "file", 99, has_subdirs) for p in paths}

    if level == "dir":
        return "dir", {p: _assign_module_id(p, common_prefix, "dir", 99, has_subdirs) for p in paths}

    if level.startswith("depth:"):
        try:
            d = max(1, int(level.split(":", 1)[1]))
        except ValueError:
            d = 1
        return f"depth:{d}", {p: _assign_module_id(p, common_prefix, "dir", d, has_subdirs) for p in paths}

    # `auto` granularity: pick the sharpest resolution keeping matrix readable (<= 40 modules)
    if len(paths) <= 35:
        mapping = {p: _assign_module_id(p, common_prefix, "file", 99, has_subdirs) for p in paths}
        return "auto:file", mapping

    for d in (2, 1):
        mapping = {p: _assign_module_id(p, common_prefix, "dir", d, has_subdirs) for p in paths}
        unique_mods = set(mapping.values())
        if 3 <= len(unique_mods) <= 45:
            return f"auto:depth:{d}", mapping

    # Fallback: depth 1 or file
    mapping = {p: _assign_module_id(p, common_prefix, "dir", 1, has_subdirs) for p in paths}
    if len(set(mapping.values())) <= 1:
        mapping = {p: _assign_module_id(p, common_prefix, "file", 99, has_subdirs) for p in paths}
        return "auto:file", mapping
    return "auto:depth:1", mapping


def scan_repository(
    repo_root: Path,
    level: str = "auto",
    languages: Optional[Sequence[str]] = None,
    include_tests: bool = False,
    exclude_patterns: Sequence[str] = (),
) -> Tuple[str, List[SourceFile], List[DependencyEdge]]:
    """Scan all supported files in repo_root and return (granularity, source_files, module_edges)."""
    discovered = discover_source_files(
        repo_root,
        languages=languages,
        include_tests=include_tests,
        exclude_patterns=exclude_patterns,
    )
    if not discovered:
        return level, [], []

    all_paths = [p for p, _ in discovered]
    granularity, file_to_module = resolve_granularity(all_paths, level)

    source_files: List[SourceFile] = []
    for rel, lang in discovered:
        full_path = repo_root / rel
        try:
            text = full_path.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue
        mod_id = file_to_module[rel]
        if lang == "python":
            sf = extract_python_file(rel, text, mod_id)
        elif lang in ("typescript", "javascript"):
            sf = extract_ts_js_file(rel, text, mod_id, lang)
        elif lang == "go":
            sf = extract_go_file(rel, text, mod_id)
        elif lang == "rust":
            sf = extract_rust_file(rel, text, mod_id, include_tests=include_tests)
        else:
            sf = extract_polyglot_file(rel, text, mod_id, lang)
        source_files.append(sf)

    # Build language-specific resolution indexes
    all_files_set = {sf.rel_path for sf in source_files}
    py_files = [sf.rel_path for sf in source_files if sf.language == "python"]
    go_files = [sf.rel_path for sf in source_files if sf.language == "go"]
    rs_files = [sf.rel_path for sf in source_files if sf.language == "rust"]
    poly_files = [
        sf
        for sf in source_files
        if sf.language not in ("python", "typescript", "javascript", "go", "rust")
    ]

    py_index = build_python_index(py_files) if py_files else {}
    ts_base_url, ts_aliases = (
        load_tsconfig_aliases(repo_root)
        if any(sf.language in ("typescript", "javascript") for sf in source_files)
        else (None, {})
    )
    go_modules = load_go_modules(repo_root) if go_files else {}
    go_dir_index = build_go_dir_index(go_files) if go_files else {}
    rs_crates = load_rust_crates(repo_root) if rs_files else {}
    rs_mod_index, rs_file_to_crate = build_rust_index(rs_files, rs_crates) if rs_files else ({}, {})
    poly_index = build_polyglot_index(poly_files) if poly_files else {}

    # Resolve raw imports -> module-to-module dependency edges with exact evidence
    edge_evidences: Dict[Tuple[str, str], List[DependencyEvidence]] = defaultdict(list)
    edge_intrusive: Dict[Tuple[str, str], bool] = defaultdict(bool)
    edge_type_only: Dict[Tuple[str, str], bool] = {}

    for sf in source_files:
        for imp in sf.imports:
            if sf.language == "python":
                targets = resolve_python_import(sf.rel_path, imp, py_index)
            elif sf.language in ("typescript", "javascript"):
                targets = resolve_ts_js_import(
                    sf.rel_path, imp, all_files_set, ts_base_url, ts_aliases
                )
            elif sf.language == "go":
                targets = resolve_go_import(sf.rel_path, imp, go_modules, go_dir_index)
            elif sf.language == "rust":
                targets = resolve_rust_import(sf.rel_path, imp, rs_mod_index, rs_file_to_crate)
            else:
                targets = resolve_polyglot_import(
                    sf.rel_path, sf.language, imp, all_files_set, poly_index
                )

            is_intrusive = imp.is_wildcard or any(
                nm.startswith("_") and not (nm.startswith("__") and nm.endswith("__"))
                for nm in imp.imported_names
            )

            for tgt_rel in targets:
                tgt_mod = file_to_module.get(tgt_rel)
                if not tgt_mod or tgt_mod == sf.module_id:
                    continue
                pair = (sf.module_id, tgt_mod)
                edge_evidences[pair].append(
                    DependencyEvidence(
                        source_file=sf.rel_path,
                        target_file=tgt_rel,
                        line=imp.line,
                        raw_import=imp.raw_target,
                        kind=imp.kind,
                    )
                )
                if is_intrusive:
                    edge_intrusive[pair] = True
                prev_type = edge_type_only.get(pair, True)
                edge_type_only[pair] = prev_type and (imp.kind == "type_import")

    edges: List[DependencyEdge] = []
    for (src, dst), evs in sorted(edge_evidences.items()):
        # Deduplicate identical evidence lines
        unique_evs = list({(e.source_file, e.target_file, e.line, e.raw_import): e for e in evs}.values())
        unique_evs.sort(key=lambda e: (e.source_file, e.line, e.target_file))
        if edge_intrusive[(src, dst)]:
            strength = "intrusive"
        elif edge_type_only.get((src, dst), False):
            strength = "contract"
        elif len(unique_evs) >= 4:
            strength = "model"
        else:
            strength = "contract"
        edges.append(
            DependencyEdge(
                source=src,
                target=dst,
                weight=len(unique_evs),
                evidences=tuple(unique_evs),
                strength=strength,
                distance=tree_distance(src, dst),
            )
        )

    return granularity, source_files, edges
