"""TypeScript / JavaScript extractor and tsconfig-aware import resolver."""

from __future__ import annotations

import json
import os
import posixpath
import re
from functools import lru_cache
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Set, Tuple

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

_ES_IMPORT_FROM_RE = re.compile(
    r"""(?mx)
    ^[ \t]*import[ \t]+
    (?:(?P<type_kw>type)[ \t]+)?
    (?:
        (?P<wild>\*)[ \t]+as[ \t]+[A-Za-z_$][\w$]*
        | \{[^;'"=`()]*\}
        | [A-Za-z_$][\w$]*(?:[ \t]*,[ \t]*(?:(?P<wild2>\*)[ \t]+as[ \t]+[A-Za-z_$][\w$]*|\{[^;'"=`()]*\}))?
    )
    \s+from\s*['"](?P<path>[^'"]+)['"]
    """
)
_ES_EXPORT_FROM_RE = re.compile(
    r"""(?mx)
    ^[ \t]*export[ \t]+
    (?:(?P<type_kw>type)[ \t]+)?
    (?:
        (?P<wild_reexport>\*)(?:[ \t]+as[ \t]+[A-Za-z_$][\w$]*)?
        | \{[^;'"=`()]*\}
    )
    \s+from\s*['"](?P<path>[^'"]+)['"]
    """
)
_SIDE_EFFECT_IMPORT_RE = re.compile(r"""(?m)^[ \t]*import[ \t]+['"](?P<path>[^'"]+)['"]""")
# `r(?<!\wr)equire` == `\brequire`, but literal-first so sre can prefix-scan (~9x faster).
_REQUIRE_RE = re.compile(r"""r(?<!\wr)equire\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)""")
_DYNAMIC_IMPORT_RE = re.compile(r"""i(?<!\wi)mport\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)""")

_EXPORT_DECL_RE = re.compile(
    r"""(?m)^[ \t]*export[ \t]+(?:default[ \t]+)?(?:declare[ \t]+)?(?:async[ \t]+)?"""
    r"""(?:function|class|abstract[ \t]+class|interface|type|enum|const|let|var)[ \t]+(\w+)?"""
)
_INTERNAL_DECL_RE = re.compile(
    r"""(?m)^[ \t]*(?!export\b)(?:async[ \t]+)?(?:function|class|abstract[ \t]+class|interface|type|enum)[ \t]+(\w+)"""
)
_ABSTRACT_RE = re.compile(r"""(?m)^[ \t]*(?:export[ \t]+)?(?:declare[ \t]+)?(?:interface|type[ \t]+\w+[ \t]*=|abstract[ \t]+class)\b""")
_CONCRETE_RE = re.compile(r"""(?m)^[ \t]*(?:export[ \t]+)?(?:default[ \t]+)?(?:async[ \t]+)?(?:function|class)\b""")
_FN_OPEN_RE = re.compile(
    r"""(?:function\s+(\w+)|(?:const|let|var)\s+(\w+)\s*=\s*(?:async\s*)?)\s*(?:<[^>]*>)?\s*\("""
)
_JSONC_TOKEN_RE = re.compile(r'"(?:\\.|[^"\\])*"|//[^\n]*|/\*[\s\S]*?\*/')
_TS_EXTENSIONS = (".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs")


_PAREN_SCAN_RE = re.compile(r"""[\\'"`()]""")
_PARAM_TOKEN_RE = re.compile(r"[({<\[)}>\],]")


def _extract_balanced_parens(text: str, open_idx: int) -> Optional[str]:
    """Scan forward from an opening `(` at open_idx and return inner text up to matching `)`.

    Visits only the characters that matter (quotes, backslashes, parens) via a C-level regex
    scan instead of stepping through every character in Python.
    """
    depth = 1
    n = min(len(text), open_idx + 1200)
    in_str: Optional[str] = None
    escaped_until = -1
    for m in _PAREN_SCAN_RE.finditer(text, open_idx + 1, n):
        i = m.start()
        if i < escaped_until:
            continue
        ch = text[i]
        if in_str is not None:
            if ch == "\\":
                if i + 1 < n:
                    escaped_until = i + 2
            elif ch == in_str:
                in_str = None
        elif ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth == 0:
                return text[open_idx + 1 : i]
        elif ch != "\\":
            in_str = ch
    return None


