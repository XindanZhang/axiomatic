"""Pure graph-theory primitives (Layer 0 — zero internal dependencies).

Provides iterative Tarjan SCC, exact bitmask DP / Eades-Lin-Smyth minimum feedback arc ordering,
condensation-DAG topological sorting, and SCC-bitmask transitive reachability shared by both DSM and
MIT FRxDP verification.

Every algorithm runs on an integer-indexed core whose node indices follow *sorted node names*, so all
name-based tie-breaking rules are preserved exactly while hot loops avoid string hashing.
`IndexedDigraph` exposes that core directly for repeated what-if evaluations (edge-removal sets)
without rebuilding the graph each time.
"""

from __future__ import annotations

import heapq
import importlib
import math
import os
from dataclasses import dataclass, field
from typing import Any, Callable, Dict, Iterable, List, Optional, Sequence, Set, Tuple

# src index -> set of removed dst indices
RemovedEdges = Dict[int, Set[int]]

_EXACT_ORDER_MAX_NODES = 10
_NATIVE_LOADED = False
_NATIVE_MOD: Optional[Any] = None


def _popcount_fallback(x: int) -> int:
    return bin(x).count("1")


# Python 3.10+ C-level int.bit_count with Python 3.9 fallback.
popcount: Callable[[int], int] = getattr(int, "bit_count", _popcount_fallback)


def get_native_module() -> Optional[Any]:
    """Return the optional compiled `axiomatic._native` module unless disabled via AXIOMATIC_DISABLE_NATIVE."""
    global _NATIVE_LOADED, _NATIVE_MOD
    if os.environ.get("AXIOMATIC_DISABLE_NATIVE", "").strip().lower() in ("1", "true", "yes"):
        return None
    if not _NATIVE_LOADED:
        _NATIVE_LOADED = True
        try:
            _NATIVE_MOD = importlib.import_module("axiomatic._native")
        except Exception:
            _NATIVE_MOD = None
    return _NATIVE_MOD


def _bytes_to_masks(raw: bytes, stride: int, count: int) -> List[int]:
    if count == 0 or stride == 0:
        return [0] * count
    mv = memoryview(raw)
    from_b = int.from_bytes
    return [from_b(mv[i : i + stride], "little") for i in range(0, count * stride, stride)]


def _removed_pairs(removed: Optional[RemovedEdges]) -> Optional[List[Tuple[int, int]]]:
    if not removed:
        return None
    pairs = [(u, v) for u, vs in removed.items() for v in vs]
    return pairs or None


@dataclass(frozen=True)
class DsmGraphAnalysis:
    """Single-pass DSM ordering, SCC condensation, and reachability bitmasks for an IndexedDigraph."""

    order: List[int]
    pos: List[int]
    cycles: List[List[int]]
    node_layer: List[int]
    sccs: List[List[int]]
    ordered_cids: List[int]
    comp_of: List[int]
    comp_deps: List[Set[int]]
    comp_rdeps: List[Set[int]]
    dep_masks: List[int]
    rdep_masks: List[int]
    propagation_cost: float
    native_handle: Optional[Any] = field(default=None, repr=False, compare=False)


# --------------------------------------------------------------------------------------------------
# Integer core
# --------------------------------------------------------------------------------------------------


def _tarjan_idx(starts: Iterable[int], succ: Sequence[Sequence[int]], n: int) -> List[List[int]]:
    """Iterative Tarjan SCC over int nodes; each `succ[u]` must be ascending. Components come out sorted."""
    index = [-1] * n
    low = [0] * n
    on_stack = [False] * n
    stack: List[int] = []
    sccs: List[List[int]] = []
    counter = 0

    for start in starts:
        if index[start] != -1:
            continue
        index[start] = low[start] = counter
        counter += 1
        stack.append(start)
        on_stack[start] = True
        call_stack = [(start, iter(succ[start]))]

        while call_stack:
            v, neighbors = call_stack[-1]
            for w in neighbors:
                if index[w] == -1:
                    index[w] = low[w] = counter
                    counter += 1
                    stack.append(w)
                    on_stack[w] = True
                    call_stack.append((w, iter(succ[w])))
                    break
                if on_stack[w] and index[w] < low[v]:
                    low[v] = index[w]
            else:
                call_stack.pop()
                if call_stack:
                    parent = call_stack[-1][0]
                    if low[v] < low[parent]:
                        low[parent] = low[v]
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


