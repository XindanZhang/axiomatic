"""High-level orchestration pipeline combining all 5 axes cleanly."""

from __future__ import annotations

from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

from axiomatic.allowlist import filter_actions_with_allowlist, load_allowlist
from axiomatic.deslop_bridge import run_deslop_bridge
from axiomatic.dsm import evaluate_dsm
from axiomatic.extractors import scan_repository
from axiomatic.git_history import analyze_git_history
from axiomatic.models import CodeSmell, ExternalFinding, GitAnalysis, ScanResult
from axiomatic.optimizer import build_optimization_playbook, compute_zero_cycle_plan, simulate_what_if_cuts


def run_full_scan(
    repo_root: Path,
    *,
    level: str = "auto",
    languages: Optional[Sequence[str]] = None,
    include_tests: bool = False,
    exclude_patterns: Sequence[str] = (),
    use_git: bool = True,
    max_commits: int = 500,
    since_days: Optional[int] = None,
    with_deslop: str = "auto",  # 'auto' | 'on' | 'off'
    allowlist_path: Optional[Path] = None,
    use_cache: bool = True,
) -> ScanResult:
    """Execute the complete deterministic 5-Axis architectural scan."""
    root = repo_root.resolve()
    if not root.is_dir():
        raise FileNotFoundError(f"Repository path does not exist or is not a directory: {root}")
    granularity, source_files, raw_edges = scan_repository(
        root,
        level=level,
        languages=languages,
        include_tests=include_tests,
        exclude_patterns=exclude_patterns,
        use_cache=use_cache,
    )

    file_to_module = {sf.rel_path: sf.module_id for sf in source_files}
    static_pairs = {(e.source, e.target) for e in raw_edges}

    if use_git and source_files:
        git_analysis = analyze_git_history(
            root,
            file_to_module=file_to_module,
            static_edge_pairs=static_pairs,
            max_commits=max_commits,
            since_days=since_days,
        )
    else:
        git_analysis = GitAnalysis(False, 0, {}, ())

    eval_res = evaluate_dsm(
        source_files=source_files,
        raw_edges=raw_edges,
        granularity=granularity,
        git_analysis=git_analysis,
    )

    all_smells: List[CodeSmell] = []
    for sf in source_files:
        all_smells.extend(sf.smells)

    ext_findings: List[ExternalFinding] = []
    if with_deslop in ("auto", "on"):
        lang_hint = languages[0] if languages and len(languages) == 1 else None
        ran_deslop, ext_findings = run_deslop_bridge(root, lang=lang_hint)
        if with_deslop == "on" and not ran_deslop:
            raise RuntimeError(
                "`--with-deslop on` was requested, but `deslop-please` is not installed or failed to execute."
            )

    what_if_cuts = simulate_what_if_cuts(eval_res)
    zero_cycle_plan = compute_zero_cycle_plan(eval_res)
    actions = build_optimization_playbook(
        eval_res=eval_res,
        temporal_couplings=git_analysis.temporal_couplings,
        smells=all_smells,
        what_if_cuts=what_if_cuts,
        external_findings=ext_findings,
    )

    suppressed: tuple[str, ...] = ()
    if allowlist_path is not None:
        if not allowlist_path.is_file():
            raise FileNotFoundError(f"Allowlist file not found: {allowlist_path}")
        allowed_ids = load_allowlist(allowlist_path)
        actions, suppressed = filter_actions_with_allowlist(actions, allowed_ids)

    return ScanResult(
        repo_root=str(root),
        timestamp=datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        summary=eval_res.summary,
        ordered_modules=eval_res.ordered_modules,
        matrix=eval_res.matrix,
        visibility_matrix=eval_res.visibility_matrix,
        modules=eval_res.modules,
        edges=eval_res.edges,
        coupled_blocks=eval_res.coupled_blocks,
        temporal_couplings=git_analysis.temporal_couplings,
        smells=tuple(all_smells),
        what_if_cuts=what_if_cuts,
        actions=actions,
        zero_cycle_plan=zero_cycle_plan,
        external_findings=tuple(ext_findings),
        suppressed_action_ids=suppressed,
    )


def generate_fr_dp_skeleton(result: ScanResult) -> Dict[str, Any]:
    """Generate a pre-populated FR x DP JSON template grounded in real discovered DPs."""
    dps = []
    frs = []
    cells = []
    for idx, mod_id in enumerate(result.ordered_modules, 1):
        mm = result.modules[mod_id]
        dp_id = f"DP{idx}"
        fr_id = f"FR{idx}"
        dps.append(
            {
                "id": dp_id,
                "name": mod_id,
                "description": f"Role={mm.role}, Layer={mm.layer}, {mm.loc} LOC, Ca={mm.fan_in}, Ce={mm.fan_out}",
                "code_modules": [mod_id],
            }
        )
        frs.append(
            {
                "id": fr_id,
                "name": f"<Describe Functional Requirement served by {mod_id}>",
                "description": "",
            }
        )
        cells.append({"fr": fr_id, "dp": dp_id, "evidence": mm.files[0] if mm.files else mod_id})

    return {
        "project": Path(result.repo_root).name,
        "notes": (
            "Fill in true business Functional Requirements (FRs) and every DP that affects each FR. "
            "Then run: axiomatic verify <this_file.json> --repo <repo_path> to test both conceptual [A] "
            "and code-verified effective [A_eff] = bool(A * (I + D)*)."
        ),
        "frs": frs,
        "dps": dps,
        "cells": cells,
    }