def _count_top_level_params(raw_params: str) -> int:
    """Top-level comma count + 1, ignoring commas nested inside (), {}, <> or []."""
    depth = 0
    commas = 0
    for ch in _PARAM_TOKEN_RE.findall(raw_params):
        if ch in "({<[":
            depth += 1
        elif ch == ",":
            if depth == 0:
                commas += 1
        elif depth:
            depth -= 1
    return commas + 1


def extract_ts_js_file(rel_path: str, text: str, module_id: str, language: str) -> SourceFile:
    """Extract imports, symbols, abstractness, complexity, and smells from TS/JS."""
    loc, blank, comment = count_lines(text, comment_prefix="//")
    cleaned = strip_c_style_comments(text)
    line_at = line_locator(cleaned)
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []
    seen_sites: Set[Tuple[str, int]] = set()

    for pat in (_ES_IMPORT_FROM_RE, _ES_EXPORT_FROM_RE):
        for m in pat.finditer(cleaned):
            raw_p = m.group("path")
            line = line_at(m.start())
            gd = m.groupdict()
            is_wild = bool(gd.get("wild") or gd.get("wild2") or gd.get("wild_reexport"))
            kind = "type_import" if gd.get("type_kw") else "import"
            if (raw_p, line) not in seen_sites:
                seen_sites.add((raw_p, line))
                imports.append(RawImport(raw_target=raw_p, line=line, kind=kind, is_wildcard=is_wild))
            if is_wild:
                smells.append(
                    CodeSmell(
                        kind="wildcard-import",
                        file=rel_path,
                        line=line,
                        symbol=raw_p,
                        detail=f"Wildcard import/re-export `{raw_p}` widens module interface.",
                        connascence_level="static",
                    )
                )
            if raw_p.count("../") >= 3:
                smells.append(
                    CodeSmell(
                        kind="deep-relative-import",
                        file=rel_path,
                        line=line,
                        symbol=raw_p,
                        detail=f"Deep traversal `{raw_p}` reaches across multiple module boundaries.",
                        connascence_level="structural",
                    )
                )

    for pat, kind in (
        (_SIDE_EFFECT_IMPORT_RE, "import"),
        (_REQUIRE_RE, "require"),
        (_DYNAMIC_IMPORT_RE, "import"),
    ):
        for m in pat.finditer(cleaned):
            raw_p = m.group("path")
            line = line_at(m.start())
            if (raw_p, line) not in seen_sites:
                seen_sites.add((raw_p, line))
                imports.append(RawImport(raw_target=raw_p, line=line, kind=kind))

    public_symbols = len(_EXPORT_DECL_RE.findall(cleaned))
    private_symbols = len(_INTERNAL_DECL_RE.findall(cleaned))
    abstract_symbols = len(_ABSTRACT_RE.findall(cleaned))
    concrete_symbols = max(0, len(_CONCRETE_RE.findall(cleaned)))
    complexity = estimate_branch_complexity(cleaned)

    max_params = 0
    for m in _FN_OPEN_RE.finditer(cleaned):
        fn_name = m.group(1) or m.group(2) or "<anonymous>"
        extracted = _extract_balanced_parens(cleaned, m.end() - 1)
        if not extracted:
            continue
        raw_params = extracted.strip()
        if not raw_params:
            continue
        pcount = _count_top_level_params(raw_params)
        if pcount > max_params:
            max_params = pcount
        if pcount >= 6:
            smells.append(
                CodeSmell(
                    kind="high-arity-cop",
                    file=rel_path,
                    line=line_at(m.start()),
                    symbol=fn_name,
                    detail=f"Function `{fn_name}` accepts {pcount} positional parameters (Connascence of Position); pass an options object.",
                    connascence_level="static",
                )
            )

    max_fn_cc = min(complexity, estimate_max_function_complexity(cleaned, language))
    smells.extend(check_god_file_smell(rel_path, loc, complexity, max_fn_complexity=max_fn_cc))

    return SourceFile(
        rel_path=rel_path,
        language=language,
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


def _strip_jsonc_comments(raw: str) -> str:
    """Strip // and /* */ comments from JSONC while keeping string literals like https:// intact."""
    return _JSONC_TOKEN_RE.sub(lambda m: m.group(0) if m.group(0).startswith('"') else "", raw)


def _parse_single_tsconfig(cfg_path: Path, depth: int = 0) -> Tuple[Optional[str], Dict[str, List[str]]]:
    """Read compilerOptions.baseUrl and paths from a tsconfig/jsconfig file (following 1-2 extends hops)."""
    if not cfg_path.is_file() or depth > 2:
        return None, {}
    try:
        raw = _strip_jsonc_comments(cfg_path.read_text(encoding="utf-8", errors="ignore"))
        raw = re.sub(r",\s*([}\]])", r"\1", raw)
        data = json.loads(raw)
    except (OSError, ValueError):
        return None, {}
    if not isinstance(data, dict):
        return None, {}

    parent_base: Optional[str] = None
    parent_paths: Dict[str, List[str]] = {}
    ext = data.get("extends")
    if isinstance(ext, str) and ext.startswith("."):
        ext_cand = (cfg_path.parent / ext).resolve()
        if not ext_cand.suffix:
            ext_cand = ext_cand.with_suffix(".json")
        parent_base, parent_paths = _parse_single_tsconfig(ext_cand, depth + 1)

    opts = data.get("compilerOptions", {})
    if not isinstance(opts, dict):
        return parent_base, parent_paths
    base_url = opts.get("baseUrl") if isinstance(opts.get("baseUrl"), str) else parent_base
    raw_paths = opts.get("paths")
    merged_paths = dict(parent_paths)
    if isinstance(raw_paths, dict):
        for k, v in raw_paths.items():
            if isinstance(v, list):
                merged_paths[k] = [str(x) for x in v]
    return base_url, merged_paths


def load_tsconfig_configs(
    repo_root: Path,
    manifests: Optional[Sequence[Path]] = None,
) -> Dict[str, Tuple[Optional[str], Dict[str, List[str]]]]:
    """Load all tsconfig.json / jsconfig.json files in repo_root keyed by relative directory."""
    if manifests is None:
        found: List[Path] = []
        for dirpath, dirnames, filenames in os.walk(repo_root):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS and not d.startswith("."))
            for nm in ("tsconfig.json", "jsconfig.json"):
                if nm in filenames:
                    found.append(Path(dirpath) / nm)
    else:
        found = list(manifests)

    # Prefer tsconfig.json over jsconfig.json in the same directory
    found.sort(key=lambda p: (p.name != "tsconfig.json", p.as_posix()))
    configs: Dict[str, Tuple[Optional[str], Dict[str, List[str]]]] = {}
    for cfg_path in found:
        rel_dir = cfg_path.parent.relative_to(repo_root).as_posix()
        key = "" if rel_dir == "." else rel_dir
        if key not in configs:
            configs[key] = _parse_single_tsconfig(cfg_path)
    return configs


