"""Pure-Python cross-module semantic analyzer mirroring Rust semantic_index + semantic_checks + symbol_graph."""

from __future__ import annotations

from dataclasses import replace
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.extractors.sem_types import PyFileSemantics, PySymbolDef
from axiomatic.models import (
    CodeSmell,
    DependencyEdge,
    DependencyEvidence,
    RawImport,
    SemanticReport,
    SourceFile,
    tree_distance,
)

_INTRA_MODULE_TANGLE_MIN_SYMBOLS = 8


def _is_contract_symbol(sym: PySymbolDef) -> bool:
    return sym.is_abstract or sym.is_dto or sym.kind in ("interface", "trait", "type_alias", "enum", "const")


def _is_intrusive_import(imp: RawImport) -> bool:
    if imp.is_wildcard:
        return True
    return any(nm.startswith("_") and not (nm.startswith("__") and nm.endswith("__")) for nm in imp.imported_names)


def _access_verb(kind: str) -> str:
    return {
        "write": "write to",
        "mut_borrow": "mutable borrow of",
        "mutate_call": "mutating call on",
        "deep_chain": "interior reach-in on",
    }.get(kind, "access to")


def _tarjan_scc_int(n: int, adj: Sequence[Sequence[int]]) -> List[List[int]]:
    """Iterative Tarjan SCC over dense 0..n-1 integer node IDs."""
    index = [-1] * n
    low = [0] * n
    on_stack = [False] * n
    stack: List[int] = []
    call_stack: List[Tuple[int, int]] = []
    sccs: List[List[int]] = []
    counter = 0

    for start in range(n):
        if index[start] != -1:
            continue
        index[start] = low[start] = counter
        counter += 1
        stack.append(start)
        on_stack[start] = True
        call_stack.append((start, 0))
        while call_stack:
            v, ni = call_stack[-1]
            nbrs = adj[v]
            if ni < len(nbrs):
                call_stack[-1] = (v, ni + 1)
                w = nbrs[ni]
                if index[w] == -1:
                    index[w] = low[w] = counter
                    counter += 1
                    stack.append(w)
                    on_stack[w] = True
                    call_stack.append((w, 0))
                elif on_stack[w] and index[w] < low[v]:
                    low[v] = index[w]
                continue
            call_stack.pop()
            if call_stack and low[v] < low[call_stack[-1][0]]:
                low[call_stack[-1][0]] = low[v]
            if low[v] == index[v]:
                comp: List[int] = []
                while True:
                    w = stack.pop()
                    on_stack[w] = False
                    comp.append(w)
                    if w == v:
                        break
                comp.sort()
                sccs.append(comp)
    return sccs


def _lang_family(lang: str) -> str:
    if lang in ("typescript", "javascript"):
        return "tsjs"
    return lang if lang in ("python", "rust", "go") else "other"


