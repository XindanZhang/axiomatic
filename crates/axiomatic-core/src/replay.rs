//! Exact local-SCC incremental cut replayer on the precomputed condensed DAG.

use rayon::prelude::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap as HashMap;

use crate::bitset::{popcount_slice, BitMatrix};
use crate::csr::CsrDigraph;
use crate::cut_plan::{plan_scc_cuts, Cut, PlanConfig};
use crate::rounding::round_propagation_cost;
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

type AncestorPatches = (Vec<(usize, usize, u64)>, Vec<(usize, i64)>, i64);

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
    cid_words: Vec<usize>,
    anc_cids: Vec<usize>,
    anc_sizes: Vec<usize>,
    anc_deps: Vec<Vec<usize>>,
    direct_entries: Vec<Vec<usize>>,
    entry_lu: Vec<usize>,
}

/// Compact reusable scratch buffers sized to `num_anc * cid_words.len()` (fits in L1/L2 cache).
struct ReplayScratch {
    static_dep: Vec<u64>,
    anc_cur: Vec<u64>,
    anc_gen: Vec<u32>,
    gen: u32,
    row_tmp: Vec<u64>,
}

impl ReplayScratch {
    fn new() -> Self {
        Self { static_dep: Vec::new(), anc_cur: Vec::new(), anc_gen: Vec::new(), gen: 0, row_tmp: Vec::new() }
    }

