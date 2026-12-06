"""4-Axis Structural Math & Graph Engine: DSM Lower-Triangularization, Propagation Cost, Martin SDP, Module Depth."""

from __future__ import annotations

import math
from collections import defaultdict
from dataclasses import dataclass, field
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.graph_math import (
    DsmGraphAnalysis,
    IndexedDigraph,
    compute_scc_reachability_bitmasks,
    get_native_module,
    popcount,
)
from axiomatic.models import (
    BitRowMatrix,
    CoupledBlock,
    DependencyEdge,
    DsmSummary,
    MatrixRows,
    ModuleMetrics,
    SourceFile,
    SparseWeightMatrix,
)

# Miller's Magical Number 7 +/- 2 (also used in Ousterhout & deslop-please)
COGNITIVE_INTERFACE_LIMIT = 7

__all__ = [
    "COGNITIVE_INTERFACE_LIMIT",
    "DsmEvaluation",
    "DsmGraphAnalysis",
    "ModuleGraph",
    "aggregate_edges",
    "build_module_graph",
    "compute_lower_triangular_ordering",
    "compute_propagation_cost_fast",
    "compute_visibility_matrix",
    "evaluate_dsm",
    "get_native_module",
    "popcount",
]


def aggregate_edges(raw_edges: Sequence[DependencyEdge]) -> List[DependencyEdge]:
    """Deduplicate and merge parallel edges sharing the same (source, target) pair."""
    strength_rank = {"contract": 0, "model": 1, "intrusive": 2}
    grouped: Dict[Tuple[str, str], List[DependencyEdge]] = defaultdict(list)
    for e in raw_edges:
        if e.source != e.target:
            grouped[(e.source, e.target)].append(e)

    merged: List[DependencyEdge] = []
    for (src, dst), items in sorted(grouped.items()):
        if len(items) == 1:
            merged.append(items[0])
            continue
        ev_map = {
            (ev.source_file, ev.target_file, ev.line, ev.raw_import): ev
            for x in items
            for ev in x.evidences
        }
        merged.append(
            DependencyEdge(
                source=src,
                target=dst,
                weight=sum(x.weight for x in items),
                evidences=tuple(sorted(ev_map.values(), key=lambda e: (e.source_file, e.line, e.target_file))),
                strength=max(items, key=lambda x: strength_rank.get(x.strength, 0)).strength,
                distance=min(x.distance for x in items),
            )
        )
    return merged


# Int-indexed module dependency graph supporting repeated what-if queries under edge-removal sets.
ModuleGraph = IndexedDigraph


def build_module_graph(nodes: Sequence[str], edges: Sequence[DependencyEdge]) -> ModuleGraph:
    """Build the weighted module graph once (parallel edges summed, self-loops dropped)."""
    return IndexedDigraph(nodes, ((e.source, e.target, e.weight) for e in edges))


