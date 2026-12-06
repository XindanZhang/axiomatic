//! Axis 1: MIT Axiomatic Design (Nam Pyo Suh) exact FR x DP verifier & code penetration engine (`axiomatic_math.py`).

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::csr::CsrDigraph;
use crate::frdp_types::{
    AxiomaticVerdict, FrDpMatrixSpec, HiddenCouplingFinding, MatrixAnalysis,
};
use crate::rounding::round_py;
use crate::scan_types::ScanResult;
use crate::scc::{condense, order_members, tarjan_scc};

fn kuhn_dfs(
    fr: &str,
    adj: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
    match_dp: &mut HashMap<String, String>,
) -> bool {
    if let Some(dps) = adj.get(fr) {
        for dp in dps {
            if !visited.insert(dp.clone()) {
                continue;
            }
            let can_assign = match match_dp.get(dp).cloned() {
                None => true,
                Some(prev_fr) => kuhn_dfs(&prev_fr, adj, visited, match_dp),
            };
            if can_assign {
                match_dp.insert(dp.clone(), fr.to_string());
                return true;
            }
        }
    }
    false
}

fn max_bipartite_matching(
    fr_ids: &[String],
    adj: &HashMap<String, Vec<String>>,
) -> (HashMap<String, String>, HashMap<String, String>) {
    let mut match_dp: HashMap<String, String> = HashMap::new();
    for fr in fr_ids {
        let mut visited = HashSet::new();
        kuhn_dfs(fr, adj, &mut visited, &mut match_dp);
    }
    let match_fr: HashMap<String, String> = match_dp
        .iter()
        .map(|(dp, fr)| (fr.clone(), dp.clone()))
        .collect();
    (match_fr, match_dp)
}

fn find_hall_deficiency(
    fr_ids: &[String],
    adj: &HashMap<String, Vec<String>>,
    match_fr: &HashMap<String, String>,
    match_dp: &HashMap<String, String>,
) -> Vec<String> {
    let unmatched: Vec<String> = fr_ids
        .iter()
        .filter(|fr| !match_fr.contains_key(*fr))
        .cloned()
        .collect();
    if unmatched.is_empty() {
        return Vec::new();
    }
    let mut seen_fr: HashSet<String> = unmatched.iter().cloned().collect();
    let mut seen_dp: HashSet<String> = HashSet::new();
    let mut q: VecDeque<String> = unmatched.into_iter().collect();
    while let Some(fr) = q.pop_front() {
        if let Some(dps) = adj.get(&fr) {
            for dp in dps {
                if !seen_dp.insert(dp.clone()) {
                    continue;
                }
                if let Some(owner) = match_dp.get(dp) {
                    if seen_fr.insert(owner.clone()) {
                        q.push_back(owner.clone());
                    }
                }
            }
        }
    }
    fr_ids
        .iter()
        .filter(|fr| seen_fr.contains(*fr))
        .cloned()
        .collect()
}

fn compute_reangularity_semangularity(
    ordered_frs: &[String],
    ordered_dps: &[String],
    weights: &HashMap<(String, String), f64>,
) -> (Option<f64>, Option<f64>) {
    let n = ordered_frs.len();
    if n == 0 || n != ordered_dps.len() {
        return (None, None);
    }
    let cols: Vec<Vec<f64>> = (0..n)
        .map(|c| {
            (0..n)
                .map(|r| {
                    weights
                        .get(&(ordered_frs[r].clone(), ordered_dps[c].clone()))
                        .copied()
                        .unwrap_or(0.0)
                })
                .collect()
        })
        .collect();
    let norms: Vec<f64> = cols
        .iter()
        .map(|col| col.iter().map(|&v| v * v).sum::<f64>().sqrt())
        .collect();
    if norms.contains(&0.0) {
        return (Some(0.0), Some(0.0));
    }

    let mut r_val = 1.0f64;
    for i in 0..n.saturating_sub(1) {
        for j in (i + 1)..n {
            let dot: f64 = (0..n).map(|k| cols[i][k] * cols[j][k]).sum();
            let denom = norms[i] * norms[i] * norms[j] * norms[j];
            let cos_sq = ((dot * dot) / denom).min(1.0);
            r_val *= (1.0 - cos_sq).max(0.0).sqrt();
        }
    }
    let mut s_val = 1.0f64;
    for j in 0..n {
        s_val *= cols[j][j].abs() / norms[j];
    }
    (Some(round_py(r_val, 4)), Some(round_py(s_val, 4)))
}