def _try_resolve_candidate(base: str, all_files_set: Set[str]) -> Optional[str]:
    if base and "//" not in base and "/." not in base and not base.startswith(".") and not base.endswith("/"):
        norm = base  # already normal: no empty, `.` or `..` segments (normpath would return it as is)
    else:
        norm = posixpath.normpath(base)
    if norm == ".":
        norm = ""
    elif norm.startswith("./"):
        norm = norm[2:]
    if norm == ".." or norm.startswith("../"):
        return None
    if norm and norm in all_files_set:
        return norm
    # Handle TypeScript ESM convention importing `.js` that actually resolves to `.ts`/`.tsx`
    if norm:
        stem, ext = posixpath.splitext(norm)
        if ext in (".js", ".mjs", ".cjs", ".jsx"):
            for ts_ext in _TS_EXTENSIONS:
                cand = stem + ts_ext
                if cand in all_files_set:
                    return cand
        for ts_ext in _TS_EXTENSIONS:
            if (norm + ts_ext) in all_files_set:
                return norm + ts_ext
    for ts_ext in _TS_EXTENSIONS:
        idx = f"index{ts_ext}" if not norm else f"{norm}/index{ts_ext}"
        if idx in all_files_set:
            return idx
    return None


def make_candidate_resolver(all_files_set: Set[str]) -> Callable[[str], Optional[str]]:
    """Return a memoised `_try_resolve_candidate` bound to `all_files_set`.

    Many files import the same targets, so one scan repeats most candidate probes; only valid
    while `all_files_set` is not mutated.
    """
    memo: Dict[str, Optional[str]] = {}

    def resolve(base: str) -> Optional[str]:
        if base in memo:
            return memo[base]
        hit = memo[base] = _try_resolve_candidate(base, all_files_set)
        return hit

    return resolve


