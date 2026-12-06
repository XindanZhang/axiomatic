"""Axis 1: MIT Axiomatic Design (Nam Pyo Suh) Exact FR x DP Matrix Verifier & Code Penetration Engine."""

from __future__ import annotations

import json
import math
from collections import defaultdict, deque
from pathlib import Path
from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.graph_math import (
    order_scc_min_feedback,
    tarjan_scc,
    topological_scc_condensation,
)
from axiomatic.models import (
    AxiomaticVerdict,
    DpItem,
    FrDpCell,
    FrDpMatrixSpec,
    FrItem,
    HiddenCouplingFinding,
    MatrixAnalysis,
    ScanResult,
)


def load_fr_dp_spec(path: Path) -> FrDpMatrixSpec:
    """Load an FR x DP matrix specification JSON file (sparse `cells` or dense `matrix`)."""
    data = json.loads(path.read_text(encoding="utf-8"))
    frs = tuple(
        FrItem(id=item, name=item)
        if isinstance(item, str)
        else FrItem(
            id=str(item["id"]),
            name=str(item.get("name", item["id"])),
            description=str(item.get("description", "")),
            parent=item.get("parent"),
        )
        for item in data.get("frs", [])
    )
    dps = tuple(
        DpItem(id=item, name=item)
        if isinstance(item, str)
        else DpItem(
            id=str(item["id"]),
            name=str(item.get("name", item["id"])),
            description=str(item.get("description", "")),
            code_modules=tuple(str(m) for m in item.get("code_modules", item.get("modules", []))),
        )
        for item in data.get("dps", [])
    )

    cells: List[FrDpCell] = []
    if isinstance(data.get("cells"), list):
        for c in data["cells"]:
            val = float(c.get("weight", 1.0))
            if val != 0.0:
                cells.append(
                    FrDpCell(fr_id=str(c["fr"]), dp_id=str(c["dp"]), weight=val, evidence=str(c.get("evidence", "")))
                )
    elif isinstance(data.get("matrix"), list):
        for i, row in enumerate(data["matrix"][: len(frs)]):
            for j, val in enumerate(row[: len(dps)]):
                if val in (1, True, "X", "x") or (isinstance(val, (int, float)) and val != 0):
                    w = 1.0 if isinstance(val, (bool, str)) else float(val)
                    cells.append(FrDpCell(fr_id=frs[i].id, dp_id=dps[j].id, weight=w))

    return FrDpMatrixSpec(
        project=str(data.get("project", path.stem)),
        frs=frs,
        dps=dps,
        cells=tuple(cells),
        notes=str(data.get("notes", "")),
    )


def _max_bipartite_matching(
    fr_ids: Sequence[str],
    dp_ids: Sequence[str],
    adj: Dict[str, List[str]],
) -> Tuple[Dict[str, str], Dict[str, str]]:
    """Kuhn augmenting-path maximum bipartite matching: returns (match_fr_to_dp, match_dp_to_fr)."""
    match_dp: Dict[str, str] = {}

    def dfs(fr: str, visited: Set[str]) -> bool:
        for dp in adj.get(fr, ()):
            if dp in visited:
                continue
            visited.add(dp)
            if dp not in match_dp or dfs(match_dp[dp], visited):
                match_dp[dp] = fr
                return True
        return False

    for fr in fr_ids:
        dfs(fr, set())
    return {fr: dp for dp, fr in match_dp.items()}, match_dp


def _find_hall_deficiency(
    fr_ids: Sequence[str],
    adj: Dict[str, List[str]],
    match_fr: Dict[str, str],
    match_dp: Dict[str, str],
) -> Tuple[str, ...]:
    """Find an FR subset S where |N(S)| < |S| (violating Hall's Marriage Theorem)."""
    unmatched = [fr for fr in fr_ids if fr not in match_fr]
    if not unmatched:
        return ()
    seen_fr: Set[str] = set(unmatched)
    seen_dp: Set[str] = set()
    q: deque[str] = deque(unmatched)
    while q:
        fr = q.popleft()
        for dp in adj.get(fr, ()):
            if dp in seen_dp:
                continue
            seen_dp.add(dp)
            if dp in match_dp and match_dp[dp] not in seen_fr:
                seen_fr.add(match_dp[dp])
                q.append(match_dp[dp])
    return tuple(fr for fr in fr_ids if fr in seen_fr)


