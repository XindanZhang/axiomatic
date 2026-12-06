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

from axiomatic.dsm import DsmGraphAnalysis, ModuleGraph, popcount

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
    return graph.cut_stats(removed, with_pc=with_pc)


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
            damage = popcount(desc[comp_of[v]] & anc[comp_of[u]] & ~cyclic)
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
    ng = graph.native_graph()
    if ng is not None:
        cuts_raw, weight, bound, proven = ng.plan_scc_cuts(
            (EXACT_FAS_MAX_NODES, REVERSE_INSERTION_BUDGET, LOWER_BOUND_BUDGET)
        )
        return SccCutPlan(cuts=tuple(cuts_raw), weight=weight, lower_bound=bound, proven_optimal=proven)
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


# --------------------------------------------------------------------------------------------------
# Incremental local-SCC cut replay on the precomputed condensed DAG
# --------------------------------------------------------------------------------------------------


@dataclass(frozen=True)
class SccReplayContext:
    """Precomputed external boundary of one cyclic SCC in the current condensed DAG."""

    cid: int
    members: Tuple[int, ...]
    sub: ModuleGraph
    ext_dep: Tuple[int, ...]
    anc_cids: Tuple[int, ...]
    anc_sizes: Tuple[int, ...]
    anc_base_mask: Tuple[int, ...]
    anc_base_pop: Tuple[int, ...]
    static_dep: Tuple[int, ...]
    anc_deps: Tuple[Tuple[int, ...], ...]
    direct_entries: Tuple[Tuple[int, ...], ...]


@dataclass(frozen=True)
class LocalCutOutcome:
    """Exact local and global metrics for removing edges inside one cyclic SCC."""

    stats: CutStats
    local_sccs: List[List[int]]
    local_ordered: List[int]
    local_deps: List[Set[int]]
    sub_dep: List[int]
    anc_cur: Optional[List[int]]
    anc_changed: Optional[List[bool]]
    delta_ones: int
    local_cyc_sccs: int
    local_cyc_mods: int
    local_upper: int


def _collect_strict_ancestors(
    cid: int,
    comp_rdeps: Sequence[Set[int]],
    topo_pos: Dict[int, int],
) -> Tuple[int, ...]:
    anc_set: Set[int] = set()
    stack = list(comp_rdeps[cid])
    while stack:
        a = stack.pop()
        if a not in anc_set:
            anc_set.add(a)
            for parent in comp_rdeps[a]:
                if parent not in anc_set:
                    stack.append(parent)
    return tuple(sorted(anc_set, key=topo_pos.__getitem__))


def _propagate_ancestors(
    ctx: SccReplayContext,
    sub_dep: Sequence[int],
    sub_of: Sequence[int],
    sub_changed: Sequence[bool],
) -> Tuple[List[int], List[bool], int]:
    num_anc = len(ctx.anc_cids)
    anc_cur = list(ctx.anc_base_mask)
    anc_changed = [False] * num_anc
    delta = 0
    direct_entries = ctx.direct_entries
    anc_deps = ctx.anc_deps
    static_dep = ctx.static_dep
    anc_base_mask = ctx.anc_base_mask
    anc_base_pop = ctx.anc_base_pop
    anc_sizes = ctx.anc_sizes
    for i in range(num_anc):
        de = direct_entries[i]
        if de:
            dirty = True
            for v in de:
                if not sub_changed[sub_of[v]]:
                    dirty = False
                    break
        else:
            dirty = False
        if not dirty:
            for d in anc_deps[i]:
                if anc_changed[d]:
                    dirty = True
                    break
        if not dirty:
            continue
        m = static_dep[i]
        for v in de:
            m |= sub_dep[sub_of[v]]
        for d in anc_deps[i]:
            m |= anc_cur[d]
        if m != anc_base_mask[i]:
            anc_cur[i] = m
            anc_changed[i] = True
            delta += anc_sizes[i] * (popcount(m) - anc_base_pop[i])
    return anc_cur, anc_changed, delta


