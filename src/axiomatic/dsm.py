"""Axis 1-4 Math & Graph Engine: DSM Lower-Triangularization, Tarjan SCC, Propagation Cost, Martin SDP, Module Depth."""

from __future__ import annotations

import math
from collections import defaultdict, deque
from dataclasses import dataclass
from typing import Dict, Iterable, List, Optional, Sequence, Set, Tuple

from axiomatic.git_history import GitAnalysis, ModuleGitStats
from axiomatic.models import (
    CoupledBlock,
    DependencyEdge,
    DsmSummary,
    ModuleMetrics,
    SourceFile,
)

# Miller's Magical Number 7 +/- 2 (also used in Ousterhout & deslop-please)
COGNITIVE_INTERFACE_LIMIT = 7


def tarjan_scc(nodes: Sequence[str], adj: Dict[str, Set[str]]) -> List[List[str]]:
    """Compute Strongly Connected Components deterministically using iterative Tarjan's algorithm."""
    index_counter = 0
    indices: Dict[str, int] = {}
    lowlink: Dict[str, int] = {}
    on_stack: Set[str] = set()
    stack: List[str] = []
    sccs: List[List[str]] = []

    for start in nodes:
        if start in indices:
            continue
        # Call stack holds (node, iterator_of_sorted_neighbors)
        call_stack: List[Tuple[str, int, List[str]]] = []
        indices[start] = lowlink[start] = index_counter
        index_counter += 1
        stack.append(start)
        on_stack.add(start)
        call_stack.append((start, 0, sorted(adj.get(start, ()))))

        while call_stack:
            v, ptr, neighbors = call_stack[-1]
            if ptr < len(neighbors):
                call_stack[-1] = (v, ptr + 1, neighbors)
                w = neighbors[ptr]
                if w not in indices:
                    indices[w] = lowlink[w] = index_counter
                    index_counter += 1
                    stack.append(w)
                    on_stack.add(w)
                    call_stack.append((w, 0, sorted(adj.get(w, ()))))
                elif w in on_stack:
                    if indices[w] < lowlink[v]:
                        lowlink[v] = indices[w]
            else:
                call_stack.pop()
                if call_stack:
                    parent = call_stack[-1][0]
                    if lowlink[v] < lowlink[parent]:
                        lowlink[parent] = lowlink[v]
                if lowlink[v] == indices[v]:
                    comp: List[str] = []
                    while True:
                        w = stack.pop()
                        on_stack.remove(w)
                        comp.append(w)
                        if w == v:
                            break
                    comp.sort()
                    sccs.append(comp)
    return sccs


