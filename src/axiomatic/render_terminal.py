"""Rich ANSI terminal renderers for ScanResult, AxiomaticVerdict, and ScanDiff."""

from __future__ import annotations

from typing import Dict, List, Optional, Sequence, Set, Tuple

from axiomatic.allowlist import ScanDiff
from axiomatic.models import AxiomaticVerdict, MatrixAnalysis, ScanResult


class _Palette:
    def __init__(self, enabled: bool) -> None:
        self.reset = "\033[0m" if enabled else ""
        self.bold = "\033[1m" if enabled else ""
        self.dim = "\033[2m" if enabled else ""
        self.red = "\033[31m" if enabled else ""
        self.bright_red = "\033[91m" if enabled else ""
        self.green = "\033[32m" if enabled else ""
        self.yellow = "\033[33m" if enabled else ""
        self.blue = "\033[34m" if enabled else ""
        self.magenta = "\033[35m" if enabled else ""
        self.cyan = "\033[36m" if enabled else ""


def _class_badge(cls: str, c: _Palette) -> str:
    if cls == "UNCOUPLED":
        return f"{c.bold}{c.green}UNCOUPLED (Diagonal){c.reset}"
    if cls == "DECOUPLED":
        return f"{c.bold}{c.cyan}DECOUPLED (Lower-Triangular){c.reset}"
    if cls == "COUPLED":
        return f"{c.bold}{c.bright_red}COUPLED (Pirate Ship!){c.reset}"
    return f"{c.bold}{c.yellow}{cls}{c.reset}"


def _sev_badge(sev: str, c: _Palette) -> str:
    if sev == "critical":
        return f"{c.bold}{c.bright_red}[CRIT]{c.reset}"
    if sev == "high":
        return f"{c.bold}{c.red}[HIGH]{c.reset}"
    if sev == "medium":
        return f"{c.yellow}[MED ]{c.reset}"
    return f"{c.dim}[LOW ]{c.reset}"


def render_dsm_ascii(
    result: ScanResult,
    c: _Palette,
    max_modules: int = 28,
) -> List[str]:
    """Render a compact lower-triangular DSM matrix in ANSI terminal art."""
    mods = list(result.ordered_modules)
    if not mods:
        return [f"{c.dim}(no modules discovered){c.reset}"]

    # If too wide, show all cycle modules + top pain/fan-in modules up to max_modules
    if len(mods) > max_modules:
        priority_set: Set[str] = set()
        for cb in result.coupled_blocks:
            priority_set.update(cb.modules)
        ranked = sorted(
            mods,
            key=lambda m: (
                0 if m in priority_set else 1,
                -result.modules[m].pain_score,
                -(result.modules[m].fan_in + result.modules[m].fan_out),
            ),
        )[:max_modules]
        keep = set(ranked)
        kept_indices = [i for i, m in enumerate(mods) if m in keep]
        note = f" (showing {len(kept_indices)} of {len(mods)} most significant modules; use HTML report for full matrix)"
    else:
        kept_indices = list(range(len(mods)))
        note = ""

    # Hidden temporal coupling pairs
    hidden_pairs: Set[Tuple[str, str]] = {
        (min(tc.module_a, tc.module_b), max(tc.module_a, tc.module_b))
        for tc in result.temporal_couplings
        if not tc.has_static_edge
    }

    lines: List[str] = []
    lines.append(
        f"{c.bold}DSM Matrix (DP x DP — rows depend on columns){c.reset}{c.dim}{note}{c.reset}"
    )
    lines.append(
        f"  Legend: {c.dim}■{c.reset} diagonal   {c.cyan}●{c.reset} lower-tri (ok)   "
        f"{c.bright_red}▲{c.reset} upper-tri (pirate-ship feedback!)   "
        f"{c.magenta}◆{c.reset} hidden git co-change"
    )

    k = len(kept_indices)
    label_w = min(28, max(len(mods[i]) for i in kept_indices) + 1)
    header_nums = " ".join(f"{n % 100:2d}" for n in range(1, k + 1))
    lines.append(f"  {'':>{label_w + 4}} {c.dim}{header_nums}{c.reset}")

    for row_pos, orig_r in enumerate(kept_indices):
        m_r = mods[orig_r]
        short_name = m_r if len(m_r) <= label_w else "..." + m_r[-(label_w - 3) :]
        cells: List[str] = []
        for col_pos, orig_c in enumerate(kept_indices):
            m_c = mods[orig_c]
            w = result.matrix[orig_r][orig_c]
            if orig_r == orig_c:
                cells.append(f"{c.dim} ■{c.reset}")
            elif w > 0:
                if row_pos < col_pos:
                    cells.append(f"{c.bold}{c.bright_red} ▲{c.reset}")
                else:
                    cells.append(f"{c.cyan} ●{c.reset}")
            elif (min(m_r, m_c), max(m_r, m_c)) in hidden_pairs:
                cells.append(f"{c.magenta} ◆{c.reset}")
            else:
                cells.append(f"{c.dim} ·{c.reset}")
        scc_tag = f"{c.bright_red}*{c.reset}" if result.modules[m_r].scc_id is not None else " "
        lines.append(
            f"  {row_pos + 1:2d}{scc_tag} {short_name:<{label_w}} {' '.join(cells)}"
        )
    return lines


