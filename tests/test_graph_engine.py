"""Equivalence and scale tests for the int-indexed graph engine, cut engine, and lazy DSM matrices."""

from __future__ import annotations

import itertools
import json
import random
import time
import unittest
from typing import Dict, List, Sequence, Set, Tuple

import axiomatic.cut_engine as cut_engine
from axiomatic.dsm import (
    build_module_graph,
    compute_lower_triangular_ordering,
    compute_propagation_cost_fast,
    compute_visibility_matrix,
    evaluate_dsm,
)
from axiomatic.graph_math import (
    IndexedDigraph,
    order_scc_min_feedback,
    tarjan_scc,
    topological_scc_condensation,
)
from axiomatic.models import (
    BitRowMatrix,
    DependencyEdge,
    SourceFile,
    SparseWeightMatrix,
)
from axiomatic.optimizer import compute_zero_cycle_plan, simulate_what_if_cuts


def _reference_greedy(nodes: Sequence[str], w: Dict[Tuple[str, str], int]) -> List[str]:
    """The original O(n^3) Eades-Lin-Smyth definition, kept verbatim as the semantic oracle."""
    remaining = set(nodes)
    left: List[str] = []
    right: List[str] = []
    while remaining:
        sink = next((u for u in sorted(remaining) if sum(w.get((u, v), 0) for v in remaining if v != u) == 0), None)
        if sink is not None:
            left.append(sink)
            remaining.remove(sink)
            continue
        source = next((u for u in sorted(remaining) if sum(w.get((v, u), 0) for v in remaining if v != u) == 0), None)
        if source is not None:
            right.append(source)
            remaining.remove(source)
            continue
        best = max(
            sorted(remaining),
            key=lambda u: sum(w.get((v, u), 0) for v in remaining if v != u) - sum(w.get((u, v), 0) for v in remaining if v != u),
        )
        left.append(best)
        remaining.remove(best)
    right.reverse()
    return left + right


def _feedback_weight(order: Sequence[str], w: Dict[Tuple[str, str], int]) -> int:
    pos = {u: i for i, u in enumerate(order)}
    return sum(wt for (u, v), wt in w.items() if u in pos and v in pos and pos[u] < pos[v])


def _random_graph(rng: random.Random, n: int, density: float) -> Tuple[List[str], Dict[str, Set[str]], Dict[Tuple[str, str], int]]:
    names = [f"n{rng.randrange(10**6):06d}_{i}" for i in range(n)]
    adj: Dict[str, Set[str]] = {u: set() for u in names}
    w: Dict[Tuple[str, str], int] = {}
    for u in names:
        for v in names:
            if u != v and rng.random() < density:
                adj[u].add(v)
                w[(u, v)] = rng.choice([0, 1, 1, 2, 3, 7])
    return names, adj, w


def _edges(adj: Dict[str, Set[str]], w: Dict[Tuple[str, str], int]) -> List[DependencyEdge]:
    return [DependencyEdge(source=u, target=v, weight=max(1, w[(u, v)])) for u in sorted(adj) for v in sorted(adj[u])]


def _closure_pc(nodes: Sequence[str], adj: Dict[str, Set[str]]) -> float:
    total = 0
    for s in nodes:
        seen = {s}
        stack = [s]
        while stack:
            for v in adj.get(stack.pop(), ()):
                if v not in seen:
                    seen.add(v)
                    stack.append(v)
        total += len(seen)
    return round(total / (len(nodes) ** 2), 4)