def _compute_reangularity_semangularity(
    ordered_frs: Sequence[str],
    ordered_dps: Sequence[str],
    weights: Dict[Tuple[str, str], float],
) -> Tuple[Optional[float], Optional[float]]:
    """Compute Nam Pyo Suh's Reangularity (R) and Semangularity (S) for square matrices."""
    n = len(ordered_frs)
    if n == 0 or n != len(ordered_dps):
        return None, None
    cols = [[weights.get((ordered_frs[r], ordered_dps[c]), 0.0) for r in range(n)] for c in range(n)]
    norms = [math.sqrt(sum(v * v for v in col)) for col in cols]
    if any(nm == 0.0 for nm in norms):
        return 0.0, 0.0

    r_val = 1.0
    for i in range(n - 1):
        for j in range(i + 1, n):
            dot = sum(cols[i][k] * cols[j][k] for k in range(n))
            cos_sq = min(1.0, (dot * dot) / (norms[i] * norms[i] * norms[j] * norms[j]))
            r_val *= math.sqrt(max(0.0, 1.0 - cos_sq))
    s_val = 1.0
    for j in range(n):
        s_val *= abs(cols[j][j]) / norms[j]
    return round(r_val, 4), round(s_val, 4)


def _peel_lower_triangular(
    frs: Sequence[str],
    dps: Sequence[str],
    fr_to_dps: Dict[str, List[str]],
    dp_to_frs: Dict[str, List[str]],
) -> Tuple[List[Tuple[str, str]], List[Tuple[str, str]], Set[str], Set[str]]:
    """Iteratively peel degree-1 FR rows (prefix) and degree-1 DP columns (suffix) over ALL DPs."""
    rem_frs: Set[str] = set(frs)
    rem_dps: Set[str] = set(dps)
    prefix: List[Tuple[str, str]] = []
    suffix: List[Tuple[str, str]] = []

    while rem_frs:
        peeled = False
        for fr in sorted(rem_frs):
            cands = [dp for dp in fr_to_dps[fr] if dp in rem_dps]
            if len(cands) == 1:
                prefix.append((fr, cands[0]))
                rem_frs.remove(fr)
                rem_dps.remove(cands[0])
                peeled = True
                break
        if peeled:
            continue
        for dp in sorted(rem_dps):
            cands = [fr for fr in dp_to_frs[dp] if fr in rem_frs]
            if len(cands) == 1:
                suffix.append((cands[0], dp))
                rem_frs.remove(cands[0])
                rem_dps.remove(dp)
                peeled = True
                break
        if not peeled:
            break

    suffix.reverse()
    return prefix, suffix, rem_frs, rem_dps


