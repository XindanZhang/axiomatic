//! Rich ANSI terminal renderers for ScanResult, AxiomaticVerdict, and ScanDiff (`render_terminal.py`).

use std::collections::HashSet;

use crate::dsm_types::ModuleMetrics;
use crate::frdp_types::{AxiomaticVerdict, MatrixAnalysis};
use crate::rounding::{fmt_py_float, fmt_with_commas};
use crate::scan_types::{ScanDiff, ScanResult};

struct Palette {
    reset: &'static str,
    bold: &'static str,
    dim: &'static str,
    red: &'static str,
    bright_red: &'static str,
    green: &'static str,
    yellow: &'static str,
    cyan: &'static str,
}

impl Palette {
    fn new(enabled: bool) -> Self {
        if enabled {
            Self {
                reset: "\x1b[0m",
                bold: "\x1b[1m",
                dim: "\x1b[2m",
                red: "\x1b[31m",
                bright_red: "\x1b[91m",
                green: "\x1b[32m",
                yellow: "\x1b[33m",
                cyan: "\x1b[36m",
            }
        } else {
            Self {
                reset: "",
                bold: "",
                dim: "",
                red: "",
                bright_red: "",
                green: "",
                yellow: "",
                cyan: "",
            }
        }
    }
}

fn class_badge(cls: &str, c: &Palette) -> String {
    match cls {
        "UNCOUPLED" => format!("{}{}UNCOUPLED (Diagonal){}", c.bold, c.green, c.reset),
        "DECOUPLED" => format!("{}{}DECOUPLED (Lower-Triangular){}", c.bold, c.cyan, c.reset),
        "COUPLED" => format!("{}{}COUPLED (Pirate Ship!){}", c.bold, c.bright_red, c.reset),
        _ => format!("{}{}{cls}{}", c.bold, c.yellow, c.reset),
    }
}

fn sev_badge(sev: &str, c: &Palette) -> String {
    match sev {
        "critical" => format!("{}{}[CRIT]{}", c.bold, c.bright_red, c.reset),
        "high" => format!("{}{}[HIGH]{}", c.bold, c.red, c.reset),
        "medium" => format!("{}[MED ]{}", c.yellow, c.reset),
        _ => format!("{}[LOW ]{}", c.dim, c.reset),
    }
}

fn direct_weight(result: &ScanResult, r: usize, c: usize) -> usize {
    let row = &result.matrices.direct_rows[r];
    row.binary_search_by_key(&c, |&(col, _)| col)
        .map(|idx| row[idx].1)
        .unwrap_or(0)
}

fn truncate_left(s: &str, max_w: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_w {
        return s.to_string();
    }
    let keep = max_w.saturating_sub(3);
    let tail: String = chars[chars.len() - keep..].iter().collect();
    format!("...{tail}")
}

