//! Iterative Tarjan SCC, condensation topological sort, exact/greedy feedback ordering, and bitset reachability.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::bitset::{popcount_slice, round_propagation_cost, BitMatrix};
use crate::csr::CsrDigraph;

pub const EXACT_ORDER_MAX_NODES: usize = 10;

/// Condensed DAG of strongly connected components.
#[derive(Clone, Debug)]
pub struct Condensation {
    pub ordered_cids: Vec<usize>,
    pub layer: Vec<u32>,
    pub comp_of: Vec<usize>,
    pub comp_deps: Vec<Vec<usize>>,
    pub comp_rdeps: Vec<Vec<usize>>,
}

/// Complete single-pass DSM graph analysis over a `CsrDigraph`.
#[derive(Clone, Debug)]
pub struct DsmAnalysis {
    pub order: Vec<u32>,
    pub pos: Vec<u32>,
    pub cycles: Vec<Vec<u32>>,
    pub node_layer: Vec<u32>,
    pub sccs: Vec<Vec<u32>>,
    pub ordered_cids: Vec<usize>,
    pub comp_of: Vec<usize>,
    pub comp_deps: Vec<Vec<usize>>,
    pub comp_rdeps: Vec<Vec<usize>>,
    pub dep_masks: BitMatrix,
    pub rdep_masks: BitMatrix,
    pub propagation_cost: f64,
}

/// Output of single-pass local SCC cut evaluation.
#[derive(Clone, Debug)]
pub struct LocalEval {
    pub sccs: Vec<Vec<u32>>,
    pub ordered_cids: Vec<usize>,
    pub comp_deps: Vec<Vec<usize>>,
    pub cyc_sccs: usize,
    pub cyc_mods: usize,
    pub upper: usize,
}

/// Reachability bitmasks for reverse-insertion cut ordering.
#[derive(Clone, Debug)]
pub struct ReachabilityData {
    pub comp_of: Vec<usize>,
    pub desc: BitMatrix,
    pub anc: BitMatrix,
    pub cyclic_words: Vec<u64>,
}