class _SemIndex:
    def __init__(
        self,
        source_files: Sequence[SourceFile],
        sem_by_file: Sequence[PyFileSemantics],
        resolved_imports: Sequence[Dict[str, List[int]]],
    ) -> None:
        self.source_files = source_files
        self.sem_by_file = sem_by_file
        self.resolved_imports = resolved_imports
        n = len(source_files)
        self.top_sym: List[Dict[str, int]] = [{} for _ in range(n)]
        self.member_sym: List[Dict[str, int]] = [{} for _ in range(n)]
        self.bindings_by_local: List[Dict[str, List[int]]] = [{} for _ in range(n)]
        self.unique_stateful: Dict[Tuple[str, str], Optional[Tuple[int, int]]] = {}
        for fi, sem in enumerate(sem_by_file):
            fam = _lang_family(source_files[fi].language)
            for si, sym in enumerate(sem.symbols):
                if not sym.owner:
                    self.top_sym[fi].setdefault(sym.name, si)
                    if sym.is_stateful and not sym.is_dto and not sym.is_abstract:
                        key = (fam, sym.name)
                        self.unique_stateful[key] = None if key in self.unique_stateful else (fi, si)
                else:
                    self.member_sym[fi].setdefault(f"{sym.owner}.{sym.name}", si)
            for bi, ib in enumerate(sem.import_bindings):
                self.bindings_by_local[fi].setdefault(ib.local_name, []).append(bi)

    def resolve_exported(self, fi: int, name: str, depth: int = 0) -> Optional[Tuple[int, int]]:
        if depth > 3:
            return None
        if name in self.top_sym[fi]:
            return fi, self.top_sym[fi][name]
        for re_exp in self.sem_by_file[fi].reexports:
            if not re_exp.is_wildcard and re_exp.exported_name != name:
                continue
            lookup = name if re_exp.is_wildcard else re_exp.orig_name
            if not re_exp.raw_target:
                if lookup != name:
                    hit = self.resolve_exported(fi, lookup, depth + 1)
                    if hit is not None:
                        return hit
                continue
            for tfi in self.resolved_imports[fi].get(re_exp.raw_target, ()):
                if tfi != fi:
                    hit = self.resolve_exported(tfi, lookup, depth + 1)
                    if hit is not None:
                        return hit
        return None

    def _is_import_reachable(self, src_fi: int, tgt_fi: int) -> bool:
        if src_fi == tgt_fi:
            return True
        visited: Set[int] = {src_fi}
        frontier = [src_fi]
        for _ in range(8):
            nxt_layer: List[int] = []
            for cur in frontier:
                for targets in self.resolved_imports[cur].values():
                    for nxt in targets:
                        if nxt == tgt_fi:
                            return True
                        if len(visited) < 256 and nxt not in visited:
                            visited.add(nxt)
                            nxt_layer.append(nxt)
            if not nxt_layer:
                break
            frontier = nxt_layer
        return False

    def _resolve_explicit_bare(self, src_fi: int, base: str) -> Tuple[bool, Optional[Tuple[int, int]]]:
        bis = self.bindings_by_local[src_fi].get(base)
        if not bis:
            return False, None
        has_explicit = False
        for bi in bis:
            ib = self.sem_by_file[src_fi].import_bindings[bi]
            if not ib.is_wildcard:
                has_explicit = True
            orig = base if ib.orig_name == "*" else ib.orig_name
            for tfi in self.resolved_imports[src_fi].get(ib.raw_target, ()):
                hit = self.resolve_exported(tfi, orig, 0)
                if hit is not None:
                    return True, hit
        return has_explicit, None

    def resolve_type_in_file(self, src_fi: int, raw_type: str) -> Optional[Tuple[int, int]]:
        if not raw_type:
            return None
        qual, base = raw_type.rsplit(".", 1) if "." in raw_type else ("", raw_type)
        if qual:
            qhead = qual.rsplit(".", 1)[-1]
            for bi in self.bindings_by_local[src_fi].get(qhead, ()):
                ib = self.sem_by_file[src_fi].import_bindings[bi]
                for tfi in self.resolved_imports[src_fi].get(ib.raw_target, ()):
                    hit = self.resolve_exported(tfi, base, 0)
                    if hit is not None:
                        return hit
            return None
        if base in self.top_sym[src_fi]:
            return src_fi, self.top_sym[src_fi][base]
        has_explicit, hit = self._resolve_explicit_bare(src_fi, base)
        if hit is not None:
            return hit
        if has_explicit:
            return None
        for ib in self.sem_by_file[src_fi].import_bindings:
            if ib.is_wildcard:
                for tfi in self.resolved_imports[src_fi].get(ib.raw_target, ()):
                    hit = self.resolve_exported(tfi, base, 0)
                    if hit is not None:
                        return hit
        for targets in self.resolved_imports[src_fi].values():
            for tfi in targets:
                hit = self.resolve_exported(tfi, base, 0)
                if hit is not None:
                    return hit
        cand = self.unique_stateful.get((_lang_family(self.source_files[src_fi].language), base))
        if cand is not None and self._is_import_reachable(src_fi, cand[0]):
            return cand
        return None


def _namespace_refs_contract_only(idx: _SemIndex, src_fi: int, tgt_fi: int, alias: str) -> bool:
    hits = 0
    for sr in idx.sem_by_file[src_fi].symbol_refs:
        if sr.qualifier == alias:
            hit = idx.resolve_exported(tgt_fi, sr.callee, 0)
            if hit is not None:
                hits += 1
                if not _is_contract_symbol(idx.sem_by_file[hit[0]].symbols[hit[1]]):
                    return False
    return True if hits > 0 else idx.sem_by_file[tgt_fi].is_schema_file


