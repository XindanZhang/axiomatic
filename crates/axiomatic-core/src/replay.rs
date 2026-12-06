//! Exact local-SCC incremental cut replayer on the precomputed condensed DAG.

use std::collections::HashMap;

use crate::bitset::{popcount_slice, round_propagation_cost, BitMatrix};
use crate::csr::CsrDigraph;
use crate::cut_plan::{plan_scc_cuts, Cut, PlanConfig};
use crate::scc::{local_cut_eval, DsmAnalysis, LocalEval};

#[inline]
fn or_slice_into(dst: &mut [u64], src: &[u64]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d |= s;
    }
}

#[inline]
fn set_row_bit(bm: &mut BitMatrix, r: usize, bit: usize) {
    bm.row_mut(r)[bit >> 6] |= 1u64 << (bit & 63);
}

/// Global cut evaluation stats `(cyclic_sccs, modules_in_cycles, upper_edges, propagation_cost)`.
pub type CutStats = (usize, usize, usize, f64);

/// Complete native zero-cycle plan output ready for Python model construction.
#[derive(Clone, Debug)]
pub struct ZeroCyclePlanResult {
    pub cuts: Vec<Cut>,
    pub total_weight: i64,
    pub lower_bound: i64,
    pub proven_optimal: bool,
    pub steps: Vec<(u32, u32, i64, usize, usize, usize, f64)>,
    pub final_propagation_cost: f64,
}

/// Precomputed external boundary of one cyclic SCC in the current condensed DAG.
struct SccContext {
    cid: usize,
    members: Vec<u32>,
    sub: CsrDigraph,
    ext_dep: BitMatrix,
    anc_cids: Vec<usize>,
    anc_sizes: Vec<usize>,
    anc_base_pop: Vec<usize>,
    anc_deps: Vec<Vec<usize>>,
    direct_entries: Vec<Vec<usize>>,
}

/// Reusable scratch buffers eliminating per-SCC and per-candidate multi-MB `BitMatrix` allocations.
struct ReplayScratch {
    words: usize,
    static_dep: BitMatrix,
    anc_cur: BitMatrix,
    anc_gen: Vec<u32>,
    gen: u32,
    row_tmp: Vec<u64>,
}

impl ReplayScratch {
    fn new(n: usize) -> Self {
        let words = n.div_ceil(64);
        Self {
            words,
            static_dep: BitMatrix::new(0, n),
            anc_cur: BitMatrix::new(0, n),
            anc_gen: Vec::new(),
            gen: 0,
            row_tmp: vec![0u64; words],
        }
    }

    fn ensure_anc(&mut self, num_anc: usize) {
        let need = num_anc * self.words;
        if self.static_dep.data.len() < need {
            self.static_dep.data.resize(need, 0);
        }
        self.static_dep.rows = num_anc;
        if self.anc_cur.data.len() < need {
            self.anc_cur.data.resize(need, 0);
        }
        self.anc_cur.rows = num_anc;
        if self.anc_gen.len() < num_anc {
            self.anc_gen.resize(num_anc, 0);
        }
    }

    fn next_gen(&mut self) -> u32 {
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.anc_gen.fill(0);
            self.gen = 1;
        }
        self.gen
    }
}

/// Local + ancestor reachability outcome for one cut evaluation inside an SCC.
struct LocalOutcome {
    stats: CutStats,
    eval: LocalEval,
    sub_dep: BitMatrix,
    changed_ancs: Vec<(usize, Vec<u64>)>,
    delta_ones: i64,
}

/// Mutable condensed-DAG state supporting exact local-SCC queries and sequential commits.
pub struct CondensedReplayer<'a> {
    graph: &'a CsrDigraph,
    n: usize,
    bit_of: &'a [u32],
    comp_members: Vec<Vec<u32>>,
    comp_of: Vec<usize>,
    comp_deps: Vec<Vec<usize>>,
    comp_rdeps: Vec<Vec<usize>>,
    dep_mask: BitMatrix,
    dep_pop: Vec<usize>,
    total_ones: u64,
    ordered_cids: Vec<usize>,
    topo_pos: Vec<usize>,
    base_local_upper: Vec<usize>,
    cur_cyclic_sccs: usize,
    cur_cyclic_mods: usize,
    cur_upper_edges: usize,
}

