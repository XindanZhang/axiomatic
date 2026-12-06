//! Full 4-Axis DSM evaluator: lower-triangularization, Propagation Cost, Martin SDP, and Ousterhout Depth (`dsm.py`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rustc_hash::FxHashMap;

use crate::bitset::popcount_slice;
use crate::csr::CsrDigraph;
use crate::dsm_types::{
    CoupledBlock, DependencyEdge, DependencyEvidence, DsmSummary, ModuleMetrics,
};
use crate::extract_types::ExtractedFileData;
use crate::rounding::round_py;
use crate::scc::{analyze_dsm, DsmAnalysis};

/// Complete native DSM evaluation retaining `(graph, analysis)` for zero-copy what-if & zero-cycle replay.
pub struct DsmEvaluation {
    pub ordered_modules: Vec<String>,
    pub direct_rows: Vec<Vec<(usize, usize)>>,
    pub row_comp: Vec<usize>,
    pub modules: HashMap<String, ModuleMetrics>,
    pub edges: Vec<DependencyEdge>,
    pub coupled_blocks: Vec<CoupledBlock>,
    pub summary: DsmSummary,
    pub graph_names: Vec<String>,
    pub graph_index: FxHashMap<String, u32>,
    pub graph: CsrDigraph,
    pub analysis: DsmAnalysis,
    pub shallow_modules: BTreeSet<String>,
}

fn strength_rank(s: &str) -> u8 {
    match s {
        "intrusive" => 2,
        "model" => 1,
        _ => 0,
    }
}

fn is_sorted_unique_no_self(edges: &[DependencyEdge]) -> bool {
    let mut prev: Option<(&str, &str)> = None;
    for e in edges {
        if e.source == e.target {
            return false;
        }
        let key = (e.source.as_str(), e.target.as_str());
        if let Some(p) = prev {
            if key <= p {
                return false;
            }
        }
        prev = Some(key);
    }
    true
}

/// Deduplicate and merge parallel edges sharing the same `(source, target)` pair (`dsm.aggregate_edges`).
pub fn aggregate_edges(raw_edges: Vec<DependencyEdge>) -> Vec<DependencyEdge> {
    if is_sorted_unique_no_self(&raw_edges) {
        return raw_edges;
    }
    let mut grouped: BTreeMap<(String, String), Vec<DependencyEdge>> = BTreeMap::new();
    for e in raw_edges {
        if e.source != e.target {
            grouped.entry((e.source.clone(), e.target.clone())).or_default().push(e);
        }
    }
    let mut merged = Vec::with_capacity(grouped.len());
    for ((src, dst), mut items) in grouped {
        if items.len() == 1 {
            merged.push(items.remove(0));
            continue;
        }
        let mut ev_map: HashMap<(String, String, usize, String), DependencyEvidence> = HashMap::new();
        let mut weight = 0usize;
        let mut best_strength = items[0].strength.clone();
        let mut best_rank = strength_rank(&best_strength);
        let mut min_dist = items[0].distance;
        for item in items {
            weight += item.weight;
            let r = strength_rank(&item.strength);
            if r > best_rank {
                best_rank = r;
                best_strength = item.strength;
            }
            if item.distance < min_dist {
                min_dist = item.distance;
            }
            for ev in item.evidences {
                ev_map.insert(
                    (ev.source_file.clone(), ev.target_file.clone(), ev.line, ev.raw_import.clone()),
                    ev,
                );
            }
        }
        let mut evidences: Vec<DependencyEvidence> = ev_map.into_values().collect();
        evidences.sort_by(|a, b| {
            a.source_file
                .cmp(&b.source_file)
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.target_file.cmp(&b.target_file))
        });
        merged.push(DependencyEdge {
            source: src,
            target: dst,
            weight,
            evidences,
            is_upper_triangle: false,
            is_cycle_edge: false,
            is_sdp_violation: false,
            strength: best_strength,
            distance: min_dist,
        });
    }
    merged
}

fn classify_role(
    scc_id: Option<usize>,
    largest_scc_id: Option<usize>,
    cycle_sccs: &[Vec<String>],
    ca: usize,
    ce: usize,
) -> &'static str {
    if let Some(cid) = scc_id {
        if Some(cid) == largest_scc_id || cycle_sccs[cid].len() >= 3 {
            return "core";
        }
    }
    if ca == 0 && ce == 0 {
        return "isolated";
    }
    if ca >= 2 && ce <= 1 {
        return "shared";
    }
    if ce >= 2 && ca == 0 {
        return "control";
    }
    "periphery"
}

