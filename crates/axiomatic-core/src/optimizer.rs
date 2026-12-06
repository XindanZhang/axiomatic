//! First-principles optimization advisor, what-if cycle cut simulator, and zero-cycle planner (`optimizer.py`).

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use crate::cut_plan::PlanConfig;
use crate::dsm_eval::DsmEvaluation;
use crate::dsm_types::{CutEdge, DependencyEdge, WhatIfCut};
use crate::extract_types::CodeSmellData;
use crate::replay::{compute_zero_cycle_plan as replay_zero_cycle, simulate_what_if_batch, CutStats};
use crate::rounding::round_py;
use crate::scan_types::{ExternalFinding, RefactoringAction, ZeroCyclePlan};
use crate::semantic_types::SemanticReport;

const WHAT_IF_CANDIDATE_CAP: usize = 256;

fn suggest_cut_pattern(edge: &DependencyEdge, eval: &DsmEvaluation) -> String {
    let src_m = &eval.modules[&edge.source];
    let dst_m = &eval.modules[&edge.target];
    if edge.strength == "intrusive" {
        return format!(
            "Replace intrusive/private access from `{}` into `{}` with a narrow public contract (Parnas Information Hiding) or inject a small Protocol/Interface.",
            edge.source, edge.target
        );
    }
    if edge.weight <= 2 {
        return format!(
            "Invert the thin back-edge `{} -> {}` ({} site(s)) via Dependency Inversion (define a small Port/Callback/DTO in `{}` or extract shared types into a leaf module).",
            edge.source, edge.target, edge.weight, edge.source
        );
    }
    if src_m.fan_in >= dst_m.fan_in {
        return format!(
            "`{}` is more foundational (Ca={}) than `{}` (Ca={}). Extract the shared concept into a leaf Design Rule module, or lift orchestration into a higher coordinator.",
            edge.source, src_m.fan_in, edge.target, dst_m.fan_in
        );
    }
    format!(
        "Introduce a Coordinator / Mediator above both `{}` and `{}` so neither imports the other (or merge them if they represent one inseparable Design Secret).",
        edge.source, edge.target
    )
}

fn make_what_if_step(
    edge: &DependencyEdge,
    eval: &DsmEvaluation,
    before: (f64, usize, usize, usize),
    after: CutStats,
) -> WhatIfCut {
    let (cur_pc, cur_sccs, cur_cyc, cur_upper) = before;
    let (new_sccs, new_cyc, new_upper, new_pc) = after;
    WhatIfCut {
        edge_source: edge.source.clone(),
        edge_target: edge.target.clone(),
        edge_weight: edge.weight,
        evidences: edge.evidences.iter().take(5).cloned().collect(),
        propagation_cost_before: cur_pc,
        propagation_cost_after: new_pc,
        propagation_cost_delta: round_py(cur_pc - new_pc, 4),
        modules_in_cycles_before: cur_cyc,
        modules_in_cycles_after: new_cyc,
        sccs_before: cur_sccs,
        sccs_after: new_sccs,
        upper_edges_before: cur_upper,
        upper_edges_after: new_upper,
        suggested_pattern: suggest_cut_pattern(edge, eval),
    }
}

