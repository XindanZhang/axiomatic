"""First-Principles Optimization Advisor, What-If Cycle Cut Simulator, and Zero-Cycle Multi-Cut Planner."""

from __future__ import annotations

from typing import Any, Dict, List, Optional, Sequence, Tuple

from axiomatic import cut_engine
from axiomatic.cut_engine import (
    CondensedCutReplayer,
    CutStats,
    LocalCutOutcome,
    RemovedEdges,
    SccCutPlan,
    plan_scc_cuts,
    with_cut,
)
from axiomatic.dsm import DsmEvaluation, DsmGraphAnalysis, ModuleGraph, build_module_graph, get_native_module
from axiomatic.models import (
    CodeSmell,
    CoupledBlock,
    CutEdge,
    DependencyEdge,
    ExternalFinding,
    RefactoringAction,
    SemanticReport,
    WhatIfCut,
    ZeroCyclePlan,
)

WHAT_IF_CANDIDATE_CAP = 256


def _graph_state(eval_res: DsmEvaluation) -> Tuple[ModuleGraph, DsmGraphAnalysis]:
    if eval_res.graph_state is not None:
        return eval_res.graph_state
    graph = build_module_graph(eval_res.ordered_modules, eval_res.edges)
    return graph, graph.analyze_dsm()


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


def _scc_edge_groups(eval_res: DsmEvaluation) -> Tuple[Dict[str, CoupledBlock], Dict[int, List[DependencyEdge]]]:
    mod_to_cb = {m: cb for cb in eval_res.coupled_blocks for m in cb.modules}
    edges_by_scc: Dict[int, List[DependencyEdge]] = {cb.scc_id: [] for cb in eval_res.coupled_blocks}
    for e in eval_res.edges:
        cb_s = mod_to_cb.get(e.source)
        if cb_s is not None and cb_s == mod_to_cb.get(e.target):
            edges_by_scc[cb_s.scc_id].append(e)
    return mod_to_cb, edges_by_scc


def _make_what_if_step(
    cut_edge: DependencyEdge,
    eval_res: DsmEvaluation,
    before: Tuple[float, int, int, int],
    after: Tuple[int, int, int, float],
) -> WhatIfCut:
    cur_pc, cur_sccs, cur_cyc, cur_upper = before
    new_sccs, new_cyc, new_upper, new_pc = after
    return WhatIfCut(
        edge_source=cut_edge.source,
        edge_target=cut_edge.target,
        edge_weight=cut_edge.weight,
        evidences=cut_edge.evidences[:5],
        propagation_cost_before=cur_pc,
        propagation_cost_after=new_pc,
        propagation_cost_delta=round(cur_pc - new_pc, 4),
        modules_in_cycles_before=cur_cyc,
        modules_in_cycles_after=new_cyc,
        sccs_before=cur_sccs,
        sccs_after=new_sccs,
        upper_edges_before=cur_upper,
        upper_edges_after=new_upper,
        suggested_pattern=_suggest_cut_pattern(cut_edge, eval_res),
    )