class TestFeedbackOrdering(unittest.TestCase):
    def test_greedy_matches_reference_definition(self) -> None:
        rng = random.Random(11)
        for trial in range(300):
            names, adj, w = _random_graph(rng, rng.choice([11, 12, 15, 25, 40]), rng.choice([0.05, 0.2, 0.5, 0.9]))
            expected = _reference_greedy(sorted(names), w)
            self.assertEqual(order_scc_min_feedback(sorted(names), w), expected, trial)
            self.assertEqual(order_scc_min_feedback(sorted(names), w, adj), expected, trial)

    def test_exact_dp_is_optimal(self) -> None:
        rng = random.Random(5)
        for _ in range(120):
            names, _, w = _random_graph(rng, rng.randint(2, 7), rng.choice([0.3, 0.6, 1.0]))
            order = order_scc_min_feedback(sorted(names), w)
            self.assertEqual(sorted(order), sorted(names))
            best = min(_feedback_weight(p, w) for p in itertools.permutations(names))
            self.assertEqual(_feedback_weight(order, w), best)

    def test_condensation_puts_dependencies_first(self) -> None:
        rng = random.Random(3)
        for _ in range(100):
            names, adj, _ = _random_graph(rng, 30, 0.06)
            sccs = tarjan_scc(names, adj)
            self.assertEqual(sorted(u for c in sccs for u in c), sorted(names))
            ordered, layer = topological_scc_condensation(sccs, adj)
            rank = {cid: i for i, cid in enumerate(ordered)}
            comp_of = {u: cid for cid, comp in enumerate(sccs) for u in comp}
            for u, vs in adj.items():
                for v in vs:
                    if comp_of[u] != comp_of[v]:
                        self.assertLess(rank[comp_of[v]], rank[comp_of[u]])
                        self.assertLess(layer[comp_of[v]], layer[comp_of[u]])


class TestIndexedDigraph(unittest.TestCase):
    def test_removed_edges_equal_rebuilt_graph(self) -> None:
        rng = random.Random(8)
        for _ in range(60):
            names, adj, w = _random_graph(rng, 35, 0.12)
            edges = _edges(adj, w)
            graph = build_module_graph(names, edges)
            drop = rng.sample(edges, min(5, len(edges)))
            removed: Dict[int, Set[int]] = {}
            for e in drop:
                removed.setdefault(graph.index[e.source], set()).add(graph.index[e.target])
            kept = [e for e in edges if e not in drop]
            order, cycles, _ = graph.lower_triangular_order(removed)
            exp_order, exp_cycles, _ = compute_lower_triangular_ordering(names, kept)
            self.assertEqual([graph.names[u] for u in order], exp_order)
            self.assertEqual([[graph.names[u] for u in c] for c in cycles], exp_cycles)
            self.assertEqual(graph.propagation_cost(removed), compute_propagation_cost_fast(names, kept))

    def test_propagation_cost_matches_brute_force_closure(self) -> None:
        rng = random.Random(21)
        for _ in range(40):
            names, adj, w = _random_graph(rng, 25, rng.choice([0.03, 0.1, 0.3]))
            self.assertEqual(compute_propagation_cost_fast(names, _edges(adj, w)), _closure_pc(names, adj))

    def test_pickle_round_trip(self) -> None:
        import pickle

        g = IndexedDigraph(["a", "b", "c"], [("a", "b", 2), ("b", "c", 1), ("c", "a", 1), ("a", "a", 9)])
        h = pickle.loads(pickle.dumps(g))
        self.assertEqual(h.lower_triangular_order(), g.lower_triangular_order())
        self.assertEqual(h.edge_count, 3)


class TestLazyMatrices(unittest.TestCase):
    def test_lazy_matrices_equal_dense_reference(self) -> None:
        rng = random.Random(4)
        names, adj, w = _random_graph(rng, 30, 0.1)
        edges = _edges(adj, w)
        direct, vis, _ = compute_visibility_matrix(sorted(names), edges)
        idx = {m: i for i, m in enumerate(sorted(names))}
        dense = [[0] * len(names) for _ in names]
        for e in edges:
            dense[idx[e.source]][idx[e.target]] += e.weight
        self.assertEqual(direct, [tuple(r) for r in dense])
        self.assertEqual(direct[-1], tuple(dense[-1]))
        self.assertEqual(len(direct[2:5]), 3)
        for s in names:
            seen = {s}
            stack = [s]
            while stack:
                for v in adj[stack.pop()]:
                    if v not in seen:
                        seen.add(v)
                        stack.append(v)
            self.assertEqual(vis[idx[s]], tuple(1 if m in seen else 0 for m in sorted(names)))

    def test_row_csv_matches_rows(self) -> None:
        m = SparseWeightMatrix(4, [{1: 3}, {}, {0: 1, 3: 2}, {}])
        b = BitRowMatrix(4, [0b1001, 0, 0b1111, 0b0100])
        for mat in (m, b):
            for r in range(4):
                self.assertEqual(mat.row_csv(r), ",".join(map(str, mat[r])))
        self.assertEqual(b[0], (1, 0, 0, 1))
        with self.assertRaises(IndexError):
            _ = m[4]


