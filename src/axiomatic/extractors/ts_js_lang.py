"""TypeScript / JavaScript extractor and tsconfig-aware import resolver."""

from __future__ import annotations

import json
import os
import posixpath
import re
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

from axiomatic.extractors.common import (
    IGNORED_DIRS,
    check_god_file_smell,
    count_lines,
    estimate_branch_complexity,
    is_test_path,
    line_number_at,
    strip_c_style_comments,
)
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
_REQUIRE_RE = re.compile(r"""\brequire\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)""")
_DYNAMIC_IMPORT_RE = re.compile(r"""\bimport\s*\(\s*['"](?P<path>[^'"]+)['"]\s*\)""")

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


def _extract_balanced_parens(text: str, open_idx: int) -> Optional[str]:
    """Scan forward from an opening `(` at open_idx and return inner text up to matching `)`."""
    depth = 1
    i = open_idx + 1
    n = min(len(text), open_idx + 1200)
    in_str: Optional[str] = None
    while i < n and depth > 0:
        ch = text[i]
        if in_str is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == in_str:
                in_str = None
        else:
            if ch in ("'", '"', "`"):
                in_str = ch
            elif ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    return text[open_idx + 1 : i]
        i += 1
    return None


def extract_ts_js_file(rel_path: str, text: str, module_id: str, language: str) -> SourceFile:
    """Extract imports, symbols, abstractness, complexity, and smells from TS/JS."""
    loc, blank, comment = count_lines(text, comment_prefix="//")
    cleaned = strip_c_style_comments(text)
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []
    seen_sites: Set[Tuple[str, int]] = set()

    for pat in (_ES_IMPORT_FROM_RE, _ES_EXPORT_FROM_RE):
        for m in pat.finditer(cleaned):
            raw_p = m.group("path")
            line = line_number_at(cleaned, m.start())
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
            line = line_number_at(cleaned, m.start())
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
        # Count top-level commas (ignore commas inside <...> or {...} or (...))
        depth = 0
        commas = 0
        for ch in raw_params:
            if ch in "({<[":
                depth += 1
            elif ch in ")}>]":
                depth = max(0, depth - 1)
            elif ch == "," and depth == 0:
                commas += 1
        pcount = commas + 1
        if pcount > max_params:
            max_params = pcount
        if pcount >= 6:
            smells.append(
                CodeSmell(
                    kind="high-arity-cop",
                    file=rel_path,
                    line=line_number_at(cleaned, m.start()),
                    symbol=fn_name,
                    detail=f"Function `{fn_name}` accepts {pcount} positional parameters (Connascence of Position); pass an options object.",
                    connascence_level="static",
                )
            )

    smells.extend(check_god_file_smell(rel_path, loc, complexity))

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
        max_function_complexity=complexity,
        max_param_count=max_params,
        imports=tuple(imports),
        smells=tuple(smells),
        is_test=is_test_path(rel_path),
    )


def _strip_jsonc_comments(raw: str) -> str:
    """Strip // and /* */ comments from JSONC while keeping string literals like https:// intact."""
    return _JSONC_TOKEN_RE.sub(lambda m: m.group(0) if m.group(0).startswith('"') else "", raw)


def load_tsconfig_aliases(repo_root: Path) -> Tuple[Optional[str], Dict[str, List[str]]]:
    """Read compilerOptions.baseUrl and paths from tsconfig.json / jsconfig.json."""
    for name in ("tsconfig.json", "jsconfig.json"):
        cfg_path = repo_root / name
        if not cfg_path.is_file():
            continue
        try:
            raw = _strip_jsonc_comments(cfg_path.read_text(encoding="utf-8", errors="ignore"))
            # Remove trailing commas common in JSONC tsconfig files
            raw = re.sub(r",\s*([}\]])", r"\1", raw)
            data = json.loads(raw)
            opts = data.get("compilerOptions", {})
            base_url = opts.get("baseUrl")
            paths = opts.get("paths", {})
            if isinstance(paths, dict):
                return base_url, {k: v for k, v in paths.items() if isinstance(v, list)}
            return base_url, {}
        except (OSError, ValueError):
            continue
    return None, {}


def _try_resolve_candidate(base: str, all_files_set: Set[str]) -> Optional[str]:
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


def _extract_pkg_entry(pkg_data: Dict[str, Any]) -> Optional[str]:
    """Extract preferred source entry path from package.json `exports`/`source`/`module`/`main`."""
    exports = pkg_data.get("exports")
    if isinstance(exports, str):
        return exports
    if isinstance(exports, dict):
        root_exp = exports.get(".", exports)
        if isinstance(root_exp, str):
            return root_exp
        if isinstance(root_exp, dict):
            for key in ("types", "import", "default", "require"):
                val = root_exp.get(key)
                if isinstance(val, str):
                    return val
                if isinstance(val, dict):
                    for sub_k in ("types", "import", "default", "require"):
                        if isinstance(val.get(sub_k), str):
                            return val[sub_k]
    for field_name in ("source", "module", "main"):
        val = pkg_data.get(field_name)
        if isinstance(val, str):
            return val
    return None