impl<'a> CondensedReplayer<'a> {
    pub fn new(graph: &'a CsrDigraph, analysis: &'a DsmAnalysis) -> Self {
        let n = graph.n;
        let num_c = analysis.sccs.len();
        let mut dep_pop = Vec::with_capacity(num_c);
        let mut total_ones = 0u64;
        for cid in 0..num_c {
            let pop = popcount_slice(analysis.dep_masks.row(cid));
            dep_pop.push(pop);
            total_ones += (analysis.sccs[cid].len() as u64) * (pop as u64);
        }

        let mut topo_pos = vec![0usize; num_c];
        for (idx, &cid) in analysis.ordered_cids.iter().enumerate() {
            topo_pos[cid] = idx;
        }

        let mut base_local_upper = vec![0usize; num_c];
        let mut cur_cyclic_sccs = 0usize;
        let mut cur_cyclic_mods = 0usize;
        let mut cur_upper_edges = 0usize;
        for (cid, comp) in analysis.sccs.iter().enumerate() {
            if comp.len() < 2 {
                continue;
            }
            cur_cyclic_sccs += 1;
            cur_cyclic_mods += comp.len();
            let mut u_cnt = 0usize;
            for &u in comp {
                let pu = analysis.pos[u as usize];
                for &v in graph.neighbors(u as usize) {
                    if analysis.comp_of[v as usize] == cid && analysis.pos[v as usize] > pu {
                        u_cnt += 1;
                    }
                }
            }
            base_local_upper[cid] = u_cnt;
            cur_upper_edges += u_cnt;
        }

        Self {
            graph,
            n,
            bit_of: &analysis.pos,
            comp_members: analysis.sccs.clone(),
            comp_of: analysis.comp_of.clone(),
            comp_deps: analysis.comp_deps.clone(),
            comp_rdeps: analysis.comp_rdeps.clone(),
            dep_mask: analysis.dep_masks.clone(),
            dep_pop,
            total_ones,
            ordered_cids: analysis.ordered_cids.clone(),
            topo_pos,
            base_local_upper,
            cur_cyclic_sccs,
            cur_cyclic_mods,
            cur_upper_edges,
        }
    }

    #[inline]
    fn propagation_cost(&self) -> f64 {
        round_propagation_cost(self.total_ones, self.n)
    }

    fn collect_strict_ancestors(&self, cid: usize) -> Vec<usize> {
        let mut seen = vec![false; self.comp_members.len()];
        let mut stack = self.comp_rdeps[cid].clone();
        let mut ancs = Vec::new();
        while let Some(a) = stack.pop() {
            if !seen[a] {
                seen[a] = true;
                ancs.push(a);
                for &parent in &self.comp_rdeps[a] {
                    if !seen[parent] {
                        stack.push(parent);
                    }
                }
            }
        }
        ancs.sort_unstable_by_key(|&a| self.topo_pos[a]);
        ancs
    }