    fn ensure_anc(&mut self, num_anc: usize, m: usize) {
        let need = num_anc.saturating_mul(m);
        if self.static_dep.len() < need { self.static_dep.resize(need, 0); }
        if self.anc_cur.len() < need { self.anc_cur.resize(need, 0); }
        if self.anc_gen.len() < num_anc { self.anc_gen.resize(num_anc, 0); }
        if self.row_tmp.len() < m { self.row_tmp.resize(m, 0); }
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
    changed_patches: Vec<(usize, usize, u64)>,
    changed_pop_deltas: Vec<(usize, i64)>,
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

        let old_cid_row = self.dep_mask.row(cid);
        let cid_words: Vec<usize> = old_cid_row
            .iter()
            .enumerate()
            .filter_map(|(w, &val)| (val != 0).then_some(w))
            .collect();
        let m = cid_words.len();

        let anc_cids = self.collect_strict_ancestors(cid);
        let num_anc = anc_cids.len();
        scratch.ensure_anc(num_anc, m);
        let mut anc_idx = vec![usize::MAX; self.comp_members.len()];
        for (i, &a) in anc_cids.iter().enumerate() {
            anc_idx[a] = i;
        }

        let mut anc_sizes = Vec::with_capacity(num_anc);
        let mut anc_deps = Vec::with_capacity(num_anc);
        let mut direct_entries = Vec::with_capacity(num_anc);

        for (i, &a) in anc_cids.iter().enumerate() {
            let a_members = &self.comp_members[a];
            anc_sizes.push(a_members.len());
            let base = i * m;
            let sm = &mut scratch.static_dep[base..base + m];
            sm.fill(0);
            for &u in a_members {
                let b = self.bit_of[u as usize] as usize;
                if let Ok(ci) = cid_words.binary_search(&(b >> 6)) {
                    sm[ci] |= 1u64 << (b & 63);
                }
            }
            let mut a_dep_list = Vec::new();
            let mut has_direct_c = false;
            for &d in &self.comp_deps[a] {
                if d == cid {
                    has_direct_c = true;
                } else if anc_idx[d] != usize::MAX {
                    a_dep_list.push(anc_idx[d]);
                } else {
                    let drow = self.dep_mask.row(d);
                    for (ci, &w) in cid_words.iter().enumerate() {
                        sm[ci] |= drow[w];
                    }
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

        let mut entry_lu = Vec::new();
        for de in &direct_entries {
            entry_lu.extend_from_slice(de);
        }
        entry_lu.sort_unstable();
        entry_lu.dedup();

        SccContext { cid, members, sub, ext_dep, cid_words, anc_cids, anc_sizes, anc_deps, direct_entries, entry_lu }
    }

    fn propagate_ancestors(
        &self,
        ctx: &SccContext,
        sub_info: (&BitMatrix, &[usize], &[bool], &[usize]),
        scratch: &mut ReplayScratch,
        record_changes: bool,
    ) -> AncestorPatches {
        let (sub_dep, sub_of, sub_changed, changed_ci) = sub_info;
        let num_anc = ctx.anc_cids.len();
        let m = ctx.cid_words.len();
        let gen = scratch.next_gen();
        let mut delta = 0i64;
        let mut patches = Vec::new();
        let mut pop_deltas = Vec::new();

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
            let anc_cid = ctx.anc_cids[i];
            let base_row = self.dep_mask.row(anc_cid);
            let static_base = i * m;
            let mut row_differs = false;
            let mut pop_delta = 0i64;
            for &ci in changed_ci {
                let w = ctx.cid_words[ci];
                let mut val = scratch.static_dep[static_base + ci];
                for &v in de {
                    val |= sub_dep.row(sub_of[v])[w];
                }
                for &d in &ctx.anc_deps[i] {
                    let src_w = if scratch.anc_gen[d] == gen {
                        scratch.anc_cur[d * m + ci]
                    } else {
                        self.dep_mask.row(ctx.anc_cids[d])[w]
                    };
                    val |= src_w;
                }
                scratch.row_tmp[ci] = val;
                let bw = base_row[w];
                if val != bw {
                    row_differs = true;
                    pop_delta += (val.count_ones() as i64) - (bw.count_ones() as i64);
                }
            }
            if row_differs {
                for &ci in changed_ci {
                    let v = scratch.row_tmp[ci];
                    scratch.anc_cur[static_base + ci] = v;
                    if record_changes {
                        patches.push((anc_cid, ctx.cid_words[ci], v));
                    }
                }
                scratch.anc_gen[i] = gen;
                delta += (ctx.anc_sizes[i] as i64) * pop_delta;
                if record_changes && pop_delta != 0 {
                    pop_deltas.push((anc_cid, pop_delta));
                }
            }
        }
        (patches, pop_deltas, delta)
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
                eval, sub_dep, changed_patches: Vec::new(), changed_pop_deltas: Vec::new(), delta_ones: 0,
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
        for (sc_id, sc) in eval.sccs.iter().enumerate() {
            new_c_ones += (sc.len() as i64) * (popcount_slice(sub_dep.row(sc_id)) as i64);
        }
        let mut delta_ones = new_c_ones - (k as i64) * (self.dep_pop[cid] as i64);

        let mut changed_patches = Vec::new();
        let mut changed_pop_deltas = Vec::new();
        if !ctx.anc_cids.is_empty() && !ctx.entry_lu.is_empty() {
            let mut entry_subs: Vec<usize> = ctx.entry_lu.iter().map(|&lu| sub_of[lu]).collect();
            entry_subs.sort_unstable();
            entry_subs.dedup();
            let mut changed_ci: Vec<usize> = Vec::new();
            for (ci, &w) in ctx.cid_words.iter().enumerate() {
                let ow = old_mask[w];
                if entry_subs.iter().any(|&sc| sub_dep.row(sc)[w] != ow) {
                    changed_ci.push(ci);
                }
            }
            if !changed_ci.is_empty() {
                let mut sub_changed = vec![false; num_sub];
                for &sc in &entry_subs {
                    let srow = sub_dep.row(sc);
                    sub_changed[sc] = changed_ci.iter().any(|&ci| {
                        let w = ctx.cid_words[ci];
                        srow[w] != old_mask[w]
                    });
                }
                let (p, pd, anc_delta) = self.propagate_ancestors(
                    ctx, (&sub_dep, &sub_of, &sub_changed, &changed_ci), scratch, record_changes,
                );
                delta_ones += anc_delta;
                changed_patches = p;
                changed_pop_deltas = pd;
            }
        }

        let new_total = (self.total_ones as i64 + delta_ones) as u64;
        let new_pc = round_propagation_cost(new_total, self.n);
        LocalOutcome {
            stats: (g_sccs, g_mods, g_upper, new_pc),
            eval, sub_dep, changed_patches, changed_pop_deltas, delta_ones,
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

        for (a, w, val) in outcome.changed_patches {
            self.dep_mask.row_mut(a)[w] = val;
        }
        for (a, pd) in outcome.changed_pop_deltas {
            self.dep_pop[a] = (self.dep_pop[a] as i64 + pd) as usize;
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
            for idx_m in 0..self.comp_members[nc].len() {
                let u = self.comp_members[nc][idx_m];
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
            for idx_m in 0..self.comp_members[a].len() {
                let u = self.comp_members[a][idx_m];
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
        for (offset, &c) in self.ordered_cids[slot..].iter().enumerate() {
            self.topo_pos[c] = slot + offset;
        }
    }
}

/// Evaluate a batch of single-edge what-if candidates in one native pass.
///
/// Intra-SCC cyclic candidates use fast local-SCC replay (parallelized across SCCs via Rayon);
/// out-of-range, self-loop, singleton-SCC, or cross-SCC candidates safely fall back to exact whole-graph `cut_stats`.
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
    let mut by_cid: HashMap<usize, Vec<usize>> = HashMap::default();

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
    let eval_one = |scratch: &mut ReplayScratch, local_of: &mut [u32], cid: usize| -> Vec<(usize, CutStats)> {
        let ctx = replayer.prepare_scc(cid, None, scratch);
        for (i, &u) in ctx.members.iter().enumerate() {
            local_of[u as usize] = i as u32;
        }
        let cands = &by_cid[&cid];
        let mut res = Vec::with_capacity(cands.len());
        for &ci in cands {
            let (u, v) = candidates[ci];
            let lu = local_of[u as usize];
            let lv = local_of[v as usize];
            let outcome = replayer.eval_local_cut(&ctx, &[(lu, lv)], scratch, (true, false));
            res.push((ci, outcome.stats));
        }
        for &u in &ctx.members {
            local_of[u as usize] = u32::MAX;
        }
        res
    };

    if cid_keys.len() >= 2 && candidates.len() >= 16 {
        let chunks: Vec<Vec<(usize, CutStats)>> = cid_keys
            .par_iter()
            .map_init(
                || (ReplayScratch::new(), vec![u32::MAX; graph.n]),
                |(scratch, local_of), &cid| eval_one(scratch, local_of, cid),
            )
            .collect();
        for chunk in chunks {
            for (ci, st) in chunk {
                out[ci] = st;
            }
        }
    } else {
        let mut scratch = ReplayScratch::new();
        let mut local_of = vec![u32::MAX; graph.n];
        for cid in cid_keys {
            for (ci, st) in eval_one(&mut scratch, &mut local_of, cid) {
                out[ci] = st;
            }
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
    let plan_one = |cid: usize| {
        let members = &analysis.sccs[cid];
        let sub = graph.subgraph(members);
        let plan = plan_scc_cuts(&sub, config);
        let ratio = -(members.len() as f64) / (plan.cuts.len() as f64);
        (ratio, plan.cuts.len(), members[0], cid, sub, plan)
    };
    let mut blocks: Vec<_> = if cyclic_cids.len() >= 4 {
        cyclic_cids.par_iter().map(|&cid| plan_one(cid)).collect()
    } else {
        cyclic_cids.iter().map(|&cid| plan_one(cid)).collect()
    };
    let mut total_weight = 0i64;
    let mut lower_bound = 0i64;
    for (_, _, _, _, _, plan) in &blocks {
        total_weight += plan.weight;
        lower_bound += plan.lower_bound;
    }

    blocks.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));

    let mut all_cuts = Vec::new();
    for (_, _, _, cid, _, plan) in &blocks {
        let members = &analysis.sccs[*cid];
        for &(lu, lv, w) in &plan.cuts {
            all_cuts.push((members[lu as usize], members[lv as usize], w));
        }
    }

    let mut steps = Vec::with_capacity(max_steps.min(all_cuts.len()));
    let mut scratch = ReplayScratch::new();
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