type PeelResult = (
    Vec<(String, String)>,
    Vec<(String, String)>,
    BTreeSet<String>,
    BTreeSet<String>,
);

fn peel_lower_triangular(
    frs: &[String],
    dps: &[String],
    fr_to_dps: &HashMap<String, Vec<String>>,
    dp_to_frs: &HashMap<String, Vec<String>>,
) -> PeelResult {
    let mut rem_frs: BTreeSet<String> = frs.iter().cloned().collect();
    let mut rem_dps: BTreeSet<String> = dps.iter().cloned().collect();
    let mut prefix: Vec<(String, String)> = Vec::new();
    let mut suffix: Vec<(String, String)> = Vec::new();

    while !rem_frs.is_empty() {
        let mut peeled_fr: Option<(String, String)> = None;
        for fr in &rem_frs {
            let cands: Vec<&String> = fr_to_dps[fr]
                .iter()
                .filter(|dp| rem_dps.contains(*dp))
                .collect();
            if cands.len() == 1 {
                peeled_fr = Some((fr.clone(), cands[0].clone()));
                break;
            }
        }
        if let Some((fr, dp)) = peeled_fr {
            rem_frs.remove(&fr);
            rem_dps.remove(&dp);
            prefix.push((fr, dp));
            continue;
        }
        let mut peeled_dp: Option<(String, String)> = None;
        for dp in &rem_dps {
            let cands: Vec<&String> = dp_to_frs[dp]
                .iter()
                .filter(|fr| rem_frs.contains(*fr))
                .collect();
            if cands.len() == 1 {
                peeled_dp = Some((cands[0].clone(), dp.clone()));
                break;
            }
        }
        if let Some((fr, dp)) = peeled_dp {
            rem_frs.remove(&fr);
            rem_dps.remove(&dp);
            suffix.push((fr, dp));
        } else {
            break;
        }
    }
    suffix.reverse();
    (prefix, suffix, rem_frs, rem_dps)
}

type SubblockList = Vec<(Vec<String>, Vec<String>)>;

