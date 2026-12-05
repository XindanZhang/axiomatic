"""Edge-cut engine: what-if cut evaluation and zero-cycle feedback-arc-set planning.

* `CutEvaluator` computes exact cycle / feedback / propagation stats under removed-edge sets. Every
  evaluation is a pure function of (graph, cut set), so large batches fan out to a process pool (results
  come back in submission order, hence deterministic) and fall back to identical serial evaluation.
* `plan_scc_cuts` turns one strongly connected component into a complete, irredundant feedback arc set:
  provably optimal for small SCCs (exact DP), Pearce-Kelly-minimalized from the DSM ordering otherwise,
  ordered by reverse insertion so the first cuts free the most modules, and certified by a cycle-packing
  lower bound (local-ratio dual of the FAS LP).
"""

from __future__ import annotations

import os
from collections import deque
from concurrent.futures import ProcessPoolExecutor
from concurrent.futures.process import BrokenProcessPool
from dataclasses import dataclass
from typing import Any, Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.dsm import ModuleGraph

# Cut set: source index -> removed target indices (indices of one ModuleGraph)
RemovedEdges = Dict[int, Set[int]]
# (cyclic_sccs, modules_in_cycles, upper_triangle_edges, propagation_cost or -1.0 when not requested)
CutStats = Tuple[int, int, int, float]
# (source index, target index, weight) inside one ModuleGraph
Cut = Tuple[int, int, int]

# Process-pool start-up costs ~0.1 s, while one evaluation costs ~1 us per edge. Go parallel only when
# (graph edges x expected evaluation batches) is large enough to amortize start-up several times over.
PARALLEL_MIN_WORK = 20_000
_MAX_WORKERS = 8

# SCCs up to this size are solved exactly (O(k * 2^k) ordering DP => provably minimum-weight cut set).
EXACT_FAS_MAX_NODES = 12
# Deterministic work budgets (operation counts, not wall time, so output never depends on machine speed).
REVERSE_INSERTION_BUDGET = 4_000_000
LOWER_BOUND_BUDGET = 2_000_000

_worker_graph: Optional[ModuleGraph] = None
_worker_with_pc = False


def with_cut(removed: RemovedEdges, u: int, v: int) -> RemovedEdges:
    """Copy-on-write extension of a cut set with one more removed edge `u -> v`."""
    out = dict(removed)
    out[u] = (removed[u] | {v}) if u in removed else {v}
    return out


def cut_stats(graph: ModuleGraph, removed: RemovedEdges, with_pc: bool = False) -> CutStats:
    """Exact (cyclic SCCs, modules in cycles, upper-triangle edges, propagation cost) after the cuts."""
    order, cycles, _ = graph.lower_triangular_order(removed)
    pc = graph.propagation_cost(removed) if with_pc else -1.0
    return len(cycles), sum(len(c) for c in cycles), graph.count_upper_edges(order, removed), pc


def _init_worker(graph: ModuleGraph, with_pc: bool) -> None:
    global _worker_graph, _worker_with_pc
    _worker_graph = graph
    _worker_with_pc = with_pc


def _worker_eval(removed: RemovedEdges) -> CutStats:
    assert _worker_graph is not None
    return cut_stats(_worker_graph, removed, _worker_with_pc)


