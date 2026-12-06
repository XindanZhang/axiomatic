"""Pure data DTOs for pure-Python AST semantic extraction (Layer 0 — zero internal dependencies)."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import List, Optional


@dataclass
class PySymbolDef:
    name: str
    kind: str
    owner: str = ""
    is_public: bool = False
    is_abstract: bool = False
    is_dto: bool = False
    is_stateful: bool = False
    is_pass_through: bool = False
    delegate_target: str = ""
    fields: List[str] = field(default_factory=list)
    param_count: int = 0
    line: int = 1


@dataclass
class PyImportBinding:
    raw_target: str
    orig_name: str
    local_name: str
    is_namespace: bool
    is_type_only: bool
    is_wildcard: bool
    line: int


@dataclass
class PyReExport:
    raw_target: str
    orig_name: str
    exported_name: str
    is_wildcard: bool
    is_type_only: bool
    line: int


@dataclass
class PyFieldAccess:
    receiver: str
    receiver_type: str
    field: str
    chain: str
    access_kind: str
    caller_symbol: str
    caller_owner: str
    line: int


@dataclass
class PySymbolRef:
    caller: str
    qualifier: str
    callee: str
    ref_kind: str
    line: int


@dataclass
class PyFileSemantics:
    has_ast_semantics: bool = False
    symbols: List[PySymbolDef] = field(default_factory=list)
    import_bindings: List[PyImportBinding] = field(default_factory=list)
    reexports: List[PyReExport] = field(default_factory=list)
    field_accesses: List[PyFieldAccess] = field(default_factory=list)
    symbol_refs: List[PySymbolRef] = field(default_factory=list)
    op_public_symbols: Optional[int] = None
    pub_fn_count: int = 0
    pass_through_count: int = 0
    is_schema_file: bool = False
