"""Unified multi-language codebase scanner with incremental cache and parallel extraction."""

from __future__ import annotations

import importlib
import multiprocessing
import os
from collections import defaultdict
from concurrent.futures import ProcessPoolExecutor
from concurrent.futures.process import BrokenProcessPool
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.extractors.cache import ExtractionCache
from axiomatic.extractors.common import (
    EXTENSION_LANGUAGE,
    IGNORED_DIRS,
    LANGUAGE_ALIASES,
    compile_path_matcher,
    is_test_path,
    load_gitignore_patterns,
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
    build_rust_file_mod_keys,
    build_rust_index,
    extract_rust_file,
    load_rust_crates,
    resolve_rust_import,
)
from axiomatic.extractors.ts_js_lang import (
    extract_ts_js_file,
    load_js_workspace_packages,
    load_tsconfig_configs,
    make_candidate_resolver,
    resolve_ts_js_import,
)
from axiomatic.models import CodeSmell, DependencyEdge, DependencyEvidence, RawImport, SourceFile, tree_distance

_MANIFEST_NAMES: Dict[str, str] = {
    "tsconfig.json": "tsconfig",
    "jsconfig.json": "tsconfig",
    "package.json": "package",
    "Cargo.toml": "cargo",
    "go.mod": "gomod",
}


@dataclass(frozen=True)
class _RepoWalkResult:
    source_files: List[Tuple[str, str]]
    tsconfig_paths: List[Path]
    package_json_paths: List[Path]
    cargo_toml_paths: List[Path]
    go_mod_paths: List[Path]


def _suffix(name: str) -> str:
    """`PurePath(name).suffix` for a bare file name, without constructing a Path."""
    i = name.rfind(".")
    return name[i:] if 0 < i < len(name) - 1 else ""


