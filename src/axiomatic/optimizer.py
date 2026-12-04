"""First-Principles Optimization Advisor, What-If Cycle Cut Simulator, and Zero-Cycle Multi-Cut Planner."""

from __future__ import annotations

from typing import Dict, List, Optional, Sequence, Tuple

from axiomatic.dsm import (
    DsmEvaluation,
    compute_lower_triangular_ordering,
    compute_visibility_matrix,
)
from axiomatic.models import (
    CodeSmell,
    DependencyEdge,
    ExternalFinding,
    RefactoringAction,
    TemporalCoupling,
    WhatIfCut,
    ZeroCyclePlan,
)


def _suggest_cut_pattern(edge: DependencyEdge, eval_res: DsmEvaluation) -> str:
    src_m = eval_res.modules[edge.source]
    dst_m = eval_res.modules[edge.target]
    if edge.strength == "intrusive":
        return (
            f"Replace intrusive/private access from `{edge.source}` into `{edge.target}` with a narrow public contract "
            f"(Parnas Information Hiding) or inject a small Protocol/Interface."
        )
    if edge.weight <= 2:
        return (
            f"Invert the thin back-edge `{edge.source} -> {edge.target}` ({edge.weight} site(s)) via Dependency Inversion "
            f"(define a small Port/Callback/DTO in `{edge.source}` or extract shared types into a leaf module)."
        )
    if src_m.fan_in >= dst_m.fan_in:
        return (
            f"`{edge.source}` is more foundational (Ca={src_m.fan_in}) than `{edge.target}` (Ca={dst_m.fan_in}). "
            f"Extract the shared concept into a leaf Design Rule module, or lift orchestration into a higher coordinator."
        )
    return (
        f"Introduce a Coordinator / Mediator above both `{edge.source}` and `{edge.target}` so neither imports the other "
        f"(or merge them if they represent one inseparable Design Secret)."
    )


def _rank_cuts_for_graph(
    all_mods: Sequence[str],
    edges: Sequence[DependencyEdge],
    eval_res: DsmEvaluation,
    *,
    max_sims: int = 35,
) -> List[WhatIfCut]:
    order, sccs, _ = compute_lower_triangular_ordering(all_mods, edges)
    if not sccs:
        return []
    idx = {m: i for i, m in enumerate(order)}
    mod_to_scc = {m: cid for cid, comp in enumerate(sccs) for m in comp}
    _, _, base_pc = compute_visibility_matrix(order, edges)
    base_sccs = len(sccs)
    base_cyc_mods = sum(len(s) for s in sccs)
    base_upper = sum(1 for e in edges if idx[e.source] < idx[e.target])

    cycle_edges = [
        e for e in edges if (mod_to_scc.get(e.source) is not None and mod_to_scc.get(e.source) == mod_to_scc.get(e.target))
    ]
    candidates = sorted(
        cycle_edges,
        key=lambda e: (
            0 if idx[e.source] < idx[e.target] else 1,
            e.weight,
            -eval_res.modules[e.source].pain_score,
            e.source,
            e.target,
        ),
    )[:max_sims]

    cuts: List[WhatIfCut] = []
    for cand in candidates:
        reduced = [e for e in edges if not (e.source == cand.source and e.target == cand.target)]
        new_order, new_sccs, _ = compute_lower_triangular_ordering(all_mods, reduced)
        new_idx = {m: i for i, m in enumerate(new_order)}
        new_upper = sum(1 for e in reduced if new_idx[e.source] < new_idx[e.target])
        new_cyc_mods = sum(len(s) for s in new_sccs)
        _, _, new_pc = compute_visibility_matrix(new_order, reduced)
        cuts.append(
            WhatIfCut(
                edge_source=cand.source,
                edge_target=cand.target,
                edge_weight=cand.weight,
                evidences=cand.evidences[:5],
                propagation_cost_before=base_pc,
                propagation_cost_after=new_pc,
                propagation_cost_delta=round(base_pc - new_pc, 4),
                modules_in_cycles_before=base_cyc_mods,
                modules_in_cycles_after=new_cyc_mods,
                sccs_before=base_sccs,
                sccs_after=len(new_sccs),
                upper_edges_before=base_upper,
                upper_edges_after=new_upper,
                suggested_pattern=_suggest_cut_pattern(cand, eval_res),
            )
        )

    cuts.sort(
        key=lambda c: (
            -(c.modules_in_cycles_before - c.modules_in_cycles_after),
            -c.propagation_cost_delta,
            -(c.upper_edges_before - c.upper_edges_after),
            c.edge_weight,
            -(c.sccs_before - c.sccs_after),
            c.edge_source,
            c.edge_target,
        )
    )
    return cuts