def simulate_what_if_cuts(
    eval_res: DsmEvaluation,
    max_candidates: int = 8,
) -> Tuple[WhatIfCut, ...]:
    """Simulate breaking cycle edges via local SCC replay and condensed-DAG reachability propagation."""
    if not eval_res.coupled_blocks:
        return ()

    all_mods = eval_res.ordered_modules
    idx = {m: i for i, m in enumerate(all_mods)}
    base_pc = eval_res.summary.propagation_cost
    base_sccs = eval_res.summary.scc_count
    base_cyc_mods = eval_res.summary.modules_in_cycles
    base_upper = eval_res.summary.upper_triangle_edges

    mod_to_cb, edges_by_scc = _scc_edge_groups(eval_res)
    cycle_edges = [e for cb in eval_res.coupled_blocks for e in edges_by_scc[cb.scc_id]]
    candidates = sorted(
        cycle_edges,
        key=lambda e: (
            0 if idx[e.source] < idx[e.target] else 1,
            e.weight,
            -eval_res.modules[e.source].pain_score,
            e.source,
            e.target,
        ),
    )[:WHAT_IF_CANDIDATE_CAP]

    graph, analysis = _graph_state(eval_res)
    gi = graph.index
    if analysis.native_handle is not None and get_native_module() is not None:
        stats_by_cand: List[CutStats] = list(
            analysis.native_handle.simulate_what_if([(gi[c.source], gi[c.target]) for c in candidates])
        )
    else:
        replayer = CondensedCutReplayer(graph, analysis, mutable=False)
        by_scc: Dict[int, List[int]] = {}
        for ci, cand in enumerate(candidates):
            by_scc.setdefault(mod_to_cb[cand.source].scc_id, []).append(ci)
        stats_by_cand = [(0, 0, 0, base_pc)] * len(candidates)
        for cand_ids in by_scc.values():
            cid = replayer.comp_of[gi[candidates[cand_ids[0]].source]]
            ctx = replayer.prepare_scc(cid)
            sub_idx = ctx.sub.index
            for ci in cand_ids:
                cand = candidates[ci]
                outcome = replayer.eval_local_cut(
                    ctx,
                    {sub_idx[cand.source]: {sub_idx[cand.target]}},
                    with_pc=True,
                    count_upper=True,
                )
                stats_by_cand[ci] = outcome.stats

    before = (base_pc, base_sccs, base_cyc_mods, base_upper)
    cuts = [_make_what_if_step(cand, eval_res, before, stats_by_cand[ci]) for ci, cand in enumerate(candidates)]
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
    return tuple(cuts[:max_candidates])


def _native_zero_cycle_plan(
    eval_res: DsmEvaluation,
    graph: ModuleGraph,
    native_handle: Any,
    max_steps: int,
) -> Optional[ZeroCyclePlan]:
    budgets = (
        cut_engine.EXACT_FAS_MAX_NODES,
        cut_engine.REVERSE_INSERTION_BUDGET,
        cut_engine.LOWER_BOUND_BUDGET,
    )
    res = native_handle.compute_zero_cycle_plan(max_steps, budgets)
    if res is None:
        return None
    raw_cuts, total_weight, lower_bound, proven_optimal, raw_steps, final_pc = res
    names = graph.names
    edge_lookup = {(e.source, e.target): e for e in eval_res.edges}
    cur_pc = eval_res.summary.propagation_cost
    cur_sccs = eval_res.summary.scc_count
    cur_cyc = eval_res.summary.modules_in_cycles
    cur_upper = eval_res.summary.upper_triangle_edges
    steps: List[WhatIfCut] = []
    for u, v, _, ns, nc, nu, npc in raw_steps:
        cut_edge = edge_lookup[(names[u], names[v])]
        steps.append(_make_what_if_step(cut_edge, eval_res, (cur_pc, cur_sccs, cur_cyc, cur_upper), (ns, nc, nu, npc)))
        cur_pc, cur_sccs, cur_cyc, cur_upper = npc, ns, nc, nu
    return ZeroCyclePlan(
        steps=tuple(steps),
        cuts=tuple(CutEdge(source=names[u], target=names[v], weight=w) for u, v, w in raw_cuts),
        total_cut_weight=total_weight,
        cut_weight_lower_bound=lower_bound,
        proven_optimal=proven_optimal,
        initial_cyclic_modules=eval_res.summary.modules_in_cycles,
        initial_sccs=eval_res.summary.scc_count,
        initial_propagation_cost=eval_res.summary.propagation_cost,
        final_propagation_cost=final_pc,
    )