def order_scc_min_feedback(
    members: Sequence[str],
    edge_weights: Dict[Tuple[str, str], int],
) -> List[str]:
    """Order nodes inside an SCC to minimize upper-triangle feedback edge weight.

    Convention: edge `u -> v` (u depends on v) is BELOW diagonal when index(u) > index(v).
    So foundation targets (high in-weight) belong earlier (small index), and consumers later.
    Uses exact bitmask DP for |SCC| <= 10, and Eades-Lin-Smyth greedy heuristic for larger SCCs.
    """
    nodes = list(members)
    n = len(nodes)
    if n <= 1:
        return nodes

    if n <= 10:
        # Exact bitmask DP: dp[mask] = minimum upper-triangle penalty for placing `mask` as prefix
        # When placing `k` NEXT after `mask`, any edge `u -> k` with `u in mask` has index(u) < index(k)
        # => UPPER TRIANGLE violation!
        idx_map = {u: i for i, u in enumerate(nodes)}
        w = [[0] * n for _ in range(n)]
        for i, u in enumerate(nodes):
            for j, v in enumerate(nodes):
                if i != j:
                    w[i][j] = edge_weights.get((u, v), 0)

        size = 1 << n
        inf = math.inf
        dp: List[float] = [inf] * size
        parent = [-1] * size
        dp[0] = 0.0

        for mask in range(size):
            cur_cost = dp[mask]
            if cur_cost == inf:
                continue
            for nxt in range(n):
                if mask & (1 << nxt):
                    continue
                # Penalty = sum of weights of edges u -> nxt where u is already placed before nxt
                pen = 0
                m = mask
                while m:
                    lsb = m & -m
                    u_idx = lsb.bit_length() - 1
                    pen += w[u_idx][nxt]
                    m ^= lsb
                nmask = mask | (1 << nxt)
                cand = cur_cost + pen
                if cand < dp[nmask]:
                    dp[nmask] = cand
                    parent[nmask] = nxt

        order_idx: List[int] = []
        mask = size - 1
        while mask:
            last = parent[mask]
            order_idx.append(last)
            mask ^= 1 << last
        order_idx.reverse()
        return [nodes[i] for i in order_idx]

    # Eades-Lin-Smyth greedy tournament ordering for large SCCs
    remaining = set(nodes)
    left: List[str] = []
    right: List[str] = []
    while remaining:
        # Place pure sinks (depend on nothing in remaining) on the left (foundations)
        placed = False
        for u in sorted(remaining):
            out_w = sum(edge_weights.get((u, v), 0) for v in remaining if v != u)
            if out_w == 0:
                left.append(u)
                remaining.remove(u)
                placed = True
                break
        if placed:
            continue
        # Place pure sources (nothing in remaining depends on them) on the right (top consumers)
        for u in sorted(remaining):
            in_w = sum(edge_weights.get((v, u), 0) for v in remaining if v != u)
            if in_w == 0:
                right.append(u)
                remaining.remove(u)
                placed = True
                break
        if placed:
            continue
        # Pick node with largest (in_w - out_w) for left (most foundational)
        best = max(
            sorted(remaining),
            key=lambda u: (
                sum(edge_weights.get((v, u), 0) for v in remaining if v != u)
                - sum(edge_weights.get((u, v), 0) for v in remaining if v != u)
            ),
        )
        left.append(best)
        remaining.remove(best)
    right.reverse()
    return left + right


