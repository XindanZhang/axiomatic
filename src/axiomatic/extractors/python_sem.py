"""Pure-Python stdlib `ast` semantic inventory extractor mirroring Rust `extract_python_sem.rs`."""

from __future__ import annotations

import ast
from typing import Dict, List, Optional, Sequence, Set, Tuple, Union

from axiomatic.extractors.sem_types import (
    PyFieldAccess,
    PyFileSemantics,
    PyImportBinding,
    PyReExport,
    PySymbolDef,
    PySymbolRef,
)

_PY_BUILTINS: Set[str] = {
    "len", "str", "int", "float", "bool", "bytes", "list", "dict", "set", "frozenset", "tuple",
    "sorted", "reversed", "enumerate", "zip", "map", "filter", "sum", "min", "max", "abs", "round",
    "all", "any", "isinstance", "issubclass", "hasattr", "getattr", "setattr", "delattr", "repr",
    "hash", "iter", "next", "open", "print", "super", "type", "range", "object", "cast",
}
_PY_MUTATING_METHODS: Set[str] = {
    "append", "extend", "insert", "pop", "remove", "clear", "sort", "reverse", "update", "add",
    "discard", "setdefault", "popitem", "put", "write", "writelines", "close", "reset", "set",
    "delete", "push", "enqueue", "dequeue", "acquire", "release",
}
_READONLY_METHODS: Set[str] = {
    "len", "length", "is_empty", "isEmpty", "count", "size", "get", "Get", "contains", "contains_key",
    "has", "Has", "includes", "keys", "values", "items", "entries", "iter", "into_iter", "clone",
    "cloned", "copied", "copy", "to_string", "toString", "String", "to_owned", "as_str", "as_slice",
    "as_ref", "as_bytes", "trim", "trim_start", "trim_end", "strip", "lstrip", "rstrip", "lower",
    "upper", "to_lowercase", "to_uppercase", "toLowerCase", "toUpperCase", "starts_with", "ends_with",
    "startswith", "endswith", "startsWith", "endsWith", "find", "rfind", "indexOf", "split", "rsplit",
    "join", "slice", "substr", "substring", "map", "filter", "reduce", "some", "every", "flatMap",
    "first", "last", "front", "back", "peek", "format", "to_dict", "to_json", "to_vec", "to_list",
    "unwrap", "unwrap_or", "expect", "ok", "is_some", "is_none", "is_ok", "is_err", "min", "max",
    "abs", "round", "display", "to_string_lossy",
}
_PRIMITIVE_TYPES: Set[str] = {
    "int", "str", "float", "bool", "bytes", "None", "Any", "object", "dict", "list", "set", "tuple",
    "string", "number", "boolean", "void", "any", "unknown", "never", "null", "undefined", "Self",
}
_ABSTRACT_BASES: Set[str] = {"ABC", "ABCMeta", "Protocol", "Generic", "Interface"}
_DTO_BASES: Set[str] = {
    "TypedDict", "NamedTuple", "Enum", "IntEnum", "StrEnum", "Flag", "IntFlag", "Exception", "BaseException",
}
_WRAPPER_TYPES: Set[str] = {"Optional", "Annotated", "ClassVar", "Final"}


def _is_dunder(name: str) -> bool:
    return name.startswith("__") and name.endswith("__")


def _split_dot(s: str) -> Tuple[str, str]:
    if "." in s:
        q, c = s.rsplit(".", 1)
        return q, c
    return "", s