fn decompose_coupled_core(
    rem_frs: &BTreeSet<String>,
    rem_dps: &BTreeSet<String>,
    fr_to_dps: &HashMap<String, Vec<String>>,
) -> (Vec<(String, String)>, SubblockList, Vec<String>) {
    if rem_frs.is_empty() {
        return (Vec::new(), Vec::new(), rem_dps.iter().cloned().collect());
    }
    let pair_nodes: Vec<String> = rem_frs.iter().cloned().collect();
    let mut sub_adj: HashMap<String, Vec<String>> = HashMap::with_capacity(pair_nodes.len());
    for fr in &pair_nodes {
        sub_adj.insert(
            fr.clone(),
            fr_to_dps[fr]
                .iter()
                .filter(|dp| rem_dps.contains(*dp))
                .cloned()
                .collect(),
        );
    }
    let (sub_m_fr, _) = max_bipartite_matching(&pair_nodes, &sub_adj);
    let mut dp_owner: HashMap<String, usize> = HashMap::with_capacity(pair_nodes.len());
    for (idx, fr) in pair_nodes.iter().enumerate() {
        if let Some(dp) = sub_m_fr.get(fr) {
            dp_owner.insert(dp.clone(), idx);
        }
    }
    let extra_dps: Vec<String> = rem_dps
        .iter()
        .filter(|dp| !dp_owner.contains_key(*dp))
        .cloned()
        .collect();

    let mut edges: Vec<(u32, u32, i64)> = Vec::new();
    for (i, fr_i) in pair_nodes.iter().enumerate() {
        for dp_j in &sub_adj[fr_i] {
            if let Some(&j) = dp_owner.get(dp_j) {
                if i != j {
                    edges.push((i as u32, j as u32, 1));
                }
            }
        }
    }
    let g = CsrDigraph::from_edges(pair_nodes.len(), &edges);
    let sccs = tarjan_scc(&g);
    let cond = condense(&g, &sccs);

    let mut middle_pairs = Vec::with_capacity(pair_nodes.len());
    let mut coupled_subblocks: SubblockList = Vec::new();
    for &cid in &cond.ordered_cids {
        let comp = &sccs[cid];
        let ordered = if comp.len() >= 2 {
            order_members(&g, comp)
        } else {
            comp.clone()
        };
        if ordered.len() >= 2 {
            let b_frs: Vec<String> = ordered.iter().map(|&u| pair_nodes[u as usize].clone()).collect();
            let b_dps: Vec<String> = b_frs.iter().map(|f| sub_m_fr[f].clone()).collect();
            coupled_subblocks.push((b_frs, b_dps));
        }
        for u in ordered {
            let fr = &pair_nodes[u as usize];
            middle_pairs.push((fr.clone(), sub_m_fr[fr].clone()));
        }
    }
    (middle_pairs, coupled_subblocks, extra_dps)
}

fn build_binary_matrix(
    ordered_frs: &[String],
    ordered_dps: &[String],
    active_edges: &HashMap<(String, String), f64>,
) -> (Vec<Vec<u8>>, Vec<(String, String)>, usize) {
    let m = ordered_frs.len();
    let n = ordered_dps.len();
    let mut mat = Vec::with_capacity(m);
    let mut upper = Vec::new();
    let mut off_ones = 0usize;
    for (r, fr) in ordered_frs.iter().enumerate() {
        let mut row = Vec::with_capacity(n);
        for (c, dp) in ordered_dps.iter().enumerate() {
            let v = u8::from(
                active_edges
                    .get(&(fr.clone(), dp.clone()))
                    .copied()
                    .unwrap_or(0.0)
                    != 0.0,
            );
            if v == 1 {
                if c > r {
                    upper.push((fr.clone(), dp.clone()));
                }
                if r != c {
                    off_ones += 1;
                }
            }
            row.push(v);
        }
        mat.push(row);
    }
    (mat, upper, off_ones)
}