def _render_cut_sections(result: ScanResult, c: _Palette) -> List[str]:
    out: List[str] = []
    plan = result.zero_cycle_plan
    if plan and plan.steps:
        status_tag = (
            f"{c.bold}{c.green}REACHES 0 CYCLES (DECOUPLED DAG){c.reset}"
            if plan.reaches_zero_cycles
            else f"{c.yellow}reduces SCCs {plan.initial_sccs}->{plan.final_sccs}{c.reset}"
        )
        out.append(
            f"{c.bold}Zero-Cycle Minimal Cut Roadmap ({len(plan.steps)} sequential cut(s)){c.reset} — {status_tag}"
        )
        out.append(
            f"  Trajectory: SCCs {plan.initial_sccs} -> {c.green}{plan.final_sccs}{c.reset} · "
            f"Cyclic mods {plan.initial_cyclic_modules} -> {c.green}{plan.final_cyclic_modules}{c.reset} · "
            f"Propagation Cost {plan.initial_propagation_cost:.1%} -> {c.green}{plan.final_propagation_cost:.1%}{c.reset}"
        )
        for idx, step in enumerate(plan.steps, 1):
            out.append(
                f"  {c.cyan}Step {idx}{c.reset} Break {c.bold}{step.edge_source} -> {step.edge_target}{c.reset} "
                f"({step.edge_weight} site(s))  "
                f"{c.dim}[SCCs {step.sccs_before}->{step.sccs_after}, "
                f"Cyclic {step.modules_in_cycles_before}->{step.modules_in_cycles_after}, "
                f"PC {step.propagation_cost_before:.1%}->{step.propagation_cost_after:.1%}]{c.reset}"
            )
            if step.evidences:
                ev = step.evidences[0]
                out.append(f"         {c.dim}at {ev.source_file}:{ev.line} (`{ev.raw_import}`){c.reset}")
        out.append("")

    if result.what_if_cuts:
        out.append(f"{c.bold}What-If Highest-Leverage Cycle Cuts (Simulated){c.reset}")
        for idx, cut in enumerate(result.what_if_cuts[:5], 1):
            out.append(
                f"  {c.cyan}#{idx}{c.reset} Cut {c.bold}{cut.edge_source} -> {cut.edge_target}{c.reset} "
                f"({cut.edge_weight} site(s)): "
                f"PC {cut.propagation_cost_before:.1%} -> {c.green}{cut.propagation_cost_after:.1%}{c.reset} "
                f"({-cut.propagation_cost_delta:+.1%}), "
                f"Cyclic mods {cut.modules_in_cycles_before}->{cut.modules_in_cycles_after}, "
                f"SCCs {cut.sccs_before}->{cut.sccs_after}, "
                f"Upper {cut.upper_edges_before}->{cut.upper_edges_after}"
            )
            for ev in cut.evidences[:2]:
                out.append(f"       {c.dim}at {ev.source_file}:{ev.line} (`{ev.raw_import}`){c.reset}")
        out.append("")
    return out


