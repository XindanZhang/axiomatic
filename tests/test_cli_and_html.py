"""End-to-end CLI, slimmed HTML dashboard, and self-dogfooding tests."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from axiomatic.cli import main
from axiomatic.pipeline import run_full_scan


class TestCliAndDogfood(unittest.TestCase):
    def test_dogfood_axiomatic_is_strictly_lower_triangular(self) -> None:
        """Axiomatic itself MUST pass MIT Axiom 1 with zero smells and 100/100 score."""
        repo_root = Path(__file__).resolve().parents[1]
        res = run_full_scan(repo_root, level="file", with_deslop="off", use_cache=False)
        self.assertEqual(res.summary.matrix_classification, "DECOUPLED")
        self.assertEqual(res.summary.upper_triangle_edges, 0)
        self.assertEqual(res.summary.scc_count, 0)
        self.assertEqual(res.summary.sdp_violations, 0)
        self.assertEqual(res.summary.smell_count, 0)
        self.assertEqual(res.summary.health_score, 100.0)
        # Verify axiomatic_math only depends on models and graph_math (never dsm)
        idx = {m: i for i, m in enumerate(res.ordered_modules)}
        am_row = res.visibility_matrix[idx["src/axiomatic/axiomatic_math"]]
        self.assertEqual(am_row[idx["src/axiomatic/dsm"]], 0)

    def test_cli_full_workflow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "sample_repo"
            root.mkdir()
            (root / "a.py").write_text("import b\ndef fa(): return b.fb()\n", encoding="utf-8")
            (root / "b.py").write_text("import a\ndef fb(): return a.fa()\n", encoding="utf-8")

            before_json = Path(tmp) / "before.json"
            after_json = Path(tmp) / "after.json"
            skel_json = Path(tmp) / "fr_dp.json"

            # 1. Coupled repo fails --fail-on-coupled and includes zero_cycle_plan in JSON
            rc = main(["scan", str(root), "--no-cache", "--with-deslop", "off", "--json-out", str(before_json), "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc, 1)
            self.assertTrue(before_json.is_file())
            before_data = json.loads(before_json.read_text(encoding="utf-8"))
            self.assertTrue(before_data["zero_cycle_plan"]["proven_optimal"])
            self.assertEqual(len(before_data["zero_cycle_plan"]["cuts"]), 1)
            self.assertEqual(len(before_data["zero_cycle_plan"]["steps"]), 1)

            # 2. Generate skeleton & verify against repo (exposes hidden coupling!)
            rc_skel = main(["skeleton", str(root), "--no-cache", "--with-deslop", "off", "-o", str(skel_json)])
            self.assertEqual(rc_skel, 0)
            rc_ver = main(["verify", str(skel_json), "--repo", str(root), "--no-cache", "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc_ver, 1)

            # 3. Generate slimmed interactive HTML dashboard (verify dense matrices omitted!)
            nested_html = Path(tmp) / "nested" / "dir" / "report.html"
            rc_rep = main(["report", str(root), "--no-cache", "--with-deslop", "off", "--matrix", str(skel_json), "-o", str(nested_html)])
            self.assertEqual(rc_rep, 0)
            html_text = nested_html.read_text(encoding="utf-8")
            self.assertIn("Axiomatic · 4-Axis Deterministic Architecture X-Ray", html_text)
            self.assertIn("Zero-Cycle Minimal Cut Roadmap", html_text)
            self.assertIn("MIT FR", html_text)
            script_body = html_text.split("<script>")[1].split("</script>")[0]
            self.assertNotIn("<!--", script_body)
            self.assertNotIn('"visibility_matrix"', script_body)

            # 3b. Allowlist --allow + --update-allow must preserve already-suppressed IDs
            allow_p = Path(tmp) / "baselines" / ".axiomatic.allow.json"
            rc_a1 = main(["scan", str(root), "--no-cache", "--with-deslop", "off", "--update-allow", str(allow_p), "--no-color"])
            self.assertEqual(rc_a1, 0)
            orig_ids = json.loads(allow_p.read_text(encoding="utf-8"))["allowed_action_ids"]
            self.assertTrue(len(orig_ids) >= 1)
            rc_a2 = main(["scan", str(root), "--no-cache", "--with-deslop", "off", "--allow", str(allow_p), "--update-allow", str(allow_p), "--no-color"])
            self.assertEqual(rc_a2, 0)
            after_ids = json.loads(allow_p.read_text(encoding="utf-8"))["allowed_action_ids"]
            self.assertEqual(after_ids, orig_ids)

            # 4. Break the cycle and verify improvement via `diff`
            (root / "b.py").write_text("def fb(): return 42\n", encoding="utf-8")
            rc_after = main(["scan", str(root), "--no-cache", "--with-deslop", "off", "--json-out", str(after_json), "--fail-on-coupled", "--no-color"])
            self.assertEqual(rc_after, 0)

            rc_diff = main(["diff", str(before_json), str(after_json), "--fail-on-regression", "--no-color"])
            self.assertEqual(rc_diff, 0)
            after_data = json.loads(after_json.read_text(encoding="utf-8"))
            self.assertEqual(after_data["summary"]["matrix_classification"], "DECOUPLED")

            # 5. --no-matrices omits dense NxN matrices from --json-out while default keeps them
            self.assertIn("matrix", after_data)
            self.assertIn("visibility_matrix", after_data)
            slim_json = Path(tmp) / "slim.json"
            rc_slim = main(["scan", str(root), "--no-cache", "--with-deslop", "off", "--json-out", str(slim_json), "--no-matrices", "--no-color"])
            self.assertEqual(rc_slim, 0)
            slim_data = json.loads(slim_json.read_text(encoding="utf-8"))
            self.assertNotIn("matrix", slim_data)
            self.assertNotIn("visibility_matrix", slim_data)
            self.assertEqual(slim_data["summary"], after_data["summary"])

            # 6. Non-existent repository path MUST fail with exit code 2
            rc_missing = main(["scan", str(Path(tmp) / "does_not_exist"), "--no-cache", "--with-deslop", "off", "--fail-on-coupled"])
            self.assertEqual(rc_missing, 2)


if __name__ == "__main__":
    unittest.main()