def _condense_idx(
    sccs: Sequence[Sequence[int]],
    succ_items: Iterable[Tuple[int, Iterable[int]]],
    n: int,
) -> Tuple[List[int], List[int], List[Set[int]], List[Set[int]]]:
    """Topologically order SCCs (dependencies first); returns (ordered_cids, layer, comp_deps, comp_rdeps).

    Ready components are released in (layer, -fan_in_components, first_member) order via a heap, where
    `first_member` is each component's first listed node (its smallest index == smallest name).
    """
    num_c = len(sccs)
    comp_of = [-1] * n
    for cid, comp in enumerate(sccs):
        for u in comp:
            comp_of[u] = cid
    comp_deps: List[Set[int]] = [set() for _ in range(num_c)]
    comp_rdeps: List[Set[int]] = [set() for _ in range(num_c)]
    for u, targets in succ_items:
        cu = comp_of[u]
        for v in targets:
            cv = comp_of[v]
            if cu != cv:
                comp_deps[cu].add(cv)
                comp_rdeps[cv].add(cu)

    in_deg = [len(d) for d in comp_deps]
    layer = [0] * num_c
    ready = [(0, -len(comp_rdeps[c]), sccs[c][0], c) for c in range(num_c) if in_deg[c] == 0]
    heapq.heapify(ready)
    ordered: List[int] = []
    while ready:
        c = heapq.heappop(ready)[3]
        ordered.append(c)
        nxt_layer = layer[c] + 1
        for consumer in comp_rdeps[c]:
            if layer[consumer] < nxt_layer:
                layer[consumer] = nxt_layer
            in_deg[consumer] -= 1
            if in_deg[consumer] == 0:
                heapq.heappush(ready, (layer[consumer], -len(comp_rdeps[consumer]), sccs[consumer][0], consumer))
    return ordered, layer, comp_deps, comp_rdeps


def _exact_order_idx(members: Sequence[int], weight: Sequence[Sequence[int]]) -> List[int]:
    """Exact O(k * 2^k) bitmask DP minimizing upper-triangle feedback weight (k <= 10).

    `weight[i][j]` is the edge weight members[i] -> members[j]. `in_pen[j][mask]` (weight flowing from the
    nodes in `mask` into j) is tabulated once via the lowest-set-bit recurrence, so each DP transition is O(1).
    Ties keep the first-found optimum in (mask, next) ascending order.
    """
    k = len(members)
    size = 1 << k
    in_pen: List[List[int]] = []
    for j in range(k):
        col = [0] * size
        for mask in range(1, size):
            low = mask & -mask
            col[mask] = col[mask ^ low] + weight[low.bit_length() - 1][j]
        in_pen.append(col)

    inf = math.inf
    dp: List[float] = [inf] * size
    parent = [-1] * size
    dp[0] = 0.0
    steps = [(j, 1 << j, in_pen[j]) for j in range(k)]
    for mask in range(size):
        cur = dp[mask]
        if cur == inf:
            continue
        for j, bit, pen in steps:
            if mask & bit:
                continue
            nmask = mask | bit
            cand = cur + pen[mask]
            if cand < dp[nmask]:
                dp[nmask] = cand
                parent[nmask] = j

    order: List[int] = []
    mask = size - 1
    while mask:
        last = parent[mask]
        order.append(last)
        mask ^= 1 << last
    order.reverse()
    return [members[i] for i in order]