def _eval_split_reachability(
    ctx: SccReplayContext,
    old_mask: int,
    old_pop: int,
    *,
    sccs: Sequence[Sequence[int]],
    ordered_cids: Sequence[int],
    comp_deps: Sequence[Set[int]],
) -> Tuple[List[int], Optional[List[int]], Optional[List[bool]], int]:
    k = len(ctx.members)
    num_sub = len(sccs)
    sub_dep = [0] * num_sub
    sub_of = [0] * k
    ext_dep = ctx.ext_dep
    for sc_id, sc in enumerate(sccs):
        m = 0
        for lu in sc:
            sub_of[lu] = sc_id
            m |= ext_dep[lu]
        sub_dep[sc_id] = m
    for sc_id in ordered_cids:
        m = sub_dep[sc_id]
        for d in comp_deps[sc_id]:
            m |= sub_dep[d]
        sub_dep[sc_id] = m

    new_c_ones = sum(len(sccs[sc_id]) * popcount(sub_dep[sc_id]) for sc_id in range(num_sub))
    delta_ones = new_c_ones - k * old_pop
    sub_changed = [m != old_mask for m in sub_dep]
    if not ctx.anc_cids:
        return sub_dep, None, None, delta_ones
    anc_cur, anc_changed, anc_delta = _propagate_ancestors(ctx, sub_dep, sub_of, sub_changed)
    return sub_dep, anc_cur, anc_changed, delta_ones + anc_delta