def _extract_export_target(val: Any) -> Optional[str]:
    if isinstance(val, str):
        return val
    if isinstance(val, dict):
        for key in ("types", "import", "default", "require"):
            sub = val.get(key)
            if isinstance(sub, str):
                return sub
            if isinstance(sub, dict):
                for sub_k in ("types", "import", "default", "require"):
                    if isinstance(sub.get(sub_k), str):
                        return sub[sub_k]
    return None


def _extract_pkg_exports(pkg_data: Dict[str, Any]) -> Tuple[Optional[str], Tuple[Tuple[str, str], ...]]:
    """Extract root entry and `./subpath` export mappings from package.json."""
    entry: Optional[str] = None
    subpaths: List[Tuple[str, str]] = []
    exports = pkg_data.get("exports")
    if isinstance(exports, str):
        entry = exports
    elif isinstance(exports, dict):
        root_exp = exports.get(".", exports)
        entry = _extract_export_target(root_exp)
        for k, v in exports.items():
            if isinstance(k, str) and k.startswith("./"):
                tgt = _extract_export_target(v)
                if tgt:
                    subpaths.append((k, tgt))
    if entry is None:
        for field_name in ("source", "module", "main"):
            val = pkg_data.get(field_name)
            if isinstance(val, str):
                entry = val
                break
    return entry, tuple(subpaths)


def load_js_workspace_packages(
    repo_root: Path,
    manifests: Optional[Sequence[Path]] = None,
) -> Dict[str, Tuple[str, Optional[str], Tuple[Tuple[str, str], ...]]]:
    """Discover TS/JS monorepo workspace packages: package_name -> (pkg_rel_dir, entry, subpaths)."""
    packages: Dict[str, Tuple[str, Optional[str], Tuple[Tuple[str, str], ...]]] = {}
    if manifests is None:
        found_manifests: List[Path] = []
        for dirpath, dirnames, filenames in os.walk(repo_root):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS and not d.startswith("."))
            if "package.json" in filenames:
                found_manifests.append(Path(dirpath) / "package.json")
    else:
        found_manifests = list(manifests)

    found_manifests.sort(key=lambda p: (len(p.relative_to(repo_root).parts), p.as_posix()))
    for pkg_json in found_manifests:
        rel_dir = pkg_json.parent.relative_to(repo_root).as_posix()
        if rel_dir == ".":
            rel_dir = ""
        try:
            data = json.loads(pkg_json.read_text(encoding="utf-8", errors="ignore"))
        except (OSError, ValueError):
            continue
        if not isinstance(data, dict):
            continue
        name = data.get("name")
        if not isinstance(name, str) or not name.strip():
            continue
        if rel_dir == "" and ("workspaces" in data or data.get("private") is True):
            continue
        entry, subpaths = _extract_pkg_exports(data)
        packages.setdefault(name.strip(), (rel_dir, entry, subpaths))
    return packages


def _append_dist_src_cands(pkg_dir: str, entry: str, cands: List[str]) -> None:
    clean = entry[2:] if entry.startswith("./") else entry.lstrip("/")
    if clean.startswith(("dist/", "build/", "lib/")):
        rest = clean.split("/", 1)[1]
        cands.append(posixpath.join(pkg_dir, "src", rest))
    cands.append(posixpath.join(pkg_dir, clean))


def _resolve_workspace_package(
    target: str,
    resolve_candidate: Callable[[str], Optional[str]],
    workspace_packages: Dict[str, Tuple[Any, ...]],
) -> Optional[str]:
    """Resolve `@scope/pkg` or `@scope/pkg/subpath` against discovered workspace packages."""
    if not workspace_packages:
        return None
    if target in workspace_packages:
        info = workspace_packages[target]
        pkg_dir, entry = info[0], info[1]
        cands: List[str] = []
        if entry:
            _append_dist_src_cands(pkg_dir, entry, cands)
        cands.extend([posixpath.join(pkg_dir, "src", "index"), posixpath.join(pkg_dir, "src"), pkg_dir])
        for cand in cands:
            hit = resolve_candidate(cand)
            if hit:
                return hit
        return None

    for pkg_name, info in workspace_packages.items():
        if target.startswith(pkg_name + "/"):
            pkg_dir = info[0]
            subpaths = info[2] if len(info) > 2 else ()
            sub = target[len(pkg_name) + 1 :]
            sub_key = f"./{sub}"
            cands = []
            for pat, exp_tgt in subpaths:
                if pat == sub_key:
                    _append_dist_src_cands(pkg_dir, exp_tgt, cands)
                elif "*" in pat:
                    pre, suf = pat.split("*", 1)
                    if len(sub_key) >= len(pre) + len(suf) and sub_key.startswith(pre) and sub_key.endswith(suf):
                        mid = sub_key[len(pre) : len(sub_key) - len(suf) if suf else len(sub_key)]
                        _append_dist_src_cands(pkg_dir, exp_tgt.replace("*", mid, 1), cands)
            cands.extend([posixpath.join(pkg_dir, "src", sub), posixpath.join(pkg_dir, sub)])
            for cand in cands:
                hit = resolve_candidate(cand)
                if hit:
                    return hit
            return None
    return None