def _greedy_order_idx(
    members: Sequence[int],
    out_adj: Sequence[Sequence[Tuple[int, int]]],
    in_adj: Sequence[Sequence[Tuple[int, int]]],
) -> List[int]:
    """Eades-Lin-Smyth greedy ordering in O((V + E) log V) over local indices 0..k-1 (k = len(members)).

    `members` must be ascending (local index order == name order). `out_adj[i]` / `in_adj[i]` hold
    (local_neighbor, weight) pairs restricted to members. Each round removes: the smallest sink (zero
    remaining out-weight) -> left; else the smallest source (zero remaining in-weight) -> right; else the
    node maximizing (in-weight - out-weight), smallest on ties -> left. Remaining weights are maintained
    incrementally with lazy heaps, which is exactly equivalent to recomputing every sum each round.
    Heap keys encode (out - in, i) as the single int (out - in) * k + i, which orders identically.
    """
    k = len(members)
    push = heapq.heappush
    pop = heapq.heappop
    out_w = [0] * k
    in_w = [0] * k
    for i in range(k):
        tot = 0
        for _, wt in out_adj[i]:
            tot += wt
        out_w[i] = tot
        tot = 0
        for _, wt in in_adj[i]:
            tot += wt
        in_w[i] = tot
    alive = [True] * k
    sinks = [i for i in range(k) if out_w[i] == 0]
    sources = [i for i in range(k) if in_w[i] == 0]
    best = [(out_w[i] - in_w[i]) * k + i for i in range(k)]
    heapq.heapify(best)  # sinks/sources lists are already ascending == valid heaps

    left: List[int] = []
    right: List[int] = []
    for _ in range(k):
        chosen = -1
        while sinks:
            i = pop(sinks)
            if alive[i]:
                chosen = i
                left.append(i)
                break
        if chosen < 0:
            # No live sink exists here, so every live source has non-zero out-weight.
            while sources:
                i = pop(sources)
                if alive[i]:
                    chosen = i
                    right.append(i)
                    break
        if chosen < 0:
            while True:
                key = pop(best)
                i = key % k
                if alive[i] and key == (out_w[i] - in_w[i]) * k + i:
                    chosen = i
                    left.append(i)
                    break

        alive[chosen] = False
        for j, wt in in_adj[chosen]:
            if wt and alive[j]:
                ow = out_w[j] - wt
                out_w[j] = ow
                push(best, (ow - in_w[j]) * k + j)
                if ow == 0:
                    push(sinks, j)
        for j, wt in out_adj[chosen]:
            if wt and alive[j]:
                iw = in_w[j] - wt
                in_w[j] = iw
                push(best, (out_w[j] - iw) * k + j)
                if iw == 0:
                    push(sources, j)
    right.reverse()
    return [members[i] for i in left + right]


def _order_members_idx(
    members: Sequence[int],
    wsucc: Sequence[Sequence[Tuple[int, int]]],
    num_nodes: int,
) -> List[int]:
    """Min-feedback ordering of `members` (ascending ints) using weighted successor pairs `wsucc`."""
    k = len(members)
    if k <= 1:
        return list(members)
    local = [-1] * num_nodes
    for i, u in enumerate(members):
        local[u] = i
    if k <= _EXACT_ORDER_MAX_NODES:
        weight = [[0] * k for _ in range(k)]
        for i, u in enumerate(members):
            row = weight[i]
            for v, wt in wsucc[u]:
                j = local[v]
                if j >= 0:
                    row[j] = wt
        return _exact_order_idx(members, weight)
    out_adj: List[List[Tuple[int, int]]] = [[] for _ in range(k)]
    in_adj: List[List[Tuple[int, int]]] = [[] for _ in range(k)]
    for i, u in enumerate(members):
        outs = out_adj[i]
        for v, wt in wsucc[u]:
            j = local[v]
            if j >= 0:
                outs.append((j, wt))
                in_adj[j].append((i, wt))
    return _greedy_order_idx(members, out_adj, in_adj)