struct ZoneInputs {
    instab: f64,
    abst_ratio: f64,
    ca: usize,
    dist: f64,
    cc: usize,
    max_fn_cc: usize,
}

fn classify_zone(z: &ZoneInputs) -> &'static str {
    let is_complex_concrete = z.cc >= 85 || z.max_fn_cc >= 35;
    if z.instab <= 0.25 && z.abst_ratio <= 0.25 && z.ca >= 3 && z.dist >= 0.55 && is_complex_concrete {
        return "zone-of-pain";
    }
    if z.instab >= 0.75 && z.abst_ratio >= 0.75 && z.ca == 0 && z.dist >= 0.55 {
        return "zone-of-uselessness";
    }
    "balanced"
}

struct ModuleEvalInputs<'a> {
    mod_id: &'a str,
    files: &'a [&'a ExtractedFileData],
    trans_dependents: usize,
    trans_deps: usize,
    n_mods: usize,
    ca: usize,
    ce: usize,
    instab: f64,
    scc_id: Option<usize>,
    largest_scc_id: Option<usize>,
    cycle_sccs: &'a [Vec<String>],
    layer: usize,
}

fn compute_single_module_metric(inp: &ModuleEvalInputs<'_>) -> (ModuleMetrics, bool, bool) {
    let n_files = inp.files.len();
    let (loc, pub_s, priv_s, abst, conc, cc, max_fn_cc, smells_n, file_paths, langs) =
        if n_files == 1 {
            let f0 = inp.files[0];
            (
                f0.loc,
                f0.public_symbols,
                f0.private_symbols,
                f0.abstract_symbols,
                f0.concrete_symbols,
                f0.cyclomatic_complexity,
                f0.max_function_complexity,
                f0.smells.len(),
                vec![f0.rel_path.clone()],
                vec![f0.language.clone()],
            )
        } else if n_files == 0 {
            (0, 0, 0, 0, 0, 0, 1, 0, Vec::new(), Vec::new())
        } else {
            let mut loc = 0usize;
            let mut pub_s = 0usize;
            let mut priv_s = 0usize;
            let mut abst = 0usize;
            let mut conc = 0usize;
            let mut cc = 0usize;
            let mut max_fn_cc = inp.files[0].max_function_complexity;
            let mut smells_n = 0usize;
            let mut lang_set = BTreeSet::new();
            let mut paths = Vec::with_capacity(n_files);
            for f in inp.files {
                loc += f.loc;
                pub_s += f.public_symbols;
                priv_s += f.private_symbols;
                abst += f.abstract_symbols;
                conc += f.concrete_symbols;
                cc += f.cyclomatic_complexity;
                if f.max_function_complexity > max_fn_cc {
                    max_fn_cc = f.max_function_complexity;
                }
                smells_n += f.smells.len();
                lang_set.insert(f.language.clone());
                paths.push(f.rel_path.clone());
            }
            paths.sort();
            (
                loc,
                pub_s,
                priv_s,
                abst,
                conc,
                cc,
                max_fn_cc,
                smells_n,
                paths,
                lang_set.into_iter().collect(),
            )
        };

    let abst_ratio = if abst + conc > 0 {
        round_py((abst as f64) / ((abst + conc) as f64), 4)
    } else {
        0.0
    };
    let dist = if abst + conc > 0 || inp.ca + inp.ce > 0 {
        round_py((abst_ratio + inp.instab - 1.0).abs(), 4)
    } else {
        0.0
    };
    let zone = classify_zone(&ZoneInputs {
        instab: inp.instab,
        abst_ratio,
        ca: inp.ca,
        dist,
        cc,
        max_fn_cc,
    });

    let total_sym = pub_s + priv_s;
    let exposure = if total_sym > 0 {
        round_py((pub_s as f64) / (total_sym as f64), 4)
    } else {
        0.0
    };
    let (depth_score, is_shallow) = crate::semantic_checks::compute_semantic_module_depth(
        inp.files,
        (loc, pub_s, priv_s, cc, exposure),
    );
    let is_god = loc >= 1200 || (cc >= 150 && (inp.ca + inp.ce) >= 6);

    let cycle_factor = if inp.scc_id.is_some() { 1.5 } else { 0.0 };
    let blast_factor = if inp.n_mods > 1 {
        ((inp.trans_dependents as f64) / ((inp.n_mods - 1).max(1) as f64)) * 2.5
    } else {
        0.0
    };
    let pain = round_py(
        (1.0 + (cc.max(1) as f64)).log2() * 0.65 * (1.0 + cycle_factor + blast_factor),
        2,
    );

    let mm = ModuleMetrics {
        module_id: inp.mod_id.to_string(),
        files: file_paths,
        languages: langs,
        loc,
        file_count: n_files,
        scc_id: inp.scc_id,
        layer: inp.layer,
        role: classify_role(inp.scc_id, inp.largest_scc_id, inp.cycle_sccs, inp.ca, inp.ce)
            .to_string(),
        fan_in: inp.ca,
        fan_out: inp.ce,
        transitive_dependents: inp.trans_dependents,
        transitive_dependencies: inp.trans_deps,
        instability: round_py(inp.instab, 4),
        abstractness: abst_ratio,
        main_seq_distance: dist,
        zone: zone.to_string(),
        public_symbols: pub_s,
        private_symbols: priv_s,
        exposure_ratio: exposure,
        depth_score,
        cyclomatic_complexity: cc,
        max_function_complexity: max_fn_cc,
        smell_count: smells_n,
        pain_score: pain,
    };
    (mm, is_shallow, is_god)
}