def _decompose_coupled_core(
    rem_frs: Set[str],
    rem_dps: Set[str],
    fr_to_dps: Dict[str, List[str]],
) -> Tuple[List[Tuple[str, str]], List[Tuple[Tuple[str, ...], Tuple[str, ...]]], List[str]]:
    """Decompose the irreducible coupled core into topologically ordered SCC blocks."""
    if not rem_frs:
        return [], [], sorted(rem_dps)

    pair_nodes = sorted(rem_frs)
    sub_adj = {fr: [dp for dp in fr_to_dps[fr] if dp in rem_dps] for fr in pair_nodes}
    sub_m_fr, _ = _max_bipartite_matching(pair_nodes, sorted(rem_dps), sub_adj)
    dp_owner = {sub_m_fr[fr]: fr for fr in pair_nodes}
    extra_dps = sorted(rem_dps - set(dp_owner.keys()))

    pair_adj: Dict[str, Set[str]] = {fr: set() for fr in pair_nodes}
    pair_weights: Dict[Tuple[str, str], int] = {}
    for fr_i in pair_nodes:
        for dp_j in sub_adj[fr_i]:
            if dp_j not in dp_owner:
                continue
            fr_j = dp_owner[dp_j]
            if fr_i != fr_j:
                pair_adj[fr_i].add(fr_j)
                pair_weights[(fr_i, fr_j)] = 1

    sccs = tarjan_scc(pair_nodes, pair_adj)
    ordered_cids, _ = topological_scc_condensation(sccs, pair_adj)

    middle_pairs: List[Tuple[str, str]] = []
    coupled_subblocks: List[Tuple[Tuple[str, ...], Tuple[str, ...]]] = []
    for cid in ordered_cids:
        comp = sccs[cid]
        ordered_comp = order_scc_min_feedback(comp, pair_weights) if len(comp) >= 2 else comp
        if len(ordered_comp) >= 2:
            coupled_subblocks.append((tuple(ordered_comp), tuple(sub_m_fr[fr] for fr in ordered_comp)))
        for fr in ordered_comp:
            middle_pairs.append((fr, sub_m_fr[fr]))
    return middle_pairs, coupled_subblocks, extra_dps


def _build_incomplete_analysis(
    frs: List[str],
    dps: List[str],
    *,
    active_edges: Dict[Tuple[str, str], float],
    fr_to_dps: Dict[str, List[str]],
    match_fr: Dict[str, str],
    match_dp: Dict[str, str],
    unmapped_frs: Tuple[str, ...],
    unused_dps: Tuple[str, ...],
) -> MatrixAnalysis:
    m, n = len(frs), len(dps)
    hall_set = _find_hall_deficiency(frs, fr_to_dps, match_fr, match_dp)
    ordered_frs = [fr for fr in frs if fr in match_fr] + [fr for fr in frs if fr not in match_fr]
    ordered_dps = [match_fr[fr] for fr in frs if fr in match_fr] + [dp for dp in dps if dp not in match_dp]
    mat = tuple(
        tuple(1 if active_edges.get((fr, dp), 0.0) != 0.0 else 0 for dp in ordered_dps)
        for fr in ordered_frs
    )
    upper = tuple(
        (ordered_frs[r], ordered_dps[c])
        for r in range(m)
        for c in range(n)
        if c > r and mat[r][c] == 1
    )
    off_ones = sum(mat[r][c] for r in range(m) for c in range(n) if r != c)
    return MatrixAnalysis(
        classification="INCOMPLETE" if unmapped_frs else "UNDER_DETERMINED",
        is_lower_triangular=False,
        is_diagonal=False,
        ordered_fr_ids=tuple(ordered_frs),
        ordered_dp_ids=tuple(ordered_dps),
        matrix=mat,
        upper_triangle_entries=upper,
        coupled_subblocks=((hall_set, tuple(sorted({d for f in hall_set for d in fr_to_dps[f]}))),)
        if hall_set
        else (),
        unmapped_frs=unmapped_frs,
        unused_dps=unused_dps,
        reangularity=None,
        semangularity=None,
        off_diagonal_density=round(off_ones / max(m * n - min(m, n), 1), 4),
        implementation_order=(),
        hall_deficiency=hall_set,
    )