def _reach_masks_idx(
    num_nodes: int,
    sccs: Sequence[Sequence[int]],
    ordered_cids: Sequence[int],
    *,
    comp_deps: Sequence[Set[int]],
    comp_rdeps: Sequence[Set[int]],
    bit_of: Sequence[int],
    need_rdep: bool = True,
) -> Tuple[List[int], List[int], float]:
    """Transitive dependency / dependent bitmasks per SCC plus MacCormack Propagation Cost."""
    own = [0] * len(sccs)
    for cid, comp in enumerate(sccs):
        m = 0
        for u in comp:
            m |= 1 << bit_of[u]
        own[cid] = m
    dep = list(own)
    for cid in ordered_cids:
        m = dep[cid]
        for d in comp_deps[cid]:
            m |= dep[d]
        dep[cid] = m
    rdep: List[int] = []
    if need_rdep:
        rdep = list(own)
        for cid in reversed(ordered_cids):
            m = rdep[cid]
            for d in comp_rdeps[cid]:
                m |= rdep[d]
            rdep[cid] = m
    total_ones = sum(len(sccs[cid]) * popcount(dep[cid]) for cid in range(len(sccs)))
    pc = round(total_ones / (num_nodes * num_nodes), 4) if num_nodes else 0.0
    return dep, rdep, pc


def _count_cyclic_upper_idx(
    sccs: Sequence[Sequence[int]],
    succ: Sequence[Sequence[int]],
    wsucc: Sequence[Sequence[Tuple[int, int]]],
    n: int,
) -> Tuple[int, int, int]:
    """Count (cyclic_sccs, modules_in_cycles, upper_triangle_edges) using only cyclic SCCs."""
    cyc_sccs = 0
    cyc_mods = 0
    upper = 0
    sc_pos: Optional[List[int]] = None
    for comp in sccs:
        k = len(comp)
        if k < 2:
            continue
        cyc_sccs += 1
        cyc_mods += k
        ordered = _order_members_idx(comp, wsucc, n)
        if sc_pos is None:
            sc_pos = [-1] * n
        for idx_u, u in enumerate(ordered):
            sc_pos[u] = idx_u
        for u in ordered:
            pu = sc_pos[u]
            for v in succ[u]:
                if sc_pos[v] > pu:
                    upper += 1
        for u in ordered:
            sc_pos[u] = -1
    return cyc_sccs, cyc_mods, upper