    fn prepare_scc(
        &self,
        cid: usize,
        sub_opt: Option<CsrDigraph>,
        scratch: &mut ReplayScratch,
    ) -> SccContext {
        let members = self.comp_members[cid].clone();
        let k = members.len();
        let sub = sub_opt.unwrap_or_else(|| self.graph.subgraph(&members));
        let mut local_of = vec![u32::MAX; self.n];
        for (i, &u) in members.iter().enumerate() {
            local_of[u as usize] = i as u32;
        }

        let mut ext_dep = BitMatrix::new(k, self.n);
        for (lu, &u) in members.iter().enumerate() {
            set_row_bit(&mut ext_dep, lu, self.bit_of[u as usize] as usize);
            let dst = ext_dep.row_mut(lu);
            for &v in self.graph.neighbors(u as usize) {
                let cv = self.comp_of[v as usize];
                if cv != cid {
                    or_slice_into(dst, self.dep_mask.row(cv));
                }
            }
        }

        let anc_cids = self.collect_strict_ancestors(cid);
        let num_anc = anc_cids.len();
        scratch.ensure_anc(num_anc);
        let mut anc_idx = vec![usize::MAX; self.comp_members.len()];
        for (i, &a) in anc_cids.iter().enumerate() {
            anc_idx[a] = i;
        }

        let mut anc_sizes = Vec::with_capacity(num_anc);
        let mut anc_base_pop = Vec::with_capacity(num_anc);
        let mut anc_deps = Vec::with_capacity(num_anc);
        let mut direct_entries = Vec::with_capacity(num_anc);

        for (i, &a) in anc_cids.iter().enumerate() {
            let a_members = &self.comp_members[a];
            anc_sizes.push(a_members.len());
            anc_base_pop.push(self.dep_pop[a]);
            let sm = scratch.static_dep.row_mut(i);
            sm.fill(0);
            for &u in a_members {
                let b = self.bit_of[u as usize] as usize;
                sm[b >> 6] |= 1u64 << (b & 63);
            }
            let mut a_dep_list = Vec::new();
            let mut has_direct_c = false;
            for &d in &self.comp_deps[a] {
                if d == cid {
                    has_direct_c = true;
                } else if anc_idx[d] != usize::MAX {
                    a_dep_list.push(anc_idx[d]);
                } else {
                    or_slice_into(sm, self.dep_mask.row(d));
                }
            }
            anc_deps.push(a_dep_list);
            if has_direct_c {
                let mut entries = Vec::new();
                for &u in a_members {
                    for &v in self.graph.neighbors(u as usize) {
                        let lv = local_of[v as usize];
                        if lv != u32::MAX {
                            entries.push(lv as usize);
                        }
                    }
                }
                entries.sort_unstable();
                entries.dedup();
                direct_entries.push(entries);
            } else {
                direct_entries.push(Vec::new());
            }
        }

        SccContext {
            cid,
            members,
            sub,
            ext_dep,
            anc_cids,
            anc_sizes,
            anc_base_pop,
            anc_deps,
            direct_entries,
        }
    }

    fn propagate_ancestors(
        &self,
        ctx: &SccContext,
        sub_info: (&BitMatrix, &[usize], &[bool]),
        scratch: &mut ReplayScratch,
        record_changes: bool,
    ) -> (Vec<(usize, Vec<u64>)>, i64) {
        let (sub_dep, sub_of, sub_changed) = sub_info;
        let num_anc = ctx.anc_cids.len();
        let gen = scratch.next_gen();
        let mut delta = 0i64;
        let mut changed_ancs = Vec::new();

        for i in 0..num_anc {
            let de = &ctx.direct_entries[i];
            let mut dirty = !de.is_empty() && de.iter().all(|&v| sub_changed[sub_of[v]]);
            if !dirty {
                for &d in &ctx.anc_deps[i] {
                    if scratch.anc_gen[d] == gen {
                        dirty = true;
                        break;
                    }
                }
            }
            if !dirty {
                continue;
            }
            scratch.row_tmp.copy_from_slice(scratch.static_dep.row(i));
            for &v in de {
                or_slice_into(&mut scratch.row_tmp, sub_dep.row(sub_of[v]));
            }
            for &d in &ctx.anc_deps[i] {
                let src_row = if scratch.anc_gen[d] == gen {
                    scratch.anc_cur.row(d)
                } else {
                    self.dep_mask.row(ctx.anc_cids[d])
                };
                or_slice_into(&mut scratch.row_tmp, src_row);
            }
            let base_row = self.dep_mask.row(ctx.anc_cids[i]);
            if scratch.row_tmp.as_slice() != base_row {
                scratch.anc_cur.row_mut(i).copy_from_slice(&scratch.row_tmp);
                scratch.anc_gen[i] = gen;
                if record_changes {
                    changed_ancs.push((ctx.anc_cids[i], scratch.row_tmp.clone()));
                }
                let new_pop = popcount_slice(&scratch.row_tmp) as i64;
                let old_pop = ctx.anc_base_pop[i] as i64;
                delta += (ctx.anc_sizes[i] as i64) * (new_pop - old_pop);
            }
        }
        (changed_ancs, delta)
    }