def compute_zero_cycle_plan(
    eval_res: DsmEvaluation,
    max_steps: int = 32,
) -> Optional[ZeroCyclePlan]:
    """Complete zero-cycle cut plan: an irredundant feedback arc set per SCC (proven optimal when small).

    SCCs are independent (every feedback edge lies inside one), so each is planned separately and the
    blocks are sequenced by modules freed per cut. The first `max_steps` cuts are replayed incrementally
    on the precomputed condensed DAG for exact SCC / cyclic-module / feedback / Propagation Cost trajectories.
    """
    if not eval_res.coupled_blocks:
        return None

    graph, analysis = _graph_state(eval_res)
    if analysis.native_handle is not None and get_native_module() is not None:
        return _native_zero_cycle_plan(eval_res, graph, analysis.native_handle, max_steps)

    replayer = CondensedCutReplayer(graph, analysis)
    gi = graph.index
    edge_lookup = {(e.source, e.target): e for e in eval_res.edges}

    blocks: List[Tuple[float, int, str, int, ModuleGraph, SccCutPlan, List[DependencyEdge]]] = []
    total_weight = 0
    lower_bound = 0
    for cb in eval_res.coupled_blocks:
        cid = replayer.comp_of[gi[cb.modules[0]]]
        sub = graph.subgraph(replayer.comp_members[cid])
        plan = plan_scc_cuts(sub)
        total_weight += plan.weight
        lower_bound += plan.lower_bound
        names = sub.names
        cut_edges = [edge_lookup[(names[u], names[v])] for u, v, _ in plan.cuts]
        blocks.append((-len(cb.modules) / len(cut_edges), len(cut_edges), names[0], cid, sub, plan, cut_edges))
    blocks.sort(key=lambda b: b[:3])
    ordered_cuts = [e for *_, cut_edges in blocks for e in cut_edges]

    cur_pc = eval_res.summary.propagation_cost
    cur_sccs = eval_res.summary.scc_count
    cur_cyc = eval_res.summary.modules_in_cycles
    cur_upper = eval_res.summary.upper_triangle_edges
    steps: List[WhatIfCut] = []

    n_blocks = len(blocks)
    for bi, (*_, cid, sub, plan, cut_edges) in enumerate(blocks):
        ctx = replayer.prepare_scc(cid, sub=sub)
        local_removed: RemovedEdges = {}
        last_outcome: Optional[LocalCutOutcome] = None
        all_replayed = True
        for (lu, lv, _), cut_edge in zip(plan.cuts, cut_edges):
            local_removed = with_cut(local_removed, lu, lv)
            if len(steps) < max_steps:
                outcome = replayer.eval_local_cut(ctx, local_removed, with_pc=True, count_upper=True)
                last_outcome = outcome
                steps.append(
                    _make_what_if_step(cut_edge, eval_res, (cur_pc, cur_sccs, cur_cyc, cur_upper), outcome.stats)
                )
                cur_sccs, cur_cyc, cur_upper, cur_pc = outcome.stats
            else:
                all_replayed = False

        if bi < n_blocks - 1 or not all_replayed:
            if all_replayed and last_outcome is not None:
                replayer.commit_outcome(ctx, last_outcome)
            else:
                full_outcome = replayer.eval_local_cut(ctx, local_removed, with_pc=True, count_upper=False)
                replayer.commit_outcome(ctx, full_outcome)

    final_pc = steps[-1].propagation_cost_after if len(steps) == len(ordered_cuts) else replayer.propagation_cost()

    return ZeroCyclePlan(
        steps=tuple(steps),
        cuts=tuple(CutEdge(source=e.source, target=e.target, weight=e.weight) for e in ordered_cuts),
        total_cut_weight=total_weight,
        cut_weight_lower_bound=lower_bound,
        proven_optimal=lower_bound == total_weight,
        initial_cyclic_modules=eval_res.summary.modules_in_cycles,
        initial_sccs=eval_res.summary.scc_count,
        initial_propagation_cost=eval_res.summary.propagation_cost,
        final_propagation_cost=final_pc,
    )


