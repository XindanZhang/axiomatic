"""AST-based Python extractor and intra-repository import resolver."""

from __future__ import annotations

import ast
from collections import deque
from typing import Deque, Dict, Iterator, List, Set, Tuple, cast

from axiomatic.extractors.common import check_god_file_smell, count_lines, is_test_path
from axiomatic.extractors.python_sem import extract_python_semantics_from_tree
from axiomatic.extractors.sem_types import PyFileSemantics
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


_ONE_BRANCH_TYPES = frozenset(
    {
        ast.If,
        ast.For,
        ast.AsyncFor,
        ast.While,
        ast.ExceptHandler,
        ast.With,
        ast.AsyncWith,
        ast.IfExp,
        ast.comprehension,
    }
)
_MATCH_TYPE = getattr(ast, "Match", None)
_FUNCTION_TYPES = (ast.FunctionDef, ast.AsyncFunctionDef)


def _branch_increment(node: ast.AST) -> int:
    """Return cyclomatic branch increment for a single AST node (exact-type dispatch on parser output)."""
    node_type = type(node)
    if node_type in _ONE_BRANCH_TYPES:
        return 1
    if node_type is ast.BoolOp:
        return max(0, len(cast(ast.BoolOp, node).values) - 1)
    if node_type is _MATCH_TYPE:
        return max(0, len(getattr(node, "cases", [])) - 1)
    return 0


def _walk_with_scopes(tree: ast.AST) -> Iterator[Tuple[ast.AST, int, int]]:
    """Breadth-first walk in exactly `ast.walk` order, yielding (node, branch_inc, scope).

    `scope` indexes the innermost enclosing def whose own-scope complexity the node counts towards
    (-1 when none: module level or directly in a class body), matching the former per-function
    re-walk that skipped nested def/class subtrees, in a single pass over the tree.
    """
    next_scope = 0
    todo: Deque[Tuple[ast.AST, int]] = deque([(tree, -1)])
    while todo:
        node, scope = todo.popleft()
        yield node, _branch_increment(node), scope
        if isinstance(node, _FUNCTION_TYPES):
            scope, next_scope = next_scope, next_scope + 1
        elif isinstance(node, ast.ClassDef):
            scope = -1
        for field in node._fields:
            value = getattr(node, field, None)
            if isinstance(value, ast.AST):
                todo.append((value, scope))
            elif isinstance(value, list):
                todo.extend((item, scope) for item in value if isinstance(item, ast.AST))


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


def _collect_top_level_symbols(
    tree: ast.Module,
    rel_path: str,
    smells: List[CodeSmell],
) -> Tuple[int, int, int, int]:
    """Count top-level public/private/abstract/concrete symbols and flag mutable module globals."""
    pub = priv = abst = conc = 0
    for stmt in tree.body:
        if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
            priv += 1 if stmt.name.startswith("_") else 0
            pub += 0 if stmt.name.startswith("_") else 1
            conc += 1
        elif isinstance(stmt, ast.ClassDef):
            is_dto = _is_data_contract_class(stmt)
            if not is_dto:
                priv += 1 if stmt.name.startswith("_") else 0
                pub += 0 if stmt.name.startswith("_") else 1
            if _is_abstract_class(stmt):
                abst += 1
            elif not is_dto:
                conc += 1
            for item in stmt.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    is_dunder = item.name.startswith("__") and item.name.endswith("__")
                    if item.name.startswith("_") and not is_dunder:
                        priv += 1
                    elif not item.name.startswith("__"):
                        pub += 1
        elif isinstance(stmt, ast.Assign) and isinstance(stmt.value, (ast.Dict, ast.List, ast.Set)):
            for target in stmt.targets:
                if isinstance(target, ast.Name) and not target.id.isupper() and target.id != "__all__":
                    smells.append(
                        CodeSmell(
                            kind="mutable-global",
                            file=rel_path,
                            line=stmt.lineno,
                            symbol=target.id,
                            detail=f"Module-level mutable container `{target.id}` creates hidden Connascence of Value.",
                            connascence_level="dynamic",
                        )
                    )
    return pub, priv, abst, conc


def _collect_import_from(
    node: ast.ImportFrom,
    rel_path: str,
    imports: List[RawImport],
    smells: List[CodeSmell],
) -> None:
    full_target = f"{'.' * node.level}{node.module or ''}"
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