    fn eval_local_cut(
        &self,
        ctx: &SccContext,
        local_removed: &[(u32, u32)],
        scratch: &mut ReplayScratch,
        flags: (bool, bool),
    ) -> LocalOutcome {
        let (count_upper, record_changes) = flags;
        let filtered = ctx.sub.without_edges(local_removed);
        let eval = local_cut_eval(&filtered, count_upper);
        let cid = ctx.cid;
        let k = ctx.members.len();
        let g_sccs = self.cur_cyclic_sccs.saturating_sub(1) + eval.cyc_sccs;
        let g_mods = self.cur_cyclic_mods.saturating_sub(k) + eval.cyc_mods;
        let g_upper = if count_upper {
            self.cur_upper_edges.saturating_sub(self.base_local_upper[cid]) + eval.upper
        } else {
            0
        };

        if eval.sccs.len() == 1 {
            let mut sub_dep = BitMatrix::new(1, self.n);
            sub_dep.row_mut(0).copy_from_slice(self.dep_mask.row(cid));
            return LocalOutcome {
                stats: (g_sccs, g_mods, g_upper, self.propagation_cost()),
                eval,
                sub_dep,
                changed_ancs: Vec::new(),
                delta_ones: 0,
            };
        }

        let num_sub = eval.sccs.len();
        let mut sub_dep = BitMatrix::new(num_sub, self.n);
        let mut sub_of = vec![0usize; k];
        for (sc_id, sc) in eval.sccs.iter().enumerate() {
            let dst = sub_dep.row_mut(sc_id);
            for &lu in sc {
                sub_of[lu as usize] = sc_id;
                or_slice_into(dst, ctx.ext_dep.row(lu as usize));
            }
        }
        for &sc_id in &eval.ordered_cids {
            for &d in &eval.comp_deps[sc_id] {
                sub_dep.or_row_into(sc_id, d);
            }
        }

        let old_mask = self.dep_mask.row(cid);
        let mut new_c_ones = 0i64;
        let mut sub_changed = Vec::with_capacity(num_sub);
        for (sc_id, sc) in eval.sccs.iter().enumerate() {
            new_c_ones += (sc.len() as i64) * (popcount_slice(sub_dep.row(sc_id)) as i64);
            sub_changed.push(sub_dep.row(sc_id) != old_mask);
        }
        let mut delta_ones = new_c_ones - (k as i64) * (self.dep_pop[cid] as i64);

        let changed_ancs = if ctx.anc_cids.is_empty() {
            Vec::new()
        } else {
            let (ch, anc_delta) = self.propagate_ancestors(
                ctx,
                (&sub_dep, &sub_of, &sub_changed),
                scratch,
                record_changes,
            );
            delta_ones += anc_delta;
            ch
        };

        let new_total = (self.total_ones as i64 + delta_ones) as u64;
        let new_pc = round_propagation_cost(new_total, self.n);
        LocalOutcome {
            stats: (g_sccs, g_mods, g_upper, new_pc),
            eval,
            sub_dep,
            changed_ancs,
            delta_ones,
        }
    }