/// Simulate breaking top cycle edges via native local-SCC replay (`optimizer.simulate_what_if_cuts`).
pub fn simulate_what_if_cuts(eval: &DsmEvaluation, max_candidates: usize) -> Vec<WhatIfCut> {
    if eval.coupled_blocks.is_empty() {
        return Vec::new();
    }
    let mut mod_to_scc: HashMap<&str, usize> = HashMap::default();
    for cb in &eval.coupled_blocks {
        for m in &cb.modules {
            mod_to_scc.insert(m.as_str(), cb.scc_id);
        }
    }
    let mut edges_by_scc: HashMap<usize, Vec<&DependencyEdge>> = HashMap::default();
    for e in &eval.edges {
        if let Some(&cid) = mod_to_scc.get(e.source.as_str()) {
            if mod_to_scc.get(e.target.as_str()) == Some(&cid) {
                edges_by_scc.entry(cid).or_default().push(e);
            }
        }
    }
    let mut candidates: Vec<&DependencyEdge> = Vec::new();
    for cb in &eval.coupled_blocks {
        if let Some(es) = edges_by_scc.get(&cb.scc_id) {
            candidates.extend(es.iter().copied());
        }
    }
    candidates.sort_by(|a, b| {
        let a_up = u8::from(
            eval.analysis.pos[eval.graph_index[&a.source] as usize]
                >= eval.analysis.pos[eval.graph_index[&a.target] as usize],
        );
        let b_up = u8::from(
            eval.analysis.pos[eval.graph_index[&b.source] as usize]
                >= eval.analysis.pos[eval.graph_index[&b.target] as usize],
        );
        let a_pain = eval.modules[&a.source].pain_score;
        let b_pain = eval.modules[&b.source].pain_score;
        a_up.cmp(&b_up)
            .then_with(|| a.weight.cmp(&b.weight))
            .then_with(|| b_pain.total_cmp(&a_pain))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.target.cmp(&b.target))
    });
    candidates.truncate(WHAT_IF_CANDIDATE_CAP);

    let pairs: Vec<(u32, u32)> = candidates
        .iter()
        .map(|c| (eval.graph_index[&c.source], eval.graph_index[&c.target]))
        .collect();
    let stats = simulate_what_if_batch(&eval.graph, &eval.analysis, &pairs);
    let before = (
        eval.summary.propagation_cost,
        eval.summary.scc_count,
        eval.summary.modules_in_cycles,
        eval.summary.upper_triangle_edges,
    );
    let mut cuts: Vec<WhatIfCut> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| make_what_if_step(c, eval, before, stats[i]))
        .collect();

    cuts.sort_by(|a, b| {
        let a_cyc = (a.modules_in_cycles_before as i64) - (a.modules_in_cycles_after as i64);
        let b_cyc = (b.modules_in_cycles_before as i64) - (b.modules_in_cycles_after as i64);
        let a_up = (a.upper_edges_before as i64) - (a.upper_edges_after as i64);
        let b_up = (b.upper_edges_before as i64) - (b.upper_edges_after as i64);
        let a_scc = (a.sccs_before as i64) - (a.sccs_after as i64);
        let b_scc = (b.sccs_before as i64) - (b.sccs_after as i64);
        b_cyc
            .cmp(&a_cyc)
            .then_with(|| b.propagation_cost_delta.total_cmp(&a.propagation_cost_delta))
            .then_with(|| b_up.cmp(&a_up))
            .then_with(|| a.edge_weight.cmp(&b.edge_weight))
            .then_with(|| b_scc.cmp(&a_scc))
            .then_with(|| a.edge_source.cmp(&b.edge_source))
            .then_with(|| a.edge_target.cmp(&b.edge_target))
    });
    cuts.truncate(max_candidates);
    cuts
}