/// Iterative Tarjan SCC; each component comes out sorted ascending by node index.
pub fn tarjan_scc(graph: &CsrDigraph) -> Vec<Vec<u32>> {
    let n = graph.n;
    let mut index = vec![u32::MAX; n];
    let mut low = vec![0u32; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::with_capacity(n);
    let mut call_stack: Vec<(usize, usize)> = Vec::new();
    let mut sccs: Vec<Vec<u32>> = Vec::new();
    let mut counter = 0u32;

    for start in 0..n {
        if index[start] != u32::MAX {
            continue;
        }
        index[start] = counter;
        low[start] = counter;
        counter += 1;
        stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((v, next_i)) = call_stack.last_mut() {
            let v = *v;
            let nbrs = graph.neighbors(v);
            let mut descended = false;
            while *next_i < nbrs.len() {
                let w = nbrs[*next_i] as usize;
                *next_i += 1;
                if index[w] == u32::MAX {
                    index[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call_stack.push((w, 0));
                    descended = true;
                    break;
                }
                if on_stack[w] && index[w] < low[v] {
                    low[v] = index[w];
                }
            }
            if descended {
                continue;
            }
            call_stack.pop();
            if let Some(&(parent, _)) = call_stack.last() {
                if low[v] < low[parent] {
                    low[parent] = low[v];
                }
            }
            if low[v] == index[v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack[w] = false;
                    comp.push(w as u32);
                    if w == v {
                        break;
                    }
                }
                comp.sort_unstable();
                sccs.push(comp);
            }
        }
    }
    sccs
}

/// Topologically sort SCCs (dependencies first) with deterministic `(layer, -fan_in, first_member)` tie-breaking.
pub fn condense(graph: &CsrDigraph, sccs: &[Vec<u32>]) -> Condensation {
    let n = graph.n;
    let num_c = sccs.len();
    let mut comp_of = vec![0usize; n];
    for (cid, comp) in sccs.iter().enumerate() {
        for &u in comp {
            comp_of[u as usize] = cid;
        }
    }

    let mut comp_deps: Vec<Vec<usize>> = vec![Vec::new(); num_c];
    let mut comp_rdeps: Vec<Vec<usize>> = vec![Vec::new(); num_c];
    for u in 0..n {
        let cu = comp_of[u];
        for &v in graph.neighbors(u) {
            let cv = comp_of[v as usize];
            if cu != cv {
                comp_deps[cu].push(cv);
                comp_rdeps[cv].push(cu);
            }
        }
    }
    for d in &mut comp_deps {
        d.sort_unstable();
        d.dedup();
    }
    for r in &mut comp_rdeps {
        r.sort_unstable();
        r.dedup();
    }

    let mut in_deg: Vec<usize> = comp_deps.iter().map(Vec::len).collect();
    let mut layer = vec![0u32; num_c];
    let mut ready: BinaryHeap<Reverse<(u32, isize, u32, usize)>> = BinaryHeap::new();
    for c in 0..num_c {
        if in_deg[c] == 0 {
            let neg_fan_in = -(comp_rdeps[c].len() as isize);
            ready.push(Reverse((0, neg_fan_in, sccs[c][0], c)));
        }
    }

    let mut ordered_cids = Vec::with_capacity(num_c);
    while let Some(Reverse((_, _, _, c))) = ready.pop() {
        ordered_cids.push(c);
        let nxt_layer = layer[c] + 1;
        for &consumer in &comp_rdeps[c] {
            if layer[consumer] < nxt_layer {
                layer[consumer] = nxt_layer;
            }
            in_deg[consumer] -= 1;
            if in_deg[consumer] == 0 {
                let neg_fan_in = -(comp_rdeps[consumer].len() as isize);
                ready.push(Reverse((layer[consumer], neg_fan_in, sccs[consumer][0], consumer)));
            }
        }
    }

    Condensation {
        ordered_cids,
        layer,
        comp_of,
        comp_deps,
        comp_rdeps,
    }
}

const MAX_EXACT_DP_NODES: usize = 20;

/// Exact `O(k * 2^k)` bitmask DP minimizing upper-triangle feedback edge weight.
pub fn exact_order_scc(members: &[u32], weight: &[Vec<i64>]) -> Vec<u32> {
    let k = members.len();
    if k <= 1 || k > MAX_EXACT_DP_NODES || weight.len() < k || weight.iter().take(k).any(|r| r.len() < k) {
        return members.to_vec();
    }
    let size = 1usize << k;
    let mut in_pen = vec![vec![0i64; size]; k];
    for j in 0..k {
        let col = &mut in_pen[j];
        for mask in 1..size {
            let low = mask & mask.wrapping_neg();
            let bit = low.trailing_zeros() as usize;
            col[mask] = col[mask ^ low] + weight[bit][j];
        }
    }

    let mut dp = vec![i64::MAX; size];
    let mut parent = vec![0u8; size];
    dp[0] = 0;
    for mask in 0..size {
        let cur = dp[mask];
        if cur == i64::MAX {
            continue;
        }
        for (j, col) in in_pen.iter().enumerate() {
            let bit = 1usize << j;
            if (mask & bit) != 0 {
                continue;
            }
            let nmask = mask | bit;
            let cand = cur + col[mask];
            if cand < dp[nmask] {
                dp[nmask] = cand;
                parent[nmask] = j as u8;
            }
        }
    }

    let mut order = Vec::with_capacity(k);
    let mut mask = size - 1;
    while mask != 0 {
        let last = parent[mask] as usize;
        order.push(members[last]);
        mask ^= 1usize << last;
    }
    order.reverse();
    order
}

/// Exact `O(k * 2^k)` DP directly on in-range `members` of a `CsrDigraph` (falls back to greedy for `k > 20`).
pub fn exact_feedback_order(graph: &CsrDigraph, members: &[u32]) -> Vec<u32> {
    let mut seen = vec![false; graph.n];
    let mut valid = Vec::with_capacity(members.len());
    for &u in members {
        let ui = u as usize;
        if ui < graph.n && !seen[ui] {
            seen[ui] = true;
            valid.push(u);
        }
    }
    let k = valid.len();
    if k <= 1 {
        return valid;
    }
    if k > MAX_EXACT_DP_NODES {
        return greedy_order_members(graph, &valid);
    }
    let mut local = vec![u32::MAX; graph.n];
    for (i, &u) in valid.iter().enumerate() {
        local[u as usize] = i as u32;
    }
    let mut weight = vec![vec![0i64; k]; k];
    for (i, &u) in valid.iter().enumerate() {
        let nbrs = graph.neighbors(u as usize);
        let wts = graph.weights_of(u as usize);
        for idx in 0..nbrs.len() {
            let j = local[nbrs[idx] as usize];
            if j != u32::MAX {
                weight[i][j as usize] = wts[idx];
            }
        }
    }
    exact_order_scc(&valid, &weight)
}

/// Eades-Lin-Smyth greedy ordering in `O((V + E) log V)` with exact tie-breaking.
fn greedy_order_scc(
    members: &[u32],
    out_adj: &[Vec<(usize, i64)>],
    in_adj: &[Vec<(usize, i64)>],
) -> Vec<u32> {
    let k = members.len();
    let mut out_w = vec![0i64; k];
    let mut in_w = vec![0i64; k];
    for i in 0..k {
        out_w[i] = out_adj[i].iter().map(|&(_, wt)| wt).sum();
        in_w[i] = in_adj[i].iter().map(|&(_, wt)| wt).sum();
    }

    let mut alive = vec![true; k];
    let mut sinks: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    let mut sources: BinaryHeap<Reverse<usize>> = BinaryHeap::new();
    let mut best: BinaryHeap<Reverse<(i64, usize)>> = BinaryHeap::with_capacity(k * 2);
    for i in 0..k {
        if out_w[i] == 0 {
            sinks.push(Reverse(i));
        }
        if in_w[i] == 0 {
            sources.push(Reverse(i));
        }
        best.push(Reverse((out_w[i] - in_w[i], i)));
    }

    let mut left = Vec::with_capacity(k);
    let mut right = Vec::new();
    for _ in 0..k {
        let mut chosen = usize::MAX;
        while let Some(Reverse(i)) = sinks.pop() {
            if alive[i] {
                chosen = i;
                left.push(i);
                break;
            }
        }
        if chosen == usize::MAX {
            while let Some(Reverse(i)) = sources.pop() {
                if alive[i] {
                    chosen = i;
                    right.push(i);
                    break;
                }
            }
        }
        if chosen == usize::MAX {
            while let Some(Reverse((diff, i))) = best.pop() {
                if alive[i] && diff == out_w[i] - in_w[i] {
                    chosen = i;
                    left.push(i);
                    break;
                }
            }
        }

        alive[chosen] = false;
        for &(j, wt) in &in_adj[chosen] {
            if wt != 0 && alive[j] {
                out_w[j] -= wt;
                best.push(Reverse((out_w[j] - in_w[j], j)));
                if out_w[j] == 0 {
                    sinks.push(Reverse(j));
                }
            }
        }
        for &(j, wt) in &out_adj[chosen] {
            if wt != 0 && alive[j] {
                in_w[j] -= wt;
                best.push(Reverse((out_w[j] - in_w[j], j)));
                if in_w[j] == 0 {
                    sources.push(Reverse(j));
                }
            }
        }
    }

    right.reverse();
    let mut result = Vec::with_capacity(k);
    for i in left {
        result.push(members[i]);
    }
    for i in right {
        result.push(members[i]);
    }
    result
}

fn greedy_order_members(graph: &CsrDigraph, members: &[u32]) -> Vec<u32> {
    let k = members.len();
    let mut local = vec![u32::MAX; graph.n];
    for (i, &u) in members.iter().enumerate() {
        local[u as usize] = i as u32;
    }
    let mut out_adj = vec![Vec::new(); k];
    let mut in_adj = vec![Vec::new(); k];
    for (i, &u) in members.iter().enumerate() {
        let nbrs = graph.neighbors(u as usize);
        let wts = graph.weights_of(u as usize);
        for idx in 0..nbrs.len() {
            let j = local[nbrs[idx] as usize];
            if j != u32::MAX {
                let ju = j as usize;
                out_adj[i].push((ju, wts[idx]));
                in_adj[ju].push((i, wts[idx]));
            }
        }
    }
    greedy_order_scc(members, &out_adj, &in_adj)
}

/// Min-feedback ordering of ascending `members` (exact DP for `k <= 10`, Eades-Lin-Smyth above).
pub fn order_members(graph: &CsrDigraph, members: &[u32]) -> Vec<u32> {
    let k = members.len();
    if k <= 1 {
        return members.to_vec();
    }
    if k <= EXACT_ORDER_MAX_NODES {
        return exact_feedback_order(graph, members);
    }
    greedy_order_members(graph, members)
}

/// Compute transitive dependency (and optional dependent) bitmasks per SCC plus Propagation Cost.
pub fn reach_masks(
    num_nodes: usize,
    sccs: &[Vec<u32>],
    cond: &Condensation,
    bit_of: &[u32],
    need_rdep: bool,
) -> (BitMatrix, Option<BitMatrix>, f64) {
    let num_c = sccs.len();
    let mut own = BitMatrix::new(num_c, num_nodes);
    for (cid, comp) in sccs.iter().enumerate() {
        let row = own.row_mut(cid);
        for &u in comp {
            let b = bit_of[u as usize] as usize;
            row[b >> 6] |= 1u64 << (b & 63);
        }
    }

    let mut dep = own.clone();
    for &cid in &cond.ordered_cids {
        for &d in &cond.comp_deps[cid] {
            dep.or_row_into(cid, d);
        }
    }

    let rdep = if need_rdep {
        let mut r = own;
        for &cid in cond.ordered_cids.iter().rev() {
            for &d in &cond.comp_rdeps[cid] {
                r.or_row_into(cid, d);
            }
        }
        Some(r)
    } else {
        None
    };

    let mut total_ones = 0u64;
    for (cid, comp) in sccs.iter().enumerate() {
        total_ones += (comp.len() as u64) * (popcount_slice(dep.row(cid)) as u64);
    }
    let pc = round_propagation_cost(total_ones, num_nodes);
    (dep, rdep, pc)
}

/// Count `(cyclic_sccs, modules_in_cycles, upper_triangle_edges)` using only cyclic SCCs.
fn count_cyclic_upper(graph: &CsrDigraph, sccs: &[Vec<u32>]) -> (usize, usize, usize) {
    let n = graph.n;
    let mut cyc_sccs = 0usize;
    let mut cyc_mods = 0usize;
    let mut upper = 0usize;
    let mut sc_pos: Vec<i32> = Vec::new();

    for comp in sccs {
        if comp.len() < 2 {
            continue;
        }
        cyc_sccs += 1;
        cyc_mods += comp.len();
        let ordered = order_members(graph, comp);
        if sc_pos.is_empty() {
            sc_pos.resize(n, -1);
        }
        for (idx_u, &u) in ordered.iter().enumerate() {
            sc_pos[u as usize] = idx_u as i32;
        }
        for &u in &ordered {
            let pu = sc_pos[u as usize];
            for &v in graph.neighbors(u as usize) {
                if sc_pos[v as usize] > pu {
                    upper += 1;
                }
            }
        }
        for &u in &ordered {
            sc_pos[u as usize] = -1;
        }
    }
    (cyc_sccs, cyc_mods, upper)
}

/// Single-pass DSM ordering, condensation, and transitive reachability bitmasks.
pub fn analyze_dsm(graph: &CsrDigraph) -> DsmAnalysis {
    let n = graph.n;
    if n == 0 {
        return DsmAnalysis {
            order: Vec::new(),
            pos: Vec::new(),
            cycles: Vec::new(),
            node_layer: Vec::new(),
            sccs: Vec::new(),
            ordered_cids: Vec::new(),
            comp_of: Vec::new(),
            comp_deps: Vec::new(),
            comp_rdeps: Vec::new(),
            dep_masks: BitMatrix::new(0, 0),
            rdep_masks: BitMatrix::new(0, 0),
            propagation_cost: 0.0,
        };
    }

    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let mut order = Vec::with_capacity(n);
    let mut cycles = Vec::new();
    let mut node_layer = vec![0u32; n];
    for &cid in &cond.ordered_cids {
        let lay = cond.layer[cid];
        if sccs[cid].len() >= 2 {
            let ordered_comp = order_members(graph, &sccs[cid]);
            for &u in &ordered_comp {
                order.push(u);
                node_layer[u as usize] = lay;
            }
            cycles.push(ordered_comp);
        } else {
            let u = sccs[cid][0];
            order.push(u);
            node_layer[u as usize] = lay;
        }
    }

    let mut pos = vec![0u32; n];
    for (idx_u, &u) in order.iter().enumerate() {
        pos[u as usize] = idx_u as u32;
    }

    let (dep_masks, rdep_opt, propagation_cost) = reach_masks(n, &sccs, &cond, &pos, true);
    let rdep_masks = rdep_opt.unwrap_or_else(|| BitMatrix::new(sccs.len(), n));
    DsmAnalysis {
        order,
        pos,
        cycles,
        node_layer,
        sccs,
        ordered_cids: cond.ordered_cids,
        comp_of: cond.comp_of,
        comp_deps: cond.comp_deps,
        comp_rdeps: cond.comp_rdeps,
        dep_masks,
        rdep_masks,
        propagation_cost,
    }
}

/// Lower-triangular ordering `(order, cycles, node_layer)` without reachability bitmasks.
pub fn lower_triangular_order(graph: &CsrDigraph) -> (Vec<u32>, Vec<Vec<u32>>, Vec<u32>) {
    let n = graph.n;
    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let mut order = Vec::with_capacity(n);
    let mut cycles = Vec::new();
    let mut node_layer = vec![0u32; n];
    for &cid in &cond.ordered_cids {
        let lay = cond.layer[cid];
        if sccs[cid].len() >= 2 {
            let ordered_comp = order_members(graph, &sccs[cid]);
            for &u in &ordered_comp {
                order.push(u);
                node_layer[u as usize] = lay;
            }
            cycles.push(ordered_comp);
        } else {
            let u = sccs[cid][0];
            order.push(u);
            node_layer[u as usize] = lay;
        }
    }
    (order, cycles, node_layer)
}

/// Single-pass local Tarjan + condensation + optional cyclic upper-edge count.
pub fn local_cut_eval(graph: &CsrDigraph, count_upper: bool) -> LocalEval {
    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let (cyc_sccs, cyc_mods, upper) = if count_upper {
        count_cyclic_upper(graph, &sccs)
    } else {
        let cs = sccs.iter().filter(|c| c.len() >= 2).count();
        let cm: usize = sccs.iter().filter(|c| c.len() >= 2).map(Vec::len).sum();
        (cs, cm, 0)
    };
    LocalEval {
        sccs,
        ordered_cids: cond.ordered_cids,
        comp_deps: cond.comp_deps,
        cyc_sccs,
        cyc_mods,
        upper,
    }
}

/// Single-pass `(cyclic_sccs, modules_in_cycles, upper_edges, propagation_cost or -1.0)`.
pub fn cut_stats(graph: &CsrDigraph, with_pc: bool) -> (usize, usize, usize, f64) {
    let n = graph.n;
    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let (cyc_sccs, cyc_mods, upper) = count_cyclic_upper(graph, &sccs);
    if !with_pc {
        return (cyc_sccs, cyc_mods, upper, -1.0);
    }
    if n == 0 {
        return (cyc_sccs, cyc_mods, upper, 0.0);
    }
    let identity: Vec<u32> = (0..n as u32).collect();
    let (_, _, pc) = reach_masks(n, &sccs, &cond, &identity, false);
    (cyc_sccs, cyc_mods, upper, pc)
}

/// Compute exact Propagation Cost alone (skipping `rdep` and member ordering).
pub fn propagation_cost(graph: &CsrDigraph) -> f64 {
    let n = graph.n;
    if n == 0 {
        return 0.0;
    }
    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let identity: Vec<u32> = (0..n as u32).collect();
    let (_, _, pc) = reach_masks(n, &sccs, &cond, &identity, false);
    pc
}

/// Transitive reachability bitmasks indexed by raw node id `0..n-1`.
pub fn reachability(graph: &CsrDigraph) -> ReachabilityData {
    let n = graph.n;
    let sccs = tarjan_scc(graph);
    let cond = condense(graph, &sccs);
    let identity: Vec<u32> = (0..n as u32).collect();
    let (desc, anc_opt, _) = reach_masks(n, &sccs, &cond, &identity, true);
    let anc = anc_opt.unwrap_or_else(|| BitMatrix::new(sccs.len(), n));
    let mut cyclic_words = vec![0u64; n.div_ceil(64)];
    for comp in &sccs {
        if comp.len() > 1 {
            for &u in comp {
                let ui = u as usize;
                cyclic_words[ui >> 6] |= 1u64 << (ui & 63);
            }
        }
    }
    ReachabilityData {
        comp_of: cond.comp_of,
        desc,
        anc,
        cyclic_words,
    }
}

#[cfg(test)]
mod tests {
    use super::{analyze_dsm, cut_stats, propagation_cost};
    use crate::csr::CsrDigraph;

    #[test]
    fn clean_dag_and_cycle_analysis() {
        let dag = CsrDigraph::from_edges(4, &[(1, 0, 1), (2, 1, 1), (3, 2, 1)]);
        let a = analyze_dsm(&dag);
        assert_eq!(a.order, vec![0, 1, 2, 3]);
        assert!(a.cycles.is_empty());
        assert_eq!(a.propagation_cost, 0.625);
        assert_eq!(propagation_cost(&dag), 0.625);

        let cyc = CsrDigraph::from_edges(3, &[(0, 1, 3), (1, 2, 3), (2, 0, 1)]);
        let st = cut_stats(&cyc, true);
        assert_eq!(st, (1, 3, 1, 1.0));
    }

    #[test]
    fn exact_feedback_order_handles_oob_and_large_k() {
        use super::exact_feedback_order;

        let dag = CsrDigraph::from_edges(2, &[(1, 0, 1)]);
        assert_eq!(exact_feedback_order(&dag, &[99, 100]), Vec::<u32>::new());
        assert_eq!(exact_feedback_order(&dag, &[1, 99, 0, 1]), vec![0, 1]);

        let ring_edges: Vec<(u32, u32, i64)> = (0..26u32).map(|i| (i, (i + 1) % 26, 1)).collect();
        let ring = CsrDigraph::from_edges(26, &ring_edges);
        let all: Vec<u32> = (0..26u32).collect();
        let mut ord = exact_feedback_order(&ring, &all);
        ord.sort_unstable();
        assert_eq!(ord, all);
    }
}
