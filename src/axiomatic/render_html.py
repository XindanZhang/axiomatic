"""Self-contained, zero-CDN interactive HTML 5-Axis Axiomatic Dashboard renderer."""

from __future__ import annotations

import html
import json
from typing import Optional

from axiomatic.models import AxiomaticVerdict, ScanResult


def render_html_dashboard(
    result: ScanResult,
    verdict: Optional[AxiomaticVerdict] = None,
) -> str:
    """Generate a single-file interactive HTML dashboard with DSM heatmap, Pain Quadrant, Martin Main Sequence, and FRxDP."""
    payload = {
        "scan": result.to_dict(),
        "verdict": verdict.to_dict() if verdict is not None else None,
    }
    # Escape `<` and JS line separators so inline JSON is immune to HTML5 script-state XSS
    json_blob = (
        json.dumps(payload, ensure_ascii=False)
        .replace("<", "\\u003c")
        .replace("\u2028", "\\u2028")
        .replace("\u2029", "\\u2029")
    )
    title = html.escape(f"Axiomatic 5-Axis Audit — {result.repo_root}")

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>{title}</title>
<style>
  :root {{
    --bg: #0b0f17;
    --panel: #121826;
    --panel-2: #182032;
    --border: #253048;
    --text: #e6edf7;
    --muted: #8b9bb4;
    --green: #34d399;
    --cyan: #38bdf8;
    --yellow: #fbbf24;
    --red: #f87171;
    --crimson: #ef4444;
    --purple: #c084fc;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    background: var(--bg);
    color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Inter, sans-serif;
    line-height: 1.45;
  }}
  header {{
    padding: 20px 28px;
    border-bottom: 1px solid var(--border);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    background: linear-gradient(180deg, #101726 0%, #0b0f17 100%);
  }}
  .brand h1 {{ margin: 0; font-size: 20px; letter-spacing: 0.3px; }}
  .brand .sub {{ color: var(--muted); font-size: 13px; margin-top: 3px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }}
  .badges {{ display: flex; gap: 10px; align-items: center; flex-wrap: wrap; }}
  .badge {{
    padding: 6px 12px;
    border-radius: 999px;
    font-weight: 700;
    font-size: 13px;
    border: 1px solid var(--border);
    background: var(--panel-2);
  }}
  .badge.good {{ color: var(--green); border-color: rgba(52,211,153,0.4); }}
  .badge.warn {{ color: var(--yellow); border-color: rgba(251,191,36,0.4); }}
  .badge.bad {{ color: var(--red); border-color: rgba(248,113,113,0.5); background: rgba(239,68,68,0.12); }}
  main {{ max-width: 1440px; margin: 0 auto; padding: 20px 28px 60px; }}
  .kpi-grid {{
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(210px, 1fr));
    gap: 14px;
    margin-bottom: 22px;
  }}
  .kpi {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 14px 16px;
  }}
  .kpi .axis {{ font-size: 11px; text-transform: uppercase; letter-spacing: 0.8px; color: var(--muted); }}
  .kpi .val {{ font-size: 24px; font-weight: 700; margin: 4px 0; }}
  .kpi .meta {{ font-size: 12px; color: var(--muted); }}
  .tabs {{
    display: flex;
    gap: 8px;
    border-bottom: 1px solid var(--border);
    margin-bottom: 18px;
    flex-wrap: wrap;
  }}
  .tab {{
    padding: 10px 16px;
    cursor: pointer;
    border: none;
    background: transparent;
    color: var(--muted);
    font-weight: 600;
    font-size: 13px;
    border-bottom: 2px solid transparent;
  }}
  .tab.active {{ color: var(--cyan); border-bottom-color: var(--cyan); }}
  .view {{ display: none; }}
  .view.active {{ display: block; }}
  .card {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 12px;
    padding: 18px;
    margin-bottom: 18px;
  }}
  .card h2 {{ margin: 0 0 8px; font-size: 16px; }}
  .card p.hint {{ margin: 0 0 14px; font-size: 13px; color: var(--muted); }}
  .controls {{ display: flex; gap: 12px; flex-wrap: wrap; align-items: center; margin-bottom: 14px; font-size: 13px; color: var(--muted); }}
  .controls label {{ display: inline-flex; align-items: center; gap: 6px; cursor: pointer; }}
  .controls input[type="search"] {{
    background: var(--panel-2); border: 1px solid var(--border); color: var(--text);
    padding: 6px 10px; border-radius: 8px; font-size: 13px; min-width: 220px;
  }}
  .dsm-layout {{ display: grid; grid-template-columns: minmax(0, 1fr) 340px; gap: 18px; align-items: start; }}
  @media (max-width: 1024px) {{ .dsm-layout {{ grid-template-columns: 1fr; }} }}
  .matrix-wrap {{ overflow: auto; max-height: 70vh; border: 1px solid var(--border); border-radius: 10px; background: #0d1320; padding: 10px; }}
  table.dsm {{ border-collapse: separate; border-spacing: 2px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 11px; }}
  table.dsm th {{ color: var(--muted); font-weight: 500; padding: 2px 4px; text-align: left; white-space: nowrap; }}
  table.dsm th.col-h {{ text-align: center; min-width: 22px; }}
  table.dsm td.cell {{
    width: 22px; height: 22px; text-align: center; vertical-align: middle;
    border-radius: 4px; cursor: pointer; transition: transform 0.08s ease;
    font-weight: 700; font-size: 11px;
  }}
  table.dsm td.cell:hover {{ transform: scale(1.2); outline: 1px solid #fff; z-index: 2; position: relative; }}
  td.cell.diag {{ background: #1e293b; color: #64748b; }}
  td.cell.diag.in-scc {{ background: rgba(239,68,68,0.22); color: var(--red); }}
  td.cell.lower {{ background: rgba(56,189,248,0.22); color: var(--cyan); }}
  td.cell.upper {{ background: rgba(239,68,68,0.82); color: #fff; box-shadow: 0 0 8px rgba(239,68,68,0.5); }}
  td.cell.sdp {{ outline: 1px dashed var(--yellow); }}
  td.cell.hidden-temp {{ background: rgba(192,132,252,0.28); color: var(--purple); }}
  td.cell.empty {{ background: rgba(255,255,255,0.025); color: transparent; }}
  .inspector {{
    background: var(--panel-2); border: 1px solid var(--border); border-radius: 10px; padding: 14px;
    font-size: 13px; position: sticky; top: 16px;
  }}
  .inspector h3 {{ margin: 0 0 8px; font-size: 14px; }}
  .ev-list {{ list-style: none; padding: 0; margin: 8px 0 0; font-family: ui-monospace, monospace; font-size: 11px; }}
  .ev-list li {{ padding: 6px 8px; background: #0d1320; border-radius: 6px; margin-bottom: 6px; border: 1px solid var(--border); word-break: break-all; }}
  .charts-2col {{ display: grid; grid-template-columns: 1fr 1fr; gap: 18px; }}
  @media (max-width: 960px) {{ .charts-2col {{ grid-template-columns: 1fr; }} }}
  svg.plot {{ width: 100%; height: 340px; background: #0d1320; border: 1px solid var(--border); border-radius: 10px; }}
  .action-card {{
    background: var(--panel-2); border: 1px solid var(--border); border-left: 4px solid var(--cyan);
    border-radius: 10px; padding: 14px 16px; margin-bottom: 12px;
  }}
  .action-card.critical {{ border-left-color: var(--crimson); }}
  .action-card.high {{ border-left-color: var(--red); }}
  .action-card.medium {{ border-left-color: var(--yellow); }}
  .action-card h3 {{ margin: 0 0 6px; font-size: 14px; }}
  .action-card .meta {{ font-size: 12px; color: var(--muted); margin-bottom: 6px; }}
  .action-card .how {{ color: var(--cyan); font-size: 13px; margin: 6px 0; }}
  table.data {{ width: 100%; border-collapse: collapse; font-size: 12.5px; }}
  table.data th, table.data td {{ padding: 8px 10px; border-bottom: 1px solid var(--border); text-align: left; }}
  table.data th {{ color: var(--muted); cursor: pointer; user-select: none; }}
  table.data tr:hover td {{ background: rgba(255,255,255,0.03); }}
  .pill {{ display: inline-block; padding: 2px 7px; border-radius: 999px; font-size: 11px; font-weight: 600; background: #1e293b; color: var(--text); }}
  .pill.core {{ background: rgba(239,68,68,0.22); color: var(--red); }}
  .pill.shared {{ background: rgba(52,211,153,0.2); color: var(--green); }}
  .pill.control {{ background: rgba(56,189,248,0.2); color: var(--cyan); }}
</style>
</head>
<body>
<header>
  <div class="brand">
    <h1>Axiomatic · 5-Axis Codebase Architecture X-Ray</h1>
    <div class="sub" id="repo-sub"></div>
  </div>
  <div class="badges" id="header-badges"></div>
</header>
<main>
  <section class="kpi-grid" id="kpi-grid"></section>
  <nav class="tabs" id="tabs">
    <button class="tab active" data-tab="dsm">1. DSM Lower-Triangular Matrix</button>
    <button class="tab" data-tab="playbook">2. Optimization Playbook & What-If</button>
    <button class="tab" data-tab="charts">3. Hotspots & Martin Main Sequence</button>
    <button class="tab" data-tab="modules">4. Module Metrics Explorer</button>
    <button class="tab" data-tab="frdp" id="tab-btn-frdp" style="display:none;">5. MIT FR × DP Penetration</button>
  </nav>

  <section class="view active" id="view-dsm">
    <div class="card">
      <h2>Design Structure Matrix (DP × DP — Rows Depend on Columns)</h2>
      <p class="hint">Foundation modules sit top-left; orchestrators sit bottom-right. Lower-triangle cyan dots are healthy DAG dependencies; <strong>glowing red upper-triangle triangles are pirate-ship feedback edges</strong> preventing decoupling; purple diamonds mark hidden Git co-changes with zero static import.</p>
      <div class="controls">
        <label><input type="checkbox" id="chk-hidden" checked /> Overlay Hidden Git Co-Changes (◆)</label>
        <label><input type="checkbox" id="chk-cycles-only" /> Show Only Coupled / Active Modules</label>
        <input type="search" id="dsm-filter" placeholder="Filter module name..." />
      </div>
      <div class="dsm-layout">
        <div class="matrix-wrap" id="dsm-container"></div>
        <aside class="inspector" id="cell-inspector">
          <h3>Cell / Module Inspector</h3>
          <p class="hint">Click any cell in the DSM matrix to inspect exact <code>file:line</code> import edges, Khononov strength, or hidden Git co-change commits.</p>
        </aside>
      </div>
    </div>
  </section>

  <section class="view" id="view-playbook">
    <div class="card" id="roadmap-card" style="display:none;">
      <h2>Zero-Cycle Minimal Cut Roadmap (Multi-Step Sequence)</h2>
      <p class="hint" id="roadmap-summary"></p>
      <div id="roadmap-list"></div>
    </div>
    <div class="card" id="whatif-card" style="display:none;">
      <h2>What-If Highest-Leverage Cycle Cuts (Simulated)</h2>
      <p class="hint">Simulated exact impact on Propagation Cost and Strongly Connected Components from removing each feedback edge.</p>
      <div id="whatif-list"></div>
    </div>
    <div class="card">
      <h2>Prioritized First-Principles Refactoring Playbook</h2>
      <p class="hint">Synthesized from all 5 axes: MIT Axiom 1 (DSM), MacCormack Propagation Cost, Martin SDP, Ousterhout Depth, Connascence, and Tornhill/Khononov Git Volatility.</p>
      <div id="playbook-list"></div>
    </div>
  </section>

  <section class="view" id="view-charts">
    <div class="charts-2col">
      <div class="card">
        <h2>Tornhill / Khononov Hotspot Pain Quadrant</h2>
        <p class="hint">X = Git Volatility (or Blast Radius fallback), Y = Cyclomatic Complexity, Bubble Size = Blast Radius. Top-right crimson bubbles yield highest refactoring ROI.</p>
        <svg class="plot" id="svg-hotspot" viewBox="0 0 560 340"></svg>
      </div>
      <div class="card">
        <h2>Robert C. Martin Main Sequence (I vs A)</h2>
        <p class="hint">Diagonal line A + I = 1 is ideal balance. Bottom-left = Zone of Pain (rigid concrete foundation); Top-right = Zone of Uselessness.</p>
        <svg class="plot" id="svg-martin" viewBox="0 0 560 340"></svg>
      </div>
    </div>
  </section>

  <section class="view" id="view-modules">
    <div class="card">
      <h2>All Modules (Click Column Header to Sort)</h2>
      <div style="overflow:auto;">
        <table class="data" id="modules-table"></table>
      </div>
    </div>
  </section>

  <section class="view" id="view-frdp">
    <div class="card" id="frdp-content"></div>
  </section>
</main>

<script>
const DATA = {json_blob};
const scan = DATA.scan;
const summary = scan.summary;
const verdict = DATA.verdict;

function esc(s) {{
  return String(s ?? '').replace(/[&<>"']/g, ch => ({{'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}}[ch]));
}}

// Header
document.getElementById('repo-sub').textContent = `${{scan.repo_root}} · ${{summary.total_files}} files · ${{summary.total_modules}} DPs [${{summary.granularity}}] · ${{summary.total_loc.toLocaleString()}} LOC · ${{scan.timestamp}}`;
const clsBadgeClass = summary.matrix_classification === 'COUPLED' ? 'bad' : 'good';
const gradeBadgeClass = summary.health_score >= 85 ? 'good' : (summary.health_score >= 65 ? 'warn' : 'bad');
document.getElementById('header-badges').innerHTML = `
  <span class="badge ${{gradeBadgeClass}}">Health ${{summary.grade}} (${{summary.health_score}}/100)</span>
  <span class="badge ${{clsBadgeClass}}">${{summary.matrix_classification}}</span>
`;

// KPIs
const kpis = [
  {{ axis: 'Axis 1 · MIT Axiom 1', val: `${{summary.upper_triangle_edges}} upper edges`, meta: `${{summary.scc_count}} coupled SCCs · ${{summary.modules_in_cycles}}/${{summary.total_modules}} in cycles`, cls: summary.upper_triangle_edges === 0 ? 'var(--green)' : 'var(--red)' }},
  {{ axis: 'Axis 2 · Propagation Cost', val: `${{(summary.propagation_cost * 100).toFixed(1)}}%`, meta: `Core ratio ${{(summary.core_ratio * 100).toFixed(1)}}% · Direct density ${{(summary.direct_density * 100).toFixed(1)}}%`, cls: summary.propagation_cost < 0.30 ? 'var(--green)' : (summary.propagation_cost < 0.55 ? 'var(--yellow)' : 'var(--red)') }},
  {{ axis: 'Axis 3 · Martin SDP', val: `${{summary.sdp_violations}} inversions`, meta: `Avg D=${{summary.avg_main_seq_distance.toFixed(2)}} · Pain Zone: ${{summary.zone_of_pain_count}}`, cls: summary.sdp_violations === 0 ? 'var(--green)' : 'var(--yellow)' }},
  {{ axis: 'Axis 4 · Module Depth', val: `${{summary.shallow_modules}} shallow / ${{summary.god_modules}} god`, meta: `${{summary.smell_count}} Connascence smells`, cls: (summary.shallow_modules + summary.god_modules) === 0 ? 'var(--green)' : 'var(--yellow)' }},
  {{ axis: 'Axis 5 · Git Behavior', val: summary.git_available ? `${{summary.hidden_temporal_couplings}} hidden pairs` : 'No Git', meta: summary.git_available ? `${{summary.git_commits_analyzed}} commits · ${{summary.hotspot_count}} hotspots` : 'Structural pain active', cls: summary.hidden_temporal_couplings === 0 ? 'var(--green)' : 'var(--purple)' }},
];
document.getElementById('kpi-grid').innerHTML = kpis.map(k => `
  <div class="kpi">
    <div class="axis">${{k.axis}}</div>
    <div class="val" style="color:${{k.cls}}">${{k.val}}</div>
    <div class="meta">${{k.meta}}</div>
  </div>
`).join('');

// Tabs
document.querySelectorAll('.tab').forEach(btn => {{
  btn.addEventListener('click', () => {{
    document.querySelectorAll('.tab').forEach(b => b.classList.remove('active'));
    document.querySelectorAll('.view').forEach(v => v.classList.remove('active'));
    btn.classList.add('active');
    document.getElementById('view-' + btn.dataset.tab).classList.add('active');
  }});
}});

// Edge & Temporal lookup maps
const edgeMap = new Map();
for (const e of scan.edges) edgeMap.set(`${{e.source}}||${{e.target}}`, e);
const hiddenMap = new Map();
for (const tc of scan.temporal_couplings) {{
  if (!tc.has_static_edge) {{
    hiddenMap.set(`${{tc.module_a}}||${{tc.module_b}}`, tc);
    hiddenMap.set(`${{tc.module_b}}||${{tc.module_a}}`, tc);
  }}
}}

function inspectCell(rMod, cMod) {{
  const box = document.getElementById('cell-inspector');
  if (rMod === cMod) {{
    const m = scan.modules[rMod];
    box.innerHTML = `
      <h3>Module: <code>${{esc(rMod)}}</code></h3>
      <div>Role: <span class="pill ${{esc(m.role)}}">${{esc(m.role)}}</span> · Layer ${{m.layer}} · Zone: <strong>${{esc(m.zone)}}</strong></div>
      <div style="margin-top:8px;font-size:12px;color:var(--muted);">
        LOC: ${{m.loc}} · CC: ${{m.cyclomatic_complexity}} · Ca/Ce: ${{m.fan_in}}/${{m.fan_out}} · Blast: ${{m.transitive_dependents}} modules<br/>
        I=${{m.instability.toFixed(2)}} · A=${{m.abstractness.toFixed(2)}} · D=${{m.main_seq_distance.toFixed(2)}} · Depth=${{m.depth_score}}<br/>
        Commits: ${{m.commits}} · Volatility: ${{(m.volatility*100).toFixed(0)}}% · Pain: <strong>${{m.pain_score}}</strong>
      </div>
      <ul class="ev-list">${{m.files.slice(0, 12).map(f => `<li>${{esc(f)}}</li>`).join('')}}</ul>
    `;
    return;
  }}
  const edge = edgeMap.get(`${{rMod}}||${{cMod}}`);
  const hidden = hiddenMap.get(`${{rMod}}||${{cMod}}`);
  let htmlOut = `<h3><code>${{esc(rMod)}}</code> → <code>${{esc(cMod)}}</code></h3>`;
  if (edge) {{
    const flags = [];
    if (edge.is_upper_triangle) flags.push('<span class="pill core">UPPER-TRIANGLE FEEDBACK</span>');
    if (edge.is_sdp_violation) flags.push('<span class="pill" style="color:var(--yellow)">SDP INVERSION</span>');
    flags.push(`<span class="pill">${{esc(edge.strength)}}</span>`);
    htmlOut += `<div style="margin-bottom:8px;">${{flags.join(' ')}} · weight=${{edge.weight}} · distance=${{edge.distance}}</div>`;
    htmlOut += `<ul class="ev-list">${{edge.evidences.map(ev => `<li><strong>${{esc(ev.source_file)}}:${{ev.line}}</strong><br/>→ ${{esc(ev.target_file)}} (<code>${{esc(ev.raw_import)}}</code>)</li>`).join('')}}</ul>`;
  }} else if (hidden) {{
    htmlOut += `<div style="color:var(--purple);font-weight:600;margin-bottom:8px;">Hidden Git Temporal Coupling (0 static imports!)</div>`;
    htmlOut += `<div style="font-size:12px;color:var(--muted);">Co-changed <strong>${{hidden.co_changes}}×</strong> · Confidence <strong>${{(hidden.confidence*100).toFixed(0)}}%</strong> · Jaccard ${{hidden.jaccard.toFixed(2)}}</div>`;
    htmlOut += `<ul class="ev-list">${{hidden.sample_commits.map(s => `<li>${{esc(s)}}</li>`).join('')}}</ul>`;
  }} else {{
    htmlOut += `<p class="hint">No direct static or hidden temporal coupling between these two modules.</p>`;
  }}
  box.innerHTML = htmlOut;
}}

function renderDSM() {{
  const showHidden = document.getElementById('chk-hidden').checked;
  const cyclesOnly = document.getElementById('chk-cycles-only').checked;
  const q = document.getElementById('dsm-filter').value.trim().toLowerCase();
  const mods = scan.ordered_modules;
  const indices = [];
  for (let i = 0; i < mods.length; i++) {{
    const m = mods[i];
    const mm = scan.modules[m];
    if (q && !m.toLowerCase().includes(q)) continue;
    if (cyclesOnly && mm.scc_id === null && mm.fan_in === 0 && mm.fan_out === 0) continue;
    indices.push(i);
  }}
  const maxShow = 60;
  const shown = indices.slice(0, maxShow);
  let tbl = '<table class="dsm"><thead><tr><th>#</th><th>Module (DP)</th>';
  shown.forEach((_, idx) => tbl += `<th class="col-h">${{idx + 1}}</th>`);
  tbl += '</tr></thead><tbody>';
  shown.forEach((origR, rPos) => {{
    const rMod = mods[origR];
    const inScc = scan.modules[rMod].scc_id !== null;
    tbl += `<tr><th>${{rPos + 1}}</th><th style="${{inScc ? 'color:var(--red)' : ''}}">${{esc(rMod)}}</th>`;
    shown.forEach((origC, cPos) => {{
      const cMod = mods[origC];
      const w = scan.matrix[origR][origC];
      const edge = edgeMap.get(`${{rMod}}||${{cMod}}`);
      const hidden = showHidden ? hiddenMap.get(`${{rMod}}||${{cMod}}`) : null;
      let cls = 'empty', sym = '';
      if (origR === origC) {{
        cls = inScc ? 'diag in-scc' : 'diag';
        sym = '■';
      }} else if (w > 0) {{
        cls = rPos < cPos ? 'upper' : 'lower';
        if (edge && edge.is_sdp_violation) cls += ' sdp';
        sym = rPos < cPos ? '▲' : (w > 1 ? String(Math.min(w, 9)) : '●');
      }} else if (hidden) {{
        cls = 'hidden-temp';
        sym = '◆';
      }}
      tbl += `<td class="cell ${{cls}}" data-r="${{esc(rMod)}}" data-c="${{esc(cMod)}}" title="${{esc(rMod)}} -> ${{esc(cMod)}}">${{sym}}</td>`;
    }});
    tbl += '</tr>';
  }});
  tbl += '</tbody></table>';
  if (indices.length > maxShow) {{
    tbl += `<p class="hint" style="margin-top:8px;">Showing first ${{maxShow}} of ${{indices.length}} matching modules. Use the filter box to zoom in.</p>`;
  }}
  const cont = document.getElementById('dsm-container');
  cont.innerHTML = tbl;
  cont.querySelectorAll('td.cell').forEach(td => {{
    td.addEventListener('click', () => inspectCell(td.dataset.r, td.dataset.c));
  }});
}}
document.getElementById('chk-hidden').addEventListener('change', renderDSM);
document.getElementById('chk-cycles-only').addEventListener('change', renderDSM);
document.getElementById('dsm-filter').addEventListener('input', renderDSM);
renderDSM();

// Playbook, Zero-Cycle Roadmap & What-If
if (scan.zero_cycle_plan && scan.zero_cycle_plan.steps && scan.zero_cycle_plan.steps.length) {{
  const plan = scan.zero_cycle_plan;
  document.getElementById('roadmap-card').style.display = 'block';
  document.getElementById('roadmap-summary').innerHTML =
    `${{plan.reaches_zero_cycles ? '<strong style="color:var(--green)">Reaches 0 cycles (Lower-Triangular DAG)</strong>' : '<strong>Partial reduction</strong>'}} in <strong>${{plan.steps.length}}</strong> sequential cut(s): ` +
    `SCCs ${{plan.initial_sccs}} → <strong>${{plan.final_sccs}}</strong> · ` +
    `Cyclic Modules ${{plan.initial_cyclic_modules}} → <strong>${{plan.final_cyclic_modules}}</strong> · ` +
    `Propagation Cost ${{(plan.initial_propagation_cost*100).toFixed(1)}}% → <strong style="color:var(--green)">${{(plan.final_propagation_cost*100).toFixed(1)}}%</strong>`;
  document.getElementById('roadmap-list').innerHTML = plan.steps.map((c, i) => `
    <div class="action-card critical">
      <h3>Step ${{i+1}}: Break <code>${{esc(c.edge_source)}} → ${{esc(c.edge_target)}}</code> (${{c.edge_weight}} site(s))</h3>
      <div class="meta">SCCs: ${{c.sccs_before}} → ${{c.sccs_after}} · Cyclic Modules: ${{c.modules_in_cycles_before}} → ${{c.modules_in_cycles_after}} · Propagation Cost: ${{(c.propagation_cost_before*100).toFixed(1)}}% → <strong style="color:var(--green)">${{(c.propagation_cost_after*100).toFixed(1)}}%</strong></div>
      <div class="how">${{esc(c.suggested_pattern)}}</div>
      <ul class="ev-list">${{c.evidences.map(ev => `<li>${{esc(ev.source_file)}}:${{ev.line}} → ${{esc(ev.target_file)}} (<code>${{esc(ev.raw_import)}}</code>)</li>`).join('')}}</ul>
    </div>
  `).join('');
}}
if (scan.what_if_cuts && scan.what_if_cuts.length) {{
  document.getElementById('whatif-card').style.display = 'block';
  document.getElementById('whatif-list').innerHTML = scan.what_if_cuts.map((c, i) => `
    <div class="action-card high">
      <h3>#${{i+1}} Cut <code>${{esc(c.edge_source)}} → ${{esc(c.edge_target)}}</code> (${{c.edge_weight}} site(s))</h3>
      <div class="meta">Propagation Cost: ${{(c.propagation_cost_before*100).toFixed(1)}}% → <strong style="color:var(--green)">${{(c.propagation_cost_after*100).toFixed(1)}}%</strong> · Cyclic Modules: ${{c.modules_in_cycles_before}} → ${{c.modules_in_cycles_after}} · SCCs: ${{c.sccs_before}} → ${{c.sccs_after}} · Upper-Tri: ${{c.upper_edges_before}} → ${{c.upper_edges_after}}</div>
      <div class="how">${{esc(c.suggested_pattern)}}</div>
      <ul class="ev-list">${{c.evidences.map(ev => `<li>${{esc(ev.source_file)}}:${{ev.line}} → ${{esc(ev.target_file)}} (<code>${{esc(ev.raw_import)}}</code>)</li>`).join('')}}</ul>
    </div>
  `).join('');
}}
document.getElementById('playbook-list').innerHTML = scan.actions.length
  ? scan.actions.map(a => `
    <div class="action-card ${{esc(a.severity)}}">
      <h3>P${{a.priority}} [${{esc(a.severity.toUpperCase())}}] ${{esc(a.title)}}</h3>
      <div class="meta">Axis: <strong>${{esc(a.axis)}}</strong> · Impact Score: <strong>${{a.impact_score}}</strong> · Targets: ${{a.targets.map(t => `<code>${{esc(t)}}</code>`).join(', ')}}</div>
      <div>${{esc(a.why)}}</div>
      <div class="how">→ ${{esc(a.how)}}</div>
      ${{a.evidence.length ? `<ul class="ev-list">${{a.evidence.map(e => `<li>${{esc(e)}}</li>`).join('')}}</ul>` : ''}}
    </div>
  `).join('')
  : '<p style="color:var(--green);font-weight:600;">Zero high-priority architectural debt items found!</p>';

// SVG Charts: Hotspot Quadrant & Martin Main Sequence
function renderCharts() {{
  const mods = Object.values(scan.modules);
  // 1. Hotspot Quadrant
  const svgH = document.getElementById('svg-hotspot');
  const maxCC = Math.max(10, ...mods.map(m => m.cyclomatic_complexity));
  const maxBlast = Math.max(1, ...mods.map(m => m.transitive_dependents));
  const pad = 44, W = 560, H = 340;
  let hStr = `
    <rect x="${{W/2}}" y="18" width="${{W/2 - 18}}" height="${{(H-pad-18)/2}}" fill="rgba(239,68,68,0.09)" />
    <line x1="${{pad}}" y1="${{H-pad}}" x2="${{W-18}}" y2="${{H-pad}}" stroke="#334155" />
    <line x1="${{pad}}" y1="18" x2="${{pad}}" y2="${{H-pad}}" stroke="#334155" />
    <text x="${{W-24}}" y="${{H-12}}" fill="#8b9bb4" font-size="11" text-anchor="end">${{summary.git_available ? 'Git Volatility (0 -> 1)' : 'Normalized Blast Radius'}}</text>
    <text x="14" y="28" fill="#8b9bb4" font-size="11">CC</text>
    <text x="${{W-24}}" y="34" fill="#f87171" font-size="11" text-anchor="end">HIGH-PAIN HOTSPOTS</text>
  `;
  for (const m of mods) {{
    const xVal = summary.git_available ? m.volatility : (m.transitive_dependents / maxBlast);
    const cx = pad + xVal * (W - pad - 28);
    const cy = (H - pad) - (m.cyclomatic_complexity / maxCC) * (H - pad - 28);
    const r = 5 + (m.transitive_dependents / maxBlast) * 14;
    const fill = m.scc_id !== null ? 'rgba(239,68,68,0.75)' : (m.pain_score >= 12 ? 'rgba(251,191,36,0.75)' : 'rgba(56,189,248,0.55)');
    hStr += `<circle cx="${{cx.toFixed(1)}}" cy="${{cy.toFixed(1)}}" r="${{r.toFixed(1)}}" fill="${{fill}}" stroke="#fff" stroke-opacity="0.3"><title>${{esc(m.module_id)}} | Pain=${{m.pain_score}} | CC=${{m.cyclomatic_complexity}} | Commits=${{m.commits}} | Blast=${{m.transitive_dependents}}</title></circle>`;
  }}
  svgH.innerHTML = hStr;

  // 2. Martin Main Sequence
  const svgM = document.getElementById('svg-martin');
  let mStr = `
    <polygon points="${{pad}},${{H-pad}} ${{pad}},${{H-pad-110}} ${{pad+170}},${{H-pad}}" fill="rgba(239,68,68,0.12)" />
    <polygon points="${{W-18}},18 ${{W-18-170}},18 ${{W-18}},128" fill="rgba(251,191,36,0.10)" />
    <line x1="${{pad}}" y1="28" x2="${{W-28}}" y2="${{H-pad}}" stroke="#34d399" stroke-dasharray="5,5" />
    <line x1="${{pad}}" y1="${{H-pad}}" x2="${{W-18}}" y2="${{H-pad}}" stroke="#334155" />
    <line x1="${{pad}}" y1="18" x2="${{pad}}" y2="${{H-pad}}" stroke="#334155" />
    <text x="${{pad+8}}" y="${{H-pad-8}}" fill="#f87171" font-size="11">Zone of Pain</text>
    <text x="${{W-24}}" y="34" fill="#fbbf24" font-size="11" text-anchor="end">Zone of Uselessness</text>
    <text x="${{W-24}}" y="${{H-12}}" fill="#8b9bb4" font-size="11" text-anchor="end">Instability I = Ce/(Ca+Ce)</text>
    <text x="12" y="28" fill="#8b9bb4" font-size="11">Abstractness A</text>
  `;
  for (const m of mods) {{
    const cx = pad + m.instability * (W - pad - 28);
    const cy = (H - pad) - m.abstractness * (H - pad - 28);
    const fill = m.zone === 'zone-of-pain' ? '#ef4444' : (m.zone === 'zone-of-uselessness' ? '#fbbf24' : '#38bdf8');
    mStr += `<circle cx="${{cx.toFixed(1)}}" cy="${{cy.toFixed(1)}}" r="6" fill="${{fill}}" fill-opacity="0.78" stroke="#fff" stroke-opacity="0.35"><title>${{esc(m.module_id)}} | I=${{m.instability.toFixed(2)}} | A=${{m.abstractness.toFixed(2)}} | D=${{m.main_seq_distance.toFixed(2)}} (${{m.zone}})</title></circle>`;
  }}
  svgM.innerHTML = mStr;
}}
renderCharts();

// Sortable Modules Table
let sortKey = 'pain_score', sortAsc = false;
function renderModulesTable() {{
  const cols = [
    ['module_id', 'Module'], ['role', 'Role'], ['pain_score', 'Pain'], ['loc', 'LOC'],
    ['cyclomatic_complexity', 'CC'], ['fan_in', 'Ca'], ['fan_out', 'Ce'],
    ['transitive_dependents', 'Blast'], ['instability', 'I'], ['abstractness', 'A'],
    ['main_seq_distance', 'D'], ['depth_score', 'Depth'], ['commits', 'Commits'],
  ];
  const rows = Object.values(scan.modules).slice().sort((a, b) => {{
    const av = a[sortKey], bv = b[sortKey];
    const cmp = typeof av === 'string' ? av.localeCompare(bv) : (av - bv);
    return sortAsc ? cmp : -cmp;
  }});
  const tbl = document.getElementById('modules-table');
  tbl.innerHTML = `<thead><tr>${{cols.map(([k, lbl]) => `<th data-k="${{k}}">${{lbl}}${{sortKey === k ? (sortAsc ? ' ▲' : ' ▼') : ''}}</th>`).join('')}}</tr></thead>
    <tbody>${{rows.map(m => `<tr>
      <td><code>${{esc(m.module_id)}}</code></td>
      <td><span class="pill ${{esc(m.role)}}">${{esc(m.role)}}</span></td>
      <td><strong>${{m.pain_score}}</strong></td>
      <td>${{m.loc}}</td>
      <td>${{m.cyclomatic_complexity}}</td>
      <td>${{m.fan_in}}</td>
      <td>${{m.fan_out}}</td>
      <td>${{m.transitive_dependents}}</td>
      <td>${{m.instability.toFixed(2)}}</td>
      <td>${{m.abstractness.toFixed(2)}}</td>
      <td>${{m.main_seq_distance.toFixed(2)}}</td>
      <td>${{m.depth_score}}</td>
      <td>${{m.commits}}</td>
    </tr>`).join('')}}</tbody>`;
  tbl.querySelectorAll('th').forEach(th => th.addEventListener('click', () => {{
    if (sortKey === th.dataset.k) sortAsc = !sortAsc;
    else {{ sortKey = th.dataset.k; sortAsc = false; }}
    renderModulesTable();
  }}));
}}
renderModulesTable();

// Optional FR x DP Tab
if (verdict) {{
  document.getElementById('tab-btn-frdp').style.display = 'inline-block';
  function renderFrDpBlock(title, ma) {{
    let h = `<h3>${{esc(title)}} — <span class="badge ${{ma.is_lower_triangular ? 'good' : 'bad'}}">${{esc(ma.classification)}}</span></h3>`;
    if (ma.reangularity !== null) h += `<p class="hint">Reangularity R = ${{ma.reangularity}} · Semangularity S = ${{ma.semangularity}}</p>`;
    h += '<div class="matrix-wrap"><table class="dsm"><thead><tr><th>FR \\\\ DP</th>';
    ma.ordered_dp_ids.forEach(d => h += `<th class="col-h">${{esc(d)}}</th>`);
    h += '</tr></thead><tbody>';
    ma.ordered_fr_ids.forEach((f, r) => {{
      h += `<tr><th>${{esc(f)}}</th>`;
      ma.ordered_dp_ids.forEach((d, c) => {{
        const v = ma.matrix[r][c];
        let cls = 'empty', sym = '';
        if (v) {{ cls = r === c ? 'diag' : (r > c ? 'lower' : 'upper'); sym = r < c ? '▲' : 'X'; }}
        h += `<td class="cell ${{cls}}">${{sym}}</td>`;
      }});
      h += '</tr>';
    }});
    h += '</tbody></table></div>';
    return h;
  }}
  let frHtml = `<h2>MIT Axiomatic Design Penetration: ${{esc(verdict.project)}}</h2>`;
  frHtml += renderFrDpBlock('Conceptual [A] (FR × DP)', verdict.conceptual);
  if (verdict.effective) frHtml += '<div style="margin-top:20px;">' + renderFrDpBlock('Code-Verified [A_eff] = bool(A · (I + D)*)', verdict.effective) + '</div>';
  if (verdict.hidden_couplings.length) {{
    frHtml += `<h3 style="color:var(--red);margin-top:20px;">Hidden Code-Level Transitive Couplings Exposed (${{verdict.hidden_couplings.length}})</h3><ul class="ev-list">` +
      verdict.hidden_couplings.map(hc => `<li><strong>${{esc(hc.fr_id)}}</strong> implicitly coupled to <strong>${{esc(hc.dp_id)}}</strong> via <strong>${{esc(hc.via_dp_id)}}</strong> · path: <code>${{esc(hc.code_path.join(' -> '))}}</code></li>`).join('') + '</ul>';
  }}
  frHtml += '<h3 style="margin-top:18px;">Recommendations</h3><ul>' + verdict.recommendations.map(r => `<li>${{esc(r)}}</li>`).join('') + '</ul>';
  document.getElementById('frdp-content').innerHTML = frHtml;
}}
</script>
</body>
</html>
"""