/// Complete zero-cycle cut plan (`optimizer.compute_zero_cycle_plan`).
pub fn compute_zero_cycle_plan(eval: &DsmEvaluation, max_steps: usize) -> Option<ZeroCyclePlan> {
    if eval.coupled_blocks.is_empty() {
        return None;
    }
    let res = replay_zero_cycle(&eval.graph, &eval.analysis, max_steps, PlanConfig::default())?;
    let wanted: HashSet<(&str, &str)> = res
        .steps
        .iter()
        .map(|&(u, v, _, _, _, _, _)| (eval.graph_names[u as usize].as_str(), eval.graph_names[v as usize].as_str()))
        .collect();
    let mut edge_lookup: HashMap<(&str, &str), &DependencyEdge> =
        HashMap::with_capacity_and_hasher(wanted.len(), Default::default());
    for e in &eval.edges {
        let key = (e.source.as_str(), e.target.as_str());
        if wanted.contains(&key) {
            edge_lookup.insert(key, e);
        }
    }

    let mut cur_pc = eval.summary.propagation_cost;
    let mut cur_sccs = eval.summary.scc_count;
    let mut cur_cyc = eval.summary.modules_in_cycles;
    let mut cur_upper = eval.summary.upper_triangle_edges;
    let mut steps = Vec::with_capacity(res.steps.len());

    for (u, v, _, ns, nc, nu, npc) in res.steps {
        let src = &eval.graph_names[u as usize];
        let dst = &eval.graph_names[v as usize];
        if let Some(&edge) = edge_lookup.get(&(src.as_str(), dst.as_str())) {
            steps.push(make_what_if_step(
                edge,
                eval,
                (cur_pc, cur_sccs, cur_cyc, cur_upper),
                (ns, nc, nu, npc),
            ));
        }
        cur_pc = npc;
        cur_sccs = ns;
        cur_cyc = nc;
        cur_upper = nu;
    }

    let cuts: Vec<CutEdge> = res
        .cuts
        .into_iter()
        .map(|(u, v, w)| CutEdge {
            source: eval.graph_names[u as usize].clone(),
            target: eval.graph_names[v as usize].clone(),
            weight: w.max(0) as usize,
        })
        .collect();

    Some(ZeroCyclePlan {
        steps,
        cuts,
        total_cut_weight: res.total_weight.max(0) as usize,
        cut_weight_lower_bound: res.lower_bound.max(0) as usize,
        proven_optimal: res.proven_optimal,
        initial_cyclic_modules: eval.summary.modules_in_cycles,
        initial_sccs: eval.summary.scc_count,
        initial_propagation_cost: eval.summary.propagation_cost,
        final_propagation_cost: res.final_propagation_cost,
    })
}