def _cycle_actions(
    eval_res: DsmEvaluation,
    what_if_cuts: Sequence[WhatIfCut],
    semantic: Optional[SemanticReport] = None,
) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    covered = set(semantic.covered_modules) if semantic is not None else set()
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
        impact = 45.0 + len(cb.modules) * 8.0
        if sim:
            impact += sim.propagation_cost_delta * 100.0 + (sim.modules_in_cycles_before - sim.modules_in_cycles_after) * 10.0

        is_false_cycle = False
        sym_cycle_labels: List[str] = []
        if semantic is not None and all(m in covered for m in cb.modules):
            for mods, _, labels in semantic.symbol_cycles:
                if sum(1 for m in mods if m in cb_set) >= 2:
                    sym_cycle_labels.extend(labels)
            is_false_cycle = not sym_cycle_labels

        if is_false_cycle:
            how = (
                f"File-only false cycle: split co-located unrelated symbols out of [{', '.join(cb.modules)}] "
                "into focused files so imports become lower-triangular — no Dependency Inversion is needed "
                "because the symbol call/type graph is already acyclic."
            )
            why = (
                f"File-only false cycle violating MIT Axiom 1 (Independence): {len(cb.modules)} modules form SCC #{cb.scc_id + 1} "
                f"with {len(cb.upper_triangle_edges)} upper-triangle feedback edge(s) (total {cb.total_loc} LOC), "
                "yet zero symbol-level cycle exists across them."
            )
        else:
            how = (
                sim.suggested_pattern
                if sim
                else (
                    _suggest_cut_pattern(ordered_ue[0], eval_res)
                    if ordered_ue
                    else f"Eliminate back-edges inside [{', '.join(cb.modules)}] via Dependency Inversion or Coordinator."
                )
            )
            base_why = (
                f"Violates MIT Axiom 1 (Independence): {len(cb.modules)} modules form SCC #{cb.scc_id + 1} "
                f"with {len(cb.upper_triangle_edges)} upper-triangle feedback edge(s) preventing lower-triangularization "
                f"(total {cb.total_loc} LOC)."
            )
            if sym_cycle_labels:
                sprev = " <-> ".join(sym_cycle_labels[:4])
                sellip = " <-> ..." if len(sym_cycle_labels) > 4 else ""
                why = f"{base_why} True symbol-level cycle confirmed ({len(sym_cycle_labels)} symbol(s): {sprev}{sellip})."
            else:
                why = base_why

        actions.append(
            RefactoringAction(
                priority=0,
                id=f"dsm-cycle:{'+'.join(sorted(cb.modules))}",
                axis="axiomatic-dsm",
                severity=cb.severity,
                title=f"Decouple pirate-ship cycle ({len(cb.modules)} modules): {' <-> '.join(cb.modules[:4])}{'...' if len(cb.modules) > 4 else ''}",
                targets=cb.modules,
                why=why,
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
                impact_score=round(24.0 + sm.fan_in * 3.0 + sm.transitive_dependents * 0.5, 1),
            )
        )
    return actions


def _hotspot_actions(eval_res: DsmEvaluation) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    for mm in sorted(eval_res.modules.values(), key=lambda x: -x.pain_score)[:6]:
        is_god = mm.loc >= 1200 or (mm.cyclomatic_complexity >= 150 and (mm.fan_in + mm.fan_out) >= 6)
        is_hot = mm.pain_score >= 14.0 and (mm.cyclomatic_complexity >= 80 or mm.loc >= 500 or mm.scc_id is not None)
        if not (is_god or is_hot):
            continue
        reasons = [f"pain={mm.pain_score:.1f}", f"CC={mm.cyclomatic_complexity}", f"{mm.loc} LOC"]
        if mm.transitive_dependents > 0:
            reasons.append(f"blast-radius={mm.transitive_dependents} modules")
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"hotspot:{mm.module_id}",
                axis="structural-hotspot",
                severity="high" if mm.pain_score >= 18.0 or is_god else "medium",
                title=f"Split high-pain {'God module' if is_god else 'structural hotspot'} `{mm.module_id}` ({', '.join(reasons[:3])})",
                targets=(mm.module_id,),
                why=f"High structural complexity and blast radius ({', '.join(reasons)}) amplify cascading change cost.",
                how=(
                    f"Audit which distinct Functional Requirements (FRs) live inside `{mm.module_id}`. "
                    f"Separate pure domain logic (Functional Core) from I/O/state (Imperative Shell) and split unrelated FRs into independent lower-triangular DPs."
                ),
                evidence=mm.files[:5],
                impact_score=round(18.0 + mm.pain_score * 1.4, 1),
            )
        )
    return actions