def _render_hotspots_and_playbook(result: ScanResult, c: _Palette, max_actions: int) -> List[str]:
    out: List[str] = []
    top_mods = sorted(result.modules.values(), key=lambda m: -m.pain_score)[:8]
    if top_mods:
        out.append(f"{c.bold}Top Modules by Khononov-Tornhill Pain Score{c.reset}")
        out.append(
            f"  {c.dim}{'Module':<28} {'Pain':>6} {'Role':<10} {'Ca/Ce':>7} {'Blast':>5} {'I':>5} {'CC':>5} {'Commits':>7} {'LOC':>6}{c.reset}"
        )
        for mm in top_mods:
            name = mm.module_id if len(mm.module_id) <= 28 else "..." + mm.module_id[-25:]
            p_col = c.bright_red if mm.pain_score >= 16 else (c.yellow if mm.pain_score >= 10 else c.dim)
            out.append(
                f"  {name:<28} {p_col}{mm.pain_score:6.1f}{c.reset} {mm.role:<10} "
                f"{mm.fan_in:>3}/{mm.fan_out:<3} {mm.transitive_dependents:>5} {mm.instability:5.2f} "
                f"{mm.cyclomatic_complexity:>5} {mm.commits:>7} {mm.loc:>6}"
            )
        out.append("")

    if result.actions:
        out.append(f"{c.bold}Prioritized First-Principles Optimization Playbook ({len(result.actions)} action(s)){c.reset}")
        for act in result.actions[:max_actions]:
            out.append(
                f"  {c.bold}P{act.priority}{c.reset} {_sev_badge(act.severity, c)} "
                f"{c.bold}{act.title}{c.reset} {c.dim}[{act.axis} · impact={act.impact_score}]{c.reset}"
            )
            out.append(f"     Why: {act.why}")
            out.append(f"     How: {c.cyan}{act.how}{c.reset}")
            for ev in act.evidence[:3]:
                out.append(f"     {c.dim}--> {ev}{c.reset}")
        if len(result.actions) > max_actions:
            out.append(f"  {c.dim}... and {len(result.actions) - max_actions} more action(s) (use --json-out or HTML report){c.reset}")
    else:
        out.append(f"{c.bold}{c.green}Clean! Zero high-priority architectural optimization actions remaining.{c.reset}")
    return out


