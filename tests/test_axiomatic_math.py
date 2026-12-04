"""Tests for MIT Axiomatic Design (Nam Pyo Suh) exact FR x DP triangularization and code penetration."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from axiomatic.axiomatic_math import (
    analyze_fr_dp_matrix,
    load_fr_dp_spec,
    verify_axiomatic_design,
)
from axiomatic.models import DpItem, FrDpCell, FrDpMatrixSpec, FrItem
from axiomatic.pipeline import run_full_scan


class TestFrDpMath(unittest.TestCase):
    def test_uncoupled_diagonal_shuffled(self) -> None:
        # Shuffled permutation matrix is still UNCOUPLED (diagonal) after row/col permutation!
        frs = ["FR1", "FR2", "FR3"]
        dps = ["DP1", "DP2", "DP3"]
        edges = {("FR1", "DP3"): 1.0, ("FR2", "DP1"): 1.0, ("FR3", "DP2"): 1.0}
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "UNCOUPLED")
        self.assertTrue(res.is_diagonal)
        self.assertTrue(res.is_lower_triangular)
        self.assertEqual(res.upper_triangle_entries, ())
        self.assertEqual(res.reangularity, 1.0)
        self.assertEqual(res.semangularity, 1.0)

    def test_decoupled_lower_triangular_even_when_shuffled(self) -> None:
        # Lower-triangular in order (FR2, DP3) -> (FR3, DP1) -> (FR1, DP2), presented completely scrambled!
        frs = ["FR1", "FR2", "FR3"]
        dps = ["DP1", "DP2", "DP3"]
        edges = {
            ("FR2", "DP3"): 1.0,
            ("FR3", "DP3"): 1.0,
            ("FR3", "DP1"): 1.0,
            ("FR1", "DP3"): 1.0,
            ("FR1", "DP1"): 1.0,
            ("FR1", "DP2"): 1.0,
        }
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "DECOUPLED")
        self.assertTrue(res.is_lower_triangular)
        self.assertFalse(res.is_diagonal)
        self.assertEqual(res.upper_triangle_entries, ())
        self.assertEqual(res.ordered_fr_ids, ("FR2", "FR3", "FR1"))
        self.assertEqual(res.ordered_dp_ids, ("DP3", "DP1", "DP2"))
        self.assertIsNotNone(res.reangularity)
        self.assertLess(res.reangularity, 1.0)  # type: ignore[arg-type]

    def test_coupled_pirate_ship_detected(self) -> None:
        # Classic 2x2 pirate ship: aiming & sailing both depend on rudder & cannon
        frs = ["FR_aim", "FR_sail", "FR_log"]
        dps = ["DP_rudder", "DP_hull", "DP_logger"]
        edges = {
            ("FR_aim", "DP_rudder"): 1.0,
            ("FR_aim", "DP_hull"): 1.0,
            ("FR_sail", "DP_rudder"): 1.0,
            ("FR_sail", "DP_hull"): 1.0,
            ("FR_log", "DP_logger"): 1.0,
        }
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "COUPLED")
        self.assertFalse(res.is_lower_triangular)
        self.assertEqual(len(res.coupled_subblocks), 1)
        b_frs, b_dps = res.coupled_subblocks[0]
        self.assertEqual(set(b_frs), {"FR_aim", "FR_sail"})
        self.assertEqual(set(b_dps), {"DP_rudder", "DP_hull"})
        self.assertGreaterEqual(len(res.upper_triangle_entries), 1)

    def test_under_determined_hall_deficiency(self) -> None:
        # 3 FRs, 3 DPs, but FR1 and FR2 ONLY touch DP1 => Hall violation!
        frs = ["FR1", "FR2", "FR3"]
        dps = ["DP1", "DP2", "DP3"]
        edges = {
            ("FR1", "DP1"): 1.0,
            ("FR2", "DP1"): 1.0,
            ("FR3", "DP2"): 1.0,
        }
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "UNDER_DETERMINED")
        self.assertFalse(res.is_lower_triangular)
        self.assertEqual(set(res.hall_deficiency), {"FR1", "FR2"})
        self.assertEqual(res.unused_dps, ("DP3",))

    def test_code_penetration_exposes_hidden_coupling(self) -> None:
        """Conceptual [A] looks DIAGONAL, but real code imports turn [A_eff] into COUPLED!"""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "auth.py").write_text("import billing\ndef check(): return billing.tier()\n", encoding="utf-8")
            (root / "billing.py").write_text("import auth\ndef tier(): return auth.check()\n", encoding="utf-8")
            scan = run_full_scan(root, level="file", with_deslop="off", use_cache=False)

            # Optimistic LLM claims diagonal FR x DP!
            spec = FrDpMatrixSpec(
                project="sneaky-pirate",
                frs=(FrItem("FR1", "Authenticate"), FrItem("FR2", "Charge")),
                dps=(
                    DpItem("DP1", "Auth Module", code_modules=("auth",)),
                    DpItem("DP2", "Billing Module", code_modules=("billing",)),
                ),
                cells=(FrDpCell("FR1", "DP1"), FrDpCell("FR2", "DP2")),
            )
            verdict = verify_axiomatic_design(spec, scan=scan)
            self.assertEqual(verdict.conceptual.classification, "UNCOUPLED")
            self.assertIsNotNone(verdict.effective)
            self.assertEqual(verdict.effective.classification, "COUPLED")  # type: ignore[union-attr]
            self.assertEqual(len(verdict.hidden_couplings), 2)
            self.assertTrue(any("REALITY GAP" in r for r in verdict.recommendations))

    def test_shared_code_module_between_distinct_dps_exposed(self) -> None:
        """Two distinct DPs pointing to the SAME code module must be exposed via (I+D)*_{mm} = 1."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "god.py").write_text("def auth(): pass\ndef bill(): pass\n", encoding="utf-8")
            scan = run_full_scan(root, level="file", with_deslop="off", use_cache=False)
            spec = FrDpMatrixSpec(
                project="shared-god",
                frs=(FrItem("FR1", "Auth"), FrItem("FR2", "Bill")),
                dps=(
                    DpItem("DP1", "Auth Logic", code_modules=("god",)),
                    DpItem("DP2", "Bill Logic", code_modules=("god",)),
                ),
                cells=(FrDpCell("FR1", "DP1"), FrDpCell("FR2", "DP2")),
            )
            verdict = verify_axiomatic_design(spec, scan=scan)
            self.assertEqual(verdict.conceptual.classification, "UNCOUPLED")
            self.assertIsNotNone(verdict.effective)
            self.assertEqual(verdict.effective.classification, "COUPLED")  # type: ignore[union-attr]
            self.assertEqual(len(verdict.hidden_couplings), 2)
            self.assertEqual(verdict.hidden_couplings[0].code_path, ("shared:god",))

    def test_redundant_matrix_avoids_false_cycle(self) -> None:
        # [[1,1,1],[1,1,0]]: picking unique DP3 for FR1 avoids false 2x2 cycle on {DP1, DP2}
        frs = ["FR1", "FR2"]
        dps = ["DP1", "DP2", "DP3"]
        edges = {
            ("FR1", "DP1"): 1.0,
            ("FR1", "DP2"): 1.0,
            ("FR1", "DP3"): 1.0,
            ("FR2", "DP1"): 1.0,
            ("FR2", "DP2"): 1.0,
        }
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "REDUNDANT")
        self.assertEqual(res.coupled_subblocks, ())

    def test_redundant_matrix_relabel_invariant_exact(self) -> None:
        # 3x4 rectangular counterexample: dropping DP1 yields strictly lower-triangular 3x3!
        frs = ["FR0", "FR1", "FR2"]
        dps = ["DP0", "DP1", "DP2", "DP3"]
        edges = {
            ("FR0", "DP0"): 1.0,
            ("FR0", "DP1"): 1.0,
            ("FR1", "DP0"): 1.0,
            ("FR1", "DP1"): 1.0,
            ("FR1", "DP3"): 1.0,
            ("FR2", "DP0"): 1.0,
            ("FR2", "DP2"): 1.0,
            ("FR2", "DP3"): 1.0,
        }
        res = analyze_fr_dp_matrix(frs, dps, edges)
        self.assertEqual(res.classification, "REDUNDANT")
        self.assertEqual(res.coupled_subblocks, ())

        # Reversing DP labels must produce the exact same classification!
        remap = {"DP0": "DP3", "DP1": "DP2", "DP2": "DP1", "DP3": "DP0"}
        rev_edges = {(f, remap[d]): w for (f, d), w in edges.items()}
        res_rev = analyze_fr_dp_matrix(frs, dps, rev_edges)
        self.assertEqual(res_rev.classification, "REDUNDANT")
        self.assertEqual(res_rev.coupled_subblocks, ())

    def test_load_dense_and_sparse_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "dense.json"
            p.write_text(
                json.dumps(
                    {
                        "project": "demo",
                        "frs": ["FR1", "FR2"],
                        "dps": ["DP1", "DP2"],
                        "matrix": [[1, 0], [1, 1]],
                    }
                ),
                encoding="utf-8",
            )
            spec = load_fr_dp_spec(p)
            verdict = verify_axiomatic_design(spec)
            self.assertEqual(verdict.conceptual.classification, "DECOUPLED")


if __name__ == "__main__":
    unittest.main()