fn cycle_actions(
    eval: &DsmEvaluation,
    what_if_cuts: &[WhatIfCut],
    semantic: Option<&SemanticReport>,
) -> Vec<RefactoringAction> {
    let mut actions = Vec::new();
    for cb in &eval.coupled_blocks {
        let cb_set: HashSet<&str> = cb.modules.iter().map(String::as_str).collect();
        let sim = what_if_cuts
            .iter()
            .find(|c| cb_set.contains(c.edge_source.as_str()) && cb_set.contains(c.edge_target.as_str()));
        let mut ordered_ue: Vec<&DependencyEdge> = cb.upper_triangle_edges.iter().collect();
        ordered_ue.sort_by(|a, b| {
            a.weight
                .cmp(&b.weight)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.target.cmp(&b.target))
        });

        let ev_lines: Vec<String> = if let Some(s) = sim.filter(|s| !s.evidences.is_empty()) {
            s.evidences
                .iter()
                .take(3)
                .map(|ev| format!("{}:{} -> {} (`{}`)", ev.source_file, ev.line, ev.target_file, ev.raw_import))
                .collect()
        } else {
            ordered_ue
                .iter()
                .take(3)
                .flat_map(|ue| ue.evidences.iter().take(2))
                .map(|ev| format!("{}:{} -> {} (`{}`)", ev.source_file, ev.line, ev.target_file, ev.raw_import))
                .collect()
        };

        let mut impact = 45.0 + (cb.modules.len() as f64) * 8.0;
        if let Some(s) = sim {
            let cyc_freed = (s.modules_in_cycles_before as i64) - (s.modules_in_cycles_after as i64);
            impact += s.propagation_cost_delta * 100.0 + (cyc_freed as f64) * 10.0;
        }

        let (is_false_cycle, sym_cycle_labels): (bool, Vec<String>) = match semantic {
            Some(rep) if cb.modules.iter().all(|m| rep.covered_modules.contains(m)) => {
                let mut matched_syms = Vec::new();
                for (mods, _, labels) in &rep.symbol_cycles {
                    let overlap = mods.iter().filter(|m| cb_set.contains(m.as_str())).count();
                    if overlap >= 2 {
                        matched_syms.extend(labels.iter().cloned());
                    }
                }
                (matched_syms.is_empty(), matched_syms)
            }
            _ => (false, Vec::new()),
        };

        let how = if is_false_cycle {
            format!(
                "File-only false cycle: split co-located unrelated symbols out of [{}] into focused files so imports become lower-triangular — no Dependency Inversion is needed because the symbol call/type graph is already acyclic.",
                cb.modules.join(", ")
            )
        } else if let Some(s) = sim {
            s.suggested_pattern.clone()
        } else if let Some(first_ue) = ordered_ue.first() {
            suggest_cut_pattern(first_ue, eval)
        } else {
            format!(
                "Eliminate back-edges inside [{}] via Dependency Inversion or Coordinator.",
                cb.modules.join(", ")
            )
        };
        let why = if is_false_cycle {
            format!(
                "File-only false cycle violating MIT Axiom 1 (Independence): {} modules form SCC #{} with {} upper-triangle feedback edge(s) (total {} LOC), yet zero symbol-level cycle exists across them.",
                cb.modules.len(),
                cb.scc_id + 1,
                cb.upper_triangle_edges.len(),
                cb.total_loc
            )
        } else if !sym_cycle_labels.is_empty() {
            let sprev: Vec<&str> = sym_cycle_labels.iter().take(4).map(String::as_str).collect();
            let sellip = if sym_cycle_labels.len() > 4 { " <-> ..." } else { "" };
            format!(
                "Violates MIT Axiom 1 (Independence): {} modules form SCC #{} with {} upper-triangle feedback edge(s) preventing lower-triangularization (total {} LOC). True symbol-level cycle confirmed ({} symbol(s): {}{sellip}).",
                cb.modules.len(),
                cb.scc_id + 1,
                cb.upper_triangle_edges.len(),
                cb.total_loc,
                sym_cycle_labels.len(),
                sprev.join(" <-> ")
            )
        } else {
            format!(
                "Violates MIT Axiom 1 (Independence): {} modules form SCC #{} with {} upper-triangle feedback edge(s) preventing lower-triangularization (total {} LOC).",
                cb.modules.len(),
                cb.scc_id + 1,
                cb.upper_triangle_edges.len(),
                cb.total_loc
            )
        };
        let mut sorted_mods = cb.modules.clone();
        sorted_mods.sort();
        let preview: Vec<&str> = cb.modules.iter().take(4).map(String::as_str).collect();
        let ellipsis = if cb.modules.len() > 4 { "..." } else { "" };

        actions.push(RefactoringAction {
            priority: 0,
            id: format!("dsm-cycle:{}", sorted_mods.join("+")),
            axis: "axiomatic-dsm".to_string(),
            severity: cb.severity.clone(),
            title: format!(
                "Decouple pirate-ship cycle ({} modules): {}{ellipsis}",
                cb.modules.len(),
                preview.join(" <-> ")
            ),
            targets: cb.modules.clone(),
            why,
            how,
            evidence: ev_lines,
            impact_score: round_py(impact, 1),
            what_if: sim.cloned(),
        });
    }
    actions
}

fn sdp_actions(eval: &DsmEvaluation) -> Vec<RefactoringAction> {
    let mut sdp_edges: Vec<&DependencyEdge> =
        eval.edges.iter().filter(|e| e.is_sdp_violation).collect();
    sdp_edges.sort_by(|a, b| {
        let ka = eval.modules[&a.source].fan_in * a.weight;
        let kb = eval.modules[&b.source].fan_in * b.weight;
        kb.cmp(&ka)
    });
    sdp_edges.truncate(8);

    sdp_edges
        .into_iter()
        .map(|e| {
            let sm = &eval.modules[&e.source];
            let dm = &eval.modules[&e.target];
            RefactoringAction {
                priority: 0,
                id: format!("martin-sdp:{}->{}", e.source, e.target),
                axis: "martin-sdp".to_string(),
                severity: if sm.fan_in >= 4 { "high" } else { "medium" }.to_string(),
                title: format!(
                    "Fix stability inversion (SDP): stable `{}` (I={:.2}) -> unstable `{}` (I={:.2})",
                    e.source, sm.instability, e.target, dm.instability
                ),
                targets: vec![e.source.clone(), e.target.clone()],
                why: format!(
                    "Violates Robert Martin's Stable Dependencies Principle: `{}` has {} dependents (blast radius: {} modules) yet depends on unstable `{}` (I={:.2}).",
                    e.source, sm.fan_in, sm.transitive_dependents, e.target, dm.instability
                ),
                how: format!(
                    "Apply Dependency Inversion (DIP): define a stable abstract interface/Protocol owned by `{}` and have `{}` implement/inject it so the arrow points toward stability.",
                    e.source, e.target
                ),
                evidence: e
                    .evidences
                    .iter()
                    .take(3)
                    .map(|ev| format!("{}:{} -> {} (`{}`)", ev.source_file, ev.line, ev.target_file, ev.raw_import))
                    .collect(),
                impact_score: round_py(
                    24.0 + (sm.fan_in as f64) * 3.0 + (sm.transitive_dependents as f64) * 0.5,
                    1,
                ),
                what_if: None,
            }
        })
        .collect()
}