def render_scan_terminal(
    result: ScanResult,
    color: bool = True,
    show_matrix: bool = True,
    max_actions: int = 12,
) -> str:
    """Format a complete 5-Axis architectural scan for terminal display."""
    c = _Palette(color)
    s = result.summary
    out: List[str] = []

    grade_color = c.green if s.health_score >= 85 else (c.yellow if s.health_score >= 65 else c.bright_red)
    out.append(f"{c.bold}═══════════════════════════════════════════════════════════════════════{c.reset}")
    out.append(
        f"{c.bold} AXIOMATIC 5-AXIS ARCHITECTURE AUDIT{c.reset}  "
        f"{grade_color}{c.bold}[ {s.grade} · {s.health_score:.1f}/100 ]{c.reset}  "
        f"{_class_badge(s.matrix_classification, c)}"
    )
    out.append(f"{c.bold}═══════════════════════════════════════════════════════════════════════{c.reset}")
    lang_str = ", ".join(f"{k}:{v}" for k, v in s.languages.items()) or "none"
    out.append(
        f"  Target: {result.repo_root}  ({s.total_files} files · {s.total_modules} DPs [{s.granularity}] · "
        f"{s.total_loc:,} LOC · {s.total_edges} edges · {lang_str})"
    )
    out.append("")

    # 5-Axis Scorecard
    out.append(f"{c.bold}5-Axis Scorecard{c.reset}")
    a1_col = c.green if s.upper_triangle_edges == 0 else c.bright_red
    out.append(
        f"  1. {c.bold}MIT Axiom 1 (DSM):{c.reset}       "
        f"{a1_col}{s.upper_triangle_edges} upper-triangle feedback edge(s){c.reset} · "
        f"{s.scc_count} coupled SCC(s) ({s.modules_in_cycles}/{s.total_modules} modules in cycles)"
    )
    pc_col = c.green if s.propagation_cost < 0.30 else (c.yellow if s.propagation_cost < 0.55 else c.bright_red)
    out.append(
        f"  2. {c.bold}Harvard DSM / Economy:{c.reset}   "
        f"Propagation Cost {pc_col}{s.propagation_cost:.1%}{c.reset} · "
        f"Core ratio {s.core_ratio:.1%} · Direct density {s.direct_density:.1%}"
    )
    sdp_col = c.green if s.sdp_violations == 0 else c.yellow
    out.append(
        f"  3. {c.bold}Martin SDP / Main Seq:{c.reset}   "
        f"{sdp_col}{s.sdp_violations} stability inversion(s){c.reset} · "
        f"Avg dist D={s.avg_main_seq_distance:.2f} · "
        f"Zone-of-Pain: {s.zone_of_pain_count} · Useless: {s.zone_of_uselessness_count}"
    )
    dep_col = c.green if (s.shallow_modules + s.god_modules) == 0 else c.yellow
    out.append(
        f"  4. {c.bold}Parnas / Ousterhout:{c.reset}     "
        f"{dep_col}{s.shallow_modules} shallow · {s.god_modules} god module(s){c.reset} · "
        f"{s.smell_count} Connascence smell(s)"
    )
    if s.git_available:
        t_col = c.green if s.hidden_temporal_couplings == 0 else c.magenta
        out.append(
            f"  5. {c.bold}Tornhill / Khononov Git:{c.reset} "
            f"{s.git_commits_analyzed} commits · "
            f"{t_col}{s.hidden_temporal_couplings} hidden temporal coupling(s){c.reset} · "
            f"{s.hotspot_count} high-pain hotspot(s)"
        )
    else:
        out.append(
            f"  5. {c.bold}Tornhill / Khononov Git:{c.reset} {c.dim}no git history available (structural pain fallback active){c.reset}"
        )
    if result.external_findings:
        out.append(
            f"  +  {c.bold}deslop-please bridge:{c.reset}    {c.yellow}{len(result.external_findings)} micro-structure finding(s) merged{c.reset}"
        )
    if result.suppressed_action_ids:
        out.append(
            f"  i  {c.dim}Allowlist suppressed {len(result.suppressed_action_ids)} baseline action(s){c.reset}"
        )
    out.append("")

    if show_matrix and result.ordered_modules:
        out.extend(render_dsm_ascii(result, c))
        out.append("")

    out.extend(_render_cut_sections(result, c))
    out.extend(_render_hotspots_and_playbook(result, c, max_actions))
    return "\n".join(out)


def _render_fr_dp_table(title: str, ma: MatrixAnalysis, c: _Palette) -> List[str]:
    lines: List[str] = []
    rs_str = (
        f"R={ma.reangularity:.3f}, S={ma.semangularity:.3f}"
        if ma.reangularity is not None and ma.semangularity is not None
        else "N/A"
    )
    lines.append(f"{c.bold}{title}{c.reset} — {_class_badge(ma.classification, c)} {c.dim}({rs_str}){c.reset}")
    if not ma.ordered_fr_ids or not ma.ordered_dp_ids:
        lines.append(f"  {c.dim}(empty matrix){c.reset}")
        return lines

    fr_w = max(6, max(len(x) for x in ma.ordered_fr_ids))
    col_w = max(4, max(len(x) for x in ma.ordered_dp_ids))
    hdr = " ".join(f"{dp:>{col_w}}" for dp in ma.ordered_dp_ids)
    lines.append(f"  {'':<{fr_w}}  {c.dim}{hdr}{c.reset}")
    for r, fr in enumerate(ma.ordered_fr_ids):
        row_cells: List[str] = []
        for col, _ in enumerate(ma.ordered_dp_ids):
            val = ma.matrix[r][col]
            if val == 0:
                row_cells.append(f"{c.dim}{'·':>{col_w}}{c.reset}")
            elif r == col:
                row_cells.append(f"{c.bold}{c.green}{'X':>{col_w}}{c.reset}")
            elif r > col:
                row_cells.append(f"{c.cyan}{'X':>{col_w}}{c.reset}")
            else:
                row_cells.append(f"{c.bold}{c.bright_red}{'▲':>{col_w}}{c.reset}")
        lines.append(f"  {fr:<{fr_w}}  {' '.join(row_cells)}")

    if ma.upper_triangle_entries:
        pairs = ", ".join(f"({f}, {d})" for f, d in ma.upper_triangle_entries[:8])
        lines.append(f"  {c.bright_red}Upper-triangle violations:{c.reset} {pairs}")
    if ma.implementation_order:
        seq = " -> ".join(f"{f}:{d}" for f, d in ma.implementation_order)
        lines.append(f"  {c.green}Valid decoupling sequence:{c.reset} {seq}")
    return lines