def _cluster_eval(seed: int, n_clusters: int = 12):
    rng = random.Random(seed)
    files: List[SourceFile] = []
    edges: List[DependencyEdge] = []
    clusters: List[List[str]] = []
    for c in range(n_clusters):
        mods = [f"pkg{c}/m{j}" for j in range(rng.randint(1, 13))]
        clusters.append(mods)
        for i, m in enumerate(mods):
            if len(mods) > 1:
                edges.append(DependencyEdge(source=m, target=mods[(i + 1) % len(mods)], weight=rng.randint(1, 3)))
                if rng.random() < 0.5:
                    edges.append(DependencyEdge(source=m, target=rng.choice(mods), weight=1))
            if c and rng.random() < 0.7:
                edges.append(DependencyEdge(source=m, target=rng.choice(clusters[rng.randrange(c)]), weight=1))
    for mods in clusters:
        for m in mods:
            files.append(
                SourceFile(
                    rel_path=f"{m}.py", language="python", module_id=m, loc=50 + rng.randint(0, 400),
                    blank_lines=0, comment_lines=0, public_symbols=3, private_symbols=3, abstract_symbols=0,
                    concrete_symbols=2, cyclomatic_complexity=rng.randint(1, 120), max_function_complexity=5,
                    max_param_count=2, imports=(), smells=(), is_test=False,
                )
            )
    edges = [e for e in edges if e.source != e.target]
    return evaluate_dsm(files, edges, "file")


class TestCutEngine(unittest.TestCase):
    def test_what_if_propagation_cost_shortcut_is_exact(self) -> None:
        for seed in range(6):
            ev = _cluster_eval(seed)
            for cut in simulate_what_if_cuts(ev, max_candidates=50):
                kept = [e for e in ev.edges if not (e.source == cut.edge_source and e.target == cut.edge_target)]
                self.assertEqual(cut.propagation_cost_after, compute_propagation_cost_fast(ev.ordered_modules, kept))

    def test_parallel_evaluation_is_identical_to_serial(self) -> None:
        ev = _cluster_eval(42, n_clusters=10)
        serial = (simulate_what_if_cuts(ev), compute_zero_cycle_plan(ev))
        old = cut_engine.PARALLEL_MIN_WORK
        cut_engine.PARALLEL_MIN_WORK = 0
        try:
            parallel = (simulate_what_if_cuts(ev), compute_zero_cycle_plan(ev))
        finally:
            cut_engine.PARALLEL_MIN_WORK = old
        self.assertEqual(serial, parallel)

    def test_large_scc_plan_scales(self) -> None:
        """A 600-module / ~3k-edge giant SCC previously took minutes (O(n^3) greedy per candidate)."""
        rng = random.Random(1)
        n = 600
        mods = [f"m{i:04d}" for i in range(n)]
        pairs = {(mods[i], mods[(i + 1) % n]) for i in range(n)}
        while len(pairs) < 3000:
            a, b = rng.sample(mods, 2)
            pairs.add((a, b))
        edges = [DependencyEdge(source=a, target=b, weight=rng.randint(1, 3)) for a, b in sorted(pairs)]
        files = [
            SourceFile(
                rel_path=f"{m}.py", language="python", module_id=m, loc=100, blank_lines=0, comment_lines=0,
                public_symbols=2, private_symbols=2, abstract_symbols=0, concrete_symbols=1, cyclomatic_complexity=5,
                max_function_complexity=3, max_param_count=1, imports=(), smells=(), is_test=False,
            )
            for m in mods
        ]
        t0 = time.perf_counter()
        ev = evaluate_dsm(files, edges, "file")
        simulate_what_if_cuts(ev)
        plan = compute_zero_cycle_plan(ev)
        self.assertIsNotNone(plan)
        self.assertLess(time.perf_counter() - t0, 30.0)


class TestScanJson(unittest.TestCase):
    def test_streamed_json_matches_to_dict(self) -> None:
        from pathlib import Path

        from axiomatic.pipeline import run_full_scan

        res = run_full_scan(Path(__file__).resolve().parents[1], with_deslop="off", use_cache=False)
        self.assertEqual(json.loads(res.to_json()), json.loads(json.dumps(res.to_dict())))
        self.assertNotIn("matrix", res.to_dict(include_matrices=False))


if __name__ == "__main__":
    unittest.main()