class CutEvaluator:
    """Evaluates many cut sets against one graph, using a lazily started process pool for large graphs."""

    def __init__(self, graph: ModuleGraph, *, with_pc: bool = False, expected_batches: int = 1) -> None:
        self.graph = graph
        self.with_pc = with_pc
        self._workers = min(os.cpu_count() or 1, _MAX_WORKERS)
        self._parallel = self._workers > 1 and graph.edge_count * max(1, expected_batches) >= PARALLEL_MIN_WORK
        self._pool: Optional[ProcessPoolExecutor] = None

    def __enter__(self) -> "CutEvaluator":
        return self

    def __exit__(self, *exc: Any) -> None:
        self.close()

    def close(self) -> None:
        if self._pool is not None:
            self._pool.shutdown(wait=True)
            self._pool = None

    def evaluate(self, cut_sets: Sequence[RemovedEdges]) -> List[CutStats]:
        if self._parallel and len(cut_sets) > 1:
            try:
                if self._pool is None:
                    self._pool = ProcessPoolExecutor(
                        max_workers=self._workers,
                        initializer=_init_worker,
                        initargs=(self.graph, self.with_pc),
                    )
                chunk = max(1, -(-len(cut_sets) // self._workers))
                return list(self._pool.map(_worker_eval, cut_sets, chunksize=chunk))
            except (OSError, PermissionError, BrokenProcessPool):
                self.close()
                self._parallel = False  # sandboxed / no fork: fall back to identical serial evaluation
        return [cut_stats(self.graph, r, self.with_pc) for r in cut_sets]


# --------------------------------------------------------------------------------------------------
# Zero-cycle feedback arc set planning (one strongly connected component at a time)
# --------------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class SccCutPlan:
    cuts: Tuple[Cut, ...]  # execution order: earliest cuts free the most modules
    weight: int
    lower_bound: int  # certified: every feedback arc set of this SCC weighs at least this much
    proven_optimal: bool


def _minimal_feedback_cuts(graph: ModuleGraph, order: Sequence[int]) -> List[Cut]:
    """Irredundant feedback arc set seeded by `order` (Pearce-Kelly incremental topological ordering).

    Start from the DAG of edges consistent with `order` and try to restore every backward edge, heaviest
    first. An edge is restored iff it closes no cycle with the edges kept so far; the topological order is
    repaired locally (only nodes inside the affected window move). Every rejected edge would close a cycle
    with the final kept set, so the returned cut set is acyclic and irredundant.
    """
    n = len(graph)
    rank = [0] * n  # kept edge u -> v (u depends on v) always satisfies rank[u] > rank[v]
    for i, u in enumerate(order):
        rank[u] = i
    succ: List[List[int]] = [[] for _ in range(n)]
    pred: List[List[int]] = [[] for _ in range(n)]
    backward: List[Cut] = []
    for u in range(n):
        for v, w in graph.wsucc[u]:
            if rank[u] > rank[v]:
                succ[u].append(v)
                pred[v].append(u)
            else:
                backward.append((u, v, w))
    backward.sort(key=lambda c: (-c[2], c[0], c[1]))

    mark = [0] * n
    stamp = 0
    cuts: List[Cut] = []
    for u, v, w in backward:
        ru, rv = rank[u], rank[v]
        if ru > rv:  # an earlier repair already ordered it consistently
            succ[u].append(v)
            pred[v].append(u)
            continue
        # Forward window: dependencies of v ranked above u. Paths v ~> u descend in rank, so hitting u = cycle.
        stamp += 1
        mark[v] = stamp
        fwd = [v]
        stack = [v]
        closes_cycle = False
        while stack and not closes_cycle:
            for y in succ[stack.pop()]:
                if y == u:
                    closes_cycle = True
                    break
                if mark[y] != stamp and rank[y] > ru:
                    mark[y] = stamp
                    fwd.append(y)
                    stack.append(y)
        if closes_cycle:
            cuts.append((u, v, w))
            continue
        # Backward window: dependents of u ranked below v; they must all move above the forward window.
        stamp += 1
        mark[u] = stamp
        bwd = [u]
        stack = [u]
        while stack:
            for y in pred[stack.pop()]:
                if mark[y] != stamp and rank[y] < rv:
                    mark[y] = stamp
                    bwd.append(y)
                    stack.append(y)
        fwd.sort(key=rank.__getitem__)
        bwd.sort(key=rank.__getitem__)
        slots = sorted(rank[x] for x in fwd + bwd)
        for x, r in zip(fwd + bwd, slots):
            rank[x] = r
        succ[u].append(v)
        pred[v].append(u)
    return cuts


def _cycle_packing_lower_bound(graph: ModuleGraph, cuts: Sequence[Cut], budget: int) -> int:
    """Certified lower bound on any feedback arc set's weight via local-ratio cycle packing.

    Repeatedly take a shortest cycle through a planned cut, charge its minimum residual weight m, and
    subtract m along the cycle. The charges form a feasible dual of the FAS LP (each edge is charged at
    most its weight), so their sum bounds the optimum from below. `budget` caps edge scans
    deterministically; stopping early only weakens (never invalidates) the bound.
    """
    n = len(graph)
    resid = [dict(pairs) for pairs in graph.wsucc]
    parent = [-1] * n
    mark = [0] * n
    stamp = 0
    work = 0
    bound = 0
    for u, v, _ in cuts:
        while resid[u].get(v, 0) > 0 and work < budget:
            stamp += 1
            mark[v] = stamp
            queue = deque([v])
            found = False
            while queue and not found:
                x = queue.popleft()
                for y, r in resid[x].items():
                    work += 1
                    if r > 0 and mark[y] != stamp:
                        mark[y] = stamp
                        parent[y] = x
                        if y == u:
                            found = True
                            break
                        queue.append(y)
            if not found:
                break
            cycle = [(u, v)]
            y = u
            while y != v:
                cycle.append((parent[y], y))
                y = parent[y]
            m = min(resid[a][b] for a, b in cycle)
            bound += m
            for a, b in cycle:
                resid[a][b] -= m
    return bound


def _order_for_early_release(graph: ModuleGraph, cuts: Sequence[Cut]) -> List[Cut]:
    """Order cuts so removing them in sequence frees modules from cycles as early as possible.

    Reverse insertion: from the acyclic graph (all cuts removed), repeatedly restore the cut that makes the
    fewest new modules cyclic (nodes on cycles through it: descendants(v) & ancestors(u)); the execution
    order is the reverse. Falls back to lightest-first when the deterministic work budget is exceeded.
    """
    k = len(cuts)
    n = len(graph)
    if k <= 1:
        return list(cuts)
    if k * (graph.edge_count + n) + k * k * (n // 64 + 1) > REVERSE_INSERTION_BUDGET:
        return sorted(cuts, key=lambda c: (c[2], c[0], c[1]))
    removed: RemovedEdges = {}
    for u, v, _ in cuts:
        removed.setdefault(u, set()).add(v)
    remaining = list(cuts)
    restored: List[Cut] = []
    while remaining:
        comp_of, desc, anc, cyclic = graph.reachability(removed)
        best_i = 0
        best_key: Optional[Tuple[int, int, int, int]] = None
        for i, (u, v, w) in enumerate(remaining):
            damage = bin(desc[comp_of[v]] & anc[comp_of[u]] & ~cyclic).count("1")
            key = (damage, -w, u, v)
            if best_key is None or key < best_key:
                best_key = key
                best_i = i
        u, v, w = remaining.pop(best_i)
        removed[u].discard(v)
        restored.append((u, v, w))
    restored.reverse()
    return restored


def plan_scc_cuts(graph: ModuleGraph) -> SccCutPlan:
    """Complete zero-cycle cut plan for a graph that is one strongly connected component."""
    n = len(graph)
    if n <= EXACT_FAS_MAX_NODES:
        order = graph.exact_feedback_order(list(range(n)))
    else:
        order = graph.lower_triangular_order()[0]
    cuts = _minimal_feedback_cuts(graph, order)
    weight = sum(w for _, _, w in cuts)
    exact = n <= EXACT_FAS_MAX_NODES  # minimalizing an optimal set keeps it optimal
    bound = weight if exact else min(weight, _cycle_packing_lower_bound(graph, cuts, LOWER_BOUND_BUDGET))
    return SccCutPlan(
        cuts=tuple(_order_for_early_release(graph, cuts)),
        weight=weight,
        lower_bound=bound,
        proven_optimal=bound == weight,
    )