def _build_complete_analysis(
    all_pairs: Sequence[Tuple[str, str]],
    extra_dps: Sequence[str],
    *,
    active_edges: Dict[Tuple[str, str], float],
    coupled_subblocks: Sequence[Tuple[Tuple[str, ...], Tuple[str, ...]]],
    unmapped_frs: Tuple[str, ...],
    unused_dps: Tuple[str, ...],
) -> MatrixAnalysis:
    ordered_frs = [fr for fr, _ in all_pairs]
    ordered_dps = [dp for _, dp in all_pairs] + sorted(extra_dps)
    m, n = len(ordered_frs), len(ordered_dps)
    mat = tuple(
        tuple(1 if active_edges.get((fr, dp), 0.0) != 0.0 else 0 for dp in ordered_dps)
        for fr in ordered_frs
    )
    upper = tuple(
        (ordered_frs[r], ordered_dps[c])
        for r in range(m)
        for c in range(n)
        if c > r and mat[r][c] == 1
    )
    core_upper = [u for u in upper if ordered_dps.index(u[1]) < m]
    total_active_core = sum(mat[r][c] for r in range(m) for c in range(m))
    extra_active = sum(mat[r][c] for r in range(m) for c in range(m, n))

    is_lower_tri = len(core_upper) == 0 and extra_active == 0 and len(coupled_subblocks) == 0
    is_diag = is_lower_tri and total_active_core == m and n == m
    if n > m:
        classification = "REDUNDANT" if not coupled_subblocks else "COUPLED"
    elif is_diag:
        classification = "UNCOUPLED"
    elif is_lower_tri:
        classification = "DECOUPLED"
    else:
        classification = "COUPLED"

    r_val, s_val = (
        _compute_reangularity_semangularity(ordered_frs, ordered_dps[:m], active_edges)
        if m == n
        else (None, None)
    )
    off_ones = sum(mat[r][c] for r in range(m) for c in range(n) if r != c)
    return MatrixAnalysis(
        classification=classification,
        is_lower_triangular=is_lower_tri,
        is_diagonal=is_diag,
        ordered_fr_ids=tuple(ordered_frs),
        ordered_dp_ids=tuple(ordered_dps),
        matrix=mat,
        upper_triangle_entries=upper,
        coupled_subblocks=tuple(coupled_subblocks),
        unmapped_frs=unmapped_frs,
        unused_dps=unused_dps,
        reangularity=r_val,
        semangularity=s_val,
        off_diagonal_density=round(off_ones / max(m * n - min(m, n), 1), 4),
        implementation_order=tuple(all_pairs) if is_lower_tri else (),
    )


def analyze_fr_dp_matrix(
    fr_ids: Sequence[str],
    dp_ids: Sequence[str],
    active_edges: Dict[Tuple[str, str], float],
) -> MatrixAnalysis:
    """Exact MIT Axiomatic Design triangularization & coupling classification."""
    frs, dps = list(fr_ids), list(dp_ids)
    m, n = len(frs), len(dps)
    fr_to_dps: Dict[str, List[str]] = {fr: [] for fr in frs}
    dp_to_frs: Dict[str, List[str]] = {dp: [] for dp in dps}
    for (fr, dp), w in active_edges.items():
        if w != 0.0 and fr in fr_to_dps and dp in dp_to_frs:
            fr_to_dps[fr].append(dp)
            dp_to_frs[dp].append(fr)
    for fr in fr_to_dps:
        fr_to_dps[fr].sort(key=lambda dp: (len(dp_to_frs[dp]), dp))
    for dp in dp_to_frs:
        dp_to_frs[dp].sort()

    unmapped_frs = tuple(fr for fr in frs if not fr_to_dps[fr])
    unused_dps = tuple(dp for dp in dps if not dp_to_frs[dp])
    match_fr, match_dp = _max_bipartite_matching(frs, dps, fr_to_dps)

    if unmapped_frs or m > n or len(match_fr) < m:
        return _build_incomplete_analysis(
            frs,
            dps,
            active_edges=active_edges,
            fr_to_dps=fr_to_dps,
            match_fr=match_fr,
            match_dp=match_dp,
            unmapped_frs=unmapped_frs,
            unused_dps=unused_dps,
        )

    prefix_pairs, suffix_pairs, rem_frs, rem_dps = _peel_lower_triangular(frs, dps, fr_to_dps, dp_to_frs)
    middle_pairs, coupled_subblocks, extra_dps = _decompose_coupled_core(rem_frs, rem_dps, fr_to_dps)
    return _build_complete_analysis(
        prefix_pairs + middle_pairs + suffix_pairs,
        extra_dps,
        active_edges=active_edges,
        coupled_subblocks=coupled_subblocks,
        unmapped_frs=unmapped_frs,
        unused_dps=unused_dps,
    )