    fn commit_outcome(&mut self, ctx: &SccContext, outcome: LocalOutcome) {
        let cid = ctx.cid;
        if outcome.eval.sccs.len() == 1 {
            self.cur_upper_edges = self.cur_upper_edges - self.base_local_upper[cid] + outcome.eval.upper;
            self.base_local_upper[cid] = outcome.eval.upper;
            return;
        }

        self.total_ones = (self.total_ones as i64 + outcome.delta_ones) as u64;
        self.cur_cyclic_sccs = self.cur_cyclic_sccs - 1 + outcome.eval.cyc_sccs;
        self.cur_cyclic_mods = self.cur_cyclic_mods - ctx.members.len() + outcome.eval.cyc_mods;
        self.cur_upper_edges = self.cur_upper_edges - self.base_local_upper[cid] + outcome.eval.upper;

        for (a, row) in &outcome.changed_ancs {
            self.dep_mask.row_mut(*a).copy_from_slice(row);
            self.dep_pop[*a] = popcount_slice(row);
        }

        let base_cid = self.comp_members.len();
        let num_sub = outcome.eval.sccs.len();
        let new_cids: Vec<usize> = (0..num_sub).map(|sc_id| base_cid + sc_id).collect();
        for (sc_id, sc) in outcome.eval.sccs.iter().enumerate() {
            let g_members: Vec<u32> = sc.iter().map(|&lu| ctx.members[lu as usize]).collect();
            let nc = new_cids[sc_id];
            for &u in &g_members {
                self.comp_of[u as usize] = nc;
            }
            self.comp_members.push(g_members);
            self.comp_deps.push(Vec::new());
            self.comp_rdeps.push(Vec::new());
            let row = outcome.sub_dep.row(sc_id);
            self.dep_mask.data.extend_from_slice(row);
            self.dep_mask.rows += 1;
            self.dep_pop.push(popcount_slice(row));
            self.base_local_upper.push(0);
            self.topo_pos.push(0);
        }

        self.rewire_split_scc(cid, base_cid, &new_cids, &outcome.eval);
    }

    fn rewire_split_scc(&mut self, cid: usize, base_cid: usize, new_cids: &[usize], eval: &LocalEval) {
        let old_deps = std::mem::take(&mut self.comp_deps[cid]);
        let old_rdeps = std::mem::take(&mut self.comp_rdeps[cid]);
        self.comp_members[cid].clear();

        for &d in &old_deps {
            self.comp_rdeps[d].retain(|&x| x != cid);
        }
        for &a in &old_rdeps {
            self.comp_deps[a].retain(|&x| x != cid);
        }

        for (sc_id, deps_sc) in eval.comp_deps.iter().enumerate() {
            let nc = new_cids[sc_id];
            for &d_sc in deps_sc {
                let nd = new_cids[d_sc];
                self.comp_deps[nc].push(nd);
                self.comp_rdeps[nd].push(nc);
            }
        }

        for &nc in new_cids {
            let members_nc = self.comp_members[nc].clone();
            for u in members_nc {
                for &v in self.graph.neighbors(u as usize) {
                    let cv = self.comp_of[v as usize];
                    if cv < base_cid {
                        self.comp_deps[nc].push(cv);
                        self.comp_rdeps[cv].push(nc);
                    }
                }
            }
        }

        for &a in &old_rdeps {
            let members_a = self.comp_members[a].clone();
            for u in members_a {
                for &v in self.graph.neighbors(u as usize) {
                    let cv = self.comp_of[v as usize];
                    if cv >= base_cid {
                        self.comp_deps[a].push(cv);
                        self.comp_rdeps[cv].push(a);
                    }
                }
            }
            self.comp_deps[a].sort_unstable();
            self.comp_deps[a].dedup();
        }

        for &nc in new_cids {
            self.comp_deps[nc].sort_unstable();
            self.comp_deps[nc].dedup();
            self.comp_rdeps[nc].sort_unstable();
            self.comp_rdeps[nc].dedup();
        }
        for &d in &old_deps {
            self.comp_rdeps[d].sort_unstable();
            self.comp_rdeps[d].dedup();
        }

        let slot = self.topo_pos[cid];
        let ordered_new: Vec<usize> = eval.ordered_cids.iter().map(|&sc_id| new_cids[sc_id]).collect();
        self.ordered_cids.splice(slot..=slot, ordered_new);
        for (idx, &c) in self.ordered_cids.iter().enumerate() {
            self.topo_pos[c] = idx;
        }
    }
}