def _site_is_contract_only(idx: _SemIndex, src_fi: int, tgt_fi: int, imp: RawImport) -> bool:
    if imp.kind == "type_import":
        return True
    tgt_sem = idx.sem_by_file[tgt_fi]
    if not tgt_sem.has_ast_semantics:
        tgt_sf = idx.source_files[tgt_fi]
        return tgt_sf.abstract_symbols > 0 and tgt_sf.concrete_symbols == 0
    bindings = [
        ib for ib in idx.sem_by_file[src_fi].import_bindings if ib.line == imp.line and ib.raw_target == imp.raw_target
    ]
    if not bindings:
        return tgt_sem.is_schema_file
    if all(ib.is_type_only for ib in bindings):
        return True
    for ib in bindings:
        if ib.is_type_only:
            continue
        if ib.is_namespace:
            if not _namespace_refs_contract_only(idx, src_fi, tgt_fi, ib.local_name):
                return False
            continue
        lookup = ib.local_name if ib.orig_name == "*" else ib.orig_name
        hit = idx.resolve_exported(tgt_fi, lookup, 0)
        if hit is not None:
            if not _is_contract_symbol(idx.sem_by_file[hit[0]].symbols[hit[1]]):
                return False
        elif not _namespace_refs_contract_only(idx, src_fi, tgt_fi, ib.local_name):
            return False
    return True


def _resolve_unqualified_sym(idx: _SemIndex, sym_id: Dict[Tuple[int, int], int], src_fi: int, callee: str) -> Optional[int]:
    sem = idx.sem_by_file[src_fi]
    for bi in idx.bindings_by_local[src_fi].get(callee, ()):
        ib = sem.import_bindings[bi]
        orig = callee if ib.orig_name == "*" else ib.orig_name
        for tfi in idx.resolved_imports[src_fi].get(ib.raw_target, ()):
            hit = idx.resolve_exported(tfi, orig, 0)
            if hit in sym_id:
                return sym_id[hit]
    for ib in sem.import_bindings:
        if ib.is_wildcard:
            for tfi in idx.resolved_imports[src_fi].get(ib.raw_target, ()):
                hit = idx.resolve_exported(tfi, callee, 0)
                if hit in sym_id:
                    return sym_id[hit]
    if callee in idx.top_sym[src_fi]:
        return sym_id.get((src_fi, idx.top_sym[src_fi][callee]))
    return None


def _resolve_sym_ref(
    idx: _SemIndex,
    sym_id: Dict[Tuple[int, int], int],
    src_fi: int,
    ref_info: Tuple[str, str, str],
) -> Optional[int]:
    caller_owner, qual, callee = ref_info
    if not qual:
        return _resolve_unqualified_sym(idx, sym_id, src_fi, callee)
    if qual in ("self", "this") and caller_owner:
        msi = idx.member_sym[src_fi].get(f"{caller_owner}.{callee}")
        return sym_id.get((src_fi, msi)) if msi is not None else None
    sem = idx.sem_by_file[src_fi]
    qhead = qual.rsplit(".", 1)[-1]
    for bi in idx.bindings_by_local[src_fi].get(qhead, ()):
        ib = sem.import_bindings[bi]
        for tfi in idx.resolved_imports[src_fi].get(ib.raw_target, ()):
            hit = idx.resolve_exported(tfi, callee, 0)
            if hit in sym_id:
                return sym_id[hit]
    ty_hit = idx.resolve_type_in_file(src_fi, qual)
    if ty_hit is not None:
        tfi, tsi = ty_hit
        tname = idx.sem_by_file[tfi].symbols[tsi].name
        msi = idx.member_sym[tfi].get(f"{tname}.{callee}")
        if msi is not None and (tfi, msi) in sym_id:
            return sym_id[(tfi, msi)]
        return sym_id.get((tfi, tsi))
    return None