def render_axiomatic_verdict_terminal(verdict: AxiomaticVerdict, color: bool = True) -> str:
    """Format an MIT Axiomatic Design FR x DP verification verdict."""
    c = _Palette(color)
    out: List[str] = []
    out.append(f"{c.bold}═══════════════════════════════════════════════════════════════════════{c.reset}")
    out.append(f"{c.bold} MIT AXIOMATIC DESIGN VERIFICATION ({verdict.project}){c.reset}")
    out.append(f"{c.bold}═══════════════════════════════════════════════════════════════════════{c.reset}")
    out.extend(_render_fr_dp_table("Conceptual Matrix [A] (FR x DP)", verdict.conceptual, c))
    out.append("")

    if verdict.effective is not None:
        out.extend(
            _render_fr_dp_table(
                "Code-Verified Effective Matrix [A_eff] = bool(A * (I + D)*)",
                verdict.effective,
                c,
            )
        )
        out.append("")

    if verdict.hidden_couplings:
        out.append(
            f"{c.bold}{c.bright_red}Hidden Code-Level Transitive Couplings Exposed ({len(verdict.hidden_couplings)}){c.reset}"
        )
        for hc in verdict.hidden_couplings[:12]:
            path_str = " -> ".join(hc.code_path) if hc.code_path else "(transitive)"
            out.append(
                f"  {c.bright_red}▲{c.reset} {hc.fr_id} implicitly depends on {hc.dp_id} via {hc.via_dp_id}  "
                f"{c.dim}[code path: {path_str}]{c.reset}"
            )
        out.append("")

    out.append(f"{c.bold}Verdict & Recommendations{c.reset}")
    for rec in verdict.recommendations:
        out.append(f"  • {rec}")
    return "\n".join(out)


def render_diff_terminal(diff: ScanDiff, color: bool = True) -> str:
    """Format a before-vs-after refactoring verification diff."""
    c = _Palette(color)
    v_col = c.green if diff.verdict == "IMPROVED" else (c.bright_red if diff.verdict == "REGRESSED" else c.yellow)
    lines = [
        f"{c.bold}AXIOMATIC REFACTORING VERIFICATION{c.reset} — {v_col}{c.bold}{diff.verdict}{c.reset}",
        f"  Health Score:          {diff.health_before:.1f} ({diff.grade_before}) -> {diff.health_after:.1f} ({diff.grade_after})  [{diff.health_after - diff.health_before:+.1f}]",
        f"  DSM Classification:    {diff.classification_before} -> {diff.classification_after}",
        f"  Propagation Cost:      {diff.propagation_cost_before:.1%} -> {diff.propagation_cost_after:.1%}  [{(diff.propagation_cost_after - diff.propagation_cost_before):+.1%}]",
        f"  Upper-Tri Feedback:    {diff.upper_edges_before} -> {diff.upper_edges_after}  [{diff.upper_edges_after - diff.upper_edges_before:+d}]",
        f"  Coupled SCCs:          {diff.sccs_before} -> {diff.sccs_after}  [{diff.sccs_after - diff.sccs_before:+d}]",
        f"  Martin SDP Violations: {diff.sdp_before} -> {diff.sdp_after}  [{diff.sdp_after - diff.sdp_before:+d}]",
        f"  Hidden Git Co-Change:  {diff.hidden_temporal_before} -> {diff.hidden_temporal_after}  [{diff.hidden_temporal_after - diff.hidden_temporal_before:+d}]",
        f"  Shallow Modules:       {diff.shallow_before} -> {diff.shallow_after}  [{diff.shallow_after - diff.shallow_before:+d}]",
    ]
    if diff.resolved_actions:
        lines.append(f"  {c.green}Resolved ({len(diff.resolved_actions)}):{c.reset} {', '.join(diff.resolved_actions[:8])}")
    if diff.new_actions:
        lines.append(f"  {c.bright_red}New Regressions ({len(diff.new_actions)}):{c.reset} {', '.join(diff.new_actions[:8])}")
    return "\n".join(lines)
