"""Unified multi-language codebase scanner with incremental cache and parallel extraction."""

from __future__ import annotations

import os
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.extractors.cache import ExtractionCache
from axiomatic.extractors.common import (
    EXTENSION_LANGUAGE,
    IGNORED_DIRS,
    LANGUAGE_ALIASES,
    is_test_path,
    load_gitignore_patterns,
    matches_any_pattern,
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
    load_js_workspace_packages,
    load_tsconfig_configs,
    resolve_ts_js_import,
)
from axiomatic.models import DependencyEdge, DependencyEvidence, SourceFile, tree_distance

_PARALLEL_THRESHOLD = 150


@dataclass(frozen=True)
class _RepoWalkResult:
    source_files: List[Tuple[str, str]]
    tsconfig_paths: List[Path]
    package_json_paths: List[Path]
    cargo_toml_paths: List[Path]
    go_mod_paths: List[Path]


def _walk_repository(
    repo_root: Path,
    languages: Optional[Sequence[str]] = None,
    include_tests: bool = False,
    exclude_patterns: Sequence[str] = (),
) -> _RepoWalkResult:
    """Single-pass directory walk collecting both source files and workspace manifests."""
    allowed_langs: Optional[Set[str]] = None
    if languages:
        allowed_langs = set()
        for lang in languages:
            key = lang.lower().strip()
            allowed_langs.update(LANGUAGE_ALIASES.get(key, {key}))

    gi_patterns = load_gitignore_patterns(repo_root)
    all_excludes = list(gi_patterns) + list(exclude_patterns)
    found: List[Tuple[str, str]] = []
    tsconfigs: List[Path] = []
    pkg_jsons: List[Path] = []
    cargos: List[Path] = []
    gomods: List[Path] = []

    for dirpath, dirnames, filenames in os.walk(repo_root):
        dpath = Path(dirpath)
        rel_dir = dpath.relative_to(repo_root).as_posix()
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
            if fname in ("tsconfig.json", "jsconfig.json"):
                tsconfigs.append(dpath / fname)
            elif fname == "package.json":
                pkg_jsons.append(dpath / fname)
            elif fname == "Cargo.toml":
                cargos.append(dpath / fname)
            elif fname == "go.mod":
                gomods.append(dpath / fname)

            ext = Path(fname).suffix.lower()
            lang = EXTENSION_LANGUAGE.get(ext)
            if not lang or (allowed_langs is not None and lang not in allowed_langs):
                continue
            rel = fname if rel_dir == "." else f"{rel_dir}/{fname}"
            if matches_any_pattern(rel, all_excludes):
                continue
            if not include_tests and is_test_path(rel):
                continue
            found.append((rel, lang))

    return _RepoWalkResult(
        source_files=found,
        tsconfig_paths=tsconfigs,
        package_json_paths=pkg_jsons,
        cargo_toml_paths=cargos,
        go_mod_paths=gomods,
    )


def _strip_common_root(rel_path: str, common_prefix: List[str]) -> List[str]:
    parts = rel_path.split("/")
    if common_prefix and parts[: len(common_prefix)] == common_prefix:
        trimmed = parts[len(common_prefix) :]
        if trimmed:
            return trimmed
    return parts


def _detect_common_source_prefix(paths: List[str]) -> List[str]:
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

    if len(paths) <= 35:
        return "auto:file", {p: _assign_module_id(p, common_prefix, "file", 99, has_subdirs) for p in paths}

    for d in (2, 1):
        mapping = {p: _assign_module_id(p, common_prefix, "dir", d, has_subdirs) for p in paths}
        if 3 <= len(set(mapping.values())) <= 45:
            return f"auto:depth:{d}", mapping

    mapping = {p: _assign_module_id(p, common_prefix, "dir", 1, has_subdirs) for p in paths}
    if len(set(mapping.values())) <= 1:
        return "auto:file", {p: _assign_module_id(p, common_prefix, "file", 99, has_subdirs) for p in paths}
    return "auto:depth:1", mapping


