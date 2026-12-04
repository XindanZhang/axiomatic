"""Command-line interface for Axiomatic."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import List, Optional, Sequence

from axiomatic import __version__
from axiomatic.allowlist import compute_scan_diff, save_allowlist
from axiomatic.axiomatic_math import load_fr_dp_spec, verify_axiomatic_design
from axiomatic.pipeline import generate_fr_dp_skeleton, run_full_scan
from axiomatic.render_html import render_html_dashboard
from axiomatic.render_terminal import (
    render_axiomatic_verdict_terminal,
    render_diff_terminal,
    render_scan_terminal,
)

AGENTS_MD_SNIPPET = """## Architecture Quality Gate (`axiomatic`)

- Run `axiomatic scan .` to check 5-axis architectural health (MIT Axiomatic Design DSM lower-triangularity, Propagation Cost, Robert Martin SDP, Ousterhout Module Depth, and Tornhill/Khononov Git Hotspots & Hidden Temporal Coupling).
- Every architectural issue MUST be fixed from **first principles** — never silence warnings with mechanical wrappers or cosmetic file moves:
  - **Upper-triangle feedback / SCC (`axiomatic-dsm`)**: Determine the intended dependency direction (lower-triangular DAG). Break cycles via Dependency Inversion (Protocol/Interface/Port), extract a shared leaf Design Rule, or lift orchestration into a higher Coordinator.
  - **Stability Inversion (`martin-sdp`)**: Stable widely-depended modules (`low I`) must never depend on volatile unstable modules (`high I`). Invert the arrow using an abstraction owned by the stable module.
  - **Hidden Temporal Coupling (`temporal-coupling`)**: Modules that co-change in Git with zero static imports share a hidden Design Secret (copy-paste, implicit protocol, shared schema). Consolidate that secret behind one authoritative module.
  - **God / Shallow Modules & Connascence (`module-depth`, `git-hotspot`, `connascence`)**: Split unrelated FRs into independent DPs, separate pure domain logic (Functional Core) from I/O (Imperative Shell), hide private helpers behind 2-5 deep facade operations, and downgrade strong Connascence (globals, >=6 positional params, wildcard imports).