@lru_cache(maxsize=8192)
def _ancestor_dirs(rel_path: str) -> Tuple[str, ...]:
    """Return ancestor POSIX directories from deepest parent down to '' (repo root)."""
    cur = posixpath.dirname(rel_path)
    out: List[str] = []
    while cur and cur != ".":
        out.append(cur)
        nxt = posixpath.dirname(cur)
        if nxt == cur:
            break
        cur = nxt
    out.append("")
    return tuple(out)


def _match_tsconfig_in_dir(
    target: str,
    cfg_dir: str,
    base_url: Optional[str],
    aliases: Dict[str, List[str]],
    resolve_candidate: Callable[[str], Optional[str]],
) -> Optional[str]:
    anchor = posixpath.join(cfg_dir, base_url) if (cfg_dir and base_url) else (cfg_dir or base_url or "")
    for pattern, replacements in aliases.items():
        if pattern.endswith("/*"):
            prefix = pattern[:-1]
            if target.startswith(prefix):
                rest = target[len(prefix) :]
                for rep in replacements:
                    rep_prefix = rep[:-1] if rep.endswith("/*") else rep
                    hit = resolve_candidate(posixpath.join(anchor, rep_prefix + rest))
                    if hit:
                        return hit
        elif target == pattern:
            for rep in replacements:
                hit = resolve_candidate(posixpath.join(anchor, rep))
                if hit:
                    return hit
    if base_url is not None:
        hit = resolve_candidate(posixpath.join(anchor, target))
        if hit:
            return hit
    return None


def resolve_ts_js_import(
    source_rel: str,
    raw_imp: RawImport,
    resolve_candidate: Callable[[str], Optional[str]],
    *,
    tsconfig_configs: Optional[Dict[str, Tuple[Optional[str], Dict[str, List[str]]]]] = None,
    workspace_packages: Optional[Dict[str, Tuple[str, Optional[str]]]] = None,
) -> List[str]:
    """Resolve relative, nearest-tsconfig alias, monorepo workspace, or `@/` TS/JS imports.

    `resolve_candidate` maps a repo-relative base path to an existing file (see `make_candidate_resolver`).
    """
    target = raw_imp.raw_target
    if not target:
        return []

    # 1. Relative import
    if target.startswith("."):
        src_dir = posixpath.dirname(source_rel)
        joined = posixpath.join(src_dir, target) if src_dir else target
        hit = resolve_candidate(joined)
        return [hit] if hit and hit != source_rel else []

    # 2. Nearest-ancestor tsconfig.json / jsconfig.json path aliases & baseUrl
    ancestors = _ancestor_dirs(source_rel)
    if tsconfig_configs:
        for anc in ancestors:
            cfg = tsconfig_configs.get(anc)
            if cfg is None:
                continue
            hit = _match_tsconfig_in_dir(target, anc, cfg[0], cfg[1], resolve_candidate)
            if hit and hit != source_rel:
                return [hit]

    # 3. Monorepo workspace packages (pnpm / yarn / npm workspaces)
    if workspace_packages:
        hit = _resolve_workspace_package(target, resolve_candidate, workspace_packages)
        if hit and hit != source_rel:
            return [hit]

    # 4. Implicit `@/` convention (package-local `src/` or package root first, then repo `src/`)
    if target.startswith("@/"):
        sub = target[2:]
        for anc in ancestors:
            for cand in (posixpath.join(anc, "src", sub), posixpath.join(anc, sub)):
                hit = resolve_candidate(cand)
                if hit and hit != source_rel:
                    return [hit]

    return []