/// Exact MIT Axiomatic Design triangularization & coupling classification (`axiomatic_math.analyze_fr_dp_matrix`).
pub fn analyze_fr_dp_matrix(
    fr_ids: &[String],
    dp_ids: &[String],
    active_edges: &HashMap<(String, String), f64>,
) -> MatrixAnalysis {
    let m = fr_ids.len();
    let n = dp_ids.len();
    let mut fr_to_dps: HashMap<String, Vec<String>> =
        fr_ids.iter().map(|f| (f.clone(), Vec::new())).collect();
    let mut dp_to_frs: HashMap<String, Vec<String>> =
        dp_ids.iter().map(|d| (d.clone(), Vec::new())).collect();
    for ((fr, dp), &w) in active_edges {
        if w != 0.0 && fr_to_dps.contains_key(fr) && dp_to_frs.contains_key(dp) {
            fr_to_dps.get_mut(fr).expect("exists").push(dp.clone());
            dp_to_frs.get_mut(dp).expect("exists").push(fr.clone());
        }
    }
    let dp_deg: HashMap<String, usize> = dp_to_frs.iter().map(|(k, v)| (k.clone(), v.len())).collect();
    for dps in fr_to_dps.values_mut() {
        dps.sort_by(|a, b| dp_deg[a].cmp(&dp_deg[b]).then_with(|| a.cmp(b)));
    }
    for frs in dp_to_frs.values_mut() {
        frs.sort();
    }

    let unmapped_frs: Vec<String> = fr_ids
        .iter()
        .filter(|f| fr_to_dps[*f].is_empty())
        .cloned()
        .collect();
    let unused_dps: Vec<String> = dp_ids
        .iter()
        .filter(|d| dp_to_frs[*d].is_empty())
        .cloned()
        .collect();
    let (match_fr, match_dp) = max_bipartite_matching(fr_ids, &fr_to_dps);

    if !unmapped_frs.is_empty() || m > n || match_fr.len() < m {
        let hall_set = find_hall_deficiency(fr_ids, &fr_to_dps, &match_fr, &match_dp);
        let mut ordered_frs: Vec<String> = fr_ids
            .iter()
            .filter(|f| match_fr.contains_key(*f))
            .cloned()
            .collect();
        ordered_frs.extend(fr_ids.iter().filter(|f| !match_fr.contains_key(*f)).cloned());

        let mut ordered_dps: Vec<String> = fr_ids
            .iter()
            .filter_map(|f| match_fr.get(f).cloned())
            .collect();
        ordered_dps.extend(dp_ids.iter().filter(|d| !match_dp.contains_key(*d)).cloned());

        let (mat, upper, off_ones) = build_binary_matrix(&ordered_frs, &ordered_dps, active_edges);
        let subblocks = if hall_set.is_empty() {
            Vec::new()
        } else {
            let hall_dps: Vec<String> = hall_set
                .iter()
                .flat_map(|f| fr_to_dps[f].iter().cloned())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            vec![(hall_set.clone(), hall_dps)]
        };
        let denom = (m * n).saturating_sub(m.min(n)).max(1);
        return MatrixAnalysis {
            classification: if unmapped_frs.is_empty() {
                "UNDER_DETERMINED"
            } else {
                "INCOMPLETE"
            }
            .to_string(),
            is_lower_triangular: false,
            is_diagonal: false,
            ordered_fr_ids: ordered_frs,
            ordered_dp_ids: ordered_dps,
            matrix: mat,
            upper_triangle_entries: upper,
            coupled_subblocks: subblocks,
            unmapped_frs,
            unused_dps,
            reangularity: None,
            semangularity: None,
            off_diagonal_density: round_py((off_ones as f64) / (denom as f64), 4),
            implementation_order: Vec::new(),
            hall_deficiency: hall_set,
        };
    }

    let (prefix, suffix, rem_frs, rem_dps) =
        peel_lower_triangular(fr_ids, dp_ids, &fr_to_dps, &dp_to_frs);
    let (middle, coupled_subblocks, mut extra_dps) =
        decompose_coupled_core(&rem_frs, &rem_dps, &fr_to_dps);
    extra_dps.sort();

    let mut all_pairs = prefix;
    all_pairs.extend(middle);
    all_pairs.extend(suffix);

    let ordered_frs: Vec<String> = all_pairs.iter().map(|(f, _)| f.clone()).collect();
    let mut ordered_dps: Vec<String> = all_pairs.iter().map(|(_, d)| d.clone()).collect();
    ordered_dps.extend(extra_dps);

    let (mat, upper, off_ones) = build_binary_matrix(&ordered_frs, &ordered_dps, active_edges);
    let cm = ordered_frs.len();
    let cn = ordered_dps.len();
    let dp_pos: HashMap<&str, usize> = ordered_dps
        .iter()
        .enumerate()
        .map(|(i, d)| (d.as_str(), i))
        .collect();
    let core_upper_count = upper.iter().filter(|(_, d)| dp_pos[d.as_str()] < cm).count();
    let total_active_core: usize = mat[..cm]
        .iter()
        .flat_map(|row| row[..cm].iter())
        .map(|&v| v as usize)
        .sum();
    let extra_active: usize = mat[..cm]
        .iter()
        .flat_map(|row| row[cm..cn].iter())
        .map(|&v| v as usize)
        .sum();

    let is_lower_tri = core_upper_count == 0 && extra_active == 0 && coupled_subblocks.is_empty();
    let is_diag = is_lower_tri && total_active_core == cm && cn == cm;
    let classification = if cn > cm {
        if coupled_subblocks.is_empty() {
            "REDUNDANT"
        } else {
            "COUPLED"
        }
    } else if is_diag {
        "UNCOUPLED"
    } else if is_lower_tri {
        "DECOUPLED"
    } else {
        "COUPLED"
    };
    let (r_val, s_val) = if cm == cn {
        compute_reangularity_semangularity(&ordered_frs, &ordered_dps[..cm], active_edges)
    } else {
        (None, None)
    };
    let denom = (cm * cn).saturating_sub(cm.min(cn)).max(1);
    MatrixAnalysis {
        classification: classification.to_string(),
        is_lower_triangular: is_lower_tri,
        is_diagonal: is_diag,
        ordered_fr_ids: ordered_frs,
        ordered_dp_ids: ordered_dps,
        matrix: mat,
        upper_triangle_entries: upper,
        coupled_subblocks,
        unmapped_frs,
        unused_dps,
        reangularity: r_val,
        semangularity: s_val,
        off_diagonal_density: round_py((off_ones as f64) / (denom as f64), 4),
        implementation_order: if is_lower_tri { all_pairs } else { Vec::new() },
        hall_deficiency: Vec::new(),
    }
}