/// Evaluate a batch of single-edge what-if candidates in one native pass.
///
/// Intra-SCC cyclic candidates use fast local-SCC replay; out-of-range, self-loop, singleton-SCC,
/// or cross-SCC candidates safely fall back to exact whole-graph `cut_stats` without panics or underflow.
pub fn simulate_what_if_batch(
    graph: &CsrDigraph,
    analysis: &DsmAnalysis,
    candidates: &[(u32, u32)],
) -> Vec<CutStats> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let replayer = CondensedReplayer::new(graph, analysis);
    let base_stats: CutStats = (
        replayer.cur_cyclic_sccs,
        replayer.cur_cyclic_mods,
        replayer.cur_upper_edges,
        analysis.propagation_cost,
    );
    let mut out = vec![base_stats; candidates.len()];
    let mut by_cid: HashMap<usize, Vec<usize>> = HashMap::new();

    for (ci, &(u, v)) in candidates.iter().enumerate() {
        let ui = u as usize;
        let vi = v as usize;
        if ui >= graph.n || vi >= graph.n || ui == vi {
            continue;
        }
        let cu = replayer.comp_of[ui];
        if cu == replayer.comp_of[vi] && replayer.comp_members[cu].len() >= 2 {
            by_cid.entry(cu).or_default().push(ci);
        } else {
            out[ci] = crate::scc::cut_stats(&graph.without_edges(&[(u, v)]), true);
        }
    }

    let mut cid_keys: Vec<usize> = by_cid.keys().copied().collect();
    cid_keys.sort_unstable();
    let mut scratch = ReplayScratch::new(graph.n);
    let mut local_of = vec![u32::MAX; graph.n];
    for cid in cid_keys {
        let ctx = replayer.prepare_scc(cid, None, &mut scratch);
        for (i, &u) in ctx.members.iter().enumerate() {
            local_of[u as usize] = i as u32;
        }
        for &ci in &by_cid[&cid] {
            let (u, v) = candidates[ci];
            let lu = local_of[u as usize];
            let lv = local_of[v as usize];
            let outcome = replayer.eval_local_cut(&ctx, &[(lu, lv)], &mut scratch, (true, false));
            out[ci] = outcome.stats;
        }
        for &u in &ctx.members {
            local_of[u as usize] = u32::MAX;
        }
    }
    out
}

/// Plan every cyclic SCC and replay the first `max_steps` cuts incrementally in one native pass.
pub fn compute_zero_cycle_plan(
    graph: &CsrDigraph,
    analysis: &DsmAnalysis,
    max_steps: usize,
    config: PlanConfig,
) -> Option<ZeroCyclePlanResult> {
    let cyclic_cids: Vec<usize> = (0..analysis.sccs.len())
        .filter(|&cid| analysis.sccs[cid].len() >= 2)
        .collect();
    if cyclic_cids.is_empty() {
        return None;
    }

    let mut replayer = CondensedReplayer::new(graph, analysis);
    let mut blocks = Vec::with_capacity(cyclic_cids.len());
    let mut total_weight = 0i64;
    let mut lower_bound = 0i64;

    for cid in cyclic_cids {
        let members = &analysis.sccs[cid];
        let sub = graph.subgraph(members);
        let plan = plan_scc_cuts(&sub, config);
        total_weight += plan.weight;
        lower_bound += plan.lower_bound;
        let ratio = -(members.len() as f64) / (plan.cuts.len() as f64);
        let first_member = members[0];
        let cut_count = plan.cuts.len();
        blocks.push((ratio, cut_count, first_member, cid, sub, plan));
    }

    blocks.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut all_cuts = Vec::new();
    for (_, _, _, cid, _, plan) in &blocks {
        let members = &analysis.sccs[*cid];
        for &(lu, lv, w) in &plan.cuts {
            all_cuts.push((members[lu as usize], members[lv as usize], w));
        }
    }

    let mut steps = Vec::with_capacity(max_steps.min(all_cuts.len()));
    let mut scratch = ReplayScratch::new(graph.n);
    let n_blocks = blocks.len();
    for (bi, (_, _, _, cid, sub, plan)) in blocks.into_iter().enumerate() {
        let ctx = replayer.prepare_scc(cid, Some(sub), &mut scratch);
        let mut local_removed = Vec::with_capacity(plan.cuts.len());
        let mut last_outcome: Option<LocalOutcome> = None;
        let mut all_replayed = true;
        let need_commit = bi + 1 < n_blocks;
        let n_cuts = plan.cuts.len();

        for (ci, &(lu, lv, w)) in plan.cuts.iter().enumerate() {
            local_removed.push((lu, lv));
            if steps.len() < max_steps {
                let record = need_commit && (ci + 1 == n_cuts);
                let outcome =
                    replayer.eval_local_cut(&ctx, &local_removed, &mut scratch, (true, record));
                let (ns, nc, nu, npc) = outcome.stats;
                steps.push((
                    ctx.members[lu as usize],
                    ctx.members[lv as usize],
                    w,
                    ns,
                    nc,
                    nu,
                    npc,
                ));
                last_outcome = Some(outcome);
            } else {
                all_replayed = false;
            }
        }

        if need_commit || !all_replayed {
            if all_replayed {
                if let Some(out) = last_outcome {
                    replayer.commit_outcome(&ctx, out);
                }
            } else {
                let full_out =
                    replayer.eval_local_cut(&ctx, &local_removed, &mut scratch, (false, true));
                replayer.commit_outcome(&ctx, full_out);
            }
        }
    }

    let final_pc = if steps.len() == all_cuts.len() {
        steps.last().map(|s| s.6).unwrap_or(0.0)
    } else {
        replayer.propagation_cost()
    };

    Some(ZeroCyclePlanResult {
        cuts: all_cuts,
        total_weight,
        lower_bound,
        proven_optimal: lower_bound == total_weight,
        steps,
        final_propagation_cost: final_pc,
    })
}

