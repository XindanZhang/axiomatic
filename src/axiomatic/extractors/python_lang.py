"""AST-based Python extractor and intra-repository import resolver."""

from __future__ import annotations

import ast
from pathlib import Path
from typing import Dict, List, Optional, Set, Tuple

from axiomatic.extractors.common import check_god_file_smell, count_lines, is_test_path
from axiomatic.models import CodeSmell, RawImport, SourceFile

_ABSTRACT_BASES = {"ABC", "ABCMeta", "Protocol", "Generic", "Interface", "TypedDict", "NamedTuple"}


def _is_data_contract_class(cls: ast.ClassDef) -> bool:
    """Return True for pure data-schema / DTO classes (frozen dataclasses, TypedDict, NamedTuple)."""
    for dec in cls.decorator_list:
        if isinstance(dec, ast.Name) and dec.id == "dataclass":
            return True
        if isinstance(dec, ast.Call):
            fn = dec.func
            if (isinstance(fn, ast.Name) and fn.id == "dataclass") or (
                isinstance(fn, ast.Attribute) and fn.attr == "dataclass"
            ):
                return True
    return False


def _positional_param_count(fn: ast.AST) -> int:
    """Count positional-capable parameters (Connascence of Position); excludes keyword-only args (CoN)."""
    if not isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)):
        return 0
    args = fn.args
    pos_all = list(args.posonlyargs) + list(args.args)
    total = len(pos_all)
    if pos_all and pos_all[0].arg in ("self", "cls"):
        total -= 1
    return max(0, total)


def _branch_increment(node: ast.AST) -> int:
    """Return cyclomatic branch increment for a single AST node."""
    if isinstance(
        node,
        (
            ast.If,
            ast.For,
            ast.AsyncFor,
            ast.While,
            ast.ExceptHandler,
            ast.With,
            ast.AsyncWith,
            ast.IfExp,
            ast.comprehension,
        ),
    ):
        return 1
    if isinstance(node, ast.BoolOp):
        return max(0, len(node.values) - 1)
    if hasattr(ast, "Match") and isinstance(node, getattr(ast, "Match")):
        cases = getattr(node, "cases", [])
        return max(0, len(cases) - 1)
    return 0