def extract_python_file_with_sem(rel_path: str, text: str, module_id: str) -> Tuple[SourceFile, PyFileSemantics]:
    """Parse a Python source file using the stdlib AST with semantic inventory."""
    loc, blank, comment = count_lines(text, comment_prefix="#")
    imports: List[RawImport] = []
    smells: List[CodeSmell] = []

    try:
        tree = ast.parse(text, filename=rel_path)
    except (SyntaxError, ValueError, RecursionError, MemoryError):  # ValueError: NUL bytes (3.9-3.11)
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
        ), PyFileSemantics()

    public_symbols, private_symbols, abstract_symbols, concrete_symbols = _collect_top_level_symbols(
        tree, rel_path, smells
    )
    sem = extract_python_semantics_from_tree(rel_path, tree)
    total_cc = 1
    fn_scope_cc: List[int] = []
    max_params = 0

    for node, branch_inc, scope in _walk_with_scopes(tree):
        if branch_inc:
            total_cc += branch_inc
            if scope >= 0:
                fn_scope_cc[scope] += branch_inc
        if isinstance(node, ast.Import):
            for alias in node.names:
                imports.append(RawImport(raw_target=alias.name, line=node.lineno, kind="import"))
        elif isinstance(node, ast.ImportFrom):
            _collect_import_from(node, rel_path, imports, smells)
        elif isinstance(node, _FUNCTION_TYPES):
            fn_scope_cc.append(1)  # slot `scope` for this def's body (defs are numbered in walk order)
            pcount = _positional_param_count(node)
            max_params = max(max_params, pcount)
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

    max_fn_cc = max(fn_scope_cc, default=1)
    smells.extend(check_god_file_smell(rel_path, loc, total_cc, max_fn_complexity=max_fn_cc))

    sf = SourceFile(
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
        has_ast_semantics=sem.has_ast_semantics,
        op_public_symbols=sem.op_public_symbols,
        pub_fn_count=sem.pub_fn_count,
        pass_through_count=sem.pass_through_count,
        is_schema_file=sem.is_schema_file,
    )
    return sf, sem


def extract_python_file(rel_path: str, text: str, module_id: str) -> SourceFile:
    """Extract Python AST imports, symbols, cyclomatic complexity, and smells."""
    sf, _ = extract_python_file_with_sem(rel_path, text, module_id)
    return sf


def build_python_index(py_files: List[str]) -> Dict[str, str]:
    """Map dotted Python module names (including src/-stripped variants) to rel_path."""
    index: Dict[str, str] = {}
    for rel in py_files:
        parts = rel.split("/")  # normalised POSIX rel path: same as Path(rel).parts
        name = parts[-1]
        dot = name.rfind(".")
        if 0 < dot < len(name) - 1:  # PurePath.with_suffix("") semantics
            parts[-1] = name[:dot]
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


def _match_prefix_in_index(
    cand_base: str,
    imported_names: Tuple[str, ...],
    py_index: Dict[str, str],
) -> List[str]:
    """Match explicit imported submodules and fallback package __init__.py for cand_base."""
    hits: List[str] = []
    matched_sub = False
    has_unmatched = False
    for nm in imported_names:
        if nm == "*":
            has_unmatched = True
            continue
        sub = f"{cand_base}.{nm}" if cand_base else nm
        hit = py_index.get(sub)
        if hit is not None:
            if hit not in hits:
                hits.append(hit)
            matched_sub = True
        else:
            has_unmatched = True
    if (not matched_sub or has_unmatched) and cand_base in py_index:
        pkg_hit = py_index[cand_base]
        if pkg_hit not in hits:
            hits.append(pkg_hit)
    return hits


def resolve_python_import(
    source_rel: str,
    raw_imp: RawImport,
    py_index: Dict[str, str],
) -> List[str]:
    """Resolve a Python RawImport into zero or more target rel_paths inside the repo."""
    target = raw_imp.raw_target
    if target.startswith("."):
        dots = len(target) - len(target.lstrip("."))
        remainder = target[dots:]
        pkg_parts = source_rel.split("/")[:-1]  # rel paths are normalised POSIX (== Path(...).parts)
        up = dots - 1
        if up > len(pkg_parts):
            return []
        base_parts = pkg_parts[: len(pkg_parts) - up] if up > 0 else pkg_parts
        prefixes: List[List[str]] = [base_parts]
        if base_parts and base_parts[0] in ("src", "lib", "python"):
            prefixes.append(base_parts[1:])

        rem_parts = [x for x in remainder.split(".") if x]
        for pref in prefixes:
            hits = _match_prefix_in_index(".".join(pref + rem_parts), raw_imp.imported_names, py_index)
            if hits:
                return _dedupe_except(hits, source_rel)
        return []

    resolved = _match_prefix_in_index(target, raw_imp.imported_names, py_index)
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