fn shortest_code_path(
    src_mods: &[String],
    dst_mods: &[String],
    adj: &HashMap<&str, Vec<&str>>,
) -> Vec<String> {
    let dst_set: HashSet<&str> = dst_mods.iter().map(String::as_str).collect();
    let mut q: VecDeque<(&str, Vec<String>)> = src_mods
        .iter()
        .map(|s| (s.as_str(), vec![s.clone()]))
        .collect();
    let mut visited: HashSet<&str> = src_mods.iter().map(String::as_str).collect();
    while let Some((u, path)) = q.pop_front() {
        if dst_set.contains(u) && path.len() >= 2 {
            return path;
        }
        if let Some(nbrs) = adj.get(u) {
            for &v in nbrs {
                if dst_set.contains(v) {
                    let mut out = path;
                    out.push(v.to_string());
                    return out;
                }
                if visited.insert(v) {
                    let mut next_p = path.clone();
                    next_p.push(v.to_string());
                    q.push_back((v, next_p));
                }
            }
        }
    }
    Vec::new()
}

fn compute_code_penetration(
    spec: &FrDpMatrixSpec,
    scan: &ScanResult,
    active_a: &HashMap<(String, String), f64>,
) -> (MatrixAnalysis, Vec<HiddenCouplingFinding>, Vec<String>) {
    let fr_ids: Vec<String> = spec.frs.iter().map(|f| f.id.clone()).collect();
    let dp_ids: Vec<String> = spec.dps.iter().map(|d| d.id.clone()).collect();
    let mod_idx: HashMap<&str, usize> = scan
        .ordered_modules
        .iter()
        .enumerate()
        .map(|(i, m)| (m.as_str(), i))
        .collect();

    let mut code_adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &scan.edges {
        code_adj
            .entry(e.source.as_str())
            .or_default()
            .push(e.target.as_str());
    }

    let mut dp_to_mods: HashMap<&str, Vec<String>> = HashMap::new();
    let mut unlinked_dps = Vec::new();
    for dp in &spec.dps {
        let mut matched: BTreeSet<String> = BTreeSet::new();
        for cm in &dp.code_modules {
            if mod_idx.contains_key(cm.as_str()) {
                matched.insert(cm.clone());
            } else {
                let prefix = format!("{cm}/");
                for m in &scan.ordered_modules {
                    if m.starts_with(&prefix) {
                        matched.insert(m.clone());
                    }
                }
            }
        }
        let list: Vec<String> = matched.into_iter().collect();
        if list.is_empty() {
            unlinked_dps.push(dp.id.clone());
        }
        dp_to_mods.insert(dp.id.as_str(), list);
    }

    let mut dp_reaches: HashMap<(&str, &str), Vec<String>> = HashMap::new();
    for dp_a in &dp_ids {
        let mods_a = &dp_to_mods[dp_a.as_str()];
        if mods_a.is_empty() {
            continue;
        }
        let set_a: HashSet<&str> = mods_a.iter().map(String::as_str).collect();
        let rows_a: Vec<&[u64]> = mods_a
            .iter()
            .map(|ma| {
                let r = mod_idx[ma.as_str()];
                scan.matrices.dep_masks.row(scan.matrices.row_comp[r])
            })
            .collect();
        for dp_b in &dp_ids {
            if dp_a == dp_b {
                continue;
            }
            let mods_b = &dp_to_mods[dp_b.as_str()];
            if mods_b.is_empty() {
                continue;
            }
            let mut shared: Vec<&str> = mods_b
                .iter()
                .map(String::as_str)
                .filter(|m| set_a.contains(m))
                .collect();
            shared.sort();
            if let Some(&first_shared) = shared.first() {
                dp_reaches.insert((dp_a.as_str(), dp_b.as_str()), vec![format!("shared:{first_shared}")]);
            } else {
                let reachable = rows_a.iter().any(|row| {
                    mods_b.iter().any(|mb| {
                        let col = mod_idx[mb.as_str()];
                        ((row[col >> 6] >> (col & 63)) & 1) != 0
                    })
                });
                if reachable {
                    let path = shortest_code_path(mods_a, mods_b, &code_adj);
                    dp_reaches.insert((dp_a.as_str(), dp_b.as_str()), path);
                }
            }
        }
    }

    let mut active_eff: HashMap<(String, String), f64> = active_a
        .iter()
        .filter(|(_, &w)| w != 0.0)
        .map(|(k, _)| (k.clone(), 1.0))
        .collect();
    let mut hidden = Vec::new();
    for fr in &fr_ids {
        let direct_dps: Vec<&String> = dp_ids
            .iter()
            .filter(|dp| active_a.get(&(fr.clone(), (*dp).clone())).copied().unwrap_or(0.0) != 0.0)
            .collect();
        for dp_a in &direct_dps {
            for dp_b in &dp_ids {
                if *dp_a != dp_b {
                    if let Some(path) = dp_reaches.get(&(dp_a.as_str(), dp_b.as_str())) {
                        let key = (fr.clone(), dp_b.clone());
                        if active_eff.get(&key).copied().unwrap_or(0.0) == 0.0 {
                            active_eff.insert(key, 1.0);
                            hidden.push(HiddenCouplingFinding {
                                fr_id: fr.clone(),
                                dp_id: dp_b.clone(),
                                via_dp_id: (*dp_a).clone(),
                                code_path: path.clone(),
                            });
                        }
                    }
                }
            }
        }
    }

    let eff = analyze_fr_dp_matrix(&fr_ids, &dp_ids, &active_eff);
    (eff, hidden, unlinked_dps)
}