fn render_dsm_ascii(result: &ScanResult, c: &Palette, max_modules: usize) -> Vec<String> {
    let mods = &result.ordered_modules;
    if mods.is_empty() {
        return vec![format!("{}(no modules discovered){}", c.dim, c.reset)];
    }

    let (kept_indices, note) = if mods.len() > max_modules {
        let mut priority_set: HashSet<&str> = HashSet::new();
        for cb in &result.coupled_blocks {
            for m in &cb.modules {
                priority_set.insert(m.as_str());
            }
        }
        let mut ranked: Vec<&String> = mods.iter().collect();
        ranked.sort_by(|a, b| {
            let ap = u8::from(!priority_set.contains(a.as_str()));
            let bp = u8::from(!priority_set.contains(b.as_str()));
            let am = &result.modules[*a];
            let bm = &result.modules[*b];
            ap.cmp(&bp)
                .then_with(|| bm.pain_score.total_cmp(&am.pain_score))
                .then_with(|| (bm.fan_in + bm.fan_out).cmp(&(am.fan_in + am.fan_out)))
        });
        ranked.truncate(max_modules);
        let keep: HashSet<&str> = ranked.into_iter().map(String::as_str).collect();
        let idxs: Vec<usize> = mods
            .iter()
            .enumerate()
            .filter(|(_, m)| keep.contains(m.as_str()))
            .map(|(i, _)| i)
            .collect();
        let note = format!(
            " (showing {} of {} most significant modules; use --json-out for full matrix)",
            idxs.len(),
            result.summary.total_modules.max(mods.len())
        );
        (idxs, note)
    } else if mods.len() < result.summary.total_modules {
        let note = format!(
            " (showing {} of {} most significant modules; use --json-out for full matrix)",
            mods.len(),
            result.summary.total_modules
        );
        ((0..mods.len()).collect(), note)
    } else {
        ((0..mods.len()).collect(), String::new())
    };

    let mut lines = Vec::new();
    lines.push(format!(
        "{}DSM Matrix (DP x DP \u{2014} rows depend on columns){}{}{note}{}",
        c.bold, c.reset, c.dim, c.reset
    ));
    lines.push(format!(
        "  Legend: {}\u{25a0}{} diagonal   {}\u{25cf}{} lower-tri (ok)   {}\u{25b2}{} upper-tri (pirate-ship feedback!)",
        c.dim, c.reset, c.cyan, c.reset, c.bright_red, c.reset
    ));

    let k = kept_indices.len();
    let max_len = kept_indices
        .iter()
        .map(|&i| mods[i].chars().count())
        .max()
        .unwrap_or(0);
    let label_w = (max_len + 1).min(28);
    let header_nums: Vec<String> = (1..=k).map(|n| format!("{:2}", n % 100)).collect();
    let pad = " ".repeat(label_w + 4);
    lines.push(format!("  {pad} {}{}{}", c.dim, header_nums.join(" "), c.reset));

    for (row_pos, &orig_r) in kept_indices.iter().enumerate() {
        let m_r = &mods[orig_r];
        let short_name = truncate_left(m_r, label_w);
        let mut cells = Vec::with_capacity(k);
        for (col_pos, &orig_c) in kept_indices.iter().enumerate() {
            let w = direct_weight(result, orig_r, orig_c);
            if orig_r == orig_c {
                cells.push(format!("{} \u{25a0}{}", c.dim, c.reset));
            } else if w > 0 {
                if row_pos < col_pos {
                    cells.push(format!("{}{} \u{25b2}{}", c.bold, c.bright_red, c.reset));
                } else {
                    cells.push(format!("{} \u{25cf}{}", c.cyan, c.reset));
                }
            } else {
                cells.push(format!("{} \u{00b7}{}", c.dim, c.reset));
            }
        }
        let scc_tag = if result.modules[m_r].scc_id.is_some() {
            format!("{}*{}", c.bright_red, c.reset)
        } else {
            " ".to_string()
        };
        lines.push(format!(
            "  {:2}{scc_tag} {short_name:<label_w$} {}",
            row_pos + 1,
            cells.join(" ")
        ));
    }
    lines
}