class CondensedCutReplayer:
    """Exact local-SCC cut evaluator and sequential replayer on a precomputed condensed DAG.

    Removing edges inside one cyclic SCC never alters other SCCs or edges outside it. Each cut query
    runs Tarjan/condensation only on the affected SCC and propagates exact external reachability
    bitmasks along its strict ancestors in the condensed DAG. Completed SCC cut sets can be committed
    into the DAG so sequential multi-SCC replays (including chains and diamond DAGs) remain exact.
    """

    def __init__(self, graph: ModuleGraph, analysis: DsmGraphAnalysis, *, mutable: bool = True) -> None:
        self.graph = graph
        self.n = len(graph)
        self._mutable = mutable
        self._bit_of = analysis.pos
        if mutable:
            self.comp_members: List[List[int]] = [list(c) for c in analysis.sccs]
            self.comp_of: List[int] = list(analysis.comp_of)
            self.comp_deps: List[Set[int]] = [set(d) for d in analysis.comp_deps]
            self.comp_rdeps: List[Set[int]] = [set(r) for r in analysis.comp_rdeps]
            self.dep_mask: List[int] = list(analysis.dep_masks)
            self.ordered_cids: List[int] = list(analysis.ordered_cids)
        else:
            self.comp_members = analysis.sccs
            self.comp_of = analysis.comp_of
            self.comp_deps = analysis.comp_deps
            self.comp_rdeps = analysis.comp_rdeps
            self.dep_mask = analysis.dep_masks
            self.ordered_cids = analysis.ordered_cids
        self.dep_pop: List[int] = [popcount(m) for m in self.dep_mask]
        self.total_ones: int = sum(
            len(self.comp_members[cid]) * self.dep_pop[cid] for cid in range(len(self.comp_members))
        )
        self._topo_pos: Dict[int, int] = {cid: i for i, cid in enumerate(self.ordered_cids)}
        self.base_local_upper: List[int] = [0] * len(self.comp_members)
        self.cur_cyclic_sccs = 0
        self.cur_cyclic_mods = 0
        self.cur_upper_edges = 0
        self._init_cyclic_totals(analysis.pos)

    def _init_cyclic_totals(self, pos: Sequence[int]) -> None:
        succ = self.graph.succ
        comp_of = self.comp_of
        for cid, comp in enumerate(self.comp_members):
            if len(comp) < 2:
                continue
            self.cur_cyclic_sccs += 1
            self.cur_cyclic_mods += len(comp)
            u_cnt = 0
            for u in comp:
                pu = pos[u]
                for v in succ[u]:
                    if comp_of[v] == cid and pos[v] > pu:
                        u_cnt += 1
            self.base_local_upper[cid] = u_cnt
            self.cur_upper_edges += u_cnt

    def propagation_cost(self) -> float:
        return round(self.total_ones / (self.n * self.n), 4) if self.n else 0.0

    def prepare_scc(self, cid: int, *, sub: Optional[ModuleGraph] = None) -> SccReplayContext:
        """Precompute external dependency masks and ancestor DAG boundary for live cyclic SCC `cid`."""
        members = tuple(self.comp_members[cid])
        sub_g = sub if sub is not None else self.graph.subgraph(members)
        local_of = {u: i for i, u in enumerate(members)}
        succ = self.graph.succ
        comp_of = self.comp_of
        dep_mask = self.dep_mask
        bit_of = self._bit_of

        ext_dep: List[int] = []
        for u in members:
            m = 1 << bit_of[u]
            for v in succ[u]:
                cv = comp_of[v]
                if cv != cid:
                    m |= dep_mask[cv]
            ext_dep.append(m)

        anc_cids = _collect_strict_ancestors(cid, self.comp_rdeps, self._topo_pos)
        anc_idx = {a: i for i, a in enumerate(anc_cids)}
        comp_members = self.comp_members
        comp_deps = self.comp_deps
        dep_pop = self.dep_pop
        anc_sizes = tuple(len(comp_members[a]) for a in anc_cids)
        anc_base_mask = tuple(dep_mask[a] for a in anc_cids)
        anc_base_pop = tuple(dep_pop[a] for a in anc_cids)
        static_dep: List[int] = [0] * len(anc_cids)
        anc_deps: List[Tuple[int, ...]] = [()] * len(anc_cids)
        direct_entries: List[Tuple[int, ...]] = [()] * len(anc_cids)

        for i, a in enumerate(anc_cids):
            a_members = comp_members[a]
            if len(a_members) == 1:
                sm = 1 << bit_of[a_members[0]]
            else:
                sm = 0
                for u in a_members:
                    sm |= 1 << bit_of[u]
            a_dep_list: List[int] = []
            has_direct_c = False
            for d in comp_deps[a]:
                if d == cid:
                    has_direct_c = True
                else:
                    ai = anc_idx.get(d)
                    if ai is not None:
                        a_dep_list.append(ai)
                    else:
                        sm |= dep_mask[d]
            static_dep[i] = sm
            if a_dep_list:
                anc_deps[i] = tuple(a_dep_list)
            if has_direct_c:
                entries: Set[int] = set()
                for u in a_members:
                    for v in succ[u]:
                        lv = local_of.get(v)
                        if lv is not None:
                            entries.add(lv)
                direct_entries[i] = tuple(sorted(entries))

        return SccReplayContext(
            cid=cid,
            members=members,
            sub=sub_g,
            ext_dep=tuple(ext_dep),
            anc_cids=anc_cids,
            anc_sizes=anc_sizes,
            anc_base_mask=anc_base_mask,
            anc_base_pop=anc_base_pop,
            static_dep=tuple(static_dep),
            anc_deps=tuple(anc_deps),
            direct_entries=tuple(direct_entries),
        )

    def eval_local_cut(
        self,
        ctx: SccReplayContext,
        local_removed: RemovedEdges,
        *,
        with_pc: bool = True,
        count_upper: bool = True,
    ) -> LocalCutOutcome:
        """Evaluate removing `local_removed` edges inside `ctx.sub` with exact global stats."""
        sccs, ordered_cids, comp_deps, local_cyc_sccs, local_cyc_mods, local_upper = ctx.sub.local_cut_eval(
            local_removed, count_upper=count_upper
        )
        cid = ctx.cid
        k = len(ctx.members)
        g_sccs = self.cur_cyclic_sccs - 1 + local_cyc_sccs
        g_mods = self.cur_cyclic_mods - k + local_cyc_mods
        g_upper = self.cur_upper_edges - self.base_local_upper[cid] + local_upper if count_upper else 0

        if not with_pc or len(sccs) == 1:
            pc = self.propagation_cost() if with_pc else -1.0
            sub_dep = [self.dep_mask[cid]] if with_pc else []
            return LocalCutOutcome(
                stats=(g_sccs, g_mods, g_upper, pc),
                local_sccs=sccs,
                local_ordered=ordered_cids,
                local_deps=comp_deps,
                sub_dep=sub_dep,
                anc_cur=None,
                anc_changed=None,
                delta_ones=0,
                local_cyc_sccs=local_cyc_sccs,
                local_cyc_mods=local_cyc_mods,
                local_upper=local_upper,
            )

        sub_dep, anc_cur, anc_changed, delta_ones = _eval_split_reachability(
            ctx,
            self.dep_mask[cid],
            self.dep_pop[cid],
            sccs=sccs,
            ordered_cids=ordered_cids,
            comp_deps=comp_deps,
        )
        new_pc = round((self.total_ones + delta_ones) / (self.n * self.n), 4) if self.n else 0.0
        return LocalCutOutcome(
            stats=(g_sccs, g_mods, g_upper, new_pc),
            local_sccs=sccs,
            local_ordered=ordered_cids,
            local_deps=comp_deps,
            sub_dep=sub_dep,
            anc_cur=anc_cur,
            anc_changed=anc_changed,
            delta_ones=delta_ones,
            local_cyc_sccs=local_cyc_sccs,
            local_cyc_mods=local_cyc_mods,
            local_upper=local_upper,
        )

    def commit_outcome(self, ctx: SccReplayContext, outcome: LocalCutOutcome) -> None:
        """Commit an evaluated SCC split (typically a fully acyclic cut set) into the live condensed DAG."""
        if not self._mutable:
            raise RuntimeError("Cannot commit on a read-only CondensedCutReplayer")
        cid = ctx.cid
        if len(outcome.local_sccs) == 1:
            self.cur_upper_edges += outcome.local_upper - self.base_local_upper[cid]
            self.base_local_upper[cid] = outcome.local_upper
            return

        self.total_ones += outcome.delta_ones
        self.cur_cyclic_sccs += outcome.local_cyc_sccs - 1
        self.cur_cyclic_mods += outcome.local_cyc_mods - len(ctx.members)
        self.cur_upper_edges += outcome.local_upper - self.base_local_upper[cid]

        if outcome.anc_cur is not None and outcome.anc_changed is not None:
            for i, a in enumerate(ctx.anc_cids):
                if outcome.anc_changed[i]:
                    self.dep_mask[a] = outcome.anc_cur[i]
                    self.dep_pop[a] = popcount(outcome.anc_cur[i])

        base_cid = len(self.comp_members)
        num_sub = len(outcome.local_sccs)
        new_cids = [base_cid + sc_id for sc_id in range(num_sub)]
        new_cid_set = set(new_cids)
        for sc_id, sc in enumerate(outcome.local_sccs):
            g_members = [ctx.members[lu] for lu in sc]
            nc = new_cids[sc_id]
            self.comp_members.append(g_members)
            self.comp_deps.append(set())
            self.comp_rdeps.append(set())
            m = outcome.sub_dep[sc_id]
            self.dep_mask.append(m)
            self.dep_pop.append(popcount(m))
            self.base_local_upper.append(0)
            for u in g_members:
                self.comp_of[u] = nc

        self._rewire_split_scc(cid, new_cids, new_cid_set, outcome)

    def _rewire_split_scc(
        self,
        cid: int,
        new_cids: Sequence[int],
        new_cid_set: Set[int],
        outcome: LocalCutOutcome,
    ) -> None:
        old_deps = self.comp_deps[cid]
        old_rdeps = self.comp_rdeps[cid]
        for d in old_deps:
            self.comp_rdeps[d].discard(cid)
        for a in old_rdeps:
            self.comp_deps[a].discard(cid)

        for sc_id, deps_sc in enumerate(outcome.local_deps):
            nc = new_cids[sc_id]
            for d_sc in deps_sc:
                nd = new_cids[d_sc]
                self.comp_deps[nc].add(nd)
                self.comp_rdeps[nd].add(nc)

        succ = self.graph.succ
        comp_of = self.comp_of
        for nc in new_cids:
            for u in self.comp_members[nc]:
                for v in succ[u]:
                    cv = comp_of[v]
                    if cv not in new_cid_set:
                        self.comp_deps[nc].add(cv)
                        self.comp_rdeps[cv].add(nc)

        for a in old_rdeps:
            for u in self.comp_members[a]:
                for v in succ[u]:
                    cv = comp_of[v]
                    if cv in new_cid_set:
                        self.comp_deps[a].add(cv)
                        self.comp_rdeps[cv].add(a)

        self.comp_deps[cid] = set()
        self.comp_rdeps[cid] = set()
        self.comp_members[cid] = []

        slot = self._topo_pos[cid]
        self.ordered_cids[slot : slot + 1] = [new_cids[sc_id] for sc_id in outcome.local_ordered]
        self._topo_pos = {c: i for i, c in enumerate(self.ordered_cids)}