fn build_verdict_recommendations(
    conceptual: &MatrixAnalysis,
    effective: Option<&MatrixAnalysis>,
    hidden_findings: &[HiddenCouplingFinding],
    unlinked_dps: &[String],
) -> Vec<String> {
    let mut recs = Vec::new();
    let target = effective.unwrap_or(conceptual);

    match target.classification.as_str() {
        "UNCOUPLED" => recs.push(
            "Design satisfies MIT Axiom 1 maximally (Diagonal / Uncoupled): each FR can evolve independently."
                .to_string(),
        ),
        "DECOUPLED" => {
            let seq: Vec<String> = target
                .implementation_order
                .iter()
                .map(|(fr, dp)| format!("{fr}({dp})"))
                .collect();
            recs.push(format!(
                "Design satisfies MIT Axiom 1 (Lower-Triangular / Decoupled). Implement/modify strictly in sequence: {}.",
                seq.join(" -> ")
            ));
        }
        "UNDER_DETERMINED" => recs.push(format!(
            "Structural Coupling (Suh Theorem 4): fewer independent DPs than FRs (Hall deficiency: {}). Introduce new orthogonal DP(s) / split overloaded God modules so each FR has a dedicated control knob.",
            target.hall_deficiency.join(", ")
        )),
        "INCOMPLETE" => recs.push(format!(
            "Unmapped FRs have no implementing DP: {}.",
            target.unmapped_frs.join(", ")
        )),
        "REDUNDANT" => {
            let unused = if target.unused_dps.is_empty() {
                "none".to_string()
            } else {
                target.unused_dps.join(", ")
            };
            recs.push(format!(
                "Redundant design (more DPs than FRs; unused: {unused}). Prune unused DPs or consolidate to minimize Axiom 2 information content."
            ));
        }
        _ => {
            for (idx, (b_frs, b_dps)) in target.coupled_subblocks.iter().enumerate() {
                recs.push(format!(
                    "Coupled Pirate-Ship Block #{}: FRs [{}] are mutually tangled with DPs [{}]. Decouple by introducing an explicit Design Rule (interface/protocol), inverting the upper-triangle edge, or splitting shared state.",
                    idx + 1,
                    b_frs.join(", "),
                    b_dps.join(", ")
                ));
            }
        }
    }

    if let Some(eff) = effective {
        if conceptual.is_lower_triangular && !eff.is_lower_triangular {
            recs.insert(
                0,
                "CRITICAL REALITY GAP: Your conceptual [A] looked lower-triangular, but real code imports turn [A_eff] = A*(I+D)* into a COUPLED design! Break the code-level hidden coupling paths listed below."
                    .to_string(),
            );
        }
    }
    if !hidden_findings.is_empty() {
        recs.push(format!(
            "Code penetration exposed {} hidden transitive FR->DP coupling(s) omitted from conceptual [A].",
            hidden_findings.len()
        ));
    }
    if !unlinked_dps.is_empty() {
        recs.push(format!(
            "DPs not linked to any scanned code module ({}): add `code_modules` paths for full ground-truth verification.",
            unlinked_dps.join(", ")
        ));
    }
    recs
}