fn render_cut_sections(result: &ScanResult, c: &Palette) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(plan) = &result.zero_cycle_plan {
        if !plan.steps.is_empty() {
            let quality = if plan.proven_optimal {
                format!("{}{}proven optimal{}", c.bold, c.green, c.reset)
            } else {
                format!(
                    "{}optimum >= {} (gap <= {}){}",
                    c.yellow,
                    plan.cut_weight_lower_bound,
                    plan.total_cut_weight.saturating_sub(plan.cut_weight_lower_bound),
                    c.reset
                )
            };
            out.push(format!(
                "{}Zero-Cycle Minimal Cut Roadmap{} \u{2014} {}{}{} cut(s) reach 0 cycles{} (weight {} site(s), {quality})",
                c.bold, c.reset, c.bold, c.green, plan.cuts.len(), c.reset, plan.total_cut_weight
            ));
            let suffix = if plan.steps.len() < plan.cuts.len() {
                format!(
                    "  {}(first {} cut(s) shown; all in --json-out){}",
                    c.dim, plan.steps.len(), c.reset
                )
            } else {
                String::new()
            };
            out.push(format!(
                "  Full plan: SCCs {} -> {}0{} \u{00b7} Cyclic mods {} -> {}0{} \u{00b7} Propagation Cost {:.1}% -> {}{:.1}%{}{suffix}",
                plan.initial_sccs,
                c.green,
                c.reset,
                plan.initial_cyclic_modules,
                c.green,
                c.reset,
                plan.initial_propagation_cost * 100.0,
                c.green,
                plan.final_propagation_cost * 100.0,
                c.reset
            ));
            for (idx, step) in plan.steps.iter().enumerate() {
                out.push(format!(
                    "  {}Step {}{} Break {}{} -> {}{} ({} site(s))  {}[SCCs {}->{}, Cyclic {}->{}, PC {:.1}%->{:.1}%]{}",
                    c.cyan,
                    idx + 1,
                    c.reset,
                    c.bold,
                    step.edge_source,
                    step.edge_target,
                    c.reset,
                    step.edge_weight,
                    c.dim,
                    step.sccs_before,
                    step.sccs_after,
                    step.modules_in_cycles_before,
                    step.modules_in_cycles_after,
                    step.propagation_cost_before * 100.0,
                    step.propagation_cost_after * 100.0,
                    c.reset
                ));
                if let Some(ev) = step.evidences.first() {
                    out.push(format!(
                        "         {}at {}:{} (`{}`){}",
                        c.dim, ev.source_file, ev.line, ev.raw_import, c.reset
                    ));
                }
            }
            out.push(String::new());
        }
    }

    if !result.what_if_cuts.is_empty() {
        out.push(format!(
            "{}What-If Highest-Leverage Cycle Cuts (Simulated){}",
            c.bold, c.reset
        ));
        for (idx, cut) in result.what_if_cuts.iter().take(5).enumerate() {
            out.push(format!(
                "  {}#{}{} Cut {}{} -> {}{} ({} site(s)): PC {:.1}% -> {}{:.1}%{} ({:+.1}%), Cyclic mods {}->{}, SCCs {}->{}, Upper {}->{}",
                c.cyan,
                idx + 1,
                c.reset,
                c.bold,
                cut.edge_source,
                cut.edge_target,
                c.reset,
                cut.edge_weight,
                cut.propagation_cost_before * 100.0,
                c.green,
                cut.propagation_cost_after * 100.0,
                c.reset,
                (-cut.propagation_cost_delta) * 100.0,
                cut.modules_in_cycles_before,
                cut.modules_in_cycles_after,
                cut.sccs_before,
                cut.sccs_after,
                cut.upper_edges_before,
                cut.upper_edges_after
            ));
            for ev in cut.evidences.iter().take(2) {
                out.push(format!(
                    "       {}at {}:{} (`{}`){}",
                    c.dim, ev.source_file, ev.line, ev.raw_import, c.reset
                ));
            }
        }
        out.push(String::new());
    }
    out
}

fn render_hotspots_and_playbook(result: &ScanResult, c: &Palette, max_actions: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut top_mods: Vec<&ModuleMetrics> = result
        .ordered_modules
        .iter()
        .filter_map(|m| result.modules.get(m))
        .collect();
    top_mods.sort_by(|a, b| b.pain_score.total_cmp(&a.pain_score));
    top_mods.truncate(8);

    if !top_mods.is_empty() {
        out.push(format!(
            "{}Top Modules by Structural Pain Score (Complexity x Blast Radius){}",
            c.bold, c.reset
        ));
        out.push(format!(
            "  {}{:<28} {:>6} {:<10} {:>7} {:>5} {:>5} {:>5} {:>6} {:>6}{}",
            c.dim, "Module", "Pain", "Role", "Ca/Ce", "Blast", "I", "CC", "Depth", "LOC", c.reset
        ));
        for mm in top_mods {
            let name = truncate_left(&mm.module_id, 28);
            let p_col = if mm.pain_score >= 16.0 {
                c.bright_red
            } else if mm.pain_score >= 10.0 {
                c.yellow
            } else {
                c.dim
            };
            out.push(format!(
                "  {name:<28} {p_col}{:6.1}{} {:<10} {:>3}/{:<3} {:>5} {:5.2} {:>5} {:6.1} {:>6}",
                mm.pain_score,
                c.reset,
                mm.role,
                mm.fan_in,
                mm.fan_out,
                mm.transitive_dependents,
                mm.instability,
                mm.cyclomatic_complexity,
                mm.depth_score,
                mm.loc
            ));
        }
        out.push(String::new());
    }

    if !result.actions.is_empty() {
        out.push(format!(
            "{}Prioritized First-Principles Optimization Playbook ({} action(s)){}",
            c.bold,
            result.actions.len(),
            c.reset
        ));
        for act in result.actions.iter().take(max_actions) {
            out.push(format!(
                "  {}P{}{} {} {}{}{} {}[{} \u{00b7} impact={}]{}",
                c.bold,
                act.priority,
                c.reset,
                sev_badge(&act.severity, c),
                c.bold,
                act.title,
                c.reset,
                c.dim,
                act.axis,
                fmt_py_float(act.impact_score),
                c.reset
            ));
            out.push(format!("     Why: {}", act.why));
            out.push(format!("     How: {}{}{}", c.cyan, act.how, c.reset));
            for ev in act.evidence.iter().take(3) {
                out.push(format!("     {}--> {ev}{}", c.dim, c.reset));
            }
        }
        if result.actions.len() > max_actions {
            out.push(format!(
                "  {}... and {} more action(s) (use --json-out){}",
                c.dim,
                result.actions.len() - max_actions,
                c.reset
            ));
        }
    } else {
        out.push(format!(
            "{}{}Clean! Zero high-priority architectural optimization actions remaining.{}",
            c.bold, c.green, c.reset
        ));
    }
    out
}