def _depth_and_pain_zone_actions(
    eval_res: DsmEvaluation,
    semantic: Optional[SemanticReport] = None,
) -> List[RefactoringAction]:
    actions: List[RefactoringAction] = []
    shallow_set = set(eval_res.shallow_modules)
    pt_map = dict(semantic.module_pass_throughs) if semantic is not None else {}
    for mm in sorted(eval_res.modules.values(), key=lambda x: -x.public_symbols):
        loc_per_pub = mm.loc / max(mm.public_symbols, 1)
        if mm.module_id in shallow_set:
            pt_cnt = pt_map.get(mm.module_id, 0)
            extra_why = f" Includes {pt_cnt} trivial pass-through wrapper(s) adding zero abstraction depth." if pt_cnt > 0 else ""
            how = (
                "Inline trivial pass-through wrappers, consolidate fine-grained helpers behind 2–5 deep cohesive facade operations, and hide representation details."
                if pt_cnt > 0
                else "Consolidate fine-grained helpers behind 2–5 cohesive high-level facade operations, mark internal helpers private, and hide representation details."
            )
            actions.append(
                RefactoringAction(
                    priority=0,
                    id=f"shallow:{mm.module_id}",
                    axis="module-depth",
                    severity="medium",
                    title=f"Deepen shallow module `{mm.module_id}` ({mm.public_symbols} public vs {mm.private_symbols} private symbols, {loc_per_pub:.1f} LOC/API)",
                    targets=(mm.module_id,),
                    why=f"Violates MIT Axiom 2 (Information Content) & Ousterhout's Deep Module rule: exposes wide/thin public API ({mm.exposure_ratio:.0%} exposed) with shallow implementation behind each.{extra_why}",
                    how=how,
                    evidence=mm.files[:4],
                    impact_score=round(12.0 + max(0, mm.public_symbols - 7) * 0.8 + pt_cnt * 1.5 + mm.fan_in * 1.5, 1),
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
                    why=f"Complex concrete foundation (CC={mm.cyclomatic_complexity}): {mm.fan_in} modules depend directly on concrete internals of `{mm.module_id}` with minimal abstraction (D={mm.main_seq_distance:.2f}).",
                    how=f"Introduce explicit abstract contracts (Protocol/Interface/Trait) or narrow DTOs in `{mm.module_id}` so dependents do not couple to complex concrete internals.",
                    evidence=mm.files[:4],
                    impact_score=round(14.0 + mm.fan_in * 1.8, 1),
                )
            )
    return actions