/// Verify conceptual `[A]` and (when `scan` is provided) effective `[A_eff] = bool(A * (I+D)*)`.
pub fn verify_axiomatic_design(spec: &FrDpMatrixSpec, scan: Option<&ScanResult>) -> AxiomaticVerdict {
    let mut active_a: HashMap<(String, String), f64> = HashMap::new();
    for c in &spec.cells {
        *active_a
            .entry((c.fr_id.clone(), c.dp_id.clone()))
            .or_insert(0.0) += c.weight;
    }
    let fr_ids: Vec<String> = spec.frs.iter().map(|f| f.id.clone()).collect();
    let dp_ids: Vec<String> = spec.dps.iter().map(|d| d.id.clone()).collect();
    let conceptual = analyze_fr_dp_matrix(&fr_ids, &dp_ids, &active_a);

    let (effective, hidden_findings, unlinked_dps) = match scan {
        Some(sc) => {
            let (eff, hid, unl) = compute_code_penetration(spec, sc, &active_a);
            (Some(eff), hid, unl)
        }
        None => (None, Vec::new(), Vec::new()),
    };
    let recommendations = build_verdict_recommendations(
        &conceptual,
        effective.as_ref(),
        &hidden_findings,
        &unlinked_dps,
    );
    AxiomaticVerdict {
        project: spec.project.clone(),
        conceptual,
        effective,
        hidden_couplings: hidden_findings,
        unlinked_dps,
        recommendations,
    }
}
