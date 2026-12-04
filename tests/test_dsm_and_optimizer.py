"""Tests for DSM lower-triangularization, Propagation Cost, Martin SDP, What-If Cuts, and Allowlist/Diff."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from axiomatic.allowlist import (
    compute_scan_diff,
    filter_actions_with_allowlist,
    load_allowlist,
    save_allowlist,
)
from axiomatic.dsm import (
    compute_lower_triangular_ordering,
    compute_visibility_matrix,
    evaluate_dsm,
)
from axiomatic.models import DependencyEdge, DependencyEvidence, GitAnalysis, SourceFile
from axiomatic.optimizer import (
    build_optimization_playbook,
    compute_zero_cycle_plan,
    simulate_what_if_cuts,
)


def _sf(mod: str, loc: int = 100, pub: int = 4, priv: int = 6, abst: int = 1, conc: int = 4, cc: int = 10) -> SourceFile:
    return SourceFile(
        rel_path=f"{mod}.py",
        language="python",
        module_id=mod,
        loc=loc,
        blank_lines=10,
        comment_lines=5,
        public_symbols=pub,
        private_symbols=priv,
        abstract_symbols=abst,
        concrete_symbols=conc,
        cyclomatic_complexity=cc,
        max_function_complexity=cc,
        max_param_count=2,
    )


def _edge(src: str, dst: str, w: int = 1) -> DependencyEdge:
    return DependencyEdge(
        source=src,
        target=dst,
        weight=w,
        evidences=(DependencyEvidence(f"{src}.py", f"{dst}.py", 1, f"import {dst}"),),
    )


class TestDsmAndOptimizer(unittest.TestCase):
    def test_clean_dag_is_strictly_lower_triangular(self) -> None:
        sfs = [_sf("models"), _sf("parser"), _sf("engine"), _sf("cli")]
        edges = [_edge("parser", "models"), _edge("engine", "parser"), _edge("cli", "engine")]
        ev = evaluate_dsm(sfs, edges, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev.summary.matrix_classification, "DECOUPLED")
        self.assertEqual(ev.summary.upper_triangle_edges, 0)
        self.assertEqual(ev.summary.scc_count, 0)
        self.assertEqual(ev.ordered_modules, ("models", "parser", "engine", "cli"))
        # MacCormack exact PC: (4 diagonal + 6 off-diagonal) / 16 = 0.625
        self.assertAlmostEqual(ev.summary.propagation_cost, 0.625, places=3)

    def test_cycle_and_what_if_cut_simulation(self) -> None:
        # 3-node cycle a -> b -> c -> a plus leaf d
        sfs = [_sf("a"), _sf("b"), _sf("c"), _sf("leaf")]
        edges = [
            _edge("a", "leaf", 3),
            _edge("b", "a", 3),
            _edge("c", "b", 3),
            _edge("a", "c", 1),  # single thin back-edge!
        ]
        ev = evaluate_dsm(sfs, edges, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev.summary.matrix_classification, "COUPLED")
        self.assertEqual(ev.summary.scc_count, 1)
        # Exact bitmask DP must place a, b, c so ONLY the weight-1 edge (a -> c) is in upper triangle!
        upper = [e for e in ev.edges if e.is_upper_triangle]
        self.assertEqual(len(upper), 1)
        self.assertEqual((upper[0].source, upper[0].target), ("a", "c"))

        cuts = simulate_what_if_cuts(ev)
        self.assertGreaterEqual(len(cuts), 1)
        # Top-ranked cut eliminates the entire SCC with maximum Propagation Cost drop
        self.assertEqual(cuts[0].sccs_before, 1)
        self.assertEqual(cuts[0].sccs_after, 0)
        self.assertEqual(cuts[0].modules_in_cycles_after, 0)
        self.assertEqual(cuts[0].upper_edges_after, 0)
        self.assertGreater(cuts[0].propagation_cost_delta, 0.0)
        # The thinnest upper-triangle edge (a -> c, weight=1) is also simulated with exact weight
        ac_cuts = [c for c in cuts if (c.edge_source, c.edge_target) == ("a", "c")]
        self.assertEqual(len(ac_cuts), 1)
        self.assertEqual(ac_cuts[0].edge_weight, 1)

    def test_martin_sdp_stability_inversion_detected(self) -> None:
        # `core_lib` has 4 dependents (Ca=4, Ce=1 => I=0.20) yet depends on `volatile_plugin` (Ca=1, Ce=3 => I=0.75)!
        sfs = [
            _sf("core_lib"),
            _sf("volatile_plugin"),
            _sf("u1"),
            _sf("u2"),
            _sf("u3"),
            _sf("u4"),
            _sf("d1"),
            _sf("d2"),
            _sf("d3"),
        ]
        edges = [
            _edge("u1", "core_lib"),
            _edge("u2", "core_lib"),
            _edge("u3", "core_lib"),
            _edge("u4", "core_lib"),
            _edge("core_lib", "volatile_plugin"),
            _edge("volatile_plugin", "d1"),
            _edge("volatile_plugin", "d2"),
            _edge("volatile_plugin", "d3"),
        ]
        ev = evaluate_dsm(sfs, edges, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev.summary.sdp_violations, 1)
        sdp_edges = [e for e in ev.edges if e.is_sdp_violation]
        self.assertEqual((sdp_edges[0].source, sdp_edges[0].target), ("core_lib", "volatile_plugin"))

    def test_allowlist_and_diff(self) -> None:
        sfs = [_sf("a"), _sf("b")]
        ev_before = evaluate_dsm(sfs, [_edge("a", "b"), _edge("b", "a")], "file", GitAnalysis(False, 0, {}, ()))
        acts_before = build_optimization_playbook(ev_before, (), (), simulate_what_if_cuts(ev_before))

        with tempfile.TemporaryDirectory() as tmp:
            allow_p = Path(tmp) / ".axiomatic.allow.json"
            save_allowlist(allow_p, acts_before)
            loaded = load_allowlist(allow_p)
            rem, supp = filter_actions_with_allowlist(acts_before, loaded)
            self.assertEqual(len(rem), 0)
            self.assertEqual(len(supp), len(acts_before))

        ev_after = evaluate_dsm(sfs, [_edge("b", "a")], "file", GitAnalysis(False, 0, {}, ()))
        acts_after = build_optimization_playbook(ev_after, (), (), ())
        diff = compute_scan_diff(
            {"summary": ev_before.summary.__dict__, "actions": [{"id": a.id} for a in acts_before]},
            {"summary": ev_after.summary.__dict__, "actions": [{"id": a.id} for a in acts_after]},
        )
        self.assertEqual(diff.verdict, "IMPROVED")
        self.assertEqual(diff.upper_edges_before, 1)
        self.assertEqual(diff.upper_edges_after, 0)

    def test_what_if_cut_ranks_scc_split_above_useless_chord(self) -> None:
        # 6-node SCC where cutting bridge c->e splits 1 SCC into 2 SCCs (1->2) while freeing c & d (6->4 cyclic mods),
        # whereas cutting redundant chord b->c leaves 1 SCC of all 6 cyclic modules (6->6).
        sfs = [_sf(x) for x in ("a", "b", "c", "d", "e", "f")]
        edges = [
            _edge("a", "b", 5),
            _edge("b", "a", 5),
            _edge("e", "f", 5),
            _edge("f", "e", 5),
            _edge("a", "c", 5),
            _edge("c", "e", 1),  # Bridge cut: SCCs 1->2, cyclic modules 6->4!
            _edge("f", "d", 5),
            _edge("d", "b", 5),
            _edge("b", "c", 1),  # Redundant chord: SCCs 1->1, cyclic modules 6->6!
        ]
        ev = evaluate_dsm(sfs, edges, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev.summary.modules_in_cycles, 6)
        cuts = simulate_what_if_cuts(ev)
        cut_by_pair = {(c.edge_source, c.edge_target): (i, c) for i, c in enumerate(cuts)}
        self.assertIn(("c", "e"), cut_by_pair)
        idx_ce, cut_ce = cut_by_pair[("c", "e")]
        self.assertEqual(cut_ce.sccs_before, 1)
        self.assertEqual(cut_ce.sccs_after, 2)
        self.assertEqual(cut_ce.modules_in_cycles_after, 4)
        # If redundant chord b->c was also an upper edge, c->e MUST outrank it!
        if ("b", "c") in cut_by_pair:
            idx_bc, cut_bc = cut_by_pair[("b", "c")]
            self.assertEqual(cut_bc.modules_in_cycles_after, 6)
            self.assertLess(idx_ce, idx_bc)

    def test_duplicate_edges_aggregated_and_regression_not_shadowed(self) -> None:
        sfs = [_sf("a"), _sf("b")]
        ev = evaluate_dsm(sfs, [_edge("a", "b", 2), _edge("a", "b", 3)], "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(len(ev.edges), 1)
        self.assertEqual(ev.edges[0].weight, 5)
        self.assertLessEqual(ev.summary.direct_density, 1.0)

        # Asymmetric regression: PC drops slightly but upper_triangle_edges increases -> MUST be REGRESSED!
        d = compute_scan_diff(
            {"summary": {"health_score": 80, "grade": "B", "matrix_classification": "DECOUPLED", "propagation_cost": 0.40, "upper_triangle_edges": 0, "scc_count": 0, "modules_in_cycles": 0, "sdp_violations": 0, "hidden_temporal_couplings": 0, "shallow_modules": 0}, "actions": []},
            {"summary": {"health_score": 78, "grade": "B", "matrix_classification": "COUPLED", "propagation_cost": 0.35, "upper_triangle_edges": 1, "scc_count": 1, "modules_in_cycles": 2, "sdp_violations": 0, "hidden_temporal_couplings": 0, "shallow_modules": 0}, "actions": []},
        )
        self.assertEqual(d.verdict, "REGRESSED")

    def test_zero_cycle_multi_cut_roadmap_reaches_zero_cycles(self) -> None:
        # Two independent SCCs: a <-> b and a 4-node coupled block c -> d -> e -> f -> c plus chord d -> f, f -> d
        sfs = [_sf(x) for x in ("a", "b", "c", "d", "e", "f")]
        edges = [
            _edge("a", "b", 1),
            _edge("b", "a", 3),
            _edge("c", "d", 3),
            _edge("d", "e", 3),
            _edge("e", "f", 3),
            _edge("f", "c", 1),
            _edge("f", "d", 1),
        ]
        ev = evaluate_dsm(sfs, edges, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev.summary.scc_count, 2)
        self.assertEqual(ev.summary.modules_in_cycles, 6)

        plan = compute_zero_cycle_plan(ev)
        self.assertIsNotNone(plan)
        assert plan is not None
        self.assertTrue(plan.reaches_zero_cycles)
        self.assertEqual(plan.initial_sccs, 2)
        self.assertEqual(plan.final_sccs, 0)
        self.assertEqual(plan.final_cyclic_modules, 0)
        self.assertLessEqual(len(plan.steps), 3)

        # Actually removing all roadmap edges MUST produce a strictly lower-triangular DAG!
        cut_pairs = {(st.edge_source, st.edge_target) for st in plan.steps}
        remaining = [e for e in edges if (e.source, e.target) not in cut_pairs]
        ev_after = evaluate_dsm(sfs, remaining, "file", GitAnalysis(False, 0, {}, ()))
        self.assertEqual(ev_after.summary.matrix_classification, "DECOUPLED")
        self.assertEqual(ev_after.summary.scc_count, 0)
        self.assertEqual(ev_after.summary.upper_triangle_edges, 0)


if __name__ == "__main__":
    unittest.main()
