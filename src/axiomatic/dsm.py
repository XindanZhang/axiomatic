"""4-Axis Structural Math & Graph Engine: DSM Lower-Triangularization, Propagation Cost, Martin SDP, Module Depth."""

from __future__ import annotations

import math
from collections import defaultdict
from dataclasses import dataclass
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.graph_math import (
    compute_scc_reachability_bitmasks,
    order_scc_min_feedback,
    tarjan_scc,
    topological_scc_condensation,
)
from axiomatic.models import (
    CoupledBlock,
    DependencyEdge,
    DsmSummary,
    ModuleMetrics,
    SourceFile,
)

# Miller's Magical Number 7 +/- 2 (also used in Ousterhout & deslop-please)
COGNITIVE_INTERFACE_LIMIT = 7

__all__ = [
    "COGNITIVE_INTERFACE_LIMIT",
    "DsmEvaluation",
    "aggregate_edges",
    "compute_lower_triangular_ordering",
    "compute_propagation_cost_fast",
    "compute_visibility_matrix",
    "evaluate_dsm",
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


def compute_lower_triangular_ordering(
    nodes: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[List[str], List[List[str]], Dict[str, int]]:
    """Return (ordered_modules, sccs_size_ge_2, module_to_layer).

    Ordering guarantees every DAG edge `src -> dst` has index(src) > index(dst) (below diagonal).
    """
    node_list = sorted(set(nodes))
    adj: Dict[str, Set[str]] = {n: set() for n in node_list}
    edge_weights: Dict[Tuple[str, str], int] = {}
    for e in edges:
        if e.source in adj and e.target in adj and e.source != e.target:
            adj[e.source].add(e.target)
            edge_weights[(e.source, e.target)] = edge_weights.get((e.source, e.target), 0) + e.weight

    all_sccs = tarjan_scc(node_list, adj)
    ordered_cids, comp_layer = topological_scc_condensation(all_sccs, adj)

    ordered_modules: List[str] = []
    module_to_layer: Dict[str, int] = {}
    cycle_sccs: List[List[str]] = []

    for cid in ordered_cids:
        comp = all_sccs[cid]
        ordered_comp = order_scc_min_feedback(comp, edge_weights) if len(comp) >= 2 else comp
        if len(comp) >= 2:
            cycle_sccs.append(ordered_comp)
        for u in ordered_comp:
            ordered_modules.append(u)
            module_to_layer[u] = comp_layer[cid]

    return ordered_modules, cycle_sccs, module_to_layer


def compute_propagation_cost_fast(
    nodes: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> float:
    """Compute exact MacCormack Propagation Cost via SCC bitmask condensation (zero NxN allocation)."""
    node_list = list(nodes)
    if not node_list:
        return 0.0
    adj: Dict[str, Set[str]] = {u: set() for u in node_list}
    for e in edges:
        if e.source in adj and e.target in adj and e.source != e.target:
            adj[e.source].add(e.target)
    _, _, _, _, _, pc = compute_scc_reachability_bitmasks(node_list, adj)
    return pc


def compute_visibility_matrix(
    ordered_modules: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[Tuple[Tuple[int, ...], ...], Tuple[Tuple[int, ...], ...], float]:
    """Compute direct DSM, transitive visibility matrix V = (I + D)*, and MacCormack Propagation Cost."""
    node_list = list(ordered_modules)
    n = len(node_list)
    if n == 0:
        return (), (), 0.0

    idx = {m: i for i, m in enumerate(node_list)}
    direct = [[0] * n for _ in range(n)]
    adj: Dict[str, Set[str]] = {m: set() for m in node_list}

    for e in edges:
        if e.source in idx and e.target in idx and e.source != e.target:
            si, ti = idx[e.source], idx[e.target]
            direct[si][ti] += e.weight
            adj[e.source].add(e.target)

    all_sccs, _, _, dep_masks, _, pc = compute_scc_reachability_bitmasks(node_list, adj)
    node_to_cid = {u: cid for cid, comp in enumerate(all_sccs) for u in comp}

    vis_rows: List[Tuple[int, ...]] = []
    for u in node_list:
        mask = dep_masks[node_to_cid[u]]
        vis_rows.append(tuple(1 if (mask >> j) & 1 else 0 for j in range(n)))

    return (
        tuple(tuple(row) for row in direct),
        tuple(vis_rows),
        pc,
    )


@dataclass(frozen=True)
class DsmEvaluation:
    ordered_modules: Tuple[str, ...]
    matrix: Tuple[Tuple[int, ...], ...]
    visibility_matrix: Tuple[Tuple[int, ...], ...]
    modules: Dict[str, ModuleMetrics]
    edges: Tuple[DependencyEdge, ...]
    coupled_blocks: Tuple[CoupledBlock, ...]
    summary: DsmSummary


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
    loc = sum(f.loc for f in files)
    pub = sum(f.public_symbols for f in files)
    priv = sum(f.private_symbols for f in files)
    abst = sum(f.abstract_symbols for f in files)
    conc = sum(f.concrete_symbols for f in files)
    cc = sum(f.cyclomatic_complexity for f in files)
    max_fn_cc = max((f.max_function_complexity for f in files), default=1)
    smells_n = sum(len(f.smells) for f in files)

    abst_ratio = round((abst / (abst + conc)) if (abst + conc) > 0 else 0.0, 4)
    dist = round(abs(abst_ratio + instab - 1.0), 4) if (abst + conc > 0 or ca + ce > 0) else 0.0
    zone = _classify_main_sequence_zone(
        instab=instab, abst_ratio=abst_ratio, ca=ca, dist=dist, cc=cc, max_fn_cc=max_fn_cc
    )

    total_sym = pub + priv
    exposure = round((pub / total_sym) if total_sym > 0 else 0.0, 4)
    loc_per_pub = loc / max(pub, 1)
    depth_score = round(min(100.0, loc_per_pub * (1.2 - 0.5 * exposure) * 1.5), 1)
    is_shallow = pub > COGNITIVE_INTERFACE_LIMIT and pub >= priv and loc_per_pub < 18.0
    is_god = loc >= 1200 or (cc >= 150 and (ca + ce) >= 6)

    cycle_factor = 1.5 if scc_id is not None else 0.0
    blast_factor = (trans_dependents / max(n_mods - 1, 1)) * 2.5 if n_mods > 1 else 0.0
    pain = round(math.log2(1.0 + max(cc, 1)) * 0.65 * (1.0 + cycle_factor + blast_factor), 2)

    mm = ModuleMetrics(
        module_id=mod_id,
        files=tuple(sorted(f.rel_path for f in files)),
        languages=tuple(sorted({f.language for f in files})),
        loc=loc,
        file_count=len(files),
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


def _compute_fan_metrics(
    ordered_modules: Sequence[str],
    dedup_edges: Sequence[DependencyEdge],
    order_idx: Dict[str, int],
) -> Tuple[Dict[str, int], Dict[str, int], Dict[str, float]]:
    fan_in: Dict[str, int] = {m: 0 for m in ordered_modules}
    fan_out: Dict[str, int] = {m: 0 for m in ordered_modules}
    for e in dedup_edges:
        if e.source in order_idx and e.target in order_idx and e.source != e.target:
            fan_out[e.source] += 1
            fan_in[e.target] += 1
    instability_map = {
        m: (fan_out[m] / (fan_in[m] + fan_out[m])) if (fan_in[m] + fan_out[m]) > 0 else 0.0
        for m in ordered_modules
    }
    return fan_in, fan_out, instability_map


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
    ordered_modules: Sequence[str],
    mod_files: Dict[str, List[SourceFile]],
    *,
    node_to_cid: Dict[str, int],
    dep_masks: Sequence[int],
    rdep_masks: Sequence[int],
    fan_in: Dict[str, int],
    fan_out: Dict[str, int],
    instability_map: Dict[str, float],
    mod_to_scc: Dict[str, int],
    largest_scc_id: Optional[int],
    cycle_sccs: Sequence[List[str]],
    mod_to_layer: Dict[str, int],
) -> Tuple[Dict[str, ModuleMetrics], int, int, int, int, int, List[float]]:
    n_mods = len(ordered_modules)
    modules_metrics: Dict[str, ModuleMetrics] = {}
    zone_pain = zone_useless = shallow_count = god_count = total_smells = 0
    main_seq_distances: List[float] = []

    for m in ordered_modules:
        cid = node_to_cid[m]
        mm, is_sh, is_gd = _compute_single_module_metric(
            m,
            mod_files[m],
            trans_dependents=max(0, bin(rdep_masks[cid]).count("1") - 1),
            trans_deps=max(0, bin(dep_masks[cid]).count("1") - 1),
            n_mods=n_mods,
            ca=fan_in[m],
            ce=fan_out[m],
            instab=instability_map[m],
            scc_id=mod_to_scc.get(m),
            largest_scc_id=largest_scc_id,
            cycle_sccs=cycle_sccs,
            layer=mod_to_layer.get(m, 0),
        )
        modules_metrics[m] = mm
        total_smells += mm.smell_count
        if (mm.fan_in + mm.fan_out) > 0:
            main_seq_distances.append(mm.main_seq_distance)
        zone_pain += 1 if mm.zone == "zone-of-pain" else 0
        zone_useless += 1 if mm.zone == "zone-of-uselessness" else 0
        shallow_count += 1 if is_sh else 0
        god_count += 1 if is_gd else 0
    return modules_metrics, zone_pain, zone_useless, shallow_count, god_count, total_smells, main_seq_distances


def evaluate_dsm(
    source_files: Sequence[SourceFile],
    raw_edges: Sequence[DependencyEdge],
    granularity: str,
) -> DsmEvaluation:
    """Compute complete deterministic 4-axis DSM, Martin SDP, Ousterhout depth, and health score."""
    mod_files: Dict[str, List[SourceFile]] = defaultdict(list)
    lang_counts: Dict[str, int] = defaultdict(int)
    for sf in source_files:
        mod_files[sf.module_id].append(sf)
        lang_counts[sf.language] += 1

    dedup_edges = aggregate_edges(raw_edges)
    ordered_modules, cycle_sccs, mod_to_layer = compute_lower_triangular_ordering(
        sorted(mod_files.keys()), dedup_edges
    )
    order_idx = {m: i for i, m in enumerate(ordered_modules)}
    mod_to_scc = {m: cid for cid, comp in enumerate(cycle_sccs) for m in comp}

    adj: Dict[str, Set[str]] = {m: set() for m in ordered_modules}
    for e in dedup_edges:
        if e.source in order_idx and e.target in order_idx and e.source != e.target:
            adj[e.source].add(e.target)
    all_sccs, _, _, dep_masks, rdep_masks, _ = compute_scc_reachability_bitmasks(ordered_modules, adj)
    node_to_cid = {u: cid for cid, comp in enumerate(all_sccs) for u in comp}
    direct_mat, vis_mat, propagation_cost = compute_visibility_matrix(ordered_modules, dedup_edges)

    fan_in, fan_out, instability_map = _compute_fan_metrics(ordered_modules, dedup_edges, order_idx)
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

    n_mods = len(ordered_modules)
    modules_metrics, zone_pain, zone_useless, shallow_count, god_count, total_smells, main_seq_distances = (
        _collect_all_module_metrics(
            ordered_modules,
            mod_files,
            node_to_cid=node_to_cid,
            dep_masks=dep_masks,
            rdep_masks=rdep_masks,
            fan_in=fan_in,
            fan_out=fan_out,
            instability_map=instability_map,
            mod_to_scc=mod_to_scc,
            largest_scc_id=largest_scc_id,
            cycle_sccs=cycle_sccs,
            mod_to_layer=mod_to_layer,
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
        total_loc=sum(f.loc for f in source_files),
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
    )