def _run_symbol_tangles(
    idx: _SemIndex,
    extra_smells: List[List[CodeSmell]],
) -> List[Tuple[Tuple[str, ...], Tuple[str, ...], Tuple[str, ...]]]:
    nodes: List[Tuple[int, str, str, str, int]] = []
    sym_id: Dict[Tuple[int, int], int] = {}
    caller_map: Dict[Tuple[int, str], Tuple[int, str]] = {}
    for fi, sf in enumerate(idx.source_files):
        sem = idx.sem_by_file[fi]
        if not sem.has_ast_semantics:
            continue
        for si, sym in enumerate(sem.symbols):
            nid = len(nodes)
            disp = f"{sym.owner}.{sym.name}" if sym.owner else sym.name
            sym_id[(fi, si)] = nid
            caller_map.setdefault((fi, disp), (nid, sym.owner))
            nodes.append((fi, sf.rel_path, sf.module_id, disp, sym.line))
    if not nodes:
        return []
    adj_sets: List[Set[int]] = [set() for _ in nodes]
    for fi, sem in enumerate(idx.sem_by_file):
        if not sem.has_ast_semantics:
            continue
        for sr in sem.symbol_refs:
            src_entry = caller_map.get((fi, sr.caller))
            if src_entry is None:
                continue
            src_id, owner = src_entry
            tgt_id = _resolve_sym_ref(idx, sym_id, fi, (owner, sr.qualifier, sr.callee))
            if tgt_id is not None and tgt_id != src_id:
                adj_sets[src_id].add(tgt_id)
    adj = [sorted(s) for s in adj_sets]
    cycles: List[Tuple[Tuple[str, ...], Tuple[str, ...], Tuple[str, ...]]] = []
    for comp in _tarjan_scc_int(len(nodes), adj):
        if len(comp) < 2:
            continue
        cnodes = sorted((nodes[u] for u in comp), key=lambda x: (x[1], x[4], x[3]))
        files = tuple(sorted({x[1] for x in cnodes}))
        mods = tuple(sorted({x[2] for x in cnodes}))
        labels = tuple(f"{x[2]}:{x[3]}" for x in cnodes)
        sym_lbl = " <-> ".join(labels[:4]) + (" <-> ..." if len(labels) > 4 else "")
        anchor = cnodes[0]
        if len(files) > 1:
            cycles.append((mods, files, labels))
            extra_smells[anchor[0]].append(
                CodeSmell(
                    kind="symbol-tangle",
                    file=anchor[1],
                    line=anchor[4],
                    symbol=sym_lbl,
                    detail=(
                        f"Cross-file symbol cycle ({len(cnodes)} mutually dependent symbols across {len(files)} files): "
                        f"{sym_lbl}. Break with Dependency Inversion, leaf contract, or coordinator."
                    ),
                    connascence_level="structural",
                )
            )
        elif len(cnodes) >= _INTRA_MODULE_TANGLE_MIN_SYMBOLS:
            extra_smells[anchor[0]].append(
                CodeSmell(
                    kind="symbol-tangle",
                    file=anchor[1],
                    line=anchor[4],
                    symbol=sym_lbl,
                    detail=(
                        f"Intra-module symbol tangle ({len(cnodes)} mutually cyclic symbols in `{anchor[1]}`): "
                        f"{sym_lbl}. Extract cohesive sub-layers to break mutual coupling."
                    ),
                    connascence_level="structural",
                )
            )
    cycles.sort()
    return cycles


def _detect_field_leaks(
    idx: _SemIndex,
    extra_smells: List[List[CodeSmell]],
) -> Set[Tuple[str, str]]:
    field_leak_edges: Set[Tuple[str, str]] = set()
    seen_leaks: Set[Tuple[int, int, str]] = set()
    for fi, sem in enumerate(idx.sem_by_file):
        if not sem.has_ast_semantics:
            continue
        sf = idx.source_files[fi]
        for site in sem.field_accesses:
            hit = idx.resolve_type_in_file(fi, site.receiver_type)
            if hit is None:
                continue
            ofi, osi = hit
            if ofi == fi or idx.source_files[ofi].module_id == sf.module_id:
                continue
            sym = idx.sem_by_file[ofi].symbols[osi]
            if not sym.is_stateful or sym.is_dto or sym.is_abstract:
                continue
            if f"{sym.name}.{site.field}" in idx.member_sym[ofi]:
                continue
            if sym.fields and site.field not in sym.fields and not site.field.startswith("_"):
                continue
            sym_lbl = f"{sym.name}.{site.field}"
            if (fi, site.line, sym_lbl) in seen_leaks:
                continue
            seen_leaks.add((fi, site.line, sym_lbl))
            field_leak_edges.add((sf.module_id, idx.source_files[ofi].module_id))
            extra_smells[fi].append(
                CodeSmell(
                    kind="field-leak",
                    file=sf.rel_path,
                    line=site.line,
                    symbol=sym_lbl,
                    detail=(
                        f"External {_access_verb(site.access_kind)} `{sym_lbl}` (owned by `{idx.source_files[ofi].module_id}`) "
                        f"breaks Parnas information hiding (`{site.receiver}.{site.chain}`)."
                    ),
                    connascence_level="structural",
                )
            )
    return field_leak_edges


def _confirm_pass_throughs(idx: _SemIndex, extra_smells: List[List[CodeSmell]]) -> None:
    for fi, sem in enumerate(idx.sem_by_file):
        if not sem.has_ast_semantics:
            continue
        sf = idx.source_files[fi]
        pt_cnt = 0
        for sym in sem.symbols:
            if not (sym.is_public and sym.is_pass_through):
                continue
            tgt = sym.delegate_target
            last = tgt.rsplit(".", 1)[-1]
            ty_hit = idx.resolve_type_in_file(fi, tgt) or idx.resolve_type_in_file(fi, last)
            if ty_hit is not None and idx.sem_by_file[ty_hit[0]].symbols[ty_hit[1]].kind in ("class", "struct", "enum"):
                sym.is_pass_through = False
                sym.delegate_target = ""
                continue
            pt_cnt += 1
            disp = f"{sym.owner}.{sym.name}" if sym.owner else sym.name
            extra_smells[fi].append(
                CodeSmell(
                    kind="pass-through-wrapper",
                    file=sf.rel_path,
                    line=sym.line,
                    symbol=disp,
                    detail=(
                        f"Public wrapper `{disp}` trivially forwards to `{tgt}` "
                        "without adding abstraction depth (Ousterhout pass-through)."
                    ),
                    connascence_level="structural",
                )
            )
        sem.pass_through_count = pt_cnt