def compute_lower_triangular_ordering(
    nodes: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[List[str], List[List[str]], Dict[str, int]]:
    """Return (ordered_modules, sccs_size_ge_2, module_to_layer).

    Ordering guarantees that every DAG edge `src -> dst` has index(src) > index(dst)
    (strictly below the diagonal in DSM where rows depend on columns).
    """
    node_list = sorted(set(nodes))
    adj: Dict[str, Set[str]] = {n: set() for n in node_list}
    edge_weights: Dict[Tuple[str, str], int] = {}
    for e in edges:
        if e.source in adj and e.target in adj and e.source != e.target:
            adj[e.source].add(e.target)
            edge_weights[(e.source, e.target)] = edge_weights.get((e.source, e.target), 0) + e.weight

    all_sccs = tarjan_scc(node_list, adj)
    node_to_comp: Dict[str, int] = {}
    for cid, comp in enumerate(all_sccs):
        for u in comp:
            node_to_comp[u] = cid

    # Build condensation graph where dep_of[c_src] contains c_dst (c_src depends on c_dst).
    # We want c_dst BEFORE c_src in topological order!
    num_c = len(all_sccs)
    comp_deps: Dict[int, Set[int]] = {i: set() for i in range(num_c)}
    comp_rdeps: Dict[int, Set[int]] = {i: set() for i in range(num_c)}
    for u, targets in adj.items():
        cu = node_to_comp[u]
        for v in targets:
            cv = node_to_comp[v]
            if cu != cv:
                comp_deps[cu].add(cv)
                comp_rdeps[cv].add(cu)

    # Kahn's topological sort starting from leaf components (comp_deps == empty)
    in_deg = {c: len(comp_deps[c]) for c in range(num_c)}
    comp_layer: Dict[int, int] = {c: 0 for c in range(num_c)}
    ready = sorted(
        [c for c in range(num_c) if in_deg[c] == 0],
        key=lambda c: (-len(comp_rdeps[c]), all_sccs[c][0]),
    )
    ordered_comps: List[int] = []

    while ready:
        c = ready.pop(0)
        ordered_comps.append(c)
        for consumer in sorted(comp_rdeps[c]):
            comp_layer[consumer] = max(comp_layer[consumer], comp_layer[c] + 1)
            in_deg[consumer] -= 1
            if in_deg[consumer] == 0:
                ready.append(consumer)
                ready.sort(key=lambda cid: (comp_layer[cid], -len(comp_rdeps[cid]), all_sccs[cid][0]))

    ordered_modules: List[str] = []
    module_to_layer: Dict[str, int] = {}
    cycle_sccs: List[List[str]] = []

    for cid in ordered_comps:
        comp = all_sccs[cid]
        if len(comp) >= 2:
            ordered_comp = order_scc_min_feedback(comp, edge_weights)
            cycle_sccs.append(ordered_comp)
        else:
            ordered_comp = comp
        for u in ordered_comp:
            ordered_modules.append(u)
            module_to_layer[u] = comp_layer[cid]

    return ordered_modules, cycle_sccs, module_to_layer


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
        tot_w = sum(x.weight for x in items)
        ev_map = {}
        for x in items:
            for ev in x.evidences:
                ev_map[(ev.source_file, ev.target_file, ev.line, ev.raw_import)] = ev
        evs = tuple(sorted(ev_map.values(), key=lambda e: (e.source_file, e.line, e.target_file)))
        strongest = max(items, key=lambda x: strength_rank.get(x.strength, 0)).strength
        min_dist = min(x.distance for x in items)
        merged.append(
            DependencyEdge(
                source=src,
                target=dst,
                weight=tot_w,
                evidences=evs,
                strength=strongest,
                distance=min_dist,
            )
        )
    return merged


def compute_visibility_matrix(
    ordered_modules: Sequence[str],
    edges: Sequence[DependencyEdge],
) -> Tuple[Tuple[Tuple[int, ...], ...], Tuple[Tuple[int, ...], ...], float]:
    """Compute direct DSM, transitive visibility matrix V = (I + D)*, and MacCormack Propagation Cost.

    Propagation Cost (MacCormack, Rusnak & Baldwin, 2006) = sum_{i,j} V[i][j] / N^2
    (including self-diagonal V[i][i] = 1: 1/N for uncoupled systems, 1.0 for fully coupled cliques).
    """
    n = len(ordered_modules)
    idx = {m: i for i, m in enumerate(ordered_modules)}
    direct = [[0] * n for _ in range(n)]
    adj: List[Set[int]] = [set() for _ in range(n)]

    for e in edges:
        if e.source in idx and e.target in idx and e.source != e.target:
            si, ti = idx[e.source], idx[e.target]
            direct[si][ti] += e.weight
            adj[si].add(ti)

    vis = [[0] * n for _ in range(n)]
    total_ones = 0
    for i in range(n):
        vis[i][i] = 1
        total_ones += 1
        q: deque[int] = deque([i])
        while q:
            u = q.popleft()
            for v in adj[u]:
                if vis[i][v] == 0:
                    vis[i][v] = 1
                    total_ones += 1
                    q.append(v)

    pc = (total_ones / (n * n)) if n > 0 else 0.0
    return (
        tuple(tuple(row) for row in direct),
        tuple(tuple(row) for row in vis),
        round(pc, 4),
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


def evaluate_dsm(
    source_files: Sequence[SourceFile],
    raw_edges: Sequence[DependencyEdge],
    granularity: str,
    git_analysis: GitAnalysis,
) -> DsmEvaluation:
    """Compute complete 5-axis DSM, Martin SDP, Ousterhout depth, and health score."""
    # Group source files by module_id
    mod_files: Dict[str, List[SourceFile]] = defaultdict(list)
    lang_counts: Dict[str, int] = defaultdict(int)
    for sf in source_files:
        mod_files[sf.module_id].append(sf)
        lang_counts[sf.language] += 1

    all_mod_ids = sorted(mod_files.keys())
    dedup_edges = aggregate_edges(raw_edges)
    ordered_modules, cycle_sccs, mod_to_layer = compute_lower_triangular_ordering(all_mod_ids, dedup_edges)
    order_idx = {m: i for i, m in enumerate(ordered_modules)}

    mod_to_scc: Dict[str, int] = {}
    for scc_id, comp in enumerate(cycle_sccs):
        for m in comp:
            mod_to_scc[m] = scc_id

    direct_mat, vis_mat, propagation_cost = compute_visibility_matrix(ordered_modules, dedup_edges)

    # Fan-in (Ca), Fan-out (Ce), and Robert C. Martin Instability
    fan_in: Dict[str, int] = {m: 0 for m in ordered_modules}
    fan_out: Dict[str, int] = {m: 0 for m in ordered_modules}
    for e in dedup_edges:
        if e.source in order_idx and e.target in order_idx and e.source != e.target:
            fan_out[e.source] += 1
            fan_in[e.target] += 1

    instability_map: Dict[str, float] = {}
    for m in ordered_modules:
        total_deg = fan_in[m] + fan_out[m]
        instability_map[m] = (fan_out[m] / total_deg) if total_deg > 0 else 0.0

    # Annotate every edge with upper-triangle, cycle, and SDP violation flags
    annotated_edges: List[DependencyEdge] = []
    upper_edges_by_scc: Dict[int, List[DependencyEdge]] = defaultdict(list)
    internal_edge_count_by_scc: Dict[int, int] = defaultdict(int)
    sdp_violation_count = 0
    upper_triangle_count = 0

    for e in dedup_edges:
        if e.source not in order_idx or e.target not in order_idx or e.source == e.target:
            continue
        si, ti = order_idx[e.source], order_idx[e.target]
        is_upper = si < ti  # row < col => above diagonal => feedback / pirate ship!
        scc_s = mod_to_scc.get(e.source)
        scc_t = mod_to_scc.get(e.target)
        is_cycle = scc_s is not None and scc_s == scc_t

        # Robert Martin Stable Dependencies Principle (on acyclic edges):
        # A stable module (low I, used by >= 2 others) should not depend on a much more unstable module.
        i_src = instability_map[e.source]
        i_dst = instability_map[e.target]
        is_sdp = (
            not is_cycle
            and (i_dst - i_src) >= 0.35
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
        annotated_edges.append(ae)
        if is_upper:
            upper_triangle_count += 1
            if is_cycle and scc_s is not None:
                upper_edges_by_scc[scc_s].append(ae)
        if is_cycle and scc_s is not None:
            internal_edge_count_by_scc[scc_s] += 1
        if is_sdp:
            sdp_violation_count += 1

    # Largest SCC determines MacCormack Core
    largest_scc_id: Optional[int] = None
    if cycle_sccs:
        largest_scc_id = max(range(len(cycle_sccs)), key=lambda idx: len(cycle_sccs[idx]))

    n_mods = len(ordered_modules)
    modules_metrics: Dict[str, ModuleMetrics] = {}
    zone_pain_count = 0
    zone_useless_count = 0
    shallow_count = 0
    god_count = 0
    total_smells = 0
    main_seq_distances: List[float] = []

    for idx_m, m in enumerate(ordered_modules):
        files = mod_files[m]
        loc = sum(f.loc for f in files)
        pub = sum(f.public_symbols for f in files)
        priv = sum(f.private_symbols for f in files)
        abst = sum(f.abstract_symbols for f in files)
        conc = sum(f.concrete_symbols for f in files)
        cc = sum(f.cyclomatic_complexity for f in files)
        smells_n = sum(len(f.smells) for f in files)
        total_smells += smells_n

        # Transitive blast radius from visibility matrix:
        # vis_mat[r][idx_m] == 1 means r transitively depends on m (dependents of m)
        trans_dependents = sum(1 for r in range(n_mods) if r != idx_m and vis_mat[r][idx_m] == 1)
        trans_deps = sum(1 for c in range(n_mods) if c != idx_m and vis_mat[idx_m][c] == 1)

        ca = fan_in[m]
        ce = fan_out[m]
        instab = round(instability_map[m], 4)
        abst_ratio = round((abst / (abst + conc)) if (abst + conc) > 0 else 0.0, 4)
        dist = round(abs(abst_ratio + instab - 1.0), 4) if (abst + conc > 0 or ca + ce > 0) else 0.0
        if (ca + ce) > 0:
            main_seq_distances.append(dist)

        gstats = git_analysis.module_stats.get(m, ModuleGitStats())
        has_rich_git = git_analysis.available and git_analysis.commits_analyzed >= 3
        is_painful_concrete = (
            (gstats.commits >= 3 and gstats.volatility >= 0.25) if has_rich_git else (cc >= 80)
        )
        if instab <= 0.25 and abst_ratio <= 0.25 and ca >= 3 and dist >= 0.55 and is_painful_concrete:
            zone = "zone-of-pain"
            zone_pain_count += 1
        elif instab >= 0.75 and abst_ratio >= 0.75 and ca == 0 and dist >= 0.55:
            zone = "zone-of-uselessness"
            zone_useless_count += 1
        else:
            zone = "balanced"

        scc_id = mod_to_scc.get(m)
        if scc_id is not None and (scc_id == largest_scc_id or len(cycle_sccs[scc_id]) >= 3):
            role = "core"
        elif ca == 0 and ce == 0:
            role = "isolated"
        elif ca >= 2 and ce <= 1:
            role = "shared"
        elif ce >= 2 and ca == 0:
            role = "control"
        else:
            role = "periphery"

        # Ousterhout Module Depth
        total_sym = pub + priv
        exposure = round((pub / total_sym) if total_sym > 0 else 0.0, 4)
        loc_per_pub = loc / max(pub, 1)
        depth_score = round(min(100.0, loc_per_pub * (1.2 - 0.5 * exposure) * 1.5), 1)
        is_shallow = pub > COGNITIVE_INTERFACE_LIMIT and pub >= priv and loc_per_pub < 18.0
        is_god = loc >= 1200 or (cc >= 150 and (ca + ce) >= 6)
        if is_shallow:
            shallow_count += 1
        if is_god:
            god_count += 1

        # Axis 5: Git volatility & Khononov Pain Score
        cycle_factor = 1.5 if scc_id is not None else 0.0
        blast_factor = (trans_dependents / max(n_mods - 1, 1)) * 2.5 if n_mods > 1 else 0.0
        vol_factor = (0.35 + 1.65 * gstats.volatility) if git_analysis.available else 0.65
        pain = round(math.log2(1.0 + max(cc, 1)) * vol_factor * (1.0 + cycle_factor + blast_factor), 2)

        modules_metrics[m] = ModuleMetrics(
            module_id=m,
            files=tuple(sorted(f.rel_path for f in files)),
            languages=tuple(sorted({f.language for f in files})),
            loc=loc,
            file_count=len(files),
            scc_id=scc_id,
            layer=mod_to_layer.get(m, 0),
            role=role,
            fan_in=ca,
            fan_out=ce,
            transitive_dependents=trans_dependents,
            transitive_dependencies=trans_deps,
            instability=instab,
            abstractness=abst_ratio,
            main_seq_distance=dist,
            zone=zone,
            public_symbols=pub,
            private_symbols=priv,
            exposure_ratio=exposure,
            depth_score=depth_score,
            cyclomatic_complexity=cc,
            smell_count=smells_n,
            commits=gstats.commits,
            churn_lines=gstats.churn_lines,
            authors=gstats.authors,
            bus_factor_risk=gstats.bus_factor_risk,
            volatility=gstats.volatility,
            pain_score=pain,
        )

    # Build CoupledBlock descriptors
    coupled_blocks: List[CoupledBlock] = []
    for scc_id, comp in enumerate(cycle_sccs):
        tot_loc = sum(modules_metrics[m].loc for m in comp)
        avg_vol = sum(modules_metrics[m].volatility for m in comp) / len(comp)
        u_edges = tuple(sorted(upper_edges_by_scc.get(scc_id, ()), key=lambda e: (-e.weight, e.source, e.target)))
        if len(comp) >= 4 or (len(comp) >= 2 and avg_vol >= 0.4):
            sev = "critical"
        elif len(comp) >= 3 or len(u_edges) >= 2:
            sev = "high"
        else:
            sev = "medium"
        coupled_blocks.append(
            CoupledBlock(
                scc_id=scc_id,
                modules=tuple(comp),
                internal_edges=internal_edge_count_by_scc.get(scc_id, 0),
                upper_triangle_edges=u_edges,
                total_loc=tot_loc,
                avg_volatility=round(avg_vol, 4),
                severity=sev,
            )
        )

    # Global classification & 5-axis composite Health Score (0..100)
    total_edges = len(annotated_edges)
    if upper_triangle_count > 0 or coupled_blocks:
        classification = "COUPLED"
    elif total_edges == 0:
        classification = "UNCOUPLED"
    else:
        classification = "DECOUPLED"

    modules_in_cycles = sum(len(cb.modules) for cb in coupled_blocks)
    core_size = len(cycle_sccs[largest_scc_id]) if largest_scc_id is not None else 0
    core_ratio = round((core_size / n_mods) if n_mods > 0 else 0.0, 4)
    feedback_ratio = round((upper_triangle_count / total_edges) if total_edges > 0 else 0.0, 4)
    direct_density = round((total_edges / (n_mods * (n_mods - 1))) if n_mods > 1 else 0.0, 4)
    avg_d = round(sum(main_seq_distances) / len(main_seq_distances), 4) if main_seq_distances else 0.0

    hidden_temp = sum(1 for tc in git_analysis.temporal_couplings if not tc.has_static_edge)
    # Hotspots: modules with high pain (top tier and commits >= 3 when git available, else high complexity+blast)
    hotspot_count = sum(
        1
        for mm in modules_metrics.values()
        if (git_analysis.available and mm.commits >= 3 and mm.pain_score >= 12.0)
        or (not git_analysis.available and mm.pain_score >= 14.0)
    )

    # Composite Health Score (transparent weighted deductions from 100)
    penalty = 0.0
    # Axis 1: Cycles & Upper-triangle violations (up to 40 pts)
    cycle_frac = (modules_in_cycles / n_mods) if n_mods > 0 else 0.0
    penalty += min(40.0, cycle_frac * 35.0 + min(upper_triangle_count, 10) * 2.5)
    # Axis 2: Excessive Propagation Cost beyond scale-adjusted baseline (1/N diagonal floor + 0.25) (up to 20 pts)
    pc_baseline = min(0.60, (1.0 / n_mods) + 0.25) if n_mods > 0 else 0.25
    penalty += min(20.0, max(0.0, (propagation_cost - pc_baseline) * 35.0))
    # Axis 3: Martin SDP violations & Zone of Pain (up to 15 pts)
    penalty += min(15.0, sdp_violation_count * 3.0 + zone_pain_count * 2.5)
    # Axis 4: Shallow/God modules & Connascence smells (up to 15 pts)
    penalty += min(15.0, shallow_count * 2.5 + god_count * 4.0 + min(total_smells, 20) * 0.4)
    # Axis 5: Hidden temporal couplings (up to 10 pts)
    penalty += min(10.0, hidden_temp * 2.0)

    health = round(max(0.0, min(100.0, 100.0 - penalty)), 1)
    if health >= 95:
        grade = "A+"
    elif health >= 88:
        grade = "A"
    elif health >= 78:
        grade = "B"
    elif health >= 65:
        grade = "C"
    elif health >= 50:
        grade = "D"
    else:
        grade = "F"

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
        core_ratio=core_ratio,
        upper_triangle_edges=upper_triangle_count,
        feedback_ratio=feedback_ratio,
        propagation_cost=propagation_cost,
        direct_density=direct_density,
        sdp_violations=sdp_violation_count,
        avg_main_seq_distance=avg_d,
        zone_of_pain_count=zone_pain_count,
        zone_of_uselessness_count=zone_useless_count,
        shallow_modules=shallow_count,
        god_modules=god_count,
        smell_count=total_smells,
        git_available=git_analysis.available,
        git_commits_analyzed=git_analysis.commits_analyzed,
        hidden_temporal_couplings=hidden_temp,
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