def _extract_single_worker(
    task: Tuple[str, str, str, str, bool],
) -> Optional[Tuple[str, int, int, SourceFile]]:
    """Top-level picklable worker for parallel multi-core file extraction."""
    root_str, rel, lang, mod_id, include_tests = task
    full_path = Path(root_str) / rel
    try:
        st = full_path.stat()
        text = full_path.read_text(encoding="utf-8", errors="ignore")
    except OSError:
        return None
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
    return (rel, st.st_mtime_ns, st.st_size, sf)


def _extract_batch_worker(
    tasks: List[Tuple[str, str, str, str, bool]],
) -> List[Tuple[str, int, int, SourceFile]]:
    results: List[Tuple[str, int, int, SourceFile]] = []
    for t in tasks:
        item = _extract_single_worker(t)
        if item is not None:
            results.append(item)
    return results


def _extract_source_files(
    repo_root: Path,
    discovered: Sequence[Tuple[str, str]],
    file_to_module: Dict[str, str],
    include_tests: bool,
    use_cache: bool,
) -> List[SourceFile]:
    """Extract SourceFiles using incremental cache and multi-core batching on large repos."""
    cache = ExtractionCache(repo_root, enabled=use_cache)
    cached_by_rel: Dict[str, SourceFile] = {}
    uncached_tasks: List[Tuple[str, str, str, str, bool]] = []
    root_str = str(repo_root)

    for rel, lang in discovered:
        mod_id = file_to_module[rel]
        if use_cache:
            try:
                st = (repo_root / rel).stat()
            except OSError:
                continue
            hit = cache.get(rel, st.st_mtime_ns, st.st_size, include_tests, mod_id)
            if hit is not None:
                cached_by_rel[rel] = hit
                continue
        uncached_tasks.append((root_str, rel, lang, mod_id, include_tests))

    extracted_items: List[Tuple[str, int, int, SourceFile]] = []
    if len(uncached_tasks) >= _PARALLEL_THRESHOLD:
        workers = min(os.cpu_count() or 4, 8)
        chunk_size = max(16, (len(uncached_tasks) + workers * 2 - 1) // (workers * 2))
        batches = [
            uncached_tasks[i : i + chunk_size]
            for i in range(0, len(uncached_tasks), chunk_size)
        ]
        try:
            with ProcessPoolExecutor(max_workers=workers) as pool:
                for batch_res in pool.map(_extract_batch_worker, batches):
                    extracted_items.extend(batch_res)
        except (OSError, PermissionError):
            for task in uncached_tasks:
                res = _extract_single_worker(task)
                if res is not None:
                    extracted_items.append(res)
    else:
        for task in uncached_tasks:
            res = _extract_single_worker(task)
            if res is not None:
                extracted_items.append(res)

    for rel, mtime_ns, size, sf in extracted_items:
        cached_by_rel[rel] = sf
        cache.put(rel, mtime_ns, size, include_tests, sf)

    cache.save()
    return [cached_by_rel[rel] for rel, _ in discovered if rel in cached_by_rel]


@dataclass(frozen=True)
class _ResolutionIndexes:
    all_files_set: Set[str]
    py_index: Dict[str, str]
    ts_configs: Dict[str, Tuple[Optional[str], Dict[str, List[str]]]]
    js_workspaces: Dict[str, Tuple[str, Optional[str]]]
    go_modules: Dict[str, str]
    go_dir_index: Dict[str, str]
    rs_mod_index: Dict[str, str]
    rs_file_to_crate: Dict[str, str]
    poly_index: Dict[str, str]


def _build_resolution_indexes(
    repo_root: Path,
    source_files: Sequence[SourceFile],
    walk: _RepoWalkResult,
) -> _ResolutionIndexes:
    all_files_set = {sf.rel_path for sf in source_files}
    py_files = [sf.rel_path for sf in source_files if sf.language == "python"]
    has_ts_js = any(sf.language in ("typescript", "javascript") for sf in source_files)
    go_files = [sf.rel_path for sf in source_files if sf.language == "go"]
    rs_files = [sf.rel_path for sf in source_files if sf.language == "rust"]
    poly_files = [
        sf
        for sf in source_files
        if sf.language not in ("python", "typescript", "javascript", "go", "rust")
    ]

    ts_configs = load_tsconfig_configs(repo_root, walk.tsconfig_paths) if has_ts_js else {}
    js_workspaces = load_js_workspace_packages(repo_root, walk.package_json_paths) if has_ts_js else {}
    rs_crates = load_rust_crates(repo_root, walk.cargo_toml_paths) if rs_files else {}
    rs_mod_index, rs_file_to_crate = build_rust_index(rs_files, rs_crates) if rs_files else ({}, {})

    return _ResolutionIndexes(
        all_files_set=all_files_set,
        py_index=build_python_index(py_files) if py_files else {},
        ts_configs=ts_configs,
        js_workspaces=js_workspaces,
        go_modules=load_go_modules(repo_root, walk.go_mod_paths) if go_files else {},
        go_dir_index=build_go_dir_index(go_files) if go_files else {},
        rs_mod_index=rs_mod_index,
        rs_file_to_crate=rs_file_to_crate,
        poly_index=build_polyglot_index(poly_files) if poly_files else {},
    )


def _resolve_file_import(sf: SourceFile, imp_idx: int, idx: _ResolutionIndexes) -> List[str]:
    imp = sf.imports[imp_idx]
    if sf.language == "python":
        return resolve_python_import(sf.rel_path, imp, idx.py_index)
    if sf.language in ("typescript", "javascript"):
        return resolve_ts_js_import(
            sf.rel_path,
            imp,
            idx.all_files_set,
            tsconfig_configs=idx.ts_configs,
            workspace_packages=idx.js_workspaces,
        )
    if sf.language == "go":
        return resolve_go_import(sf.rel_path, imp, idx.go_modules, idx.go_dir_index)
    if sf.language == "rust":
        return resolve_rust_import(sf.rel_path, imp, idx.rs_mod_index, idx.rs_file_to_crate)
    return resolve_polyglot_import(sf.rel_path, sf.language, imp, idx.all_files_set, idx.poly_index)


def _resolve_module_edges(
    source_files: Sequence[SourceFile],
    file_to_module: Dict[str, str],
    idx: _ResolutionIndexes,
) -> List[DependencyEdge]:
    edge_evidences: Dict[Tuple[str, str], List[DependencyEvidence]] = defaultdict(list)
    edge_intrusive: Dict[Tuple[str, str], bool] = defaultdict(bool)
    edge_type_only: Dict[Tuple[str, str], bool] = {}

    for sf in source_files:
        for i, imp in enumerate(sf.imports):
            targets = _resolve_file_import(sf, i, idx)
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
                edge_type_only[pair] = edge_type_only.get(pair, True) and (imp.kind == "type_import")

    edges: List[DependencyEdge] = []
    for (src, dst), evs in sorted(edge_evidences.items()):
        unique_evs = list({(e.source_file, e.target_file, e.line, e.raw_import): e for e in evs}.values())
        unique_evs.sort(key=lambda e: (e.source_file, e.line, e.target_file))
        strength = (
            "intrusive"
            if edge_intrusive[(src, dst)]
            else ("contract" if edge_type_only.get((src, dst), False) or len(unique_evs) < 4 else "model")
        )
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
    return edges


def scan_repository(
    repo_root: Path,
    *,
    level: str = "auto",
    languages: Optional[Sequence[str]] = None,
    include_tests: bool = False,
    exclude_patterns: Sequence[str] = (),
    use_cache: bool = True,
) -> Tuple[str, List[SourceFile], List[DependencyEdge]]:
    """Scan all supported files in repo_root and return (granularity, source_files, module_edges)."""
    walk = _walk_repository(
        repo_root,
        languages=languages,
        include_tests=include_tests,
        exclude_patterns=exclude_patterns,
    )
    discovered = walk.source_files
    if not discovered:
        return level, [], []

    granularity, file_to_module = resolve_granularity([p for p, _ in discovered], level)
    source_files = _extract_source_files(repo_root, discovered, file_to_module, include_tests, use_cache)
    idx = _build_resolution_indexes(repo_root, source_files, walk)
    edges = _resolve_module_edges(source_files, file_to_module, idx)
    return granularity, source_files, edges