#[cfg(test)]
mod tests {
    use super::{compute_zero_cycle_plan, simulate_what_if_batch};
    use crate::csr::CsrDigraph;
    use crate::cut_plan::PlanConfig;
    use crate::scc::{analyze_dsm, cut_stats, propagation_cost};

    #[test]
    fn incremental_replay_matches_full_graph_on_chain_and_diamond() {
        let edges = vec![
            (0, 1, 1), (0, 2, 1), (0, 7, 1),
            (1, 3, 1), (1, 5, 1), (2, 4, 1),
            (3, 4, 2), (4, 5, 2), (5, 3, 1),
            (4, 6, 1), (5, 8, 1),
            (6, 7, 3), (7, 8, 3), (8, 6, 1),
            (7, 9, 1), (8, 9, 1),
        ];
        let g = CsrDigraph::from_edges(10, &edges);
        let analysis = analyze_dsm(&g);

        let cands = vec![(5, 3), (3, 4), (8, 6), (6, 7)];
        let wif = simulate_what_if_batch(&g, &analysis, &cands);
        for (i, &c) in cands.iter().enumerate() {
            let expected = cut_stats(&g.without_edges(&[c]), true);
            assert_eq!(wif[i], expected, "what-if mismatch for {c:?}");
        }

        for ms in [0, 1, 2, 10] {
            let plan = compute_zero_cycle_plan(&g, &analysis, ms, PlanConfig::default()).unwrap();
            let mut rem = Vec::new();
            for (i, &(u, v, _)) in plan.cuts.iter().enumerate() {
                rem.push((u, v));
                if i < plan.steps.len() {
                    let st = plan.steps[i];
                    let exp = cut_stats(&g.without_edges(&rem), true);
                    assert_eq!((st.3, st.4, st.5, st.6), exp, "step {i} ms={ms}");
                }
            }
            assert_eq!(plan.final_propagation_cost, propagation_cost(&g.without_edges(&rem)));
        }
    }

    #[test]
    fn what_if_guards_non_cyclic_cross_scc_and_oob_candidates() {
        let dag = CsrDigraph::from_edges(2, &[(1, 0, 1)]);
        let a_dag = analyze_dsm(&dag);
        let res = simulate_what_if_batch(&dag, &a_dag, &[(1, 0), (0, 0), (99, 0), (0, 99)]);
        assert_eq!(res[0], (0, 0, 0, 0.5));
        assert_eq!(res[1], (0, 0, 0, 0.75));
        assert_eq!(res[2], (0, 0, 0, 0.75));
        assert_eq!(res[3], (0, 0, 0, 0.75));
    }
}