def compute_lower_triangular_ordering(
    nodes: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[List[str], List[List[str]], Dict[str, int]]:
    """Return (ordered_modules, sccs_size_ge_2, module_to_layer).

    Ordering guarantees every DAG edge `src -> dst` has index(src) > index(dst) (below diagonal).
    """
    graph = build_module_graph(nodes, edges)
    order, cycles, layer = graph.lower_triangular_order()
    names = graph.names
    return (
        [names[u] for u in order],
        [[names[u] for u in comp] for comp in cycles],
        {names[u]: layer[u] for u in order},
    )


def compute_propagation_cost_fast(
    nodes: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> float:
    """Compute exact MacCormack Propagation Cost via SCC bitmask condensation (zero NxN allocation)."""
    node_list = list(nodes)
    if not node_list:
        return 0.0
    _, _, _, _, _, pc = compute_scc_reachability_bitmasks(node_list, _module_adjacency(node_list, edges))
    return pc


def _module_adjacency(node_list: Sequence[str], edges: Sequence[DependencyEdge]) -> Dict[str, Set[str]]:
    adj: Dict[str, Set[str]] = {m: set() for m in node_list}
    for e in edges:
        if e.source in adj and e.target in adj and e.source != e.target:
            adj[e.source].add(e.target)
    return adj


def _lazy_matrices(
    node_list: Sequence[str],
    edges: Sequence[DependencyEdge],
    all_sccs: Sequence[List[str]],
    dep_masks: Sequence[int],
) -> Tuple[SparseWeightMatrix, BitRowMatrix]:
    """Direct-weight and transitive-visibility matrices in O(N + E) memory (rows materialize on access)."""
    n = len(node_list)
    idx = {m: i for i, m in enumerate(node_list)}
    direct: List[Dict[int, int]] = [{} for _ in range(n)]
    for e in edges:
        si = idx.get(e.source)
        ti = idx.get(e.target)
        if si is not None and ti is not None and si != ti:
            row = direct[si]
            row[ti] = row.get(ti, 0) + e.weight
    node_to_cid = {u: cid for cid, comp in enumerate(all_sccs) for u in comp}
    # Every member of one SCC shares the same reachability mask (bit j <-> node_list[j]).
    vis_masks = [dep_masks[node_to_cid[u]] for u in node_list]
    return SparseWeightMatrix(n, direct), BitRowMatrix(n, vis_masks)


def compute_visibility_matrix(
    ordered_modules: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[MatrixRows, MatrixRows, float]:
    """Compute direct DSM, transitive visibility matrix V = (I + D)*, and MacCormack Propagation Cost."""
    node_list = list(ordered_modules)
    if not node_list:
        return (), (), 0.0
    adj = _module_adjacency(node_list, edges)
    all_sccs, _, _, dep_masks, _, pc = compute_scc_reachability_bitmasks(node_list, adj)
    direct, vis = _lazy_matrices(node_list, edges, all_sccs, dep_masks)
    return direct, vis, pc


@dataclass(frozen=True)
class DsmEvaluation:
    ordered_modules: Tuple[str, ...]
    matrix: MatrixRows
    visibility_matrix: MatrixRows
    modules: Dict[str, ModuleMetrics]
    edges: Tuple[DependencyEdge, ...]
    coupled_blocks: Tuple[CoupledBlock, ...]
    summary: DsmSummary
    graph_state: Optional[Tuple[ModuleGraph, DsmGraphAnalysis]] = field(default=None, repr=False, compare=False)
    shallow_modules: Tuple[str, ...] = ()


def _annotate_edges(
    dedup_edges: Sequence[DependencyEdge],
    *,
    order_idx: Dict[str, int],
    mod_to_scc: Dict[str, int],
    fan_in: Dict[str, int],
    fan_out: Dict[str, int],
    instability_map: Dict[str, float],
) -> Tuple[List[DependencyEdge], Dict[int, List[DependencyEdge]], Dict[int, int], int, int]:
    annotated: List[DependencyEdge] = []
    upper_by_scc: Dict[int, List[DependencyEdge]] = defaultdict(list)
    internal_by_scc: Dict[int, int] = defaultdict(int)
    sdp_count = 0
    upper_count = 0

    for e in dedup_edges:
        if e.source not in order_idx or e.target not in order_idx or e.source == e.target:
            continue
        is_upper = order_idx[e.source] < order_idx[e.target]
        scc_s, scc_t = mod_to_scc.get(e.source), mod_to_scc.get(e.target)
        is_cycle = scc_s is not None and scc_s == scc_t
        is_sdp = (
            not is_cycle
            and (instability_map[e.target] - instability_map[e.source]) >= 0.35
            and fan_in[e.source] >= 2
            and fan_out[e.target] >= 1
        )
        ae = DependencyEdge(
            source=e.source,
            target=e.target,
            weight=e.weight,
            evidences=e.evidences,
            is_upper_triangle=is_upper,
            is_cycle_edge=is_cycle,
            is_sdp_violation=is_sdp,
            strength=e.strength,
            distance=e.distance,
        )
        annotated.append(ae)
        if is_upper:
            upper_count += 1
            if is_cycle and scc_s is not None:
                upper_by_scc[scc_s].append(ae)
        if is_cycle and scc_s is not None:
            internal_by_scc[scc_s] += 1
        if is_sdp:
            sdp_count += 1
    return annotated, upper_by_scc, internal_by_scc, sdp_count, upper_count


def _classify_module_role(
    scc_id: Optional[int],
    largest_scc_id: Optional[int],
    cycle_sccs: Sequence[List[str]],
    ca: int,
    ce: int,
) -> str:
    if scc_id is not None and (scc_id == largest_scc_id or len(cycle_sccs[scc_id]) >= 3):
        return "core"
    if ca == 0 and ce == 0:
        return "isolated"
    if ca >= 2 and ce <= 1:
        return "shared"
    if ce >= 2 and ca == 0:
        return "control"
    return "periphery"


def _classify_main_sequence_zone(
    *,
    instab: float,
    abst_ratio: float,
    ca: int,
    dist: float,
    cc: int,
    max_fn_cc: int,
) -> str:
    is_complex_concrete = cc >= 85 or max_fn_cc >= 35
    if instab <= 0.25 and abst_ratio <= 0.25 and ca >= 3 and dist >= 0.55 and is_complex_concrete:
        return "zone-of-pain"
    if instab >= 0.75 and abst_ratio >= 0.75 and ca == 0 and dist >= 0.55:
        return "zone-of-uselessness"
    return "balanced"


def _compute_semantic_depth(
    files: Sequence[SourceFile],
    metrics: Tuple[int, int, int, int, float],
) -> Tuple[float, bool]:
    loc, pub, priv, cc, exposure = metrics
    has_ast = bool(files) and all(f.has_ast_semantics for f in files)
    all_schema = has_ast and all(f.is_schema_file for f in files)
    eff_pub = sum(f.op_public_symbols if f.op_public_symbols is not None else f.public_symbols for f in files) if has_ast else pub
    pt_count = sum(f.pass_through_count for f in files)
    pub_fn_count = sum(f.pub_fn_count for f in files) if has_ast else 0
    pt_ratio = (pt_count / pub_fn_count) if pub_fn_count > 0 else 0.0
    loc_per_pub = loc / max(eff_pub, 1)
    cc_per_pub = cc / max(eff_pub, 1)
    raw_depth = loc_per_pub * (1.2 - 0.5 * exposure) * 1.5
    if all_schema:
        adjusted_depth = max(60.0, raw_depth)
    elif has_ast:
        adjusted_depth = raw_depth * (1.0 - 0.65 * pt_ratio)
    else:
        adjusted_depth = raw_depth
    depth_score = round(min(100.0, max(0.0, adjusted_depth)), 1)
    if all_schema:
        is_shallow = False
    elif has_ast:
        is_shallow = (
            (pt_count >= 2 and pt_ratio >= 0.5 and eff_pub >= 2 and loc_per_pub < 25.0)
            or (eff_pub > COGNITIVE_INTERFACE_LIMIT and eff_pub >= priv and loc_per_pub < 18.0 and cc_per_pub < 4.0)
        )
    else:
        is_shallow = pub > COGNITIVE_INTERFACE_LIMIT and pub >= priv and loc_per_pub < 18.0
    return depth_score, is_shallow


def _compute_single_module_metric(
    mod_id: str,
    files: Sequence[SourceFile],
    *,
    trans_dependents: int,
    trans_deps: int,
    n_mods: int,
    ca: int,
    ce: int,
    instab: float,
    scc_id: Optional[int],
    largest_scc_id: Optional[int],
    cycle_sccs: Sequence[List[str]],
    layer: int,
) -> Tuple[ModuleMetrics, bool, bool]:
    n_files = len(files)
    if n_files == 1:
        f0 = files[0]
        loc = f0.loc
        pub = f0.public_symbols
        priv = f0.private_symbols
        abst = f0.abstract_symbols
        conc = f0.concrete_symbols
        cc = f0.cyclomatic_complexity
        max_fn_cc = f0.max_function_complexity
        smells_n = len(f0.smells)
        file_paths: Tuple[str, ...] = (f0.rel_path,)
        langs: Tuple[str, ...] = (f0.language,)
    elif n_files == 0:
        loc = pub = priv = abst = conc = cc = smells_n = 0
        max_fn_cc = 1
        file_paths = ()
        langs = ()
    else:
        loc = pub = priv = abst = conc = cc = smells_n = 0
        max_fn_cc = files[0].max_function_complexity
        lang_set: Set[str] = set()
        for f in files:
            loc += f.loc
            pub += f.public_symbols
            priv += f.private_symbols
            abst += f.abstract_symbols
            conc += f.concrete_symbols
            cc += f.cyclomatic_complexity
            if f.max_function_complexity > max_fn_cc:
                max_fn_cc = f.max_function_complexity
            smells_n += len(f.smells)
            lang_set.add(f.language)
        file_paths = tuple(sorted(f.rel_path for f in files))
        langs = tuple(sorted(lang_set))

    abst_ratio = round((abst / (abst + conc)) if (abst + conc) > 0 else 0.0, 4)
    dist = round(abs(abst_ratio + instab - 1.0), 4) if (abst + conc > 0 or ca + ce > 0) else 0.0
    zone = _classify_main_sequence_zone(
        instab=instab, abst_ratio=abst_ratio, ca=ca, dist=dist, cc=cc, max_fn_cc=max_fn_cc
    )

    total_sym = pub + priv
    exposure = round((pub / total_sym) if total_sym > 0 else 0.0, 4)
    depth_score, is_shallow = _compute_semantic_depth(files, (loc, pub, priv, cc, exposure))
    is_god = loc >= 1200 or (cc >= 150 and (ca + ce) >= 6)

    cycle_factor = 1.5 if scc_id is not None else 0.0
    blast_factor = (trans_dependents / max(n_mods - 1, 1)) * 2.5 if n_mods > 1 else 0.0
    pain = round(math.log2(1.0 + max(cc, 1)) * 0.65 * (1.0 + cycle_factor + blast_factor), 2)

    mm = ModuleMetrics(
        module_id=mod_id,
        files=file_paths,
        languages=langs,
        loc=loc,
        file_count=n_files,
        scc_id=scc_id,
        layer=layer,
        role=_classify_module_role(scc_id, largest_scc_id, cycle_sccs, ca, ce),
        fan_in=ca,
        fan_out=ce,
        transitive_dependents=trans_dependents,
        transitive_dependencies=trans_deps,
        instability=round(instab, 4),
        abstractness=abst_ratio,
        main_seq_distance=dist,
        zone=zone,
        public_symbols=pub,
        private_symbols=priv,
        exposure_ratio=exposure,
        depth_score=depth_score,
        cyclomatic_complexity=cc,
        max_function_complexity=max_fn_cc,
        smell_count=smells_n,
        pain_score=pain,
    )
    return mm, is_shallow, is_god


def _score_and_grade(
    *,
    n_mods: int,
    modules_in_cycles: int,
    upper_count: int,
    propagation_cost: float,
    sdp_count: int,
    zone_pain_count: int,
    shallow_count: int,
    god_count: int,
    total_smells: int,
) -> Tuple[float, str]:
    cycle_frac = (modules_in_cycles / n_mods) if n_mods > 0 else 0.0
    pc_baseline = min(0.60, (1.0 / n_mods) + 0.25) if n_mods > 0 else 0.25
    penalty = (
        min(40.0, cycle_frac * 35.0 + min(upper_count, 10) * 2.5)
        + min(20.0, max(0.0, (propagation_cost - pc_baseline) * 35.0))
        + min(20.0, sdp_count * 3.0 + zone_pain_count * 2.5)
        + min(20.0, shallow_count * 2.5 + god_count * 4.0 + min(total_smells, 20) * 0.4)
    )
    health = round(max(0.0, min(100.0, 100.0 - penalty)), 1)
    for cutoff, label in ((95.0, "A+"), (88.0, "A"), (78.0, "B"), (65.0, "C"), (50.0, "D")):
        if health >= cutoff:
            return health, label
    return health, "F"


def _build_coupled_blocks(
    cycle_sccs: Sequence[List[str]],
    modules_metrics: Dict[str, ModuleMetrics],
    upper_by_scc: Dict[int, List[DependencyEdge]],
    internal_by_scc: Dict[int, int],
) -> List[CoupledBlock]:
    blocks: List[CoupledBlock] = []
    for scc_id, comp in enumerate(cycle_sccs):
        u_edges = tuple(sorted(upper_by_scc.get(scc_id, ()), key=lambda e: (-e.weight, e.source, e.target)))
        sev = "critical" if len(comp) >= 4 else ("high" if len(comp) >= 3 or len(u_edges) >= 2 else "medium")
        blocks.append(
            CoupledBlock(
                scc_id=scc_id,
                modules=tuple(comp),
                internal_edges=internal_by_scc.get(scc_id, 0),
                upper_triangle_edges=u_edges,
                total_loc=sum(modules_metrics[m].loc for m in comp),
                severity=sev,
            )
        )
    return blocks


def _collect_all_module_metrics(
    graph: ModuleGraph,
    analysis: DsmGraphAnalysis,
    mod_files: Dict[str, List[SourceFile]],
    *,
    fan_in_idx: Sequence[int],
    fan_out_idx: Sequence[int],
    instability_map: Dict[str, float],
    mod_to_scc: Dict[str, int],
    largest_scc_id: Optional[int],
    cycle_sccs: Sequence[List[str]],
) -> Tuple[Dict[str, ModuleMetrics], int, int, int, int, int, List[float], Tuple[str, ...]]:
    names = graph.names
    n_mods = len(names)
    comp_of = analysis.comp_of
    node_layer = analysis.node_layer
    dep_counts = [max(0, popcount(m) - 1) for m in analysis.dep_masks]
    rdep_counts = [max(0, popcount(m) - 1) for m in analysis.rdep_masks]

    modules_metrics: Dict[str, ModuleMetrics] = {}
    shallow_mods: List[str] = []
    zone_pain = zone_useless = shallow_count = god_count = total_smells = 0
    main_seq_distances: List[float] = []

    for u in analysis.order:
        m = names[u]
        cid = comp_of[u]
        mm, is_sh, is_gd = _compute_single_module_metric(
            m,
            mod_files[m],
            trans_dependents=rdep_counts[cid],
            trans_deps=dep_counts[cid],
            n_mods=n_mods,
            ca=fan_in_idx[u],
            ce=fan_out_idx[u],
            instab=instability_map[m],
            scc_id=mod_to_scc.get(m),
            largest_scc_id=largest_scc_id,
            cycle_sccs=cycle_sccs,
            layer=node_layer[u],
        )
        modules_metrics[m] = mm
        total_smells += mm.smell_count
        if (mm.fan_in + mm.fan_out) > 0:
            main_seq_distances.append(mm.main_seq_distance)
        zone_pain += 1 if mm.zone == "zone-of-pain" else 0
        zone_useless += 1 if mm.zone == "zone-of-uselessness" else 0
        if is_sh:
            shallow_count += 1
            shallow_mods.append(m)
        god_count += 1 if is_gd else 0
    return (
        modules_metrics,
        zone_pain,
        zone_useless,
        shallow_count,
        god_count,
        total_smells,
        main_seq_distances,
        tuple(sorted(shallow_mods)),
    )


def _fan_metrics_from_graph(
    graph: ModuleGraph,
) -> Tuple[List[int], List[int], Dict[str, int], Dict[str, int], Dict[str, float]]:
    names = graph.names
    n_mods = len(names)
    fan_out_idx = [len(vs) for vs in graph.succ]
    fan_in_idx = [0] * n_mods
    for vs in graph.succ:
        for v in vs:
            fan_in_idx[v] += 1
    fan_in = {names[u]: fan_in_idx[u] for u in range(n_mods)}
    fan_out = {names[u]: fan_out_idx[u] for u in range(n_mods)}
    instability_map = {
        names[u]: (fan_out_idx[u] / (fan_in_idx[u] + fan_out_idx[u])) if (fan_in_idx[u] + fan_out_idx[u]) > 0 else 0.0
        for u in range(n_mods)
    }
    return fan_in_idx, fan_out_idx, fan_in, fan_out, instability_map


def evaluate_dsm(
    source_files: Sequence[SourceFile],
    raw_edges: Sequence[DependencyEdge],
    granularity: str,
) -> DsmEvaluation:
    """Compute complete deterministic 4-axis DSM, Martin SDP, Ousterhout depth, and health score."""
    mod_files: Dict[str, List[SourceFile]] = defaultdict(list)
    lang_counts: Dict[str, int] = defaultdict(int)
    total_loc = 0
    for sf in source_files:
        mod_files[sf.module_id].append(sf)
        lang_counts[sf.language] += 1
        total_loc += sf.loc

    dedup_edges = aggregate_edges(raw_edges)
    graph = build_module_graph(list(mod_files.keys()), dedup_edges)
    analysis = graph.analyze_dsm()
    names = graph.names
    n_mods = len(names)
    order = analysis.order
    pos = analysis.pos

    ordered_modules = [names[u] for u in order]
    cycle_sccs = [[names[u] for u in comp] for comp in analysis.cycles]
    order_idx = {names[u]: pos[u] for u in range(n_mods)}
    mod_to_scc = {m: cid for cid, comp in enumerate(cycle_sccs) for m in comp}
    propagation_cost = analysis.propagation_cost

    direct_rows = [{pos[v]: w for v, w in graph.wsucc[u]} for u in order]
    vis_masks = [analysis.dep_masks[analysis.comp_of[u]] for u in order]
    direct_mat = SparseWeightMatrix(n_mods, direct_rows)
    vis_mat = BitRowMatrix(n_mods, vis_masks)

    fan_in_idx, fan_out_idx, fan_in, fan_out, instability_map = _fan_metrics_from_graph(graph)

    annotated_edges, upper_by_scc, internal_by_scc, sdp_count, upper_count = _annotate_edges(
        dedup_edges,
        order_idx=order_idx,
        mod_to_scc=mod_to_scc,
        fan_in=fan_in,
        fan_out=fan_out,
        instability_map=instability_map,
    )
    largest_scc_id = (
        max(range(len(cycle_sccs)), key=lambda i: len(cycle_sccs[i])) if cycle_sccs else None
    )

    modules_metrics, zone_pain, zone_useless, shallow_count, god_count, total_smells, main_seq_distances, shallow_mods = (
        _collect_all_module_metrics(
            graph,
            analysis,
            mod_files,
            fan_in_idx=fan_in_idx,
            fan_out_idx=fan_out_idx,
            instability_map=instability_map,
            mod_to_scc=mod_to_scc,
            largest_scc_id=largest_scc_id,
            cycle_sccs=cycle_sccs,
        )
    )

    coupled_blocks = _build_coupled_blocks(cycle_sccs, modules_metrics, upper_by_scc, internal_by_scc)
    total_edges = len(annotated_edges)
    classification = "COUPLED" if (upper_count > 0 or coupled_blocks) else ("UNCOUPLED" if total_edges == 0 else "DECOUPLED")
    modules_in_cycles = sum(len(cb.modules) for cb in coupled_blocks)
    core_size = len(cycle_sccs[largest_scc_id]) if largest_scc_id is not None else 0
    hotspot_count = sum(
        1
        for mm in modules_metrics.values()
        if mm.pain_score >= 14.0 and (mm.cyclomatic_complexity >= 80 or mm.loc >= 500 or mm.scc_id is not None)
    )
    health, grade = _score_and_grade(
        n_mods=n_mods,
        modules_in_cycles=modules_in_cycles,
        upper_count=upper_count,
        propagation_cost=propagation_cost,
        sdp_count=sdp_count,
        zone_pain_count=zone_pain,
        shallow_count=shallow_count,
        god_count=god_count,
        total_smells=total_smells,
    )

    summary = DsmSummary(
        total_files=len(source_files),
        total_modules=n_mods,
        total_loc=total_loc,
        total_edges=total_edges,
        languages=dict(sorted(lang_counts.items())),
        granularity=granularity,
        matrix_classification=classification,
        scc_count=len(coupled_blocks),
        modules_in_cycles=modules_in_cycles,
        core_ratio=round((core_size / n_mods) if n_mods > 0 else 0.0, 4),
        upper_triangle_edges=upper_count,
        feedback_ratio=round((upper_count / total_edges) if total_edges > 0 else 0.0, 4),
        propagation_cost=propagation_cost,
        direct_density=round((total_edges / (n_mods * (n_mods - 1))) if n_mods > 1 else 0.0, 4),
        sdp_violations=sdp_count,
        avg_main_seq_distance=round(sum(main_seq_distances) / len(main_seq_distances), 4) if main_seq_distances else 0.0,
        zone_of_pain_count=zone_pain,
        zone_of_uselessness_count=zone_useless,
        shallow_modules=shallow_count,
        god_modules=god_count,
        smell_count=total_smells,
        hotspot_count=hotspot_count,
        health_score=health,
        grade=grade,
    )

    return DsmEvaluation(
        ordered_modules=tuple(ordered_modules),
        matrix=direct_mat,
        visibility_matrix=vis_mat,
        modules=modules_metrics,
        edges=tuple(annotated_edges),
        coupled_blocks=tuple(coupled_blocks),
        summary=summary,
        graph_state=(graph, analysis),
        shallow_modules=shallow_mods,
    )
