"""Pure graph-theory primitives (Layer 0 — zero internal dependencies).

Provides iterative Tarjan SCC, exact bitmask DP / Eades-Lin-Smyth minimum feedback arc ordering,
and condensation-DAG topological sorting shared by both DSM and MIT FRxDP verification.
"""

from __future__ import annotations

import math
from typing import Dict, List, Sequence, Set, Tuple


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
                elif w in on_stack and indices[w] < lowlink[v]:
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


def _exact_bitmask_feedback_order(
    nodes: List[str],
    edge_weights: Dict[Tuple[str, str], int],
) -> List[str]:
    """Exact O(n^2 * 2^n) bitmask DP minimizing upper-triangle feedback edge weight for n <= 10."""
    n = len(nodes)
    w = [
        [edge_weights.get((u, v), 0) if i != j else 0 for j, v in enumerate(nodes)]
        for i, u in enumerate(nodes)
    ]
    size = 1 << n
    dp: List[float] = [math.inf] * size
    parent = [-1] * size
    dp[0] = 0.0

    for mask in range(size):
        cur_cost = dp[mask]
        if cur_cost == math.inf:
            continue
        for nxt in range(n):
            if mask & (1 << nxt):
                continue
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


def _greedy_eades_feedback_order(
    nodes: List[str],
    edge_weights: Dict[Tuple[str, str], int],
) -> List[str]:
    """Eades-Lin-Smyth greedy tournament ordering for large SCCs (n > 10)."""
    remaining = set(nodes)
    left: List[str] = []
    right: List[str] = []
    while remaining:
        sink = next(
            (u for u in sorted(remaining) if sum(edge_weights.get((u, v), 0) for v in remaining if v != u) == 0),
            None,
        )
        if sink is not None:
            left.append(sink)
            remaining.remove(sink)
            continue
        source = next(
            (u for u in sorted(remaining) if sum(edge_weights.get((v, u), 0) for v in remaining if v != u) == 0),
            None,
        )
        if source is not None:
            right.append(source)
            remaining.remove(source)
            continue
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


def order_scc_min_feedback(
    members: Sequence[str],
    edge_weights: Dict[Tuple[str, str], int],
) -> List[str]:
    """Order nodes inside an SCC to minimize upper-triangle feedback edge weight.

    Convention: edge `u -> v` (u depends on v) sits BELOW the diagonal when index(u) > index(v).
    Foundations (high in-weight) go earlier; consumers go later.
    """
    nodes = list(members)
    if len(nodes) <= 1:
        return nodes
    if len(nodes) <= 10:
        return _exact_bitmask_feedback_order(nodes, edge_weights)
    return _greedy_eades_feedback_order(nodes, edge_weights)


def topological_scc_condensation(
    all_sccs: Sequence[List[str]],
    adj: Dict[str, Set[str]],
) -> Tuple[List[int], Dict[int, int]]:
    """Topologically sort SCCs so dependencies come before consumers; returns (ordered_cids, comp_layer)."""
    num_c = len(all_sccs)
    node_to_comp = {u: cid for cid, comp in enumerate(all_sccs) for u in comp}
    comp_deps: Dict[int, Set[int]] = {i: set() for i in range(num_c)}
    comp_rdeps: Dict[int, Set[int]] = {i: set() for i in range(num_c)}

    for u, targets in adj.items():
        cu = node_to_comp[u]
        for v in targets:
            cv = node_to_comp[v]
            if cu != cv:
                comp_deps[cu].add(cv)
                comp_rdeps[cv].add(cu)

    in_deg = {c: len(comp_deps[c]) for c in range(num_c)}
    comp_layer: Dict[int, int] = {c: 0 for c in range(num_c)}
    ready = sorted(
        [c for c in range(num_c) if in_deg[c] == 0],
        key=lambda c: (-len(comp_rdeps[c]), all_sccs[c][0]),
    )
    ordered_cids: List[int] = []
    while ready:
        c = ready.pop(0)
        ordered_cids.append(c)
        for consumer in sorted(comp_rdeps[c]):
            comp_layer[consumer] = max(comp_layer[consumer], comp_layer[c] + 1)
            in_deg[consumer] -= 1
            if in_deg[consumer] == 0:
                ready.append(consumer)
                ready.sort(key=lambda cid: (comp_layer[cid], -len(comp_rdeps[cid]), all_sccs[cid][0]))
    return ordered_cids, comp_layer


def compute_scc_reachability_bitmasks(
    nodes: Sequence[str],
    adj: Dict[str, Set[str]],
) -> Tuple[List[List[str]], List[int], Dict[int, int], List[int], List[int], float]:
    """Compute SCC condensation + exact transitive reachability bitmasks in O((V+E) * V/64) C-int ops.

    Returns (all_sccs, ordered_cids, comp_layer, dep_masks_by_cid, rdep_masks_by_cid, propagation_cost).
    """
    node_list = list(nodes)
    n = len(node_list)
    if n == 0:
        return [], [], {}, [], [], 0.0

    node_idx = {u: i for i, u in enumerate(node_list)}
    all_sccs = tarjan_scc(node_list, adj)
    ordered_cids, comp_layer = topological_scc_condensation(all_sccs, adj)

    num_c = len(all_sccs)
    node_to_comp = {u: cid for cid, comp in enumerate(all_sccs) for u in comp}
    comp_deps: List[Set[int]] = [set() for _ in range(num_c)]
    comp_rdeps: List[Set[int]] = [set() for _ in range(num_c)]
    for u, targets in adj.items():
        cu = node_to_comp[u]
        for v in targets:
            if v in node_to_comp:
                cv = node_to_comp[v]
                if cu != cv:
                    comp_deps[cu].add(cv)
                    comp_rdeps[cv].add(cu)

    own_masks = [0] * num_c
    for cid, comp in enumerate(all_sccs):
        m = 0
        for u in comp:
            m |= 1 << node_idx[u]
        own_masks[cid] = m

    dep_masks = list(own_masks)
    for cid in ordered_cids:
        dm = dep_masks[cid]
        for dep_cid in comp_deps[cid]:
            dm |= dep_masks[dep_cid]
        dep_masks[cid] = dm

    rdep_masks = list(own_masks)
    for cid in reversed(ordered_cids):
        rm = rdep_masks[cid]
        for rdep_cid in comp_rdeps[cid]:
            rm |= rdep_masks[rdep_cid]
        rdep_masks[cid] = rm

    total_ones = sum(len(all_sccs[cid]) * bin(dep_masks[cid]).count("1") for cid in range(num_c))
    pc = round(total_ones / (n * n), 4)
    return all_sccs, ordered_cids, comp_layer, dep_masks, rdep_masks, pc