def _plan_graph(names: Sequence[str], w: Dict[Tuple[str, str], int]):
    return build_module_graph(names, [DependencyEdge(source=u, target=v, weight=wt) for (u, v), wt in sorted(w.items())])


def _is_acyclic_without(graph, cuts) -> bool:
    removed: Dict[int, Set[int]] = {}
    for u, v, _ in cuts:
        removed.setdefault(u, set()).add(v)
    return all(len(c) == 1 for c in graph.components(removed))


def _strongly_connected_random(rng: random.Random, n: int, extra: int) -> Dict[Tuple[str, str], int]:
    names = [f"s{i:03d}" for i in range(n)]
    w = {(names[i], names[(i + 1) % n]): rng.randint(1, 4) for i in range(n)}
    while len(w) < min(n + extra, n * (n - 1)):
        a, b = rng.sample(names, 2)
        w[(a, b)] = rng.randint(1, 4)
    return w


class TestFeedbackArcPlanning(unittest.TestCase):
    def test_plan_is_acyclic_irredundant_and_bounded(self) -> None:
        rng = random.Random(17)
        for trial in range(80):
            n = rng.choice([3, 5, 9, 13, 20, 40, 80])
            w = _strongly_connected_random(rng, n, rng.randint(0, 3 * n))
            graph = _plan_graph(sorted({x for e in w for x in e}), w)
            plan = cut_engine.plan_scc_cuts(graph)
            self.assertTrue(_is_acyclic_without(graph, plan.cuts), trial)
            for i in range(len(plan.cuts)):  # irredundant: restoring any single cut recreates a cycle
                self.assertFalse(_is_acyclic_without(graph, plan.cuts[:i] + plan.cuts[i + 1 :]), (trial, i))
            self.assertEqual(plan.weight, sum(c[2] for c in plan.cuts))
            self.assertLessEqual(plan.lower_bound, plan.weight)
            self.assertEqual(plan.proven_optimal, plan.lower_bound == plan.weight)

    def test_small_sccs_are_optimal_and_bound_is_valid(self) -> None:
        rng = random.Random(23)
        old_exact = cut_engine.EXACT_FAS_MAX_NODES
        try:
            for trial in range(60):
                n = rng.randint(2, 7)
                w = _strongly_connected_random(rng, n, rng.randint(0, 2 * n))
                names = sorted({x for e in w for x in e})
                best = min(_feedback_weight(p, w) for p in itertools.permutations(names))
                graph = _plan_graph(names, w)
                cut_engine.EXACT_FAS_MAX_NODES = old_exact
                exact = cut_engine.plan_scc_cuts(graph)
                self.assertEqual(exact.weight, best, trial)
                self.assertTrue(exact.proven_optimal)
                cut_engine.EXACT_FAS_MAX_NODES = 0  # force the heuristic + certificate path
                heuristic = cut_engine.plan_scc_cuts(graph)
                self.assertLessEqual(heuristic.lower_bound, best, trial)
                self.assertGreaterEqual(heuristic.weight, best, trial)
        finally:
            cut_engine.EXACT_FAS_MAX_NODES = old_exact

    def test_roadmap_trajectory_and_full_plan(self) -> None:
        for seed in range(4):
            ev = _cluster_eval(seed, n_clusters=14)
            plan = compute_zero_cycle_plan(ev)
            assert plan is not None
            self.assertEqual(plan, compute_zero_cycle_plan(ev))  # deterministic
            cyc = [plan.initial_cyclic_modules] + [s.modules_in_cycles_after for s in plan.steps]
            self.assertEqual(cyc, sorted(cyc, reverse=True))  # removing edges never adds cycles
            cut_pairs = {(c.source, c.target) for c in plan.cuts}
            self.assertEqual(len(cut_pairs), len(plan.cuts))
            kept = [e for e in ev.edges if (e.source, e.target) not in cut_pairs]
            after = evaluate_dsm(
                [SourceFile(rel_path=f"{m}.py", language="python", module_id=m, loc=1, blank_lines=0, comment_lines=0,
                            public_symbols=0, private_symbols=0, abstract_symbols=0, concrete_symbols=0,
                            cyclomatic_complexity=1, max_function_complexity=1, max_param_count=0, imports=(),
                            smells=(), is_test=False) for m in ev.ordered_modules],
                kept,
                "file",
            )
            self.assertEqual(after.summary.scc_count, 0)
            self.assertEqual(plan.final_propagation_cost, after.summary.propagation_cost)
            if len(plan.steps) == len(plan.cuts):
                self.assertEqual(plan.steps[-1].sccs_after, 0)