def _field_leak_actions(items: Sequence[CodeSmell]) -> List[RefactoringAction]:
    by_type: Dict[str, List[CodeSmell]] = {}
    for s in items:
        owner = s.symbol.split(".", 1)[0]
        by_type.setdefault(owner, []).append(s)
    actions: List[RefactoringAction] = []
    for owner, sites in sorted(by_type.items(), key=lambda kv: (-len(kv[1]), kv[0])):
        fields = sorted({f"`{s.symbol.split('.', 1)[1]}`" for s in sites if "." in s.symbol})[:4]
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"field-leak:{owner}",
                axis="connascence",
                severity="high",
                title=f"Encapsulate leaked state of `{owner}` ({len(sites)} external site(s) on {', '.join(fields)})",
                targets=tuple(sorted({i.file for i in sites})[:5]),
                why=f"Violates Parnas Information Hiding: {len(sites)} external site(s) mutate or reach into internal field(s) of `{owner}` across module boundaries.",
                how=f"Make leaked field(s) private on `{owner}` and expose narrow intent-revealing domain methods so invariants stay owned inside `{owner}`'s module.",
                evidence=tuple(f"{i.file}:{i.line} ({i.symbol})" for i in sites[:5]),
                impact_score=round(20.0 + min(len(sites), 15) * 1.2, 1),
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
        if kind == "field-leak":
            actions.extend(_field_leak_actions(items))
        elif kind == "pass-through-wrapper":
            actions.append(
                RefactoringAction(
                    priority=0,
                    id="connascence:pass-through-wrapper",
                    axis="module-depth",
                    severity="medium",
                    title=f"Eliminate {len(items)} trivial pass-through wrapper(s)",
                    targets=tuple(sorted({i.file for i in items})[:5]),
                    why=f"Detected {len(items)} public pass-through wrapper(s) forwarding parameters 1:1 without adding abstraction depth (Ousterhout shallow interface).",
                    how="Remove redundant forwarding wrappers so callers depend directly on the deeper abstraction, or consolidate related calls behind a genuine higher-level operation.",
                    evidence=tuple(f"{i.file}:{i.line} ({i.symbol})" for i in items[:5]),
                    impact_score=round(13.0 + min(len(items), 15) * 0.8, 1),
                )
            )
        elif kind == "symbol-tangle":
            actions.append(
                RefactoringAction(
                    priority=0,
                    id="axiomatic:symbol-tangle",
                    axis="axiomatic-dsm",
                    severity="high",
                    title=f"Untangle {len(items)} fine-grained symbol cycle(s)",
                    targets=tuple(sorted({i.file for i in items})[:5]),
                    why=f"Detected {len(items)} strongly connected symbol tangle(s) creating mutual call/type recursion across boundaries or large intra-module hairballs.",
                    how="Invert one dependency direction with a narrow Protocol/Interface/Trait, extract shared types into a leaf module, or decompose tangled functions into layered sub-steps.",
                    evidence=tuple(f"{i.file}:{i.line} ({i.symbol})" for i in items[:5]),
                    impact_score=round(18.0 + min(len(items), 10) * 1.5, 1),
                )
            )
        elif kind in ("mutable-global", "private-import", "wildcard-import", "high-arity-cop", "deep-relative-import"):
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
    for rule, findings in sorted(by_rule.items(), key=lambda kv: -len(kv[1])):
        actions.append(
            RefactoringAction(
                priority=0,
                id=f"deslop:{rule}",
                axis="deslop",
                severity="high" if rule in ("field-leak", "tangle", "module-cycle") else "medium",
                title=f"[deslop-please] Fix {len(findings)} `{rule}` micro-structure finding(s)",
                targets=tuple(sorted({i.location for i in findings})[:5]),
                why=f"Micro-level encapsulation/timing diagnostics bridged from `deslop-please` (`{rule}`).",
                how="Fix from first principles: hide leaked fields behind narrow domain methods (`field-leak`), replace sleep/real-clock guesses with deterministic sync/injected clocks (`time-in-test`).",
                evidence=tuple(f"{i.location}: {i.message}" for i in findings[:5]),
                impact_score=round(16.0 + min(len(findings), 10) * 1.2, 1),
            )
        )
    return actions


def build_optimization_playbook(
    eval_res: DsmEvaluation,
    smells: Sequence[CodeSmell],
    what_if_cuts: Sequence[WhatIfCut],
    external_findings: Sequence[ExternalFinding] = (),
    semantic: Optional[SemanticReport] = None,
) -> Tuple[RefactoringAction, ...]:
    """Synthesize all 4 structural axes into a prioritized, deterministic refactoring playbook."""
    raw_actions: List[RefactoringAction] = []
    raw_actions.extend(_cycle_actions(eval_res, what_if_cuts, semantic))
    raw_actions.extend(_sdp_actions(eval_res))
    raw_actions.extend(_hotspot_actions(eval_res))
    raw_actions.extend(_depth_and_pain_zone_actions(eval_res, semantic))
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