def _shortest_code_path(
    src_mods: Sequence[str],
    dst_mods: Sequence[str],
    adj: Dict[str, List[str]],
) -> Tuple[str, ...]:
    dst_set = set(dst_mods)
    q: deque[Tuple[str, Tuple[str, ...]]] = deque((s, (s,)) for s in src_mods)
    visited: Set[str] = set(src_mods)
    while q:
        u, path = q.popleft()
        if u in dst_set and len(path) >= 2:
            return path
        for v in adj.get(u, ()):
            if v in dst_set:
                return path + (v,)
            if v not in visited:
                visited.add(v)
                q.append((v, path + (v,)))
    return ()


def _compute_code_penetration(
    spec: FrDpMatrixSpec,
    scan: ScanResult,
    active_a: Dict[Tuple[str, str], float],
) -> Tuple[MatrixAnalysis, List[HiddenCouplingFinding], List[str]]:
    fr_ids = [f.id for f in spec.frs]
    dp_ids = [d.id for d in spec.dps]
    dsm_mods = set(scan.ordered_modules)
    mod_idx = {m: i for i, m in enumerate(scan.ordered_modules)}
    vis = scan.visibility_matrix

    code_adj: Dict[str, List[str]] = defaultdict(list)
    for e in scan.edges:
        code_adj[e.source].append(e.target)

    dp_to_mods: Dict[str, List[str]] = {}
    unlinked_dps: List[str] = []
    for dp in spec.dps:
        matched: List[str] = []
        for cm in dp.code_modules:
            if cm in dsm_mods:
                matched.append(cm)
            else:
                matched.extend(m for m in scan.ordered_modules if m.startswith(cm + "/"))
        dp_to_mods[dp.id] = sorted(set(matched))
        if not dp_to_mods[dp.id]:
            unlinked_dps.append(dp.id)

    dp_reaches: Dict[Tuple[str, str], Tuple[str, ...]] = {}
    for dp_a in dp_ids:
        mods_a = dp_to_mods[dp_a]
        if not mods_a:
            continue
        set_a = set(mods_a)
        rows_a = [vis[mod_idx[ma]] for ma in mods_a]  # materialize each reachability row once per DP
        for dp_b in dp_ids:
            if dp_a == dp_b or not dp_to_mods[dp_b]:
                continue
            mods_b = dp_to_mods[dp_b]
            shared = sorted(set_a.intersection(mods_b))
            if shared:
                dp_reaches[(dp_a, dp_b)] = (f"shared:{shared[0]}",)
            elif any(row[mod_idx[mb]] == 1 for row in rows_a for mb in mods_b):
                dp_reaches[(dp_a, dp_b)] = _shortest_code_path(mods_a, mods_b, code_adj)

    active_eff: Dict[Tuple[str, str], float] = {k: 1.0 for k, w in active_a.items() if w != 0.0}
    hidden: List[HiddenCouplingFinding] = []
    for fr in fr_ids:
        direct_dps = [dp for dp in dp_ids if active_a.get((fr, dp), 0.0) != 0.0]
        for dp_a in direct_dps:
            for dp_b in dp_ids:
                if dp_a != dp_b and (dp_a, dp_b) in dp_reaches and active_eff.get((fr, dp_b), 0.0) == 0.0:
                    active_eff[(fr, dp_b)] = 1.0
                    hidden.append(HiddenCouplingFinding(fr, dp_b, dp_a, dp_reaches[(dp_a, dp_b)]))

    return analyze_fr_dp_matrix(fr_ids, dp_ids, active_eff), hidden, unlinked_dps