def simulate_what_if_cuts(
    eval_res: DsmEvaluation,
    max_candidates: int = 8,
) -> Tuple[WhatIfCut, ...]:
    """Simulate breaking cycle edges (upper-triangle and internal bridges) and rank by gain."""
    if not eval_res.coupled_blocks:
        return ()
    return tuple(_rank_cuts_for_graph(eval_res.ordered_modules, eval_res.edges, eval_res)[:max_candidates])


def compute_zero_cycle_plan(
    eval_res: DsmEvaluation,
    max_steps: int = 12,
) -> Optional[ZeroCyclePlan]:
    """Greedily compute a sequential minimal cut set driving SCCs to 0 (strict lower-triangular DAG)."""
    if not eval_res.coupled_blocks:
        return None

    all_mods = list(eval_res.ordered_modules)
    cur_edges = list(eval_res.edges)
    steps: List[WhatIfCut] = []

    init_cyc = eval_res.summary.modules_in_cycles
    init_sccs = eval_res.summary.scc_count
    init_pc = eval_res.summary.propagation_cost
    final_cyc, final_sccs, final_pc = init_cyc, init_sccs, init_pc

    for _ in range(max_steps):
        ranked = _rank_cuts_for_graph(all_mods, cur_edges, eval_res, max_sims=25)
        if not ranked:
            break
        best = ranked[0]
        steps.append(best)
        cur_edges = [e for e in cur_edges if not (e.source == best.edge_source and e.target == best.edge_target)]
        final_cyc = best.modules_in_cycles_after
        final_sccs = best.sccs_after
        final_pc = best.propagation_cost_after
        if final_sccs == 0:
            break

    return ZeroCyclePlan(
        steps=tuple(steps),
        initial_cyclic_modules=init_cyc,
        final_cyclic_modules=final_cyc,
        initial_sccs=init_sccs,
        final_sccs=final_sccs,
        initial_propagation_cost=init_pc,
        final_propagation_cost=final_pc,
        reaches_zero_cycles=(final_sccs == 0),
    )


def _cycle_actions(eval_res: DsmEvaluation, what_if_cuts: Sequence[WhatIfCut]) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    for cb in eval_res.coupled_blocks:
        cb_set = set(cb.modules)
        sim = next((c for c in what_if_cuts if c.edge_source in cb_set and c.edge_target in cb_set), None)
        ordered_ue = sorted(cb.upper_triangle_edges, key=lambda e: (e.weight, e.source, e.target))
        if sim and sim.evidences:
            ev_lines = [f"{ev.source_file}:{ev.line} -> {ev.target_file} (`{ev.raw_import}`)" for ev in sim.evidences[:3]]
        else:
            ev_lines = [
                f"{ev.source_file}:{ev.line} -> {ev.target_file} (`{ev.raw_import}`)"
                for ue in ordered_ue[:3]
                for ev in ue.evidences[:2]
            ]
        impact = 40.0 + len(cb.modules) * 8.0 + cb.avg_volatility * 25.0
        if sim:
            impact += sim.propagation_cost_delta * 100.0 + (sim.modules_in_cycles_before - sim.modules_in_cycles_after) * 10.0
        how = (
            sim.suggested_pattern
            if sim
            else (
                _suggest_cut_pattern(ordered_ue[0], eval_res)
                if ordered_ue
                else f"Eliminate back-edges inside [{', '.join(cb.modules)}] via Dependency Inversion or Coordinator."
            )
        )
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"dsm-cycle:{'+'.join(sorted(cb.modules))}",
                axis="axiomatic-dsm",
                severity=cb.severity,
                title=f"Decouple pirate-ship cycle ({len(cb.modules)} modules): {' <-> '.join(cb.modules[:4])}{'...' if len(cb.modules) > 4 else ''}",
                targets=cb.modules,
                why=(
                    f"Violates MIT Axiom 1 (Independence): {len(cb.modules)} modules form SCC #{cb.scc_id + 1} "
                    f"with {len(cb.upper_triangle_edges)} upper-triangle feedback edge(s) preventing lower-triangularization "
                    f"(total {cb.total_loc} LOC, avg git volatility {cb.avg_volatility:.0%})."
                ),
                how=how,
                evidence=tuple(ev_lines),
                impact_score=round(impact, 1),
                what_if=sim,
            )
        )
    return actions