def _sf_stub(mod: str, cc: int = 5) -> SourceFile:
    return SourceFile(
        rel_path=f"{mod}.py",
        language="python",
        module_id=mod,
        loc=50,
        blank_lines=0,
        comment_lines=0,
        public_symbols=2,
        private_symbols=2,
        abstract_symbols=0,
        concrete_symbols=2,
        cyclomatic_complexity=cc,
        max_function_complexity=cc,
        max_param_count=1,
        imports=(),
        smells=(),
        is_test=False,
    )


def _full_graph_oracle_stats(graph: IndexedDigraph, removed: Dict[int, Set[int]]) -> Tuple[int, int, int, float]:
    order, cycles, _ = graph.lower_triangular_order(removed)
    upper = graph.count_upper_edges(order, removed)
    pc = graph.propagation_cost(removed)
    return len(cycles), sum(len(c) for c in cycles), upper, pc


class TestPhase1Equivalence(unittest.TestCase):
    def test_single_pass_analyze_dsm_matches_legacy_primitives(self) -> None:
        from axiomatic.graph_math import compute_scc_reachability_bitmasks

        # Empty and 1-node edge cases
        empty_ev = evaluate_dsm([], [], "file")
        self.assertEqual(empty_ev.ordered_modules, ())
        self.assertEqual(empty_ev.summary.propagation_cost, 0.0)
        self.assertEqual(len(empty_ev.matrix), 0)

        one_ev = evaluate_dsm([_sf_stub("solo")], [], "file")
        self.assertEqual(one_ev.ordered_modules, ("solo",))
        self.assertEqual(one_ev.summary.propagation_cost, 1.0)
        self.assertEqual(one_ev.visibility_matrix[0], (1,))

        rng = random.Random(101)
        for trial in range(40):
            n = rng.choice([2, 5, 12, 25, 45])
            names, adj, w = _random_graph(rng, n, rng.choice([0.04, 0.12, 0.25]))
            edges = _edges(adj, w)
            graph = build_module_graph(names, edges)
            analysis = graph.analyze_dsm()

            ord_idx, cyc_idx, layer_idx = graph.lower_triangular_order()
            self.assertEqual(analysis.order, ord_idx, trial)
            self.assertEqual(analysis.cycles, cyc_idx, trial)
            self.assertEqual(analysis.node_layer, layer_idx, trial)

            ordered_names = [graph.names[u] for u in ord_idx]
            sccs_ref, _, _, dep_ref, rdep_ref, pc_ref = compute_scc_reachability_bitmasks(ordered_names, adj)
            self.assertEqual(analysis.propagation_cost, pc_ref, trial)
            ref_cid = {u: cid for cid, comp in enumerate(sccs_ref) for u in comp}
            for u, name in enumerate(graph.names):
                cid = analysis.comp_of[u]
                self.assertEqual(analysis.dep_masks[cid], dep_ref[ref_cid[name]], (trial, name))
                self.assertEqual(analysis.rdep_masks[cid], rdep_ref[ref_cid[name]], (trial, name))

    def test_incremental_replay_matches_oracle_on_chains_and_diamonds(self) -> None:
        # Adversarial graph: top -> {left, right} -> SCC_A -> {mid1, mid2} -> SCC_B -> {bot1, bot2} -> SCC_C -> sink
        # Plus diamond bypass edges: left -> bot1, mid2 -> sink, top -> SCC_B entry2, SCC_A -> SCC_C.
        nodes = [
            "top", "left", "right",
            "a0", "a1", "a2", "a3",
            "mid1", "mid2",
            "b0", "b1", "b2", "b3", "b4",
            "bot1", "bot2",
            "c0", "c1", "c2",
            "sink",
        ]
        pairs = [
            # SCC A (4 nodes + chord)
            ("a0", "a1", 2), ("a1", "a2", 2), ("a2", "a3", 2), ("a3", "a0", 1), ("a0", "a2", 1),
            # SCC B (5 nodes + chords)
            ("b0", "b1", 3), ("b1", "b2", 3), ("b2", "b3", 3), ("b3", "b4", 3), ("b4", "b0", 1),
            ("b1", "b3", 1), ("b3", "b1", 1),
            # SCC C (3 nodes)
            ("c0", "c1", 2), ("c1", "c2", 2), ("c2", "c0", 1),
            # Diamonds above, between, and below
            ("top", "left", 1), ("top", "right", 1), ("top", "b2", 1),
            ("left", "a0", 1), ("left", "a2", 1), ("left", "bot1", 1),
            ("right", "a1", 1), ("right", "mid2", 1),
            ("a1", "mid1", 1), ("a3", "mid2", 1), ("a2", "c1", 1),
            ("mid1", "b0", 1), ("mid1", "b4", 1), ("mid2", "b1", 1), ("mid2", "sink", 1),
            ("b0", "bot1", 1), ("b3", "bot2", 1),
            ("bot1", "c0", 1), ("bot2", "c2", 1),
            ("c1", "sink", 1),
        ]
        sfs = [_sf_stub(m) for m in nodes]
        edges = [DependencyEdge(source=u, target=v, weight=wt) for u, v, wt in pairs]
        ev = evaluate_dsm(sfs, edges, "file")
        graph = build_module_graph(ev.ordered_modules, ev.edges)
        gi = graph.index

        # Verify every WhatIfCut field against full-graph oracle
        for cut in simulate_what_if_cuts(ev, max_candidates=50):
            rem = {gi[cut.edge_source]: {gi[cut.edge_target]}}
            exp_sccs, exp_cyc, exp_upper, exp_pc = _full_graph_oracle_stats(graph, rem)
            self.assertEqual(
                (cut.sccs_after, cut.modules_in_cycles_after, cut.upper_edges_after, cut.propagation_cost_after),
                (exp_sccs, exp_cyc, exp_upper, exp_pc),
                (cut.edge_source, cut.edge_target),
            )

        # Verify ZeroCyclePlan under multiple max_steps truncations (0, 1, 3, 32)
        for ms in (0, 1, 3, 32):
            plan = compute_zero_cycle_plan(ev, max_steps=ms)
            assert plan is not None
            self.assertEqual(len(plan.steps), min(ms, len(plan.cuts)))
            rem_cum: Dict[int, Set[int]] = {}
            for i, c in enumerate(plan.cuts):
                rem_cum = cut_engine.with_cut(rem_cum, gi[c.source], gi[c.target])
                if i < len(plan.steps):
                    st = plan.steps[i]
                    exp_sccs, exp_cyc, exp_upper, exp_pc = _full_graph_oracle_stats(graph, rem_cum)
                    self.assertEqual(
                        (st.sccs_after, st.modules_in_cycles_after, st.upper_edges_after, st.propagation_cost_after),
                        (exp_sccs, exp_cyc, exp_upper, exp_pc),
                        (ms, i, c),
                    )
            self.assertEqual(plan.final_propagation_cost, graph.propagation_cost(rem_cum), ms)

        # Verify fallback when DsmEvaluation has graph_state=None
        from dataclasses import replace

        ev_no_state = replace(ev, graph_state=None)
        self.assertEqual(simulate_what_if_cuts(ev_no_state), simulate_what_if_cuts(ev))
        self.assertEqual(compute_zero_cycle_plan(ev_no_state), compute_zero_cycle_plan(ev))

    def test_randomized_fuzz_incremental_replay_matches_full_graph(self) -> None:
        # Multi-SCC randomized fuzzing (with cross-SCC diamonds & chains)
        for seed in range(25):
            ev = _cluster_eval(seed + 100, n_clusters=8)
            if not ev.coupled_blocks:
                continue
            graph = build_module_graph(ev.ordered_modules, ev.edges)
            gi = graph.index
            for cut in simulate_what_if_cuts(ev, max_candidates=35):
                rem = {gi[cut.edge_source]: {gi[cut.edge_target]}}
                self.assertEqual(
                    (cut.sccs_after, cut.modules_in_cycles_after, cut.upper_edges_after, cut.propagation_cost_after),
                    _full_graph_oracle_stats(graph, rem),
                    (seed, cut.edge_source, cut.edge_target),
                )
            ms = (seed % 5) * 3  # exercises 0, 3, 6, 9, 12 truncations
            plan = compute_zero_cycle_plan(ev, max_steps=ms)
            assert plan is not None
            rem_cum: Dict[int, Set[int]] = {}
            for i, c in enumerate(plan.cuts):
                rem_cum = cut_engine.with_cut(rem_cum, gi[c.source], gi[c.target])
                if i < len(plan.steps):
                    st = plan.steps[i]
                    self.assertEqual(
                        (st.sccs_after, st.modules_in_cycles_after, st.upper_edges_after, st.propagation_cost_after),
                        _full_graph_oracle_stats(graph, rem_cum),
                        (seed, ms, i),
                    )
            self.assertEqual(plan.final_propagation_cost, graph.propagation_cost(rem_cum), (seed, ms))

        # Single large SCC fuzzing with truncation
        rng = random.Random(77)
        for trial in range(5):
            n = 45
            w = _strongly_connected_random(rng, n, 2 * n)
            names = sorted({x for e in w for x in e})
            edges = [DependencyEdge(source=u, target=v, weight=wt) for (u, v), wt in sorted(w.items())]
            ev = evaluate_dsm([_sf_stub(m) for m in names], edges, "file")
            graph = build_module_graph(ev.ordered_modules, ev.edges)
            gi = graph.index
            plan = compute_zero_cycle_plan(ev, max_steps=6)
            assert plan is not None
            rem_cum = {}
            for i, c in enumerate(plan.cuts):
                rem_cum = cut_engine.with_cut(rem_cum, gi[c.source], gi[c.target])
                if i < len(plan.steps):
                    st = plan.steps[i]
                    self.assertEqual(
                        (st.sccs_after, st.modules_in_cycles_after, st.upper_edges_after, st.propagation_cost_after),
                        _full_graph_oracle_stats(graph, rem_cum),
                        (trial, i),
                    )
            self.assertEqual(plan.final_propagation_cost, graph.propagation_cost(rem_cum), trial)

    def test_popcount_matches_fallback(self) -> None:
        from axiomatic.graph_math import _popcount_fallback, popcount

        rng = random.Random(314)
        cases = [0, 1, 2, 3, (1 << 63) - 1, (1 << 64) - 1, (1 << 200) - 1]
        cases.extend(rng.getrandbits(bits) for bits in (1, 7, 32, 65, 257, 1024, 5000))
        for x in cases:
            self.assertEqual(popcount(x), _popcount_fallback(x), x)

    def test_matrix_row_csv_and_tree_distance_edge_cases(self) -> None:
        import re

        from axiomatic.models import tree_distance

        rng = random.Random(271)
        for n in (0, 1, 2, 7, 8, 9, 15, 16, 17, 64, 65, 130):
            # Sparse, empty, boundary cols (0 and n-1), and dense rows
            rows: List[Dict[int, int]] = []
            masks: List[int] = []
            for r in range(n):
                if r % 4 == 0:
                    rows.append({})
                elif r % 4 == 1:
                    rows.append({0: 1, n - 1: 99})
                elif r % 4 == 2:
                    rows.append({c: c + 1 for c in range(n)})
                else:
                    cols = rng.sample(range(n), min(3, n))
                    rows.append({c: rng.randint(1, 50) for c in cols})
                m = rng.getrandbits(n) if r % 3 != 0 else (1 << n) - 1
                if r == 0 and n > 0:
                    m |= 1 << (n + 5)  # verify excess high bits are masked cleanly
                masks.append(m)
            sm = SparseWeightMatrix(n, rows)
            bm = BitRowMatrix(n, masks)
            for r in range(n):
                self.assertEqual(sm.row_csv(r), ",".join(map(str, sm[r])), (n, r))
                self.assertEqual(bm.row_csv(r), ",".join(map(str, bm[r])), (n, r))
            if n == 0:
                self.assertEqual(sm.row_csv(0), "")
                self.assertEqual(bm.row_csv(0), "")

        # tree_distance fast-path vs regex reference
        samples = ["a", "a/b/c", "a/b/d", "crate::foo::bar", "crate::foo::baz", "pkg.mod.sub", "/a//b/", "a/b.c::d"]
        for a in samples:
            for b in samples:
                pa = [p for p in re.split(r"[/::.]+", a) if p]
                pb = [p for p in re.split(r"[/::.]+", b) if p]
                common = 0
                for x, y in zip(pa, pb):
                    if x == y:
                        common += 1
                    else:
                        break
                expected = 0 if a == b else max(1, (len(pa) - common) + (len(pb) - common))
                self.assertEqual(tree_distance(a, b), expected, (a, b))