class IndexedDigraph:
    """Weighted digraph over name-sorted int indices, built once and queried under edge-removal sets.

    Parallel edges are summed; self-loops and edges touching unknown nodes are dropped (matching the DSM
    ordering semantics). Queries accept `removed` (src index -> removed dst indices) so what-if cut
    simulations never rebuild the graph.
    """

    __slots__ = ("names", "index", "succ", "wsucc", "_native_cache")

    def __init__(self, nodes: Iterable[str], weighted_edges: Iterable[Tuple[str, str, int]]) -> None:
        self.names: List[str] = sorted(set(nodes))
        self.index: Dict[str, int] = {u: i for i, u in enumerate(self.names)}
        wmap: List[Dict[int, int]] = [{} for _ in self.names]
        index = self.index
        for src, dst, wt in weighted_edges:
            ui = index.get(src)
            vi = index.get(dst)
            if ui is None or vi is None or ui == vi:
                continue
            wu = wmap[ui]
            wu[vi] = wu.get(vi, 0) + wt
        self.wsucc: List[List[Tuple[int, int]]] = [sorted(wu.items()) for wu in wmap]
        self.succ: List[List[int]] = [[v for v, _ in pairs] for pairs in self.wsucc]
        self._native_cache: Optional[Any] = None

    def __len__(self) -> int:
        return len(self.names)

    @property
    def edge_count(self) -> int:
        return sum(len(vs) for vs in self.succ)

    def __getstate__(self) -> Tuple[List[str], List[List[Tuple[int, int]]]]:
        return self.names, self.wsucc

    def __setstate__(self, state: Tuple[List[str], List[List[Tuple[int, int]]]]) -> None:
        self.names, self.wsucc = state
        self.index = {u: i for i, u in enumerate(self.names)}
        self.succ = [[v for v, _ in pairs] for pairs in self.wsucc]
        self._native_cache = None

    def native_graph(self) -> Optional[Any]:
        """Lazily build and cache the Rust CSR `NativeDigraph` handle when native mode is active."""
        nat = get_native_module()
        if nat is None:
            return None
        if self._native_cache is None:
            self._native_cache = nat.NativeDigraph.from_wsucc(len(self.names), self.wsucc)
        return self._native_cache

    def subgraph(self, members: Sequence[int]) -> "IndexedDigraph":
        """Induced subgraph over ascending node indices (zero string hashing or sorting)."""
        sub_names = [self.names[u] for u in members]
        local = {u: i for i, u in enumerate(members)}
        sub_wsucc: List[List[Tuple[int, int]]] = [
            [(local[v], wt) for v, wt in self.wsucc[u] if v in local]
            for u in members
        ]
        g = object.__new__(IndexedDigraph)
        g.names = sub_names
        g.index = {u: i for i, u in enumerate(sub_names)}
        g.wsucc = sub_wsucc
        g.succ = [[v for v, _ in pairs] for pairs in sub_wsucc]
        g._native_cache = None
        return g

    def _views(
        self, removed: Optional[RemovedEdges]
    ) -> Tuple[List[List[int]], List[List[Tuple[int, int]]]]:
        if not removed:
            return self.succ, self.wsucc
        succ = list(self.succ)
        wsucc = list(self.wsucc)
        for u, gone in removed.items():
            if gone:
                wsucc[u] = [p for p in wsucc[u] if p[0] not in gone]
                succ[u] = [v for v, _ in wsucc[u]]
        return succ, wsucc

    def successors(self, removed: Optional[RemovedEdges] = None) -> List[List[int]]:
        return self._views(removed)[0]

    def lower_triangular_order(
        self, removed: Optional[RemovedEdges] = None
    ) -> Tuple[List[int], List[List[int]], List[int]]:
        """Return (ordered_nodes, cyclic_sccs_in_order, node_layer) as int indices."""
        ng = self.native_graph()
        if ng is not None:
            order, cycles, node_layer = ng.lower_triangular_order(_removed_pairs(removed))
            return order, cycles, node_layer
        n = len(self.names)
        succ, wsucc = self._views(removed)
        sccs = _tarjan_idx(range(n), succ, n)
        ordered_cids, layer, _, _ = _condense_idx(sccs, enumerate(succ), n)
        order = []
        cycles = []
        node_layer = [0] * n
        for cid in ordered_cids:
            comp = sccs[cid]
            if len(comp) >= 2:
                comp = _order_members_idx(comp, wsucc, n)
                cycles.append(comp)
            lay = layer[cid]
            for u in comp:
                order.append(u)
                node_layer[u] = lay
        return order, cycles, node_layer

    def analyze_dsm(self, removed: Optional[RemovedEdges] = None) -> DsmGraphAnalysis:
        """Single-pass DSM ordering, SCC condensation, and transitive reachability bitmasks."""
        n = len(self.names)
        if n == 0:
            return DsmGraphAnalysis([], [], [], [], [], [], [], [], [], [], [], 0.0)
        if not removed:
            ng = self.native_graph()
            if ng is not None:
                na = ng.analyze_dsm()
                sccs = na.sccs()
                dep_raw, stride = na.dep_bytes()
                rdep_raw, _ = na.rdep_bytes()
                return DsmGraphAnalysis(
                    order=na.order(), pos=na.pos(), cycles=na.cycles(), node_layer=na.node_layer(),
                    sccs=sccs, ordered_cids=na.ordered_cids(), comp_of=na.comp_of(),
                    comp_deps=[set(d) for d in na.comp_deps()], comp_rdeps=[set(r) for r in na.comp_rdeps()],
                    dep_masks=_bytes_to_masks(dep_raw, stride, len(sccs)),
                    rdep_masks=_bytes_to_masks(rdep_raw, stride, len(sccs)),
                    propagation_cost=na.propagation_cost(), native_handle=na,
                )
        succ, wsucc = self._views(removed)
        sccs = _tarjan_idx(range(n), succ, n)
        ordered_cids, layer, comp_deps, comp_rdeps = _condense_idx(sccs, enumerate(succ), n)
        order: List[int] = []
        cycles: List[List[int]] = []
        node_layer = [0] * n
        comp_of = [0] * n
        for cid, comp in enumerate(sccs):
            for u in comp:
                comp_of[u] = cid
        for cid in ordered_cids:
            comp = sccs[cid]
            if len(comp) >= 2:
                comp = _order_members_idx(comp, wsucc, n)
                cycles.append(comp)
            lay = layer[cid]
            for u in comp:
                order.append(u)
                node_layer[u] = lay
        pos = [0] * n
        for idx_u, u in enumerate(order):
            pos[u] = idx_u
        dep_masks, rdep_masks, pc = _reach_masks_idx(
            n, sccs, ordered_cids, comp_deps=comp_deps, comp_rdeps=comp_rdeps, bit_of=pos
        )
        return DsmGraphAnalysis(
            order=order, pos=pos, cycles=cycles, node_layer=node_layer, sccs=sccs,
            ordered_cids=ordered_cids, comp_of=comp_of, comp_deps=comp_deps,
            comp_rdeps=comp_rdeps, dep_masks=dep_masks, rdep_masks=rdep_masks, propagation_cost=pc,
        )

    def local_cut_eval(
        self,
        removed: Optional[RemovedEdges] = None,
        *,
        count_upper: bool = True,
    ) -> Tuple[List[List[int]], List[int], List[Set[int]], int, int, int]:
        """Single-pass Tarjan + condensation + local cyclic/upper stats under `removed`."""
        ng = self.native_graph()
        if ng is not None:
            sccs, ordered_cids, deps_l, cyc_sccs, cyc_mods, upper = ng.local_cut_eval(
                _removed_pairs(removed), count_upper
            )
            return sccs, ordered_cids, [set(d) for d in deps_l], cyc_sccs, cyc_mods, upper
        n = len(self.names)
        succ, wsucc = self._views(removed)
        sccs = _tarjan_idx(range(n), succ, n)
        ordered_cids, _, comp_deps, _ = _condense_idx(sccs, enumerate(succ), n)
        if count_upper:
            cyc_sccs, cyc_mods, upper = _count_cyclic_upper_idx(sccs, succ, wsucc, n)
        else:
            cyc_sccs = sum(1 for c in sccs if len(c) >= 2)
            cyc_mods = sum(len(c) for c in sccs if len(c) >= 2)
            upper = 0
        return sccs, ordered_cids, comp_deps, cyc_sccs, cyc_mods, upper

    def cut_stats(
        self,
        removed: Optional[RemovedEdges] = None,
        *,
        with_pc: bool = False,
    ) -> Tuple[int, int, int, float]:
        """Single-pass (cyclic_sccs, modules_in_cycles, upper_triangle_edges, propagation_cost or -1.0)."""
        ng = self.native_graph()
        if ng is not None:
            cs, cm, up, pc = ng.cut_stats(_removed_pairs(removed), with_pc)
            return int(cs), int(cm), int(up), float(pc)
        n = len(self.names)
        sccs, ordered_cids, comp_deps, cyc_sccs, cyc_mods, upper = self.local_cut_eval(removed, count_upper=True)
        if not with_pc:
            return cyc_sccs, cyc_mods, upper, -1.0
        if n == 0:
            return cyc_sccs, cyc_mods, upper, 0.0
        _, _, pc = _reach_masks_idx(
            n, sccs, ordered_cids, comp_deps=comp_deps, comp_rdeps=(), bit_of=range(n), need_rdep=False
        )
        return cyc_sccs, cyc_mods, upper, pc

    def components(self, removed: Optional[RemovedEdges] = None) -> List[List[int]]:
        """Strongly connected components (each ascending) under the cuts, in Tarjan completion order."""
        ng = self.native_graph()
        if ng is not None:
            return list(ng.components(_removed_pairs(removed)))
        n = len(self.names)
        return _tarjan_idx(range(n), self.successors(removed), n)

    def exact_feedback_order(self, members: Sequence[int]) -> List[int]:
        """Provably optimal min-weight feedback ordering of `members` via O(k * 2^k) DP (keep k small)."""
        ng = self.native_graph()
        if ng is not None:
            return list(ng.exact_feedback_order(list(members)))
        k = len(members)
        local = {u: i for i, u in enumerate(members)}
        weight = [[0] * k for _ in range(k)]
        for i, u in enumerate(members):
            row = weight[i]
            for v, wt in self.wsucc[u]:
                j = local.get(v)
                if j is not None:
                    row[j] = wt
        return _exact_order_idx(members, weight)

    def reachability(
        self, removed: Optional[RemovedEdges] = None
    ) -> Tuple[List[int], List[int], List[int], int]:
        """(comp_of, descendants_mask_by_comp, ancestors_mask_by_comp, cyclic_nodes_mask) under the cuts.

        Bit i of every mask is node i; descendants follow dependency edges (u -> v: u depends on v).
        """
        n = len(self.names)
        succ = self.successors(removed)
        sccs = _tarjan_idx(range(n), succ, n)
        ordered, _, deps, rdeps = _condense_idx(sccs, enumerate(succ), n)
        desc, anc, _ = _reach_masks_idx(n, sccs, ordered, comp_deps=deps, comp_rdeps=rdeps, bit_of=range(n))
        comp_of = [0] * n
        cyclic = 0
        for cid, comp in enumerate(sccs):
            for u in comp:
                comp_of[u] = cid
                if len(comp) > 1:
                    cyclic |= 1 << u
        return comp_of, desc, anc, cyclic

    def count_upper_edges(self, order: Sequence[int], removed: Optional[RemovedEdges] = None) -> int:
        """Number of surviving edges u -> v placed above the diagonal (pos[u] < pos[v])."""
        pos = [0] * len(self.names)
        for i, u in enumerate(order):
            pos[u] = i
        succ = self.successors(removed)
        return sum(1 for u, vs in enumerate(succ) for v in vs if pos[u] < pos[v])

    def propagation_cost(self, removed: Optional[RemovedEdges] = None) -> float:
        n = len(self.names)
        if n == 0:
            return 0.0
        ng = self.native_graph()
        if ng is not None:
            return float(ng.propagation_cost(_removed_pairs(removed)))
        succ = self.successors(removed)
        sccs = _tarjan_idx(range(n), succ, n)
        ordered_cids, _, deps, _ = _condense_idx(sccs, enumerate(succ), n)
        _, _, pc = _reach_masks_idx(
            n, sccs, ordered_cids, comp_deps=deps, comp_rdeps=(), bit_of=range(n), need_rdep=False
        )
        return pc