def _build_semantic_edges(
    idx: _SemIndex,
    updated_files: Sequence[SourceFile],
    resolved_imports: Sequence[Dict[str, List[int]]],
    field_leak_edges: Set[Tuple[str, str]],
) -> List[DependencyEdge]:
    pairs: Dict[Tuple[str, str], Tuple[Dict[Tuple[str, int, str, str], str], bool, bool]] = {}
    for fi, sf in enumerate(updated_files):
        for imp in sf.imports:
            intr = _is_intrusive_import(imp)
            for tfi in resolved_imports[fi].get(imp.raw_target, ()):
                tsf = updated_files[tfi]
                if tsf.module_id == sf.module_id:
                    continue
                contract = (not intr) and _site_is_contract_only(idx, fi, tfi, imp)
                pair = (sf.module_id, tsf.module_id)
                sites, prev_intr, prev_con = pairs.get(pair, ({}, False, True))
                sites[(sf.rel_path, imp.line, imp.raw_target, tsf.rel_path)] = imp.kind
                pairs[pair] = (sites, prev_intr or intr, prev_con and contract)

    edges: List[DependencyEdge] = []
    for (src, dst), (sites, intr, con) in sorted(pairs.items()):
        evs = tuple(
            DependencyEvidence(source_file=sf, target_file=tf, line=ln, raw_import=raw, kind=k)
            for (sf, ln, raw, tf), k in sorted(sites.items(), key=lambda kv: (kv[0][0], kv[0][1], kv[0][3], kv[0][2]))
        )
        strength = "intrusive" if (intr or (src, dst) in field_leak_edges) else ("contract" if con else "model")
        edges.append(
            DependencyEdge(
                source=src,
                target=dst,
                weight=len(evs),
                evidences=evs,
                strength=strength,
                distance=tree_distance(src, dst),
            )
        )
    return edges


def run_python_semantic_analysis(
    source_files: List[SourceFile],
    sem_by_file: List[PyFileSemantics],
    resolved_imports: List[Dict[str, List[int]]],
) -> Tuple[List[SourceFile], List[DependencyEdge], SemanticReport]:
    """Run cross-module field-leak, pass-through-wrapper, symbol-tangle, and semantic edge strength checks."""
    idx = _SemIndex(source_files, sem_by_file, resolved_imports)
    extra_smells: List[List[CodeSmell]] = [[] for _ in source_files]
    field_leak_edges = _detect_field_leaks(idx, extra_smells)
    _confirm_pass_throughs(idx, extra_smells)
    symbol_cycles = _run_symbol_tangles(idx, extra_smells)

    updated_files: List[SourceFile] = []
    mod_all_ast: Dict[str, bool] = {}
    mod_pts: Dict[str, int] = {}
    for fi, sf in enumerate(source_files):
        sem = sem_by_file[fi]
        smells = sf.smells + tuple(extra_smells[fi]) if extra_smells[fi] else sf.smells
        updated_files.append(
            replace(
                sf,
                smells=smells,
                has_ast_semantics=sem.has_ast_semantics,
                op_public_symbols=sem.op_public_symbols,
                pub_fn_count=sem.pub_fn_count,
                pass_through_count=sem.pass_through_count,
                is_schema_file=sem.is_schema_file,
            )
        )
        mod_all_ast[sf.module_id] = mod_all_ast.get(sf.module_id, True) and sem.has_ast_semantics
        if sem.pass_through_count > 0:
            mod_pts[sf.module_id] = mod_pts.get(sf.module_id, 0) + sem.pass_through_count

    edges = _build_semantic_edges(idx, updated_files, resolved_imports, field_leak_edges)
    report = SemanticReport(
        symbol_cycles=tuple(symbol_cycles),
        covered_modules=tuple(sorted(m for m, ok in mod_all_ast.items() if ok)),
        field_leak_edges=tuple(sorted(field_leak_edges)),
        module_pass_throughs=tuple(sorted(mod_pts.items())),
    )
    return updated_files, edges, report