def _sdp_actions(eval_res: DsmEvaluation) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    sdp_edges = [e for e in eval_res.edges if e.is_sdp_violation]
    for e in sorted(sdp_edges, key=lambda x: -(eval_res.modules[x.source].fan_in * x.weight))[:8]:
        sm, dm = eval_res.modules[e.source], eval_res.modules[e.target]
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"martin-sdp:{e.source}->{e.target}",
                axis="martin-sdp",
                severity="high" if sm.fan_in >= 4 else "medium",
                title=f"Fix stability inversion (SDP): stable `{e.source}` (I={sm.instability:.2f}) -> unstable `{e.target}` (I={dm.instability:.2f})",
                targets=(e.source, e.target),
                why=(
                    f"Violates Robert Martin's Stable Dependencies Principle: `{e.source}` has {sm.fan_in} dependents "
                    f"(blast radius: {sm.transitive_dependents} modules) yet depends on unstable `{e.target}` (I={dm.instability:.2f})."
                ),
                how=(
                    f"Apply Dependency Inversion (DIP): define a stable abstract interface/Protocol owned by `{e.source}` "
                    f"and have `{e.target}` implement/inject it so the arrow points toward stability."
                ),
                evidence=tuple(f"{ev.source_file}:{ev.line} -> {ev.target_file} (`{ev.raw_import}`)" for ev in e.evidences[:3]),
                impact_score=round(22.0 + sm.fan_in * 3.0 + dm.volatility * 20.0, 1),
            )
        )
    return actions


def _temporal_actions(temporal_couplings: Sequence[TemporalCoupling]) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    for tc in [t for t in temporal_couplings if not t.has_static_edge][:6]:
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"temporal-hidden:{tc.module_a}::{tc.module_b}",
                axis="temporal-coupling",
                severity="high" if tc.confidence >= 0.70 and tc.co_changes >= 5 else "medium",
                title=f"Untangle hidden temporal coupling: `{tc.module_a}` & `{tc.module_b}` co-change {tc.confidence:.0%} ({tc.co_changes}x) with NO static import",
                targets=(tc.module_a, tc.module_b),
                why=(
                    f"Tornhill/Khononov hidden coupling across tree distance {tc.distance}: static analyzers see 0 edges, "
                    f"yet Git history proves changing one forces changing the other (Jaccard={tc.jaccard:.2f}) — typically copy-pasted logic, implicit protocol, or shared schema."
                ),
                how=(
                    "Inspect shared commits below. Either extract the shared design secret / schema contract into one authoritative DP (Design Rule), "
                    "or co-locate them if they always evolve for the same FR (Common Closure Principle)."
                ),
                evidence=tc.sample_commits,
                impact_score=round(25.0 + tc.confidence * tc.co_changes * 2.5 + tc.distance * 3.0, 1),
            )
        )
    return actions


