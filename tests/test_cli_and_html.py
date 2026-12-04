"""End-to-end CLI, HTML dashboard, and self-dogfooding tests."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from axiomatic.cli import main
from axiomatic.pipeline import run_full_scan


class TestCliAndDogfood(unittest.TestCase):
    def test_dogfood_axiomatic_is_strictly_lower_triangular(self) -> None:
        """Axiomatic itself MUST pass MIT Axiom 1 with zero smells and clean L0 graph_math layering."""
        repo_root = Path(__file__).resolve().parents[1]
        res = run_full_scan(repo_root, level="file", use_git=False, with_deslop="off", use_cache=False)
        self.assertEqual(res.summary.matrix_classification, "DECOUPLED")
        self.assertEqual(res.summary.upper_triangle_edges, 0)
        self.assertEqual(res.summary.scc_count, 0)
        self.assertEqual(res.summary.sdp_violations, 0)
        self.assertEqual(res.summary.smell_count, 0)
        self.assertGreaterEqual(res.summary.health_score, 99.0)
        # Verify axiomatic_math does NOT depend (even transitively) on dsm or git_history
        idx = {m: i for i, m in enumerate(res.ordered_modules)}
        am_row = res.visibility_matrix[idx["src/axiomatic/axiomatic_math"]]
        self.assertEqual(am_row[idx["src/axiomatic/dsm"]], 0)
        self.assertEqual(am_row[idx["src/axiomatic/git_history"]], 0)

    def test_cli_full_workflow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "sample_repo"
            root.mkdir()
            (root / "a.py").write_text("import b\ndef fa(): return b.fb()\n", encoding="utf-8")
            (root / "b.py").write_text("import a\ndef fb(): return a.fa()\n", encoding="utf-8")

            before_json = Path(tmp) / "before.json"
            after_json = Path(tmp) / "after.json"
            html_out = Path(tmp) / "report.html"
            skel_json = Path(tmp) / "fr_dp.json"

            # 1. Coupled repo fails --fail-on-coupled and includes zero_cycle_plan in JSON
            rc = main(["scan", str(root), "--no-git", "--no-cache", "--with-deslop", "off", "--json-out", str(before_json), "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc, 1)
            self.assertTrue(before_json.is_file())
            before_data = json.loads(before_json.read_text(encoding="utf-8"))
            self.assertTrue(before_data["zero_cycle_plan"]["reaches_zero_cycles"])
            self.assertEqual(len(before_data["zero_cycle_plan"]["steps"]), 1)

            # 2. Generate skeleton & verify against repo (exposes hidden coupling!)
            rc_skel = main(["skeleton", str(root), "--no-git", "--with-deslop", "off", "-o", str(skel_json)])
            self.assertEqual(rc_skel, 0)
            rc_ver = main(["verify", str(skel_json), "--repo", str(root), "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc_ver, 1)

            # 3. Generate interactive HTML dashboard with embedded FR x DP (including nested dir creation & XSS test)
            nested_html = Path(tmp) / "nested" / "dir" / "report.html"
            rc_rep = main(["report", str(root), "--no-git", "--with-deslop", "off", "--matrix", str(skel_json), "-o", str(nested_html)])
            self.assertEqual(rc_rep, 0)
            html_text = nested_html.read_text(encoding="utf-8")
            self.assertIn("Axiomatic · 5-Axis Codebase Architecture X-Ray", html_text)
            self.assertIn("Zero-Cycle Minimal Cut Roadmap", html_text)
            self.assertIn("MIT FR", html_text)
            self.assertNotIn("<!--", html_text.split("<script>")[1].split("</script>")[0])

            # 3b. Allowlist --allow + --update-allow must preserve already-suppressed IDs
            allow_p = Path(tmp) / "baselines" / ".axiomatic.allow.json"
            rc_a1 = main(["scan", str(root), "--no-git", "--with-deslop", "off", "--update-allow", str(allow_p), "--no-color"])
            self.assertEqual(rc_a1, 0)
            orig_ids = json.loads(allow_p.read_text(encoding="utf-8"))["allowed_action_ids"]
            self.assertTrue(len(orig_ids) >= 1)
            rc_a2 = main(["scan", str(root), "--no-git", "--with-deslop", "off", "--allow", str(allow_p), "--update-allow", str(allow_p), "--no-color"])
            self.assertEqual(rc_a2, 0)
            after_ids = json.loads(allow_p.read_text(encoding="utf-8"))["allowed_action_ids"]
            self.assertEqual(after_ids, orig_ids)

            # 4. Break the cycle and verify improvement via `diff`
            (root / "b.py").write_text("def fb(): return 42\n", encoding="utf-8")
            rc_after = main(["scan", str(root), "--no-git", "--with-deslop", "off", "--json-out", str(after_json), "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc_after, 0)

            rc_diff = main(["diff", str(before_json), str(after_json), "--fail-on-regression", "--no-color"])
            self.assertEqual(rc_diff, 0)
            after_data = json.loads(after_json.read_text(encoding="utf-8"))
            self.assertEqual(after_data["summary"]["matrix_classification"], "DECOUPLED")

            # 5. Non-existent repository path MUST fail with exit code 2 (no silent A+ CI bypass!)
            rc_missing = main(["scan", str(Path(tmp) / "does_not_exist"), "--no-git", "--with-deslop", "off", "--fail-on-coupled"])
            self.assertEqual(rc_missing, 2)


if __name__ == "__main__":
    unittest.main()
