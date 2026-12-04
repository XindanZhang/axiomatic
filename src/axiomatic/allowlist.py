"""Baseline debt allowlist (.axiomatic.allow.json) and before/after scan diffing."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, List, Set, Tuple

from axiomatic.models import RefactoringAction, ScanResult


def load_allowlist(path: Path) -> Set[str]:
    """Load suppressed action IDs from a JSON allowlist file."""
    if not path.is_file():
        return set()
    data = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(data, list):
        return {str(x) for x in data}
    if isinstance(data, dict):
        return {str(x) for x in data.get("allowed_action_ids", [])}
    return set()


def save_allowlist(
    path: Path,
    actions: Tuple[RefactoringAction, ...],
    preserve_ids: Tuple[str, ...] = (),
) -> None:
    """Persist current action IDs (plus any already-suppressed baseline IDs) to allowlist JSON."""
    all_ids = sorted(set(preserve_ids) | {a.id for a in actions})
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "schema": "axiomatic-allowlist/v1",
        "allowed_action_ids": all_ids,
        "entries": [
            {"id": a.id, "axis": a.axis, "severity": a.severity, "title": a.title}
            for a in actions
        ],
    }
    path.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def filter_actions_with_allowlist(
    actions: Tuple[RefactoringAction, ...],
    allowed_ids: Set[str],
) -> Tuple[Tuple[RefactoringAction, ...], Tuple[str, ...]]:
    """Return (remaining_actions_renumbered, suppressed_ids)."""
    kept: List[RefactoringAction] = []
    suppressed: List[str] = []
    for a in actions:
        if a.id in allowed_ids:
            suppressed.append(a.id)
        else:
            kept.append(a)
    renumbered = tuple(
        RefactoringAction(
            priority=i,
            id=a.id,
            axis=a.axis,
            severity=a.severity,
            title=a.title,
            targets=a.targets,
            why=a.why,
            how=a.how,
            evidence=a.evidence,
            impact_score=a.impact_score,
            what_if=a.what_if,
        )
        for i, a in enumerate(kept, 1)
    )
    return renumbered, tuple(suppressed)


@dataclass(frozen=True)
class ScanDiff:
    """Objective before-vs-after architectural delta to verify real optimization."""

    health_before: float
    health_after: float
    grade_before: str
    grade_after: str
    classification_before: str
    classification_after: str
    propagation_cost_before: float
    propagation_cost_after: float
    upper_edges_before: int
    upper_edges_after: int
    sccs_before: int
    sccs_after: int
    sdp_before: int
    sdp_after: int
    hidden_temporal_before: int
    hidden_temporal_after: int
    shallow_before: int
    shallow_after: int
    resolved_actions: Tuple[str, ...]
    new_actions: Tuple[str, ...]
    verdict: str  # 'IMPROVED' | 'REGRESSED' | 'UNCHANGED'


def compute_scan_diff(before_json: Dict[str, Any], after_json: Dict[str, Any]) -> ScanDiff:
    """Compare two serialized ScanResult JSON payloads."""
    sb = before_json["summary"]
    sa = after_json["summary"]

    ids_b = {a["id"] for a in before_json.get("actions", [])}
    ids_a = {a["id"] for a in after_json.get("actions", [])}
    resolved = tuple(sorted(ids_b - ids_a))
    added = tuple(sorted(ids_a - ids_b))

    hb = float(sb["health_score"])
    ha = float(sa["health_score"])
    pcb = float(sb["propagation_cost"])
    pca = float(sa["propagation_cost"])
    ub = int(sb["upper_triangle_edges"])
    ua = int(sa["upper_triangle_edges"])
    cycb = int(sb.get("modules_in_cycles", 0))
    cyca = int(sa.get("modules_in_cycles", 0))

    # Check regressions FIRST so improving one secondary metric never masks a cycle/health regression
    if ua > ub or cyca > cycb or ha < hb - 0.5 or pca > pcb + 0.01:
        verdict = "REGRESSED"
    elif ha > hb + 0.1 or ua < ub or cyca < cycb or pca < pcb - 0.005:
        verdict = "IMPROVED"
    else:
        verdict = "UNCHANGED"

    return ScanDiff(
        health_before=hb,
        health_after=ha,
        grade_before=str(sb["grade"]),
        grade_after=str(sa["grade"]),
        classification_before=str(sb["matrix_classification"]),
        classification_after=str(sa["matrix_classification"]),
        propagation_cost_before=pcb,
        propagation_cost_after=pca,
        upper_edges_before=ub,
        upper_edges_after=ua,
        sccs_before=int(sb["scc_count"]),
        sccs_after=int(sa["scc_count"]),
        sdp_before=int(sb["sdp_violations"]),
        sdp_after=int(sa["sdp_violations"]),
        hidden_temporal_before=int(sb["hidden_temporal_couplings"]),
        hidden_temporal_after=int(sa["hidden_temporal_couplings"]),
        shallow_before=int(sb["shallow_modules"]),
        shallow_after=int(sa["shallow_modules"]),
        resolved_actions=resolved,
        new_actions=added,
        verdict=verdict,
    )