def _hotspot_actions(eval_res: DsmEvaluation) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    for mm in sorted(eval_res.modules.values(), key=lambda x: -x.pain_score)[:6]:
        is_god = mm.loc >= 1200 or (mm.cyclomatic_complexity >= 150 and (mm.fan_in + mm.fan_out) >= 6)
        is_hot = (eval_res.summary.git_available and mm.commits >= 3 and mm.pain_score >= 12.0) or (
            not eval_res.summary.git_available and mm.pain_score >= 14.0
        )
        if not (is_god or is_hot):
            continue
        reasons = [f"pain={mm.pain_score:.1f}", f"CC={mm.cyclomatic_complexity}", f"{mm.loc} LOC"]
        if eval_res.summary.git_available:
            reasons.append(f"{mm.commits} commits (volatility={mm.volatility:.0%})")
        if mm.bus_factor_risk:
            reasons.append("bus-factor=1 risk")
        if mm.transitive_dependents > 0:
            reasons.append(f"blast-radius={mm.transitive_dependents} modules")
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"hotspot:{mm.module_id}",
                axis="git-hotspot",
                severity="high" if mm.pain_score >= 18.0 or is_god else "medium",
                title=f"Refactor high-pain {'God module' if is_god else 'hotspot'} `{mm.module_id}` ({', '.join(reasons[:3])})",
                targets=(mm.module_id,),
                why=f"Top evolutionary pain point ({', '.join(reasons)}). Per Tornhill/Khononov, refactoring complex high-volatility code yields the highest ROI.",
                how=(
                    f"Audit which distinct Functional Requirements (FRs) live inside `{mm.module_id}`. "
                    f"Separate pure domain logic (Functional Core) from I/O/state (Imperative Shell) and split unrelated FRs into independent lower-triangular DPs."
                ),
                evidence=mm.files[:5],
                impact_score=round(18.0 + mm.pain_score * 1.4, 1),
            )
        )
    return actions


def _depth_and_pain_zone_actions(eval_res: DsmEvaluation) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    for mm in sorted(eval_res.modules.values(), key=lambda x: -x.public_symbols):
        loc_per_pub = mm.loc / max(mm.public_symbols, 1)
        if mm.public_symbols > 7 and mm.public_symbols >= mm.private_symbols and loc_per_pub < 18.0:
            actions.append(
                RefactoringAction(
                    priority=0,
                    id=f"shallow:{mm.module_id}",
                    axis="module-depth",
                    severity="medium",
                    title=f"Deepen shallow module `{mm.module_id}` ({mm.public_symbols} public vs {mm.private_symbols} private symbols, {loc_per_pub:.1f} LOC/API)",
                    targets=(mm.module_id,),
                    why=f"Violates MIT Axiom 2 (Information Content) & Ousterhout's Deep Module rule: exposes >7 public symbols ({mm.exposure_ratio:.0%} exposed) with thin implementation behind each.",
                    how="Consolidate fine-grained helpers behind 2–5 cohesive high-level facade operations, mark internal helpers private, and hide representation details.",
                    evidence=mm.files[:4],
                    impact_score=round(12.0 + (mm.public_symbols - 7) * 0.8 + mm.fan_in * 1.5, 1),
                )
            )
        if mm.zone == "zone-of-pain":
            actions.append(
                RefactoringAction(
                    priority=0,
                    id=f"zone-of-pain:{mm.module_id}",
                    axis="martin-sdp",
                    severity="medium",
                    title=f"Ease Zone-of-Pain module `{mm.module_id}` (Ca={mm.fan_in}, I={mm.instability:.2f}, A={mm.abstractness:.2f}, D={mm.main_seq_distance:.2f})",
                    targets=(mm.module_id,),
                    why=f"Rigid concrete foundation: {mm.fan_in} modules depend directly on concrete internals of `{mm.module_id}` with minimal abstraction (Main Sequence Distance D={mm.main_seq_distance:.2f}).",
                    how=f"If `{mm.module_id}` is volatile, introduce explicit abstract contracts (Protocol/Interface/Trait) or stable DTOs to shield dependents from implementation churn.",
                    evidence=mm.files[:4],
                    impact_score=round(14.0 + mm.fan_in * 1.8 + mm.volatility * 15.0, 1),
                )
            )
    return actions