def _unwrap_type_str(raw: str) -> str:
    cur = raw.strip().strip("\"'")
    for _ in range(5):
        if "|" in cur and "[" not in cur and "<" not in cur:
            parts = [p.strip() for p in cur.split("|") if p.strip() not in ("", "None", "null", "undefined", "void")]
            if parts:
                cur = parts[0]
        if "[" in cur and cur.endswith("]"):
            idx = cur.find("[")
            outer = cur[:idx].strip().rsplit(".", 1)[-1]
            if outer in _WRAPPER_TYPES:
                inner = cur[idx + 1 : -1].split(",", 1)[0].strip()
                if inner:
                    cur = inner
                    continue
        break
    for sep in ("[", "<", "(", "{", " ", "\t", "\n"):
        if sep in cur:
            cur = cur.split(sep, 1)[0]
    return "" if (not cur or cur in _PRIMITIVE_TYPES) else cur


def _expr_to_dotted(expr: ast.AST) -> Optional[str]:
    if isinstance(expr, ast.Name):
        return expr.id
    if isinstance(expr, ast.Attribute):
        base = _expr_to_dotted(expr.value)
        return f"{base}.{expr.attr}" if base else None
    if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
        return expr.value
    return None


def _annotation_type_name(expr: Optional[ast.AST]) -> str:
    if expr is None:
        return ""
    if isinstance(expr, ast.Name):
        return _unwrap_type_str(expr.id)
    if isinstance(expr, ast.Attribute):
        return _unwrap_type_str(_expr_to_dotted(expr) or expr.attr)
    if isinstance(expr, ast.Constant) and isinstance(expr.value, str):
        return _unwrap_type_str(expr.value)
    if isinstance(expr, ast.BinOp):
        return _annotation_type_name(expr.left) or _annotation_type_name(expr.right)
    if isinstance(expr, ast.Subscript):
        outer = _expr_to_dotted(expr.value) or ""
        if outer.rsplit(".", 1)[-1] in _WRAPPER_TYPES:
            sl = expr.slice
            return _annotation_type_name(sl.elts[0] if isinstance(sl, ast.Tuple) and sl.elts else sl)
        return _unwrap_type_str(outer)
    return ""


def _attr_chain(expr: ast.AST) -> Optional[Tuple[str, List[str]]]:
    parts: List[str] = []
    cur = expr
    for _ in range(16):
        if isinstance(cur, ast.Attribute):
            parts.append(cur.attr)
            cur = cur.value
        elif isinstance(cur, ast.Subscript):
            cur = cur.value
        elif isinstance(cur, ast.Name):
            parts.reverse()
            return cur.id, parts
        else:
            return None
    return None


def _has_decorator(f: ast.AST, target: str) -> bool:
    for dec in getattr(f, "decorator_list", ()):
        fn = dec.func if isinstance(dec, ast.Call) else dec
        if (isinstance(fn, ast.Name) and fn.id == target) or (isinstance(fn, ast.Attribute) and fn.attr == target):
            return True
    return False


def _is_exempt_decorator(f: ast.AST) -> bool:
    return any(_has_decorator(f, d) for d in ("property", "abstractmethod", "overload", "setter", "deleter"))


def _dataclass_flags(cls: ast.ClassDef) -> Tuple[bool, bool]:
    is_dc = is_frozen = False
    for dec in cls.decorator_list:
        fn = dec.func if isinstance(dec, ast.Call) else dec
        if (isinstance(fn, ast.Name) and fn.id == "dataclass") or (isinstance(fn, ast.Attribute) and fn.attr == "dataclass"):
            is_dc = True
            if isinstance(dec, ast.Call):
                for kw in dec.keywords:
                    if kw.arg == "frozen" and isinstance(kw.value, ast.Constant) and kw.value.value is True:
                        is_frozen = True
    return is_dc, is_frozen


def _classify_class(cls: ast.ClassDef) -> Tuple[bool, bool, bool, bool, List[str]]:
    is_dc, is_frozen = _dataclass_flags(cls)
    is_abs = is_dto_base = False
    bases: List[str] = []
    for base in cls.bases:
        bn = _annotation_type_name(base)
        short = bn.rsplit(".", 1)[-1]
        is_abs |= short in _ABSTRACT_BASES
        is_dto_base |= short in _DTO_BASES
        if bn:
            bases.append(bn)
    for kw in cls.keywords:
        if kw.arg == "metaclass" and _annotation_type_name(kw.value).rsplit(".", 1)[-1] in _ABSTRACT_BASES:
            is_abs = True
    if any(isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef)) and _has_decorator(s, "abstractmethod") for s in cls.body):
        is_abs = True
    return is_dc, is_frozen, is_abs, is_dto_base, bases