- Before refactoring, capture a baseline (`axiomatic scan . --json-out before.json`); after refactoring, prove objective improvement with `axiomatic scan . --json-out after.json && axiomatic diff before.json after.json`.
- For major features or architecture reviews, map Functional Requirements (FRs) to real code modules (DPs) and verify ground-truth decoupling with `axiomatic verify fr_dp.json --repo .`.
"""


def _add_scan_args(p: argparse.ArgumentParser) -> None:
    p.add_argument("path", nargs="?", default=".", help="Path to target repository (default: .)")
    p.add_argument(
        "--level",
        default="auto",
        help="Module DP granularity: auto | file | dir | depth:N (default: auto)",
    )
    p.add_argument(
        "--lang",
        action="append",
        dest="languages",
        help="Filter language(s) (repeatable): py, ts, js, go, rust, java, kt, cs, c, cpp, swift, rb, php",
    )
    p.add_argument("--include-tests", action="store_true", help="Include test files in DSM graph")
    p.add_argument(
        "--exclude",
        action="append",
        default=[],
        help="Additional glob pattern(s) to exclude (repeatable)",
    )
    p.add_argument("--no-git", action="store_true", help="Skip Git history hotspot/temporal mining")
    p.add_argument("--no-cache", action="store_true", help="Bypass incremental file extraction cache")
    p.add_argument("--max-commits", type=int, default=500, help="Max Git commits to analyze (default: 500)")
    p.add_argument("--since-days", type=int, default=None, help="Restrict Git mining to last N days")
    p.add_argument(
        "--with-deslop",
        choices=("auto", "on", "off"),
        default="auto",
        help="Optional integration with `deslop-please` if installed (default: auto)",
    )
    p.add_argument("--allow", type=Path, default=None, help="Path to baseline allowlist JSON")
    p.add_argument("--update-allow", type=Path, default=None, help="Write current actions to allowlist JSON")
    p.add_argument("--no-color", action="store_true", help="Disable ANSI colors")


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="axiomatic",
        description="5-Axis Codebase Architecture Analyzer & MIT Axiomatic Design Optimizer",
    )
    parser.add_argument("--version", action="version", version=f"%(prog)s {__version__}")
    sub = parser.add_subparsers(dest="command", required=True)

    # 1. scan
    p_scan = sub.add_parser("scan", help="Run 5-Axis deterministic codebase scan (DSM + Git + Playbook)")
    _add_scan_args(p_scan)
    p_scan.add_argument("--no-matrix", action="store_true", help="Hide ASCII DSM matrix")
    p_scan.add_argument("--json-out", type=Path, default=None, help="Write full scan JSON to path")
    p_scan.add_argument("--html-out", type=Path, default=None, help="Write interactive HTML dashboard to path")
    p_scan.add_argument(
        "--fail-on-coupled",
        action="store_true",
        help="Exit non-zero (1) if DSM is COUPLED (upper-triangle edges > 0)",
    )
    p_scan.add_argument(
        "--min-health",
        type=float,
        default=None,
        help="CI quality gate: exit non-zero (1) if health score < threshold",
    )

    # 2. report
    p_rep = sub.add_parser("report", help="Generate standalone interactive HTML 5-Axis Dashboard")
    _add_scan_args(p_rep)
    p_rep.add_argument("-o", "--output", type=Path, default=Path("axiomatic-report.html"), help="HTML output path")
    p_rep.add_argument("--matrix", type=Path, default=None, help="Optional FR x DP JSON to embed in dashboard")

    # 3. verify
    p_ver = sub.add_parser(
        "verify",
        help="Verify an MIT Axiomatic Design FR x DP matrix (with optional ground-truth code penetration!)",
    )
    p_ver.add_argument("matrix_file", type=Path, help="Path to FR x DP JSON specification")
    p_ver.add_argument("--repo", type=Path, default=None, help="Optional repo path for [A_eff] = bool(A * (I+D)*) check")
    p_ver.add_argument("--level", default="auto", help="Module granularity when --repo is given")
    p_ver.add_argument(
        "--lang",
        action="append",
        dest="languages",
        help="Filter language(s) when --repo is given (match scan/skeleton flags)",
    )
    p_ver.add_argument("--include-tests", action="store_true", help="Include test files when --repo is given")
    p_ver.add_argument("--no-cache", action="store_true", help="Bypass incremental file extraction cache")
    p_ver.add_argument(
        "--exclude",
        action="append",
        default=[],
        help="Additional glob pattern(s) to exclude when --repo is given",
    )
    p_ver.add_argument("--json-out", type=Path, default=None, help="Write verdict JSON to path")
    p_ver.add_argument("--fail-on-coupled", action="store_true", help="Exit 1 if matrix is not lower-triangular")
    p_ver.add_argument("--no-color", action="store_true", help="Disable ANSI colors")

    # 4. skeleton
    p_skel = sub.add_parser(
        "skeleton",
        help="Generate a pre-populated FR x DP JSON template grounded in real discovered code DPs",
    )
    _add_scan_args(p_skel)
    p_skel.add_argument("-o", "--output", type=Path, default=None, help="Write JSON template to path (default: stdout)")

    # 5. diff
    p_diff = sub.add_parser("diff", help="Compare before/after scan JSONs to verify refactoring improvement")
    p_diff.add_argument("before", type=Path, help="Before scan JSON")
    p_diff.add_argument("after", type=Path, help="After scan JSON")
    p_diff.add_argument("--fail-on-regression", action="store_true", help="Exit 1 if architecture regressed")
    p_diff.add_argument("--no-color", action="store_true", help="Disable ANSI colors")

    # 6. init-agents
    p_ag = sub.add_parser("init-agents", help="Print (or append) recommended AGENTS.md architecture instructions")
    p_ag.add_argument("--append", type=Path, default=None, help="Append snippet to given AGENTS.md file")

    return parser


def _write_text_safe(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")


def _cmd_init_agents(args: argparse.Namespace) -> int:
    if args.append is not None:
        existing = args.append.read_text(encoding="utf-8") if args.append.is_file() else ""
        sep = "\n\n" if existing and not existing.endswith("\n\n") else ""
        _write_text_safe(args.append, existing + sep + AGENTS_MD_SNIPPET)
        print(f"Appended axiomatic guidelines to {args.append}")
    else:
        print(AGENTS_MD_SNIPPET)
    return 0


def _cmd_diff(args: argparse.Namespace, use_color: bool) -> int:
    try:
        before_data = json.loads(args.before.read_text(encoding="utf-8"))
        after_data = json.loads(args.after.read_text(encoding="utf-8"))
        diff = compute_scan_diff(before_data, after_data)
    except (FileNotFoundError, json.JSONDecodeError, KeyError, ValueError) as exc:
        sys.stderr.write(f"axiomatic error: {exc}\n")
        return 2
    print(render_diff_terminal(diff, color=use_color))
    return 1 if (args.fail_on_regression and diff.verdict == "REGRESSED") else 0


def _cmd_verify(args: argparse.Namespace, use_color: bool) -> int:
    try:
        spec = load_fr_dp_spec(args.matrix_file)
        scan_res = (
            run_full_scan(
                args.repo,
                level=args.level,
                languages=args.languages,
                include_tests=args.include_tests,
                exclude_patterns=args.exclude,
                use_git=False,
                with_deslop="off",
                use_cache=not args.no_cache,
            )
            if args.repo is not None
            else None
        )
    except (FileNotFoundError, json.JSONDecodeError, KeyError, ValueError, RuntimeError) as exc:
        sys.stderr.write(f"axiomatic error: {exc}\n")
        return 2
    verdict = verify_axiomatic_design(spec, scan=scan_res)
    print(render_axiomatic_verdict_terminal(verdict, color=use_color))
    if args.json_out is not None:
        _write_text_safe(
            args.json_out,
            json.dumps(verdict.to_dict(), indent=2, ensure_ascii=False) + "\n",
        )
    target = verdict.effective if verdict.effective is not None else verdict.conceptual
    return 1 if (args.fail_on_coupled and not target.is_lower_triangular) else 0


def _cmd_scan_family(args: argparse.Namespace, use_color: bool) -> int:
    try:
        result = run_full_scan(
            Path(args.path),
            level=args.level,
            languages=args.languages,
            include_tests=args.include_tests,
            exclude_patterns=args.exclude,
            use_git=not args.no_git,
            max_commits=args.max_commits,
            since_days=args.since_days,
            with_deslop=args.with_deslop,
            allowlist_path=args.allow,
            use_cache=not args.no_cache,
        )
    except (FileNotFoundError, RuntimeError) as exc:
        sys.stderr.write(f"axiomatic error: {exc}\n")
        return 2

    if args.update_allow is not None:
        save_allowlist(
            args.update_allow,
            result.actions,
            preserve_ids=result.suppressed_action_ids,
        )
        total_allowed = len(set(result.suppressed_action_ids) | {a.id for a in result.actions})
        print(f"Updated allowlist at {args.update_allow} ({total_allowed} action IDs)")

    if args.command == "skeleton":
        skel = generate_fr_dp_skeleton(result)
        text = json.dumps(skel, indent=2, ensure_ascii=False) + "\n"
        if args.output is not None:
            _write_text_safe(args.output, text)
            print(f"Wrote FR x DP skeleton ({len(skel['dps'])} DPs) to {args.output}")
        else:
            print(text)
        return 0

    if args.command == "report":
        verdict = None
        if args.matrix is not None:
            try:
                spec = load_fr_dp_spec(args.matrix)
            except (FileNotFoundError, json.JSONDecodeError, KeyError, ValueError) as exc:
                sys.stderr.write(f"axiomatic error: {exc}\n")
                return 2
            verdict = verify_axiomatic_design(spec, scan=result)
        html_doc = render_html_dashboard(result, verdict=verdict)
        _write_text_safe(args.output, html_doc)
        print(
            f"Generated 5-Axis Axiomatic HTML dashboard -> {args.output.resolve()} "
            f"[{result.summary.grade} · {result.summary.health_score}/100 · {result.summary.matrix_classification}]"
        )
        return 0

    print(render_scan_terminal(result, color=use_color, show_matrix=not args.no_matrix))
    if args.json_out is not None:
        _write_text_safe(
            args.json_out,
            json.dumps(result.to_dict(), indent=2, ensure_ascii=False) + "\n",
        )
    if args.html_out is not None:
        _write_text_safe(args.html_out, render_html_dashboard(result))

    failed = (args.fail_on_coupled and result.summary.matrix_classification == "COUPLED") or (
        args.min_health is not None and result.summary.health_score < args.min_health
    )
    return 1 if failed else 0


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)
    use_color = sys.stdout.isatty() and not getattr(args, "no_color", False)

    if args.command == "init-agents":
        return _cmd_init_agents(args)
    if args.command == "diff":
        return _cmd_diff(args, use_color)
    if args.command == "verify":
        return _cmd_verify(args, use_color)
    return _cmd_scan_family(args, use_color)


if __name__ == "__main__":
    raise SystemExit(main())