def load_js_workspace_packages(repo_root: Path) -> Dict[str, Tuple[str, Optional[str]]]:
    """Discover TS/JS monorepo workspace packages: package_name -> (pkg_rel_dir, entry_rel_path)."""
    packages: Dict[str, Tuple[str, Optional[str]]] = {}
    manifests: List[Path] = []
    for dirpath, dirnames, filenames in os.walk(repo_root):
        dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_DIRS and not d.startswith("."))
        if "package.json" in filenames:
            manifests.append(Path(dirpath) / "package.json")

    manifests.sort(key=lambda p: (len(p.relative_to(repo_root).parts), p.as_posix()))
    for pkg_json in manifests:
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
        # Skip root monorepo aggregator package.json that only declares `workspaces`
        if rel_dir == "" and ("workspaces" in data or data.get("private") is True):
            continue
        entry = _extract_pkg_entry(data)
        packages.setdefault(name.strip(), (rel_dir, entry))
    return packages


def _resolve_workspace_package(
    target: str,
    all_files_set: Set[str],
    workspace_packages: Dict[str, Tuple[str, Optional[str]]],
) -> Optional[str]:
    """Resolve `@scope/pkg` or `@scope/pkg/subpath` against discovered workspace packages."""
    if not workspace_packages:
        return None
    # Direct package root match
    if target in workspace_packages:
        pkg_dir, entry = workspace_packages[target]
        cands: List[str] = []
        if entry:
            clean_entry = entry[2:] if entry.startswith("./") else entry.lstrip("/")
            # Map dist/build outputs back to src/ when package.json points to compiled dist/
            if clean_entry.startswith(("dist/", "build/", "lib/")):
                rest = clean_entry.split("/", 1)[1]
                cands.append(posixpath.join(pkg_dir, "src", rest))
            cands.append(posixpath.join(pkg_dir, clean_entry))
        cands.extend([posixpath.join(pkg_dir, "src", "index"), posixpath.join(pkg_dir, "src"), pkg_dir])
        for cand in cands:
            hit = _try_resolve_candidate(cand, all_files_set)
            if hit:
                return hit
        return None

    # Subpath import `@scope/pkg/foo/bar` or `pkg/foo/bar`
    for pkg_name, (pkg_dir, _) in workspace_packages.items():
        if target.startswith(pkg_name + "/"):
            sub = target[len(pkg_name) + 1 :]
            for cand in (posixpath.join(pkg_dir, "src", sub), posixpath.join(pkg_dir, sub)):
                hit = _try_resolve_candidate(cand, all_files_set)
                if hit:
                    return hit
            return None
    return None


def resolve_ts_js_import(
    source_rel: str,
    raw_imp: RawImport,
    all_files_set: Set[str],
    *,
    base_url: Optional[str] = None,
    path_aliases: Optional[Dict[str, List[str]]] = None,
    workspace_packages: Optional[Dict[str, Tuple[str, Optional[str]]]] = None,
) -> List[str]:
    """Resolve relative, tsconfig alias, monorepo workspace, or baseUrl TS/JS imports."""
    target = raw_imp.raw_target
    if not target:
        return []
    aliases = path_aliases or {}

    # 1. Relative import
    if target.startswith("."):
        src_dir = posixpath.dirname(source_rel)
        joined = posixpath.join(src_dir, target) if src_dir else target
        hit = _try_resolve_candidate(joined, all_files_set)
        return [hit] if hit and hit != source_rel else []

    # 2. tsconfig path aliases (e.g. "@/*": ["src/*"])
    for pattern, replacements in aliases.items():
        if pattern.endswith("/*"):
            prefix = pattern[:-1]
            if target.startswith(prefix):
                rest = target[len(prefix) :]
                for rep in replacements:
                    rep_prefix = rep[:-1] if rep.endswith("/*") else rep
                    cand_base = posixpath.join(base_url or "", rep_prefix + rest)
                    hit = _try_resolve_candidate(cand_base, all_files_set)
                    if hit and hit != source_rel:
                        return [hit]
        elif target == pattern:
            for rep in replacements:
                cand_base = posixpath.join(base_url or "", rep)
                hit = _try_resolve_candidate(cand_base, all_files_set)
                if hit and hit != source_rel:
                    return [hit]

    # 3. Monorepo workspace packages (pnpm / yarn / npm workspaces)
    if workspace_packages:
        hit = _resolve_workspace_package(target, all_files_set, workspace_packages)
        if hit and hit != source_rel:
            return [hit]

    # 4. Common implicit alias `@/` -> `src/`
    if target.startswith("@/"):
        hit = _try_resolve_candidate("src/" + target[2:], all_files_set)
        if hit and hit != source_rel:
            return [hit]

    # 5. baseUrl resolution
    if base_url:
        hit = _try_resolve_candidate(posixpath.join(base_url, target), all_files_set)
        if hit and hit != source_rel:
            return [hit]

    return []