def _single_call_expr(fn_def: ast.AST) -> Optional[ast.Call]:
    stmts = list(getattr(fn_def, "body", ()))
    if stmts and isinstance(stmts[0], ast.Expr) and isinstance(stmts[0].value, ast.Constant) and isinstance(stmts[0].value.value, str):
        stmts = stmts[1:]
    if len(stmts) != 1:
        return None
    s0 = stmts[0]
    expr = s0.value if isinstance(s0, (ast.Return, ast.Expr)) else None
    if isinstance(expr, ast.Await):
        expr = expr.value
    return expr if isinstance(expr, ast.Call) else None


def _collect_forwarded_args(
    call: ast.Call,
    param_names: Set[str],
    vararg: Optional[str],
    kwarg: Optional[str],
    seen: Set[str],
) -> Optional[int]:
    count = 0
    for arg in call.args:
        if isinstance(arg, ast.Name) and arg.id in param_names:
            nm = arg.id
        elif isinstance(arg, ast.Starred) and isinstance(arg.value, ast.Name) and arg.value.id == vararg:
            nm = arg.value.id
        else:
            return None
        if nm in seen:
            return None
        seen.add(nm)
        count += 1
    for kw in call.keywords:
        if kw.arg is None and isinstance(kw.value, ast.Name) and kw.value.id == kwarg:
            nm = kw.value.id
        elif kw.arg is not None and isinstance(kw.value, ast.Name) and kw.value.id in param_names:
            nm = kw.value.id
        else:
            return None
        if nm in seen:
            return None
        seen.add(nm)
        count += 1
    return count


def _check_pass_through(
    fn_def: ast.AST,
    is_method: bool,
    param_names: Set[str],
    vararg: Optional[str],
    kwarg: Optional[str],
) -> Optional[str]:
    call = _single_call_expr(fn_def)
    if call is None:
        return None
    callee_str = _expr_to_dotted(call.func)
    if not callee_str:
        return None
    last_seg = callee_str.rsplit(".", 1)[-1]
    if last_seg in _PY_BUILTINS or _is_dunder(last_seg):
        return None
    is_self_field = is_method and callee_str.startswith("self.")
    if is_self_field:
        if callee_str.count(".") < 2 or last_seg in _PY_MUTATING_METHODS or last_seg in _READONLY_METHODS:
            return None
    if "." not in callee_str and last_seg[:1].isupper():
        return None
    seen: Set[str] = set()
    total_args = 0
    if (not is_self_field) and callee_str.count(".") == 1:
        root = callee_str.split(".", 1)[0]
        if root in param_names:
            seen.add(root)
            total_args += 1
    arg_fwd = _collect_forwarded_args(call, param_names, vararg, kwarg, seen)
    if arg_fwd is None:
        return None
    total_args += arg_fwd
    expected = len(param_names) + (1 if vararg else 0) + (1 if kwarg else 0)
    if (expected == 0 and not is_self_field) or total_args != expected or len(seen) != expected:
        return None
    return callee_str


def _collect_self_fields(stmts: Sequence[ast.stmt], field_set: Set[str], fields_out: List[str]) -> None:
    for s in stmts:
        if isinstance(s, ast.Assign):
            targets = s.targets
        elif isinstance(s, ast.AnnAssign):
            targets = [s.target]
        elif isinstance(s, ast.If):
            _collect_self_fields(s.body, field_set, fields_out)
            _collect_self_fields(s.orelse, field_set, fields_out)
            continue
        else:
            continue
        for t in targets:
            ch = _attr_chain(t)
            if ch and ch[0] == "self" and len(ch[1]) == 1 and ch[1][0] not in field_set:
                field_set.add(ch[1][0])
                fields_out.append(ch[1][0])