struct ScoreInputs {
    n_mods: usize,
    modules_in_cycles: usize,
    upper_count: usize,
    propagation_cost: f64,
    sdp_count: usize,
    zone_pain_count: usize,
    shallow_count: usize,
    god_count: usize,
    total_smells: usize,
}

fn score_and_grade(s: &ScoreInputs) -> (f64, String) {
    let cycle_frac = if s.n_mods > 0 {
        (s.modules_in_cycles as f64) / (s.n_mods as f64)
    } else {
        0.0
    };
    let pc_baseline = if s.n_mods > 0 {
        ((1.0 / (s.n_mods as f64)) + 0.25).min(0.60)
    } else {
        0.25
    };
    let penalty = (cycle_frac * 35.0 + (s.upper_count.min(10) as f64) * 2.5).min(40.0)
        + ((s.propagation_cost - pc_baseline) * 35.0).clamp(0.0, 20.0)
        + ((s.sdp_count as f64) * 3.0 + (s.zone_pain_count as f64) * 2.5).min(20.0)
        + ((s.shallow_count as f64) * 2.5
            + (s.god_count as f64) * 4.0
            + (s.total_smells.min(20) as f64) * 0.4)
            .min(20.0);
    let health = round_py((100.0 - penalty).clamp(0.0, 100.0), 1);
    let grade = if health >= 95.0 {
        "A+"
    } else if health >= 88.0 {
        "A"
    } else if health >= 78.0 {
        "B"
    } else if health >= 65.0 {
        "C"
    } else if health >= 50.0 {
        "D"
    } else {
        "F"
    };
    (health, grade.to_string())
}

struct AnnotatedEdgesOut {
    annotated: Vec<DependencyEdge>,
    upper_by_scc: FxHashMap<usize, Vec<DependencyEdge>>,
    internal_by_scc: FxHashMap<usize, usize>,
    sdp_count: usize,
    upper_count: usize,
}

struct AnnotateInputs<'a> {
    graph_index: &'a FxHashMap<String, u32>,
    pos: &'a [u32],
    mod_to_scc: &'a FxHashMap<String, usize>,
    fan_in: &'a [usize],
    fan_out: &'a [usize],
    instability: &'a [f64],
}