def _build_verdict_recommendations(
    conceptual: MatrixAnalysis,
    effective: Optional[MatrixAnalysis],
    hidden_findings: Sequence[HiddenCouplingFinding],
    unlinked_dps: Sequence[str],
) -> Tuple[str, ...]:
    recs: List[str] = []
    target = effective if effective is not None else conceptual

    if target.classification == "UNCOUPLED":
        recs.append("Design satisfies MIT Axiom 1 maximally (Diagonal / Uncoupled): each FR can evolve independently.")
    elif target.classification == "DECOUPLED":
        seq = " -> ".join(f"{fr}({dp})" for fr, dp in target.implementation_order)
        recs.append(f"Design satisfies MIT Axiom 1 (Lower-Triangular / Decoupled). Implement/modify strictly in sequence: {seq}.")
    elif target.classification == "UNDER_DETERMINED":
        recs.append(
            f"Structural Coupling (Suh Theorem 4): fewer independent DPs than FRs (Hall deficiency: {', '.join(target.hall_deficiency)}). "
            "Introduce new orthogonal DP(s) / split overloaded God modules so each FR has a dedicated control knob."
        )
    elif target.classification == "INCOMPLETE":
        recs.append(f"Unmapped FRs have no implementing DP: {', '.join(target.unmapped_frs)}.")
    elif target.classification == "REDUNDANT":
        recs.append(
            f"Redundant design (more DPs than FRs; unused: {', '.join(target.unused_dps) or 'none'}). "
            "Prune unused DPs or consolidate to minimize Axiom 2 information content."
        )
    else:
        for idx_b, (b_frs, b_dps) in enumerate(target.coupled_subblocks, 1):
            recs.append(
                f"Coupled Pirate-Ship Block #{idx_b}: FRs [{', '.join(b_frs)}] are mutually tangled with DPs [{', '.join(b_dps)}]. "
                "Decouple by introducing an explicit Design Rule (interface/protocol), inverting the upper-triangle edge, or splitting shared state."
            )

    if effective is not None and conceptual.is_lower_triangular and not effective.is_lower_triangular:
        recs.insert(
            0,
            "CRITICAL REALITY GAP: Your conceptual [A] looked lower-triangular, but real code imports turn [A_eff] = A*(I+D)* into a COUPLED design! "
            "Break the code-level hidden coupling paths listed below.",
        )
    if hidden_findings:
        recs.append(f"Code penetration exposed {len(hidden_findings)} hidden transitive FR->DP coupling(s) omitted from conceptual [A].")
    if unlinked_dps:
        recs.append(f"DPs not linked to any scanned code module ({', '.join(unlinked_dps)}): add `code_modules` paths for full ground-truth verification.")
    return tuple(recs)


def verify_axiomatic_design(
    spec: FrDpMatrixSpec,
    scan: Optional[ScanResult] = None,
) -> AxiomaticVerdict:
    """Verify conceptual [A] and (if scan provided) code-verified effective [A_eff] = bool(A * (I+D)*)."""
    active_a: Dict[Tuple[str, str], float] = {}
    for c in spec.cells:
        key = (c.fr_id, c.dp_id)
        active_a[key] = active_a.get(key, 0.0) + c.weight

    conceptual = analyze_fr_dp_matrix([f.id for f in spec.frs], [d.id for d in spec.dps], active_a)
    effective: Optional[MatrixAnalysis] = None
    hidden_findings: List[HiddenCouplingFinding] = []
    unlinked_dps: List[str] = []

    if scan is not None:
        effective, hidden_findings, unlinked_dps = _compute_code_penetration(spec, scan, active_a)

    recs = _build_verdict_recommendations(conceptual, effective, hidden_findings, unlinked_dps)
    return AxiomaticVerdict(
        project=spec.project,
        conceptual=conceptual,
        effective=effective,
        hidden_couplings=tuple(hidden_findings),
        unlinked_dps=tuple(unlinked_dps),
        recommendations=recs,
    )