fn hotspot_actions(eval: &DsmEvaluation) -> Vec<RefactoringAction> {
    let mut mods: Vec<&_> = eval
        .ordered_modules
        .iter()
        .filter_map(|m| eval.modules.get(m))
        .collect();
    mods.sort_by(|a, b| b.pain_score.total_cmp(&a.pain_score));
    mods.truncate(6);

    let mut actions = Vec::new();
    for mm in mods {
        let is_god = mm.loc >= 1200 || (mm.cyclomatic_complexity >= 150 && (mm.fan_in + mm.fan_out) >= 6);
        let is_hot = mm.pain_score >= 14.0
            && (mm.cyclomatic_complexity >= 80 || mm.loc >= 500 || mm.scc_id.is_some());
        if !(is_god || is_hot) {
            continue;
        }
        let mut reasons = vec![
            format!("pain={:.1}", mm.pain_score),
            format!("CC={}", mm.cyclomatic_complexity),
            format!("{} LOC", mm.loc),
        ];
        if mm.transitive_dependents > 0 {
            reasons.push(format!("blast-radius={} modules", mm.transitive_dependents));
        }
        let label = if is_god { "God module" } else { "structural hotspot" };
        actions.push(RefactoringAction {
            priority: 0,
            id: format!("hotspot:{}", mm.module_id),
            axis: "structural-hotspot".to_string(),
            severity: if mm.pain_score >= 18.0 || is_god { "high" } else { "medium" }.to_string(),
            title: format!(
                "Split high-pain {label} `{}` ({})",
                mm.module_id,
                reasons[..3].join(", ")
            ),
            targets: vec![mm.module_id.clone()],
            why: format!(
                "High structural complexity and blast radius ({}) amplify cascading change cost.",
                reasons.join(", ")
            ),
            how: format!(
                "Audit which distinct Functional Requirements (FRs) live inside `{}`. Separate pure domain logic (Functional Core) from I/O/state (Imperative Shell) and split unrelated FRs into independent lower-triangular DPs.",
                mm.module_id
            ),
            evidence: mm.files.iter().take(5).cloned().collect(),
            impact_score: round_py(18.0 + mm.pain_score * 1.4, 1),
            what_if: None,
        });
    }
    actions
}