# --------------------------------------------------------------------------------------------------
# Name-based API (thin wrappers over the integer core)
# --------------------------------------------------------------------------------------------------


def _index_universe(nodes: Iterable[str], adj: Dict[str, Set[str]]) -> Tuple[List[str], Dict[str, int]]:
    universe: Set[str] = set(nodes)
    universe.update(adj)
    for targets in adj.values():
        universe.update(targets)
    names = sorted(universe)
    return names, {u: i for i, u in enumerate(names)}


def tarjan_scc(nodes: Sequence[str], adj: Dict[str, Set[str]]) -> List[List[str]]:
    """Compute Strongly Connected Components deterministically using iterative Tarjan's algorithm.

    DFS starts follow `nodes` order and neighbors are visited in name order; each component is sorted.
    """
    names, index = _index_universe(nodes, adj)
    succ = [sorted(index[v] for v in adj.get(u, ())) for u in names]
    sccs = _tarjan_idx((index[u] for u in nodes), succ, len(names))
    return [[names[i] for i in comp] for comp in sccs]


def order_scc_min_feedback(
    members: Sequence[str],
    edge_weights: Dict[Tuple[str, str], int],
    adj: Optional[Dict[str, Set[str]]] = None,
) -> List[str]:
    """Order nodes inside an SCC to minimize upper-triangle feedback edge weight.

    Convention: edge `u -> v` (u depends on v) sits BELOW the diagonal when index(u) > index(v).
    Foundations (high in-weight) go earlier; consumers go later. Exact DP for <= 10 nodes (ties follow
    the given member order), Eades-Lin-Smyth greedy (ties by name) above. Pass `adj` (successor sets)
    when available to avoid scanning the full `edge_weights` mapping.
    """
    nodes = list(members)
    k = len(nodes)
    if k <= 1:
        return nodes
    if k <= _EXACT_ORDER_MAX_NODES:
        weight = [[edge_weights.get((u, v), 0) if i != j else 0 for j, v in enumerate(nodes)] for i, u in enumerate(nodes)]
        return [nodes[i] for i in _exact_order_idx(range(k), weight)]

    ordered = sorted(set(nodes))
    local = {u: i for i, u in enumerate(ordered)}
    out_adj: List[List[Tuple[int, int]]] = [[] for _ in ordered]
    in_adj: List[List[Tuple[int, int]]] = [[] for _ in ordered]
    if adj is not None:
        pairs: Iterable[Tuple[str, str]] = ((u, v) for u in ordered for v in adj.get(u, ()))
    else:
        pairs = edge_weights
    for u, v in pairs:
        i = local.get(u)
        j = local.get(v)
        if i is None or j is None or i == j:
            continue
        wt = edge_weights.get((u, v), 0)
        out_adj[i].append((j, wt))
        in_adj[j].append((i, wt))
    return [ordered[i] for i in _greedy_order_idx(range(len(ordered)), out_adj, in_adj)]