def _infer_assign_types(targets: Sequence[ast.expr], value: ast.expr, types: Dict[str, str]) -> None:
    if not isinstance(value, ast.Call):
        return
    dotted = _expr_to_dotted(value.func)
    if not dotted:
        return
    last = dotted.rsplit(".", 1)[-1]
    if last[:1].isupper() and last not in _PY_BUILTINS:
        ty = _unwrap_type_str(dotted)
        if ty:
            for t in targets:
                if isinstance(t, ast.Name):
                    types[t.id] = ty


_SERIALIZER_METHODS: Set[str] = {"to_dict", "to_json", "iter_json", "as_dict", "to_lists"}


def _collect_slots_fields(stmt: ast.Assign, field_set: Set[str], fields_out: List[str]) -> None:
    if not any(isinstance(t, ast.Name) and t.id == "__slots__" for t in stmt.targets):
        return
    if not isinstance(stmt.value, (ast.Tuple, ast.List)):
        return
    for e in stmt.value.elts:
        if isinstance(e, ast.Constant) and isinstance(e.value, str) and e.value not in field_set:
            field_set.add(e.value)
            fields_out.append(e.value)


def _collect_dunder_all(body: Sequence[ast.stmt]) -> Set[str]:
    names: Set[str] = set()
    for s in body:
        if isinstance(s, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "__all__" for t in s.targets):
            if isinstance(s.value, (ast.List, ast.Tuple)):
                for e in s.value.elts:
                    if isinstance(e, ast.Constant) and isinstance(e.value, str):
                        names.add(e.value)
    return names


def _finalize_py_semantics(sem: PyFileSemantics) -> None:
    if not sem.has_ast_semantics:
        sem.op_public_symbols = None
        sem.pub_fn_count = sem.pass_through_count = 0
        sem.is_schema_file = False
        return
    op_pub = pub_fn = pt = schema_cnt = stateful_cnt = 0
    for s in sem.symbols:
        is_schema = s.is_dto or s.is_abstract or s.kind in ("interface", "trait", "type_alias", "enum", "const")
        schema_cnt += 1 if is_schema else 0
        stateful_cnt += 1 if s.is_stateful else 0
        if s.is_public:
            if s.kind in ("fn", "method"):
                pub_fn += 1
                op_pub += 1
                pt += 1 if s.is_pass_through else 0
            elif s.kind in ("class", "struct") and not s.is_dto and not s.is_abstract:
                op_pub += 1
    sem.op_public_symbols = op_pub
    sem.pub_fn_count = pub_fn
    sem.pass_through_count = pt
    sem.is_schema_file = (op_pub == 0 and schema_cnt > 0) or (pub_fn == 0 and stateful_cnt == 0 and schema_cnt > 0)