/// Format a complete 4-Axis deterministic architectural scan for terminal display.
pub fn render_scan_terminal(
    result: &ScanResult,
    color: bool,
    show_matrix: bool,
    max_actions: usize,
) -> String {
    let c = Palette::new(color);
    let s = &result.summary;
    let mut out = Vec::new();

    let grade_col = if s.health_score >= 85.0 {
        c.green
    } else if s.health_score >= 65.0 {
        c.yellow
    } else {
        c.bright_red
    };
    let bar = "\u{2550}".repeat(71);
    out.push(format!("{}{bar}{}", c.bold, c.reset));
    out.push(format!(
        "{} AXIOMATIC 4-AXIS ARCHITECTURE AUDIT{}  {}{}[ {} \u{00b7} {:.1}/100 ]{}  {}",
        c.bold,
        c.reset,
        grade_col,
        c.bold,
        s.grade,
        s.health_score,
        c.reset,
        class_badge(&s.matrix_classification, &c)
    ));
    out.push(format!("{}{bar}{}", c.bold, c.reset));

    let lang_str = if s.languages.is_empty() {
        "none".to_string()
    } else {
        s.languages
            .iter()
            .map(|(k, v)| format!("{k}:{v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push(format!(
        "  Target: {}  ({} files \u{00b7} {} DPs [{}] \u{00b7} {} LOC \u{00b7} {} edges \u{00b7} {lang_str})",
        result.repo_root,
        s.total_files,
        s.total_modules,
        s.granularity,
        fmt_with_commas(s.total_loc),
        s.total_edges
    ));
    out.push(String::new());

    out.push(format!("{}4-Axis Scorecard{}", c.bold, c.reset));
    let a1_col = if s.upper_triangle_edges == 0 {
        c.green
    } else {
        c.bright_red
    };
    out.push(format!(
        "  1. {}MIT Axiom 1 (DSM):{}       {a1_col}{} upper-triangle feedback edge(s){} \u{00b7} {} coupled SCC(s) ({}/{} modules in cycles)",
        c.bold, c.reset, s.upper_triangle_edges, c.reset, s.scc_count, s.modules_in_cycles, s.total_modules
    ));
    let pc_col = if s.propagation_cost < 0.30 {
        c.green
    } else if s.propagation_cost < 0.55 {
        c.yellow
    } else {
        c.bright_red
    };
    out.push(format!(
        "  2. {}Harvard DSM / Economy:{}   Propagation Cost {pc_col}{:.1}%{} \u{00b7} Core ratio {:.1}% \u{00b7} Direct density {:.1}%",
        c.bold,
        c.reset,
        s.propagation_cost * 100.0,
        c.reset,
        s.core_ratio * 100.0,
        s.direct_density * 100.0
    ));
    let sdp_col = if s.sdp_violations == 0 { c.green } else { c.yellow };
    out.push(format!(
        "  3. {}Martin SDP / Main Seq:{}   {sdp_col}{} stability inversion(s){} \u{00b7} Avg dist D={:.2} \u{00b7} Zone-of-Pain: {} \u{00b7} Useless: {}",
        c.bold,
        c.reset,
        s.sdp_violations,
        c.reset,
        s.avg_main_seq_distance,
        s.zone_of_pain_count,
        s.zone_of_uselessness_count
    ));
    let dep_col = if s.shallow_modules + s.god_modules + s.hotspot_count == 0 {
        c.green
    } else {
        c.yellow
    };
    out.push(format!(
        "  4. {}Parnas / Ousterhout:{}     {dep_col}{} shallow \u{00b7} {} god \u{00b7} {} hotspot(s){} \u{00b7} {} Connascence smell(s)",
        c.bold, c.reset, s.shallow_modules, s.god_modules, s.hotspot_count, c.reset, s.smell_count
    ));
    if !result.external_findings.is_empty() {
        out.push(format!(
            "  +  {}deslop-please bridge:{}    {}{} micro-structure finding(s) merged{}",
            c.bold,
            c.reset,
            c.yellow,
            result.external_findings.len(),
            c.reset
        ));
    }
    if !result.suppressed_action_ids.is_empty() {
        out.push(format!(
            "  i  {}Allowlist suppressed {} baseline action(s){}",
            c.dim,
            result.suppressed_action_ids.len(),
            c.reset
        ));
    }
    out.push(String::new());

    if show_matrix && !result.ordered_modules.is_empty() {
        out.extend(render_dsm_ascii(result, &c, 28));
        out.push(String::new());
    }
    out.extend(render_cut_sections(result, &c));
    out.extend(render_hotspots_and_playbook(result, &c, max_actions));
    out.join("\n")
}

fn render_fr_dp_table(title: &str, ma: &MatrixAnalysis, c: &Palette) -> Vec<String> {
    let mut lines = Vec::new();
    let rs_str = match (ma.reangularity, ma.semangularity) {
        (Some(r), Some(s)) => format!("R={r:.3}, S={s:.3}"),
        _ => "N/A".to_string(),
    };
    lines.push(format!(
        "{}{title}{} \u{2014} {} {}({rs_str}){}",
        c.bold,
        c.reset,
        class_badge(&ma.classification, c),
        c.dim,
        c.reset
    ));
    if ma.ordered_fr_ids.is_empty() || ma.ordered_dp_ids.is_empty() {
        lines.push(format!("  {}(empty matrix){}", c.dim, c.reset));
        return lines;
    }

    let fr_w = ma
        .ordered_fr_ids
        .iter()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(0)
        .max(6);
    let col_w = ma
        .ordered_dp_ids
        .iter()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(0)
        .max(4);
    let hdr: Vec<String> = ma
        .ordered_dp_ids
        .iter()
        .map(|dp| format!("{dp:>col_w$}"))
        .collect();
    let pad = " ".repeat(fr_w);
    lines.push(format!("  {pad}  {}{}{}", c.dim, hdr.join(" "), c.reset));

    for (r, fr) in ma.ordered_fr_ids.iter().enumerate() {
        let mut row_cells = Vec::with_capacity(ma.ordered_dp_ids.len());
        for (col, &val) in ma.matrix[r].iter().enumerate().take(ma.ordered_dp_ids.len()) {
            if val == 0 {
                row_cells.push(format!("{}{:>col_w$}{}", c.dim, "\u{00b7}", c.reset));
            } else if r == col {
                row_cells.push(format!("{}{}{:>col_w$}{}", c.bold, c.green, "X", c.reset));
            } else if r > col {
                row_cells.push(format!("{}{:>col_w$}{}", c.cyan, "X", c.reset));
            } else {
                row_cells.push(format!(
                    "{}{}{:>col_w$}{}",
                    c.bold, c.bright_red, "\u{25b2}", c.reset
                ));
            }
        }
        lines.push(format!("  {fr:<fr_w$}  {}", row_cells.join(" ")));
    }
    if !ma.upper_triangle_entries.is_empty() {
        let pairs: Vec<String> = ma
            .upper_triangle_entries
            .iter()
            .take(8)
            .map(|(f, d)| format!("({f}, {d})"))
            .collect();
        lines.push(format!(
            "  {}Upper-triangle violations:{} {}",
            c.bright_red,
            c.reset,
            pairs.join(", ")
        ));
    }
    if !ma.implementation_order.is_empty() {
        let seq: Vec<String> = ma
            .implementation_order
            .iter()
            .map(|(f, d)| format!("{f}:{d}"))
            .collect();
        lines.push(format!(
            "  {}Valid decoupling sequence:{} {}",
            c.green,
            c.reset,
            seq.join(" -> ")
        ));
    }
    lines
}

/// Format an MIT Axiomatic Design FR x DP verification verdict (`render_axiomatic_verdict_terminal`).
pub fn render_axiomatic_verdict_terminal(verdict: &AxiomaticVerdict, color: bool) -> String {
    let c = Palette::new(color);
    let bar = "\u{2550}".repeat(71);
    let mut out = vec![
        format!("{}{bar}{}", c.bold, c.reset),
        format!("{} MIT AXIOMATIC DESIGN VERIFICATION ({}){}", c.bold, verdict.project, c.reset),
        format!("{}{bar}{}", c.bold, c.reset),
    ];
    out.extend(render_fr_dp_table(
        "Conceptual Matrix [A] (FR x DP)",
        &verdict.conceptual,
        &c,
    ));
    out.push(String::new());

    if let Some(eff) = &verdict.effective {
        out.extend(render_fr_dp_table(
            "Code-Verified Effective Matrix [A_eff] = bool(A * (I + D)*)",
            eff,
            &c,
        ));
        out.push(String::new());
    }
    if !verdict.hidden_couplings.is_empty() {
        out.push(format!(
            "{}{}Hidden Code-Level Transitive Couplings Exposed ({}){}",
            c.bold,
            c.bright_red,
            verdict.hidden_couplings.len(),
            c.reset
        ));
        for hc in verdict.hidden_couplings.iter().take(12) {
            let path_str = if hc.code_path.is_empty() {
                "(transitive)".to_string()
            } else {
                hc.code_path.join(" -> ")
            };
            out.push(format!(
                "  {}\u{25b2}{} {} implicitly depends on {} via {}  {}[code path: {path_str}]{}",
                c.bright_red, c.reset, hc.fr_id, hc.dp_id, hc.via_dp_id, c.dim, c.reset
            ));
        }
        out.push(String::new());
    }
    out.push(format!("{}Verdict & Recommendations{}", c.bold, c.reset));
    for rec in &verdict.recommendations {
        out.push(format!("  \u{2022} {rec}"));
    }
    out.join("\n")
}

/// Format a before-vs-after refactoring verification diff (`render_diff_terminal`).
pub fn render_diff_terminal(diff: &ScanDiff, color: bool) -> String {
    let c = Palette::new(color);
    let v_col = match diff.verdict.as_str() {
        "IMPROVED" => c.green,
        "REGRESSED" => c.bright_red,
        _ => c.yellow,
    };
    let mut lines = vec![
        format!(
            "{}AXIOMATIC REFACTORING VERIFICATION{} \u{2014} {v_col}{}{}{}",
            c.bold, c.reset, c.bold, diff.verdict, c.reset
        ),
        format!(
            "  Health Score:          {:.1} ({}) -> {:.1} ({})  [{:+.1}]",
            diff.health_before,
            diff.grade_before,
            diff.health_after,
            diff.grade_after,
            diff.health_after - diff.health_before
        ),
        format!(
            "  DSM Classification:    {} -> {}",
            diff.classification_before, diff.classification_after
        ),
        format!(
            "  Propagation Cost:      {:.1}% -> {:.1}%  [{:+.1}%]",
            diff.propagation_cost_before * 100.0,
            diff.propagation_cost_after * 100.0,
            (diff.propagation_cost_after - diff.propagation_cost_before) * 100.0
        ),
        format!(
            "  Upper-Tri Feedback:    {} -> {}  [{:+}]",
            diff.upper_edges_before,
            diff.upper_edges_after,
            (diff.upper_edges_after as i64) - (diff.upper_edges_before as i64)
        ),
        format!(
            "  Coupled SCCs:          {} -> {}  [{:+}]",
            diff.sccs_before,
            diff.sccs_after,
            (diff.sccs_after as i64) - (diff.sccs_before as i64)
        ),
        format!(
            "  Martin SDP Violations: {} -> {}  [{:+}]",
            diff.sdp_before,
            diff.sdp_after,
            (diff.sdp_after as i64) - (diff.sdp_before as i64)
        ),
        format!(
            "  Shallow Modules:       {} -> {}  [{:+}]",
            diff.shallow_before,
            diff.shallow_after,
            (diff.shallow_after as i64) - (diff.shallow_before as i64)
        ),
    ];
    if !diff.resolved_actions.is_empty() {
        let shown: Vec<&str> = diff.resolved_actions.iter().take(8).map(String::as_str).collect();
        lines.push(format!(
            "  {}Resolved ({}):{} {}",
            c.green,
            diff.resolved_actions.len(),
            c.reset,
            shown.join(", ")
        ));
    }
    if !diff.new_actions.is_empty() {
        let shown: Vec<&str> = diff.new_actions.iter().take(8).map(String::as_str).collect();
        lines.push(format!(
            "  {}New Regressions ({}):{} {}",
            c.bright_red,
            diff.new_actions.len(),
            c.reset,
            shown.join(", ")
        ));
    }
    lines.join("\n")
}