def topological_scc_condensation(
    all_sccs: Sequence[List[str]],
    adj: Dict[str, Set[str]],
) -> Tuple[List[int], Dict[int, int]]:
    """Topologically sort SCCs so dependencies come before consumers; returns (ordered_cids, comp_layer)."""
    names = sorted(u for comp in all_sccs for u in comp)
    index = {u: i for i, u in enumerate(names)}
    sccs = [[index[u] for u in comp] for comp in all_sccs]
    succ_items = ((index[u], [index[v] for v in targets]) for u, targets in adj.items())
    ordered, layer, _, _ = _condense_idx(sccs, succ_items, len(names))
    return ordered, {c: layer[c] for c in range(len(all_sccs))}


def compute_scc_reachability_bitmasks(
    nodes: Sequence[str],
    adj: Dict[str, Set[str]],
) -> Tuple[List[List[str]], List[int], Dict[int, int], List[int], List[int], float]:
    """Compute SCC condensation + exact transitive reachability bitmasks in O((V+E) * V/64) C-int ops.

    Bit j of every mask corresponds to `nodes[j]`.
    Returns (all_sccs, ordered_cids, comp_layer, dep_masks_by_cid, rdep_masks_by_cid, propagation_cost).
    """
    node_list = list(nodes)
    n = len(node_list)
    if n == 0:
        return [], [], {}, [], [], 0.0

    names, index = _index_universe(node_list, adj)
    succ = [sorted(index[v] for v in adj.get(u, ())) for u in names]
    sccs = _tarjan_idx((index[u] for u in node_list), succ, len(names))
    ordered, layer, deps, rdeps = _condense_idx(sccs, ((index[u], succ[index[u]]) for u in adj), len(names))
    bit_of = [0] * len(names)
    for j, u in enumerate(node_list):
        bit_of[index[u]] = j
    dep_masks, rdep_masks, pc = _reach_masks_idx(n, sccs, ordered, comp_deps=deps, comp_rdeps=rdeps, bit_of=bit_of)
    all_sccs = [[names[i] for i in comp] for comp in sccs]
    return all_sccs, ordered, {c: layer[c] for c in range(len(sccs))}, dep_masks, rdep_masks, pc