def _stem(name: str) -> str:
    """`PurePath(name).stem` for a bare file name, without constructing a Path."""
    i = name.rfind(".")
    return name[:i] if 0 < i < len(name) - 1 else name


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
        for requested in languages:
            key = requested.lower().strip()
            allowed_langs.update(LANGUAGE_ALIASES.get(key, {key}))

    is_excluded = compile_path_matcher(list(load_gitignore_patterns(repo_root)) + list(exclude_patterns))
    found: List[Tuple[str, str]] = []
    manifests: Dict[str, List[Path]] = {name: [] for name in _MANIFEST_NAMES.values()}
    root_str = str(repo_root)
    root_prefix_len = len(os.path.join(root_str, ""))

    for dirpath, dirnames, filenames in os.walk(root_str):
        rel_dir = "." if dirpath == root_str else dirpath[root_prefix_len:].replace(os.sep, "/")
        rel_prefix = "" if rel_dir == "." else rel_dir + "/"
        dirnames[:] = [
            d
            for d in sorted(dirnames)
            if d not in IGNORED_DIRS and not d.startswith(".") and not is_excluded(rel_prefix + d, True)
        ]

        for fname in sorted(filenames):
            manifest_kind = _MANIFEST_NAMES.get(fname)
            if manifest_kind is not None:
                manifests[manifest_kind].append(Path(dirpath, fname))

            lang = EXTENSION_LANGUAGE.get(_suffix(fname).lower())
            if not lang or (allowed_langs is not None and lang not in allowed_langs):
                continue
            rel = rel_prefix + fname
            if is_excluded(rel, True):  # parent dirs were tested before the walk descended
                continue
            if not include_tests and is_test_path(rel):
                continue
            found.append((rel, lang))

    return _RepoWalkResult(
        source_files=found,
        tsconfig_paths=manifests["tsconfig"],
        package_json_paths=manifests["package"],
        cargo_toml_paths=manifests["cargo"],
        go_mod_paths=manifests["gomod"],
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
    stem = _stem(parts[-1])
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


# A task is (rel_path, language, module_id); a batch shares (root_str, include_tests).
_Task = Tuple[str, str, str]
_Batch = Tuple[str, bool, List[_Task]]
_Extracted = Tuple[str, int, int, SourceFile]


def _read_source(full_path: str) -> Optional[Tuple[str, int, int]]:
    """Return (text, mtime_ns, size) with one open + fstat + bulk read.

    Byte-for-byte equal to `Path.stat()` + `Path.read_text(encoding="utf-8", errors="ignore")`:
    UTF-8 decoding with dropped invalid bytes, then universal-newline translation.
    """
    try:
        with open(full_path, "rb") as fh:
            st = os.fstat(fh.fileno())
            raw = fh.read()
    except OSError:
        return None
    text = raw.decode("utf-8", "ignore")
    if "\r" in text:
        text = text.replace("\r\n", "\n").replace("\r", "\n")
    return text, st.st_mtime_ns, st.st_size


def _extract_one(root_str: str, include_tests: bool, task: _Task) -> Optional[_Extracted]:
    rel, lang, mod_id = task
    read = _read_source(os.path.join(root_str, rel))
    if read is None:
        return None
    text, mtime_ns, size = read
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
    return (rel, mtime_ns, size, sf)


def _extract_batch_worker(batch: _Batch) -> List[_Extracted]:
    """Top-level picklable worker: extract one batch of files inside a pool process."""
    root_str, include_tests, tasks = batch
    results: List[_Extracted] = []
    for task in tasks:
        item = _extract_one(root_str, include_tests, task)
        if item is not None:
            results.append(item)
    return results


# Spawning the pool costs ~0.13 s (interpreter start + importing axiomatic in every worker), so it
# only pays off past ~0.2 s of serial work. Measured serial cost per KiB: Python (C-level `ast`)
# ~0.03 ms; regex-based TS/JS/Go/Rust/polyglot extractors ~0.2 ms, hence the 4x weight.
_PARALLEL_MIN_WORK = 2 * 1024 * 1024
_NON_PYTHON_WORK_WEIGHT = 4
# At or above this many files the pool is always worth it; skip stat()-ing every file for sizes.
_PARALLEL_ALWAYS_FILES = 2000
_MAX_WORKERS = 16  # bounds per-worker RSS; >8 workers measured no faster on a 10-core machine
_BATCHES_PER_WORKER = 4


def _plan_batches(tasks: List[_Task], sizes: Optional[List[int]], workers: int) -> List[List[_Task]]:
    """Split tasks into ~workers*_BATCHES_PER_WORKER batches for dynamic load balancing.

    With known sizes, files are dealt largest-first into byte-balanced batches so one huge file
    gets its own batch instead of serialising its neighbours behind it.
    """
    target = workers * _BATCHES_PER_WORKER
    if sizes is None:
        step = max(8, -(-len(tasks) // target))
        return [tasks[i : i + step] for i in range(0, len(tasks), step)]
    budget = max(1, sum(sizes) // target)
    batches: List[List[_Task]] = []
    cur: List[_Task] = []
    cur_bytes = 0
    for size, task in sorted(zip(sizes, tasks), key=lambda st: -st[0]):
        cur.append(task)
        cur_bytes += size
        if cur_bytes >= budget:
            batches.append(cur)
            cur, cur_bytes = [], 0
    if cur:
        batches.append(cur)
    return batches


def _file_sizes(root_str: str, tasks: List[_Task]) -> List[int]:
    sizes: List[int] = []
    for rel, _, _ in tasks:
        try:
            sizes.append(os.stat(os.path.join(root_str, rel)).st_size)
        except OSError:
            sizes.append(0)
    return sizes


def _available_cpus() -> int:
    sched_getaffinity = getattr(os, "sched_getaffinity", None)
    if sched_getaffinity is not None:
        return len(sched_getaffinity(0))  # honours container / taskset CPU limits on Linux
    return os.cpu_count() or 1


_NATIVE_EXTRACTOR_LOADED = False
_NATIVE_EXTRACTOR_MOD: Optional[Any] = None
_RAYON_ACTIVE = False


def _load_native_extractor() -> Optional[Any]:
    global _NATIVE_EXTRACTOR_LOADED, _NATIVE_EXTRACTOR_MOD
    if os.environ.get("AXIOMATIC_DISABLE_NATIVE", "").strip().lower() in ("1", "true", "yes"):
        return None
    if not _NATIVE_EXTRACTOR_LOADED:
        _NATIVE_EXTRACTOR_LOADED = True
        try:
            _NATIVE_EXTRACTOR_MOD = importlib.import_module("axiomatic._native")
        except Exception:
            _NATIVE_EXTRACTOR_MOD = None
    return _NATIVE_EXTRACTOR_MOD


def _extract_native_batch(
    nat: Any,
    root_str: str,
    include_tests: bool,
    tasks: List[_Task],
) -> List[_Extracted]:
    global _RAYON_ACTIVE
    if len(tasks) >= 16:
        _RAYON_ACTIVE = True
    raw_items = nat.extract_files_batch(root_str, include_tests, tasks)
    out: List[_Extracted] = []
    for rel, mtime_ns, size, f_tup in raw_items:
        f_rel, lang, mod_id, metrics, raw_imports, raw_smells, is_test = f_tup
        loc, blank, comment, pub_s, priv_s, abst_s, conc_s, cc, max_fn_cc, max_params = metrics
        imports = (
            tuple(
                RawImport(raw_target=rt, line=ln, kind=kd, is_wildcard=iw, imported_names=tuple(nms))
                for rt, ln, kd, iw, nms in raw_imports
            )
            if raw_imports
            else ()
        )
        smells = (
            tuple(
                CodeSmell(kind=kd, file=fl, line=ln, symbol=sym, detail=det, connascence_level=lvl)
                for kd, fl, ln, sym, det, lvl in raw_smells
            )
            if raw_smells
            else ()
        )
        sf = SourceFile(
            rel_path=f_rel,
            language=lang,
            module_id=mod_id,
            loc=loc,
            blank_lines=blank,
            comment_lines=comment,
            public_symbols=pub_s,
            private_symbols=priv_s,
            abstract_symbols=abst_s,
            concrete_symbols=conc_s,
            cyclomatic_complexity=cc,
            max_function_complexity=max_fn_cc,
            max_param_count=max_params,
            imports=imports,
            smells=smells,
            is_test=is_test,
        )
        out.append((rel, mtime_ns, size, sf))
    return out


def _run_python_extraction(
    root_str: str,
    include_tests: bool,
    tasks: List[_Task],
    sizes: Optional[List[int]],
) -> List[_Extracted]:
    """Extract tasks serially or on a process pool, depending on the estimated amount of work."""
    if not tasks:
        return []
    workers = min(_available_cpus(), _MAX_WORKERS)
    go_parallel = workers > 1 and len(tasks) >= _PARALLEL_ALWAYS_FILES
    if workers > 1 and 1 < len(tasks) < _PARALLEL_ALWAYS_FILES:
        if sizes is None:
            sizes = _file_sizes(root_str, tasks)
        work = sum(sz if task[1] == "python" else sz * _NON_PYTHON_WORK_WEIGHT for sz, task in zip(sizes, tasks))
        go_parallel = work >= _PARALLEL_MIN_WORK
    if go_parallel:
        batches = _plan_batches(tasks, sizes, workers)
        mp_ctx = multiprocessing.get_context("spawn") if _RAYON_ACTIVE else None
        try:
            with ProcessPoolExecutor(max_workers=min(workers, len(batches)), mp_context=mp_ctx) as pool:
                out: List[_Extracted] = []
                for batch_res in pool.map(_extract_batch_worker, [(root_str, include_tests, b) for b in batches]):
                    out.extend(batch_res)
                return out
        except (OSError, NotImplementedError, BrokenProcessPool):
            pass  # no usable multiprocessing here (sandbox, no sem_open, killed worker): run serially
    return _extract_batch_worker((root_str, include_tests, tasks))


def _run_extraction(
    root_str: str,
    include_tests: bool,
    tasks: List[_Task],
    sizes: Optional[List[int]],
) -> List[_Extracted]:
    """Extract tasks using native Rayon workers for non-Python files and stdlib AST for Python."""
    if not tasks:
        return []
    nat = _load_native_extractor()
    if nat is None:
        return _run_python_extraction(root_str, include_tests, tasks, sizes)
    py_tasks: List[_Task] = []
    py_sizes: Optional[List[int]] = [] if sizes is not None else None
    native_tasks: List[_Task] = []
    for i, task in enumerate(tasks):
        if task[1] == "python":
            py_tasks.append(task)
            if py_sizes is not None and sizes is not None:
                py_sizes.append(sizes[i])
        else:
            native_tasks.append(task)
    out: List[_Extracted] = []
    if native_tasks:
        out.extend(_extract_native_batch(nat, root_str, include_tests, native_tasks))
    if py_tasks:
        out.extend(_run_python_extraction(root_str, include_tests, py_tasks, py_sizes))
    return out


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
    uncached_tasks: List[_Task] = []
    uncached_sizes: Optional[List[int]] = [] if use_cache else None
    root_str = str(repo_root)

    for rel, lang in discovered:
        mod_id = file_to_module[rel]
        if uncached_sizes is not None:
            try:
                st = os.stat(os.path.join(root_str, rel))
            except OSError:
                continue
            hit = cache.get(rel, st.st_mtime_ns, st.st_size, include_tests, mod_id)
            if hit is not None:
                cached_by_rel[rel] = hit
                continue
            uncached_sizes.append(st.st_size)
        uncached_tasks.append((rel, lang, mod_id))

    for rel, mtime_ns, size, sf in _run_extraction(root_str, include_tests, uncached_tasks, uncached_sizes):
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
    ts_candidate_resolver: Callable[[str], Optional[str]]
    go_modules: Dict[str, str]
    go_dir_index: Dict[str, str]
    rs_mod_index: Dict[str, str]
    rs_file_to_crate: Dict[str, str]
    rs_file_mod_keys: Dict[str, str]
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
        ts_candidate_resolver=make_candidate_resolver(all_files_set),
        go_modules=load_go_modules(repo_root, walk.go_mod_paths) if go_files else {},
        go_dir_index=build_go_dir_index(go_files) if go_files else {},
        rs_mod_index=rs_mod_index,
        rs_file_to_crate=rs_file_to_crate,
        rs_file_mod_keys=build_rust_file_mod_keys(rs_mod_index),
        poly_index=build_polyglot_index(poly_files) if poly_files else {},
    )


def _make_file_import_resolver(sf: SourceFile, idx: _ResolutionIndexes) -> Callable[[RawImport], List[str]]:
    rel = sf.rel_path
    lang = sf.language
    if lang == "python":
        py_index = idx.py_index
        return lambda imp: resolve_python_import(rel, imp, py_index)
    if lang in ("typescript", "javascript"):
        ts_res = idx.ts_candidate_resolver
        ts_cfg = idx.ts_configs
        js_ws = idx.js_workspaces
        return lambda imp: resolve_ts_js_import(rel, imp, ts_res, tsconfig_configs=ts_cfg, workspace_packages=js_ws)
    if lang == "go":
        go_mods = idx.go_modules
        go_dirs = idx.go_dir_index
        return lambda imp: resolve_go_import(rel, imp, go_mods, go_dirs)
    if lang == "rust":
        rs_mod = idx.rs_mod_index
        rs_crate = idx.rs_file_to_crate
        rs_keys = idx.rs_file_mod_keys
        return lambda imp: resolve_rust_import(rel, imp, rs_mod, rs_crate, rs_keys)
    all_files = idx.all_files_set
    poly = idx.poly_index
    return lambda imp: resolve_polyglot_import(rel, lang, imp, all_files, poly)


def _is_intrusive_import(imp: RawImport) -> bool:
    if imp.is_wildcard:
        return True
    for nm in imp.imported_names:
        if nm.startswith("_") and not (nm.startswith("__") and nm.endswith("__")):
            return True
    return False


def _resolve_module_edges(
    source_files: Sequence[SourceFile],
    file_to_module: Dict[str, str],
    idx: _ResolutionIndexes,
) -> List[DependencyEdge]:
    # pair -> {(source_file, target_file, line, raw_import): kind}. The dict keeps first-seen order
    # and the last-seen kind, i.e. exactly what deduplicating a list of evidences through a dict did,
    # without materialising a frozen DependencyEvidence for every duplicate site.
    edge_sites: Dict[Tuple[str, str], Dict[Tuple[str, str, int, str], str]] = defaultdict(dict)
    edge_intrusive: Set[Tuple[str, str]] = set()
    edge_type_only: Dict[Tuple[str, str], bool] = {}

    for sf in source_files:
        if not sf.imports:
            continue
        src_mod = sf.module_id
        src_rel = sf.rel_path
        resolve_imp = _make_file_import_resolver(sf, idx)
        for imp in sf.imports:
            targets = resolve_imp(imp)
            if not targets:
                continue
            is_intrusive = _is_intrusive_import(imp)
            is_type = imp.kind == "type_import"
            imp_line = imp.line
            imp_raw = imp.raw_target
            imp_kind = imp.kind
            for tgt_rel in targets:
                tgt_mod = file_to_module.get(tgt_rel)
                if not tgt_mod or tgt_mod == src_mod:
                    continue
                pair = (src_mod, tgt_mod)
                edge_sites[pair][(src_rel, tgt_rel, imp_line, imp_raw)] = imp_kind
                if is_intrusive:
                    edge_intrusive.add(pair)
                edge_type_only[pair] = edge_type_only.get(pair, True) and is_type

    edges: List[DependencyEdge] = []
    for pair in sorted(edge_sites):
        site_map = edge_sites[pair]
        if len(site_map) == 1:
            (src_rel, tgt_rel, line, raw), kind = next(iter(site_map.items()))
            evidences: Tuple[DependencyEvidence, ...] = (
                DependencyEvidence(source_file=src_rel, target_file=tgt_rel, line=line, raw_import=raw, kind=kind),
            )
        else:
            sites = sorted(site_map.items(), key=lambda site: (site[0][0], site[0][2], site[0][1]))
            evidences = tuple(
                DependencyEvidence(source_file=src_rel, target_file=tgt_rel, line=line, raw_import=raw, kind=kind)
                for (src_rel, tgt_rel, line, raw), kind in sites
            )
        strength = (
            "intrusive"
            if pair in edge_intrusive
            else ("contract" if edge_type_only.get(pair, False) or len(evidences) < 4 else "model")
        )
        edges.append(
            DependencyEdge(
                source=pair[0],
                target=pair[1],
                weight=len(evidences),
                evidences=evidences,
                strength=strength,
                distance=tree_distance(pair[0], pair[1]),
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