def _smell_and_external_actions(
    smells: Sequence[CodeSmell],
    external_findings: Sequence[ExternalFinding],
) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    grouped: Dict[str, List[CodeSmell]] = {}
    for s in smells:
        grouped.setdefault(s.kind, []).append(s)
    for kind, items in sorted(grouped.items(), key=lambda kv: -len(kv[1])):
        if kind in ("mutable-global", "private-import", "wildcard-import", "high-arity-cop", "deep-relative-import"):
            sev = "high" if kind in ("mutable-global", "private-import") else "low"
            actions.append(
                RefactoringAction(
                    priority=0,
                    id=f"connascence:{kind}",
                    axis="connascence",
                    severity=sev,
                    title=f"Downgrade Connascence (`{kind}`): {len(items)} occurrence(s)",
                    targets=tuple(sorted({i.file for i in items})[:5]),
                    why=f"Detected {len(items)} `{kind}` site(s) increasing implicit coupling strength across module boundaries.",
                    how="Eliminate shared mutable globals (pass explicit state/context), ban cross-module private/wildcard imports, and replace >=6 positional arguments (CoP) with typed parameter/options objects (CoN).",
                    evidence=tuple(f"{i.file}:{i.line} ({i.symbol})" for i in items[:5]),
                    impact_score=round((15.0 if sev == "high" else 7.0) + min(len(items), 15) * 0.7, 1),
                )
            )

    by_rule: Dict[str, List[ExternalFinding]] = {}
    for ef in external_findings:
        by_rule.setdefault(ef.rule, []).append(ef)
    for rule, items in sorted(by_rule.items(), key=lambda kv: -len(kv[1])):
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"deslop:{rule}",
                axis="deslop",
                severity="high" if rule in ("field-leak", "tangle", "module-cycle") else "medium",
                title=f"[deslop-please] Fix {len(items)} `{rule}` micro-structure finding(s)",
                targets=tuple(sorted({i.location for i in items})[:5]),
                why=f"Micro-level encapsulation/timing diagnostics bridged from `deslop-please` (`{rule}`).",
                how="Fix from first principles: hide leaked fields behind narrow domain methods (`field-leak`), replace sleep/real-clock guesses with deterministic sync/injected clocks (`time-in-test`).",
                evidence=tuple(f"{i.location}: {i.message}" for i in items[:5]),
                impact_score=round(16.0 + min(len(items), 10) * 1.2, 1),
            )
        )
    return actions


def build_optimization_playbook(
    eval_res: DsmEvaluation,
    temporal_couplings: Sequence[TemporalCoupling],
    smells: Sequence[CodeSmell],
    what_if_cuts: Sequence[WhatIfCut],
    external_findings: Sequence[ExternalFinding] = (),
) -> Tuple[RefactoringAction, ...]:
    """Synthesize all 5 axes into a prioritized, concrete, first-principles refactoring playbook."""
    raw_actions: List[RefactoringAction] = []
    raw_actions.extend(_cycle_actions(eval_res, what_if_cuts))
    raw_actions.extend(_sdp_actions(eval_res))
    raw_actions.extend(_temporal_actions(temporal_couplings))
    raw_actions.extend(_hotspot_actions(eval_res))
    raw_actions.extend(_depth_and_pain_zone_actions(eval_res))
    raw_actions.extend(_smell_and_external_actions(smells, external_findings))

    raw_actions.sort(key=lambda a: (-a.impact_score, a.id))
    return tuple(
        RefactoringAction(
            priority=idx,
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
        for idx, a in enumerate(raw_actions, 1)
    )