fn annotate_edges(dedup_edges: Vec<DependencyEdge>, ctx: &AnnotateInputs<'_>) -> AnnotatedEdgesOut {
    let mut annotated = Vec::with_capacity(dedup_edges.len());
    let mut upper_by_scc: FxHashMap<usize, Vec<DependencyEdge>> = FxHashMap::default();
    let mut internal_by_scc: FxHashMap<usize, usize> = FxHashMap::default();
    let mut sdp_count = 0usize;
    let mut upper_count = 0usize;

    for mut ae in dedup_edges {
        if ae.source == ae.target {
            continue;
        }
        let (Some(&su), Some(&tu)) = (ctx.graph_index.get(&ae.source), ctx.graph_index.get(&ae.target)) else {
            continue;
        };
        let si = su as usize;
        let ti = tu as usize;
        let is_upper = ctx.pos[si] < ctx.pos[ti];
        let scc_s = ctx.mod_to_scc.get(&ae.source).copied();
        let scc_t = ctx.mod_to_scc.get(&ae.target).copied();
        let is_cycle = scc_s.is_some() && scc_s == scc_t;
        let is_sdp = !is_cycle
            && (ctx.instability[ti] - ctx.instability[si]) >= 0.35
            && ctx.fan_in[si] >= 2
            && ctx.fan_out[ti] >= 1;

        ae.is_upper_triangle = is_upper;
        ae.is_cycle_edge = is_cycle;
        ae.is_sdp_violation = is_sdp;
        if is_upper {
            upper_count += 1;
            if let (true, Some(cid)) = (is_cycle, scc_s) {
                upper_by_scc.entry(cid).or_default().push(ae.clone());
            }
        }
        if let (true, Some(cid)) = (is_cycle, scc_s) {
            *internal_by_scc.entry(cid).or_insert(0) += 1;
        }
        if is_sdp {
            sdp_count += 1;
        }
        annotated.push(ae);
    }

    AnnotatedEdgesOut {
        annotated,
        upper_by_scc,
        internal_by_scc,
        sdp_count,
        upper_count,
    }
}

fn build_coupled_blocks(
    cycle_sccs: &[Vec<String>],
    modules_metrics: &HashMap<String, ModuleMetrics>,
    upper_by_scc: &mut FxHashMap<usize, Vec<DependencyEdge>>,
    internal_by_scc: &FxHashMap<usize, usize>,
) -> Vec<CoupledBlock> {
    let mut blocks = Vec::with_capacity(cycle_sccs.len());
    for (scc_id, comp) in cycle_sccs.iter().enumerate() {
        let mut u_edges = upper_by_scc.remove(&scc_id).unwrap_or_default();
        u_edges.sort_by(|a, b| {
            b.weight
                .cmp(&a.weight)
                .then_with(|| a.source.cmp(&b.source))
                .then_with(|| a.target.cmp(&b.target))
        });
        let sev = if comp.len() >= 4 {
            "critical"
        } else if comp.len() >= 3 || u_edges.len() >= 2 {
            "high"
        } else {
            "medium"
        };
        let total_loc: usize = comp.iter().map(|m| modules_metrics[m].loc).sum();
        blocks.push(CoupledBlock {
            scc_id,
            modules: comp.clone(),
            internal_edges: internal_by_scc.get(&scc_id).copied().unwrap_or(0),
            upper_triangle_edges: u_edges,
            total_loc,
            severity: sev.to_string(),
        });
    }
    blocks
}