fn depth_and_pain_zone_actions(
    eval: &DsmEvaluation,
    semantic: Option<&SemanticReport>,
) -> Vec<RefactoringAction> {
    let mut mods: Vec<&_> = eval
        .ordered_modules
        .iter()
        .filter_map(|m| eval.modules.get(m))
        .collect();
    mods.sort_by_key(|a| std::cmp::Reverse(a.public_symbols));

    let mut actions = Vec::new();
    for mm in mods {
        let loc_per_pub = (mm.loc as f64) / (mm.public_symbols.max(1) as f64);
        if eval.shallow_modules.contains(&mm.module_id) {
            let pt_cnt = semantic
                .and_then(|r| r.module_pass_throughs.get(&mm.module_id))
                .copied()
                .unwrap_or(0);
            let extra_why = if pt_cnt > 0 {
                format!(" Includes {pt_cnt} trivial pass-through wrapper(s) adding zero abstraction depth.")
            } else {
                String::new()
            };
            let how = if pt_cnt > 0 {
                "Inline trivial pass-through wrappers, consolidate fine-grained helpers behind 2\u{2013}5 deep cohesive facade operations, and hide representation details.".to_string()
            } else {
                "Consolidate fine-grained helpers behind 2\u{2013}5 cohesive high-level facade operations, mark internal helpers private, and hide representation details.".to_string()
            };
            actions.push(RefactoringAction {
                priority: 0,
                id: format!("shallow:{}", mm.module_id),
                axis: "module-depth".to_string(),
                severity: "medium".to_string(),
                title: format!(
                    "Deepen shallow module `{}` ({} public vs {} private symbols, {:.1} LOC/API)",
                    mm.module_id, mm.public_symbols, mm.private_symbols, loc_per_pub
                ),
                targets: vec![mm.module_id.clone()],
                why: format!(
                    "Violates MIT Axiom 2 (Information Content) & Ousterhout's Deep Module rule: exposes wide/thin public API ({:.0}% exposed) with shallow implementation behind each.{extra_why}",
                    mm.exposure_ratio * 100.0
                ),
                how,
                evidence: mm.files.iter().take(4).cloned().collect(),
                impact_score: round_py(
                    12.0 + (mm.public_symbols.saturating_sub(7) as f64) * 0.8
                        + (pt_cnt as f64) * 1.5
                        + (mm.fan_in as f64) * 1.5,
                    1,
                ),
                what_if: None,
            });
        }
        if mm.zone == "zone-of-pain" {
            actions.push(RefactoringAction {
                priority: 0,
                id: format!("zone-of-pain:{}", mm.module_id),
                axis: "martin-sdp".to_string(),
                severity: "medium".to_string(),
                title: format!(
                    "Ease Zone-of-Pain module `{}` (Ca={}, I={:.2}, A={:.2}, D={:.2})",
                    mm.module_id, mm.fan_in, mm.instability, mm.abstractness, mm.main_seq_distance
                ),
                targets: vec![mm.module_id.clone()],
                why: format!(
                    "Complex concrete foundation (CC={}): {} modules depend directly on concrete internals of `{}` with minimal abstraction (D={:.2}).",
                    mm.cyclomatic_complexity, mm.fan_in, mm.module_id, mm.main_seq_distance
                ),
                how: format!(
                    "Introduce explicit abstract contracts (Protocol/Interface/Trait) or narrow DTOs in `{}` so dependents do not couple to complex concrete internals.",
                    mm.module_id
                ),
                evidence: mm.files.iter().take(4).cloned().collect(),
                impact_score: round_py(14.0 + (mm.fan_in as f64) * 1.8, 1),
                what_if: None,
            });
        }
    }
    actions
}

/// Synthesize all 4 structural axes into a prioritized, deterministic refactoring playbook.
pub fn build_optimization_playbook(
    eval: &DsmEvaluation,
    smells: &[CodeSmellData],
    what_if_cuts: &[WhatIfCut],
    external_findings: &[ExternalFinding],
    semantic: Option<&SemanticReport>,
) -> Vec<RefactoringAction> {
    let mut raw = Vec::new();
    raw.extend(cycle_actions(eval, what_if_cuts, semantic));
    raw.extend(sdp_actions(eval));
    raw.extend(hotspot_actions(eval));
    raw.extend(depth_and_pain_zone_actions(eval, semantic));
    raw.extend(crate::optimizer_smells::smell_and_external_actions(
        smells,
        external_findings,
    ));

    raw.sort_by(|a, b| b.impact_score.total_cmp(&a.impact_score).then_with(|| a.id.cmp(&b.id)));
    for (i, a) in raw.iter_mut().enumerate() {
        a.priority = i + 1;
    }
    raw
}