class _PySemWalker:
    def __init__(self, rel_path: str) -> None:
        self.rel_path = rel_path
        self.sem = PyFileSemantics(has_ast_semantics=True)
        self._seen_refs: Set[Tuple[str, str, str]] = set()

    def _record_ref(self, caller: str, qual: str, callee: str, kind: str, line: int) -> None:
        if not caller or not callee or callee in _PY_BUILTINS:
            return
        key = (caller, qual, callee)
        if key not in self._seen_refs:
            self._seen_refs.add(key)
            self.sem.symbol_refs.append(PySymbolRef(caller, qual, callee, kind, line))

    def _record_import(self, imp: ast.Import, is_type_only: bool = False) -> None:
        line = getattr(imp, "lineno", 1)
        for alias in imp.names:
            raw = alias.name
            local = alias.asname or raw.split(".", 1)[0]
            self.sem.import_bindings.append(PyImportBinding(raw, "*", local, True, is_type_only, False, line))

    def _record_import_from(
        self,
        imp: ast.ImportFrom,
        is_type_only: bool,
        is_init: bool,
        all_names: Set[str],
    ) -> None:
        line = getattr(imp, "lineno", 1)
        target = "." * (imp.level or 0) + (imp.module or "")
        for alias in imp.names:
            orig = alias.name
            local = alias.asname or orig
            is_wild = orig == "*"
            self.sem.import_bindings.append(PyImportBinding(target, orig, local, False, is_type_only, is_wild, line))
            if is_init or local in all_names:
                self.sem.reexports.append(PyReExport(target, orig, local, is_wild, is_type_only, line))

    def _record_write(self, target: ast.AST, caller: str, owner: str, types: Dict[str, str], line: int) -> None:
        ch = _attr_chain(target)
        if not ch or not ch[1] or ch[0] in ("self", "cls"):
            return
        rty = types.get(ch[0])
        if rty:
            self.sem.field_accesses.append(
                PyFieldAccess(ch[0], rty, ch[1][0], ".".join(ch[1]), "write", caller, owner, line)
            )

    def _visit_expr_tree(self, expr: ast.AST, caller: str, owner: str, types: Dict[str, str]) -> None:
        for node in ast.walk(expr):
            if not isinstance(node, ast.Call):
                continue
            line = getattr(node, "lineno", 1)
            fn = node.func
            if isinstance(fn, ast.Name):
                self._record_ref(caller, "", fn.id, "call", line)
            elif isinstance(fn, ast.Attribute):
                ch = _attr_chain(fn)
                if not ch:
                    continue
                root, parts = ch
                if len(parts) == 1:
                    self._record_ref(caller, types.get(root, root), parts[0], "call", line)
                elif len(parts) >= 2 and root not in ("self", "cls"):
                    rty = types.get(root)
                    if rty:
                        method = parts[-1]
                        ak = (
                            "mutate_call"
                            if method in _PY_MUTATING_METHODS
                            else ("deep_chain" if len(parts) >= 3 and method not in _READONLY_METHODS else None)
                        )
                        if ak:
                            self.sem.field_accesses.append(
                                PyFieldAccess(root, rty, parts[0], ".".join(parts), ak, caller, owner, line)
                            )

    def _handle_simple_stmt(self, s: ast.stmt, caller: str, owner: str, types: Dict[str, str]) -> bool:
        line = getattr(s, "lineno", 1)
        if isinstance(s, ast.Assign):
            _infer_assign_types(s.targets, s.value, types)
            for t in s.targets:
                self._record_write(t, caller, owner, types, line)
            self._visit_expr_tree(s.value, caller, owner, types)
            return True
        if isinstance(s, ast.AugAssign):
            self._record_write(s.target, caller, owner, types, line)
            self._visit_expr_tree(s.value, caller, owner, types)
            return True
        if isinstance(s, ast.AnnAssign):
            if isinstance(s.target, ast.Name):
                ty = _annotation_type_name(s.annotation)
                if ty:
                    types[s.target.id] = ty
            else:
                self._record_write(s.target, caller, owner, types, line)
            if s.value is not None:
                self._visit_expr_tree(s.value, caller, owner, types)
            return True
        if isinstance(s, ast.Delete):
            for t in s.targets:
                self._record_write(t, caller, owner, types, line)
            return True
        if isinstance(s, ast.Expr):
            self._visit_expr_tree(s.value, caller, owner, types)
            return True
        if isinstance(s, ast.Return):
            if s.value is not None:
                self._visit_expr_tree(s.value, caller, owner, types)
            return True
        return False

    def _walk_stmts(self, stmts: Sequence[ast.stmt], caller: str, owner: str, types: Dict[str, str], depth: int = 0) -> None:
        if depth > 200:
            return
        for s in stmts:
            if isinstance(s, ast.Import):
                self._record_import(s, False)
            elif isinstance(s, ast.ImportFrom):
                self._record_import_from(s, False, False, set())
            elif not self._handle_simple_stmt(s, caller, owner, types):
                self._walk_compound_stmt(s, caller, owner, types, depth)

    def _walk_compound_stmt(self, s: ast.stmt, caller: str, owner: str, types: Dict[str, str], depth: int) -> None:
        if isinstance(s, ast.If):
            self._visit_expr_tree(s.test, caller, owner, types)
            self._walk_stmts(s.body, caller, owner, types, depth + 1)
            self._walk_stmts(s.orelse, caller, owner, types, depth + 1)
        elif isinstance(s, (ast.For, ast.AsyncFor)):
            self._visit_expr_tree(s.iter, caller, owner, types)
            self._walk_stmts(s.body, caller, owner, types, depth + 1)
            self._walk_stmts(s.orelse, caller, owner, types, depth + 1)
        elif isinstance(s, ast.While):
            self._visit_expr_tree(s.test, caller, owner, types)
            self._walk_stmts(s.body, caller, owner, types, depth + 1)
            self._walk_stmts(s.orelse, caller, owner, types, depth + 1)
        elif isinstance(s, (ast.With, ast.AsyncWith)):
            for item in s.items:
                self._visit_expr_tree(item.context_expr, caller, owner, types)
            self._walk_stmts(s.body, caller, owner, types, depth + 1)
        elif isinstance(s, ast.Try):
            self._walk_stmts(s.body, caller, owner, types, depth + 1)
            for h in s.handlers:
                self._walk_stmts(h.body, caller, owner, types, depth + 1)
            self._walk_stmts(s.orelse, caller, owner, types, depth + 1)
            self._walk_stmts(s.finalbody, caller, owner, types, depth + 1)
        elif isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef)):
            self._walk_stmts(s.body, caller, owner, dict(types), depth + 1)
        elif hasattr(ast, "Match") and isinstance(s, ast.Match):
            self._visit_expr_tree(s.subject, caller, owner, types)
            for c in s.cases:
                self._walk_stmts(c.body, caller, owner, types, depth + 1)

    def _extract_fn(
        self,
        f: Union[ast.FunctionDef, ast.AsyncFunctionDef],
        owner: str,
        owner_pub: bool,
        parent_types: Dict[str, str],
    ) -> None:
        name: str = f.name
        is_method = bool(owner)
        is_pub = (owner_pub and not name.startswith("_")) if is_method else (not name.startswith("_"))
        line = getattr(f, "lineno", 1)
        full_caller = f"{owner}.{name}" if is_method else name

        args = f.args
        all_args = list(getattr(args, "posonlyargs", ())) + list(args.args) + list(args.kwonlyargs)
        local_types = dict(parent_types)
        non_self: Set[str] = set()
        for idx, a in enumerate(all_args):
            if idx == 0 and a.arg in ("self", "cls"):
                continue
            non_self.add(a.arg)
            ty = _annotation_type_name(a.annotation)
            if ty:
                local_types[a.arg] = ty
                q, c = _split_dot(ty)
                self._record_ref(full_caller, q, c, "type_ref", line)
        rty = _annotation_type_name(getattr(f, "returns", None))
        if rty:
            q, c = _split_dot(rty)
            self._record_ref(full_caller, q, c, "type_ref", line)

        self._walk_stmts(getattr(f, "body", ()), full_caller, owner, local_types, 0)
        vararg = args.vararg.arg if args.vararg else None
        kwarg = args.kwarg.arg if args.kwarg else None
        pt = (
            _check_pass_through(f, is_method, non_self, vararg, kwarg)
            if (is_pub and not _is_dunder(name) and not _is_exempt_decorator(f))
            else None
        )
        self.sem.symbols.append(
            PySymbolDef(
                name=name,
                kind="method" if is_method else "fn",
                owner=owner,
                is_public=is_pub,
                is_pass_through=pt is not None,
                delegate_target=pt or "",
                param_count=len(non_self),
                line=line,
            )
        )

    def _extract_class(self, cls: ast.ClassDef, mod_types: Dict[str, str]) -> None:
        cname = cls.name
        is_pub = not cname.startswith("_")
        is_dc, is_frozen, is_abs, is_dto_base, bases = _classify_class(cls)
        line = getattr(cls, "lineno", 1)
        for b in bases:
            q, c = _split_dot(b)
            self._record_ref(cname, q, c, "inherit", line)

        fields_out: List[str] = []
        field_set: Set[str] = set()
        behavioral = 0
        methods: List[Union[ast.FunctionDef, ast.AsyncFunctionDef]] = []
        for stmt in cls.body:
            if isinstance(stmt, ast.AnnAssign) and isinstance(stmt.target, ast.Name):
                if stmt.target.id not in field_set:
                    field_set.add(stmt.target.id)
                    fields_out.append(stmt.target.id)
                ty = _annotation_type_name(stmt.annotation)
                if ty:
                    q, c = _split_dot(ty)
                    self._record_ref(cname, q, c, "type_ref", getattr(stmt, "lineno", line))
            elif isinstance(stmt, ast.Assign):
                _collect_slots_fields(stmt, field_set, fields_out)
            elif isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef)):
                if not _is_exempt_decorator(stmt):
                    _collect_self_fields(stmt.body, field_set, fields_out)
                    if stmt.name != "__init__" and not _is_dunder(stmt.name) and stmt.name not in _SERIALIZER_METHODS:
                        behavioral += 1
                methods.append(stmt)

        is_dto = is_frozen or is_dto_base or (is_dc and behavioral == 0) or (not is_abs and behavioral == 0)
        is_stateful = (not is_abs) and (not is_dto) and behavioral > 0
        self.sem.symbols.append(
            PySymbolDef(
                name=cname,
                kind="class",
                is_public=is_pub,
                is_abstract=is_abs,
                is_dto=is_dto,
                is_stateful=is_stateful,
                fields=fields_out,
                line=line,
            )
        )
        for m in methods:
            self._extract_fn(m, cname, is_pub and not is_abs, mod_types)

    def walk_module(self, tree: ast.Module) -> None:
        is_init = self.rel_path.endswith("/__init__.py") or self.rel_path == "__init__.py"
        all_names = _collect_dunder_all(tree.body)
        mod_types: Dict[str, str] = {}
        for s in tree.body:
            if isinstance(s, ast.Import):
                self._record_import(s, False)
            elif isinstance(s, ast.ImportFrom):
                self._record_import_from(s, False, is_init, all_names)
            elif isinstance(s, ast.If):
                d = _expr_to_dotted(s.test) or ""
                if d == "TYPE_CHECKING" or d.endswith(".TYPE_CHECKING"):
                    for sub in s.body:
                        if isinstance(sub, ast.Import):
                            self._record_import(sub, True)
                        elif isinstance(sub, ast.ImportFrom):
                            self._record_import_from(sub, True, is_init, all_names)
            elif isinstance(s, (ast.FunctionDef, ast.AsyncFunctionDef)):
                self._extract_fn(s, "", True, mod_types)
            elif isinstance(s, ast.ClassDef):
                self._extract_class(s, mod_types)
            else:
                self._handle_simple_stmt(s, "<module>", "", mod_types)


def extract_python_semantics_from_tree(rel_path: str, tree: ast.Module) -> PyFileSemantics:
    """Extract Python semantic inventory directly from a parsed `ast.Module`."""
    walker = _PySemWalker(rel_path)
    walker.walk_module(tree)
    _finalize_py_semantics(walker.sem)
    return walker.sem