/// Evaluate 4-axis DSM metrics, ordering, lazy matrices, coupled blocks, and health summary.
pub fn evaluate_dsm(
    source_files: &[ExtractedFileData],
    raw_edges: Vec<DependencyEdge>,
    granularity: &str,
) -> DsmEvaluation {
    let mut mod_files: FxHashMap<&str, Vec<&ExtractedFileData>> = FxHashMap::default();
    let mut lang_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_loc = 0usize;
    for sf in source_files {
        mod_files.entry(sf.module_id.as_str()).or_default().push(sf);
        *lang_counts.entry(sf.language.clone()).or_insert(0) += 1;
        total_loc += sf.loc;
    }

    let dedup_edges = aggregate_edges(raw_edges);
    let mut graph_names: Vec<String> = mod_files.keys().map(|s| (*s).to_string()).collect();
    graph_names.sort();
    let n_mods = graph_names.len();
    let mut graph_index: FxHashMap<String, u32> =
        FxHashMap::with_capacity_and_hasher(n_mods, Default::default());
    for (i, name) in graph_names.iter().enumerate() {
        graph_index.insert(name.clone(), i as u32);
    }

    let mut triples: Vec<(u32, u32, i64)> = Vec::with_capacity(dedup_edges.len());
    for e in &dedup_edges {
        if let (Some(&u), Some(&v)) = (graph_index.get(&e.source), graph_index.get(&e.target)) {
            if u != v {
                triples.push((u, v, e.weight as i64));
            }
        }
    }
    let graph = CsrDigraph::from_edges(n_mods, &triples);
    let analysis = analyze_dsm(&graph);

    let ordered_modules: Vec<String> = analysis
        .order
        .iter()
        .map(|&u| graph_names[u as usize].clone())
        .collect();
    let cycle_sccs: Vec<Vec<String>> = analysis
        .cycles
        .iter()
        .map(|comp| comp.iter().map(|&u| graph_names[u as usize].clone()).collect())
        .collect();

    let mut mod_to_scc: FxHashMap<String, usize> = FxHashMap::default();
    for (cid, comp) in cycle_sccs.iter().enumerate() {
        for m in comp {
            mod_to_scc.insert(m.clone(), cid);
        }
    }

    let mut direct_rows: Vec<Vec<(usize, usize)>> = Vec::with_capacity(n_mods);
    let mut row_comp: Vec<usize> = Vec::with_capacity(n_mods);
    for &u in &analysis.order {
        let ui = u as usize;
        let nbrs = graph.neighbors(ui);
        let wts = graph.weights_of(ui);
        let mut row: Vec<(usize, usize)> = nbrs
            .iter()
            .zip(wts.iter())
            .map(|(&v, &w)| (analysis.pos[v as usize] as usize, w.max(0) as usize))
            .collect();
        row.sort_unstable_by_key(|&(c, _)| c);
        direct_rows.push(row);
        row_comp.push(analysis.comp_of[ui]);
    }

    let mut fan_out = vec![0usize; n_mods];
    let mut fan_in = vec![0usize; n_mods];
    for (u, fo) in fan_out.iter_mut().enumerate() {
        let nbrs = graph.neighbors(u);
        *fo = nbrs.len();
        for &v in nbrs {
            fan_in[v as usize] += 1;
        }
    }
    let instability: Vec<f64> = (0..n_mods)
        .map(|u| {
            let deg = fan_in[u] + fan_out[u];
            if deg > 0 {
                (fan_out[u] as f64) / (deg as f64)
            } else {
                0.0
            }
        })
        .collect();

    let mut ann = annotate_edges(
        dedup_edges,
        &AnnotateInputs {
            graph_index: &graph_index,
            pos: &analysis.pos,
            mod_to_scc: &mod_to_scc,
            fan_in: &fan_in,
            fan_out: &fan_out,
            instability: &instability,
        },
    );

    let mut largest_scc_id: Option<usize> = None;
    let mut largest_scc_len = 0usize;
    for (i, comp) in cycle_sccs.iter().enumerate() {
        if largest_scc_id.is_none() || comp.len() > largest_scc_len {
            largest_scc_id = Some(i);
            largest_scc_len = comp.len();
        }
    }

    let dep_counts: Vec<usize> = (0..analysis.sccs.len())
        .map(|cid| popcount_slice(analysis.dep_masks.row(cid)).saturating_sub(1))
        .collect();
    let rdep_counts: Vec<usize> = (0..analysis.sccs.len())
        .map(|cid| popcount_slice(analysis.rdep_masks.row(cid)).saturating_sub(1))
        .collect();

    let eval_one_mod = |u: u32| {
        let ui = u as usize;
        let mod_name = &graph_names[ui];
        let cid = analysis.comp_of[ui];
        let files_slice = mod_files.get(mod_name.as_str()).map(Vec::as_slice).unwrap_or(&[]);
        let (mm, is_sh, is_gd) = compute_single_module_metric(&ModuleEvalInputs {
            mod_id: mod_name,
            files: files_slice,
            trans_dependents: rdep_counts[cid],
            trans_deps: dep_counts[cid],
            n_mods,
            ca: fan_in[ui],
            ce: fan_out[ui],
            instab: instability[ui],
            scc_id: mod_to_scc.get(mod_name).copied(),
            largest_scc_id,
            cycle_sccs: &cycle_sccs,
            layer: analysis.node_layer[ui] as usize,
        });
        (mod_name.clone(), mm, is_sh, is_gd)
    };
    let computed: Vec<(String, ModuleMetrics, bool, bool)> = if n_mods >= 512 {
        use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};
        analysis.order.par_iter().map(|&u| eval_one_mod(u)).collect()
    } else {
        analysis.order.iter().map(|&u| eval_one_mod(u)).collect()
    };

    let mut modules_metrics: HashMap<String, ModuleMetrics> = HashMap::with_capacity(n_mods);
    let mut shallow_set: BTreeSet<String> = BTreeSet::new();
    let mut zone_pain = 0usize;
    let mut zone_useless = 0usize;
    let mut shallow_count = 0usize;
    let mut god_count = 0usize;
    let mut total_smells = 0usize;
    let mut main_seq_distances: Vec<f64> = Vec::with_capacity(n_mods);

    for (mod_name, mm, is_sh, is_gd) in computed {
        total_smells += mm.smell_count;
        if mm.fan_in + mm.fan_out > 0 {
            main_seq_distances.push(mm.main_seq_distance);
        }
        if mm.zone == "zone-of-pain" {
            zone_pain += 1;
        } else if mm.zone == "zone-of-uselessness" {
            zone_useless += 1;
        }
        if is_sh {
            shallow_count += 1;
            shallow_set.insert(mod_name.clone());
        }
        if is_gd {
            god_count += 1;
        }
        modules_metrics.insert(mod_name, mm);
    }

    let coupled_blocks = build_coupled_blocks(
        &cycle_sccs,
        &modules_metrics,
        &mut ann.upper_by_scc,
        &ann.internal_by_scc,
    );
    let total_edges = ann.annotated.len();
    let classification = if ann.upper_count > 0 || !coupled_blocks.is_empty() {
        "COUPLED"
    } else if total_edges == 0 {
        "UNCOUPLED"
    } else {
        "DECOUPLED"
    };
    let modules_in_cycles: usize = coupled_blocks.iter().map(|cb| cb.modules.len()).sum();
    let core_size = largest_scc_id.map(|id| cycle_sccs[id].len()).unwrap_or(0);
    let hotspot_count = modules_metrics
        .values()
        .filter(|mm| {
            mm.pain_score >= 14.0
                && (mm.cyclomatic_complexity >= 80 || mm.loc >= 500 || mm.scc_id.is_some())
        })
        .count();

    let (health, grade) = score_and_grade(&ScoreInputs {
        n_mods,
        modules_in_cycles,
        upper_count: ann.upper_count,
        propagation_cost: analysis.propagation_cost,
        sdp_count: ann.sdp_count,
        zone_pain_count: zone_pain,
        shallow_count,
        god_count,
        total_smells,
    });

    let avg_msd = if main_seq_distances.is_empty() {
        0.0
    } else {
        let sum: f64 = main_seq_distances.iter().sum();
        round_py(sum / (main_seq_distances.len() as f64), 4)
    };

    let summary = DsmSummary {
        total_files: source_files.len(),
        total_modules: n_mods,
        total_loc,
        total_edges,
        languages: lang_counts,
        granularity: granularity.to_string(),
        matrix_classification: classification.to_string(),
        scc_count: coupled_blocks.len(),
        modules_in_cycles,
        core_ratio: if n_mods > 0 {
            round_py((core_size as f64) / (n_mods as f64), 4)
        } else {
            0.0
        },
        upper_triangle_edges: ann.upper_count,
        feedback_ratio: if total_edges > 0 {
            round_py((ann.upper_count as f64) / (total_edges as f64), 4)
        } else {
            0.0
        },
        propagation_cost: analysis.propagation_cost,
        direct_density: if n_mods > 1 {
            round_py((total_edges as f64) / ((n_mods * (n_mods - 1)) as f64), 4)
        } else {
            0.0
        },
        sdp_violations: ann.sdp_count,
        avg_main_seq_distance: avg_msd,
        zone_of_pain_count: zone_pain,
        zone_of_uselessness_count: zone_useless,
        shallow_modules: shallow_count,
        god_modules: god_count,
        smell_count: total_smells,
        hotspot_count,
        health_score: health,
        grade,
    };

    DsmEvaluation {
        ordered_modules,
        direct_rows,
        row_comp,
        modules: modules_metrics,
        edges: ann.annotated,
        coupled_blocks,
        summary,
        graph_names,
        graph_index,
        graph,
        analysis,
        shallow_modules: shallow_set,
    }
}