def _cyclomatic_own_scope(fn: ast.AST) -> int:
    """Compute cyclomatic complexity of a function excluding nested def/class scopes."""
    complexity = 1
    stack: List[ast.AST] = list(ast.iter_child_nodes(fn))
    while stack:
        cur = stack.pop()
        if isinstance(cur, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            continue
        complexity += _branch_increment(cur)
        stack.extend(ast.iter_child_nodes(cur))
    return complexity


def _is_abstract_class(cls: ast.ClassDef) -> bool:
    for base in cls.bases:
        if isinstance(base, ast.Name) and base.id in _ABSTRACT_BASES:
            return True
        if isinstance(base, ast.Attribute) and base.attr in _ABSTRACT_BASES:
            return True
        if isinstance(base, ast.Subscript):
            val = base.value
            if isinstance(val, ast.Name) and val.id in _ABSTRACT_BASES:
                return True
            if isinstance(val, ast.Attribute) and val.attr in _ABSTRACT_BASES:
                return True
    for kw in cls.keywords:
        if kw.arg == "metaclass":
            if isinstance(kw.value, ast.Name) and kw.value.id in _ABSTRACT_BASES:
                return True
            if isinstance(kw.value, ast.Attribute) and kw.value.attr in _ABSTRACT_BASES:
                return True
    for stmt in cls.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for dec in stmt.decorator_list:
                if isinstance(dec, ast.Name) and dec.id == "abstractmethod":
                    return True
                if isinstance(dec, ast.Attribute) and dec.attr == "abstractmethod":
                    return True
    return False


def extract_python_file(rel_path: str, text: str, module_id: str) -> SourceFile:
    """Parse a Python source file using the stdlib AST."""
    loc, blank, comment = count_lines(text, comment_prefix="#")
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []
    public_symbols = 0
    private_symbols = 0
    abstract_symbols = 0
    concrete_symbols = 0
    total_cc = 1
    max_fn_cc = 1
    max_params = 0

    try:
        tree = ast.parse(text, filename=rel_path)
    except SyntaxError:
        smells.extend(check_god_file_smell(rel_path, loc, 1))
        return SourceFile(
            rel_path=rel_path,
            language="python",
            module_id=module_id,
            loc=loc,
            blank_lines=blank,
            comment_lines=comment,
            public_symbols=0,
            private_symbols=0,
            abstract_symbols=0,
            concrete_symbols=0,
            cyclomatic_complexity=1,
            max_function_complexity=1,
            max_param_count=0,
            imports=(),
            smells=tuple(smells),
            is_test=is_test_path(rel_path),
        )

    # Top-level symbols & module-level mutable globals
    for stmt in tree.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            if stmt.name.startswith("_"):
                private_symbols += 1
            else:
                public_symbols += 1
            concrete_symbols += 1
        elif isinstance(stmt, ast.ClassDef):
            is_dto = _is_data_contract_class(stmt)
            if not is_dto:
                if stmt.name.startswith("_"):
                    private_symbols += 1
                else:
                    public_symbols += 1
            if _is_abstract_class(stmt):
                abstract_symbols += 1
            elif not is_dto:
                concrete_symbols += 1
            for item in stmt.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    if item.name.startswith("_") and not (
                        item.name.startswith("__") and item.name.endswith("__")
                    ):
                        private_symbols += 1
                    elif not item.name.startswith("__"):
                        public_symbols += 1
        elif isinstance(stmt, ast.Assign):
            is_mutable_val = isinstance(stmt.value, (ast.Dict, ast.List, ast.Set))
            if is_mutable_val:
                for target in stmt.targets:
                    if isinstance(target, ast.Name):
                        name = target.id
                        # UPPER_CASE constants are conventional; lowercase module-level mutable containers are shared state
                        if not name.isupper() and name != "__all__":
                            smells.append(
                                CodeSmell(
                                    kind="mutable-global",
                                    file=rel_path,
                                    line=stmt.lineno,
                                    symbol=name,
                                    detail=f"Module-level mutable container `{name}` creates hidden Connascence of Value.",
                                    connascence_level="dynamic",
                                )
                            )

    # Walk entire AST once (non-overlapping total_cc including top-level branches, own-scope max_fn_cc)
    for node in ast.walk(tree):
        total_cc += _branch_increment(node)
        if isinstance(node, ast.Import):
            for alias in node.names:
                imports.append(
                    RawImport(
                        raw_target=alias.name,
                        line=node.lineno,
                        kind="import",
                    )
                )
        elif isinstance(node, ast.ImportFrom):
            prefix = "." * node.level
            mod = node.module or ""
            full_target = f"{prefix}{mod}"
            names = tuple(a.name for a in node.names)
            is_wild = "*" in names
            imports.append(
                RawImport(
                    raw_target=full_target,
                    line=node.lineno,
                    kind="from_import",
                    is_wildcard=is_wild,
                    imported_names=names,
                )
            )
            if is_wild:
                smells.append(
                    CodeSmell(
                        kind="wildcard-import",
                        file=rel_path,
                        line=node.lineno,
                        symbol=full_target or "*",
                        detail=f"Wildcard `from {full_target} import *` destroys interface boundaries (Connascence of Name).",
                        connascence_level="static",
                    )
                )
            for nm in names:
                if nm.startswith("_") and not (nm.startswith("__") and nm.endswith("__")):
                    smells.append(
                        CodeSmell(
                            kind="private-import",
                            file=rel_path,
                            line=node.lineno,
                            symbol=f"{full_target}.{nm}",
                            detail=f"Imports private symbol `{nm}` across module boundary (intrusive coupling / secret leak).",
                            connascence_level="static",
                        )
                    )
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            cc = _cyclomatic_own_scope(node)
            if cc > max_fn_cc:
                max_fn_cc = cc
            pcount = _positional_param_count(node)
            if pcount > max_params:
                max_params = pcount
            if pcount >= 6:
                smells.append(
                    CodeSmell(
                        kind="high-arity-cop",
                        file=rel_path,
                        line=node.lineno,
                        symbol=node.name,
                        detail=f"Function `{node.name}` takes {pcount} positional parameters (Connascence of Position); use `*` keyword-only params or a typed config object.",
                        connascence_level="static",
                    )
                )

    smells.extend(check_god_file_smell(rel_path, loc, total_cc, max_fn_complexity=max_fn_cc))

    return SourceFile(
        rel_path=rel_path,
        language="python",
        module_id=module_id,
        loc=loc,
        blank_lines=blank,
        comment_lines=comment,
        public_symbols=public_symbols,
        private_symbols=private_symbols,
        abstract_symbols=abstract_symbols,
        concrete_symbols=concrete_symbols,
        cyclomatic_complexity=total_cc,
        max_function_complexity=max_fn_cc,
        max_param_count=max_params,
        imports=tuple(imports),
        smells=tuple(smells),
        is_test=is_test_path(rel_path),
    )


def build_python_index(py_files: List[str]) -> Dict[str, str]:
    """Map dotted Python module names (including src/-stripped variants) to rel_path."""
    index: Dict[str, str] = {}
    for rel in py_files:
        p = Path(rel)
        parts = list(p.with_suffix("").parts)
        candidates: List[List[str]] = [parts]
        # Strip common source roots like src/ or lib/ or python/
        for idx, part in enumerate(parts[:-1]):
            if part in ("src", "lib", "python"):
                candidates.append(parts[idx + 1 :])
        for cand in candidates:
            if not cand:
                continue
            if cand[-1] == "__init__":
                pkg = ".".join(cand[:-1])
                if pkg:
                    index.setdefault(pkg, rel)
            else:
                dotted = ".".join(cand)
                index.setdefault(dotted, rel)
    return index


def resolve_python_import(
    source_rel: str,
    raw_imp: RawImport,
    py_index: Dict[str, str],
) -> List[str]:
    """Resolve a Python RawImport into zero or more target rel_paths inside the repo."""
    target = raw_imp.raw_target
    resolved: List[str] = []

    if target.startswith("."):
        # Relative import
        dots = len(target) - len(target.lstrip("."))
        remainder = target[dots:]
        src_parts = list(Path(source_rel).parts)
        # Drop filename; for __init__.py dots=1 means current package
        pkg_parts = src_parts[:-1]
        up = dots - 1
        if up > len(pkg_parts):
            return []
        base_parts = pkg_parts[: len(pkg_parts) - up] if up > 0 else pkg_parts
        # Strip leading src/ if indexed without it
        prefixes: List[List[str]] = [base_parts]
        if base_parts and base_parts[0] in ("src", "lib", "python"):
            prefixes.append(base_parts[1:])

        for pref in prefixes:
            rem_parts = [x for x in remainder.split(".") if x]
            cand_base = ".".join(pref + rem_parts)
            matched_here = False
            # Always check explicit submodules (`from . import b` or `from .sub import mod`)
            # even when `cand_base` itself resolves to `__init__.py`.
            if raw_imp.imported_names:
                for nm in raw_imp.imported_names:
                    if nm == "*":
                        continue
                    sub = f"{cand_base}.{nm}" if cand_base else nm
                    if sub in py_index:
                        resolved.append(py_index[sub])
                        matched_here = True
            if cand_base in py_index:
                # Only add package __init__.py if no explicit submodule resolved, or some imported name lives in __init__.py
                if not matched_here or any(
                    nm == "*" or (f"{cand_base}.{nm}" if cand_base else nm) not in py_index
                    for nm in raw_imp.imported_names
                ):
                    resolved.append(py_index[cand_base])
                matched_here = True
            if matched_here:
                break
        return _dedupe_except(resolved, source_rel)

    # Absolute import: check explicit submodules first, then package __init__.py only when needed,
    # then progressively shorten prefix.
    matched_sub = False
    if raw_imp.imported_names:
        for nm in raw_imp.imported_names:
            if nm == "*":
                continue
            sub = f"{target}.{nm}"
            if sub in py_index and py_index[sub] not in resolved:
                resolved.append(py_index[sub])
                matched_sub = True
    if target in py_index:
        if not matched_sub or any(
            nm == "*" or f"{target}.{nm}" not in py_index for nm in raw_imp.imported_names
        ):
            if py_index[target] not in resolved:
                resolved.append(py_index[target])
    if not resolved:
        parts = target.split(".")
        for end in range(len(parts) - 1, 0, -1):
            prefix = ".".join(parts[:end])
            if prefix in py_index:
                resolved.append(py_index[prefix])
                break
    return _dedupe_except(resolved, source_rel)


def _dedupe_except(paths: List[str], self_path: str) -> List[str]:
    seen: Set[str] = set()
    out: List[str] = []
    for p in paths:
        if p != self_path and p not in seen:
            seen.add(p)
            out.append(p)
    return out
