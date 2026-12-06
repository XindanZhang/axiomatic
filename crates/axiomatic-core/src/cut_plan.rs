//! Single-SCC feedback arc set planner: exact DP / Pearce-Kelly minimalization,
//! local-ratio cycle-packing lower bound, and reverse-insertion early-release ordering.

use std::cmp::Reverse;
use std::collections::VecDeque;

use crate::csr::CsrDigraph;
use crate::scc::{exact_feedback_order, lower_triangular_order, reachability};

/// Weighted directed edge `(src, dst, weight)`.
pub type Cut = (u32, u32, i64);

/// Deterministic thresholds and work budgets matching Python `cut_engine.py`.
#[derive(Clone, Copy, Debug)]
pub struct PlanConfig {
    pub exact_fas_max_nodes: usize,
    pub reverse_insertion_budget: usize,
    pub lower_bound_budget: usize,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self {
            exact_fas_max_nodes: 12,
            reverse_insertion_budget: 4_000_000,
            lower_bound_budget: 2_000_000,
        }
    }
}

/// Complete irredundant zero-cycle cut plan for one strongly connected component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SccCutPlan {
    pub cuts: Vec<Cut>,
    pub weight: i64,
    pub lower_bound: i64,
    pub proven_optimal: bool,
}

fn and_not_popcount(a: &[u64], b: &[u64], exclude: &[u64]) -> usize {
    let mut total = 0usize;
    for i in 0..a.len() {
        total += (a[i] & b[i] & !exclude[i]).count_ones() as usize;
    }
    total
}

/// Irredundant feedback arc set seeded by `order` via Pearce-Kelly incremental topological ordering.
pub fn minimal_feedback_cuts(graph: &CsrDigraph, order: &[u32]) -> Vec<Cut> {
    let n = graph.n;
    let mut rank = vec![0usize; n];
    for (i, &u) in order.iter().enumerate() {
        rank[u as usize] = i;
    }

    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut pred: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut backward: Vec<Cut> = Vec::new();
    for u in 0..n {
        let nbrs = graph.neighbors(u);
        let wts = graph.weights_of(u);
        for idx in 0..nbrs.len() {
            let v = nbrs[idx] as usize;
            if rank[u] > rank[v] {
                succ[u].push(v);
                pred[v].push(u);
            } else {
                backward.push((u as u32, v as u32, wts[idx]));
            }
        }
    }
    backward.sort_unstable_by_key(|&(u, v, w)| (Reverse(w), u, v));

    let mut mark = vec![0u32; n];
    let mut stamp = 0u32;
    let mut cuts = Vec::new();
    let mut stack = Vec::new();
    let mut fwd = Vec::new();
    let mut bwd = Vec::new();
    let mut slots = Vec::new();

    for (u32_u, u32_v, w) in backward {
        let u = u32_u as usize;
        let v = u32_v as usize;
        let ru = rank[u];
        let rv = rank[v];
        if ru > rv {
            succ[u].push(v);
            pred[v].push(u);
            continue;
        }

        stamp += 1;
        mark[v] = stamp;
        fwd.clear();
        fwd.push(v);
        stack.clear();
        stack.push(v);
        let mut closes_cycle = false;
        while let Some(cur) = stack.pop() {
            for &y in &succ[cur] {
                if y == u {
                    closes_cycle = true;
                    break;
                }
                if mark[y] != stamp && rank[y] > ru {
                    mark[y] = stamp;
                    fwd.push(y);
                    stack.push(y);
                }
            }
            if closes_cycle {
                break;
            }
        }
        if closes_cycle {
            cuts.push((u32_u, u32_v, w));
            continue;
        }

        stamp += 1;
        mark[u] = stamp;
        bwd.clear();
        bwd.push(u);
        stack.clear();
        stack.push(u);
        while let Some(cur) = stack.pop() {
            for &y in &pred[cur] {
                if mark[y] != stamp && rank[y] < rv {
                    mark[y] = stamp;
                    bwd.push(y);
                    stack.push(y);
                }
            }
        }

        fwd.sort_unstable_by_key(|&x| rank[x]);
        bwd.sort_unstable_by_key(|&x| rank[x]);
        slots.clear();
        for &x in fwd.iter().chain(bwd.iter()) {
            slots.push(rank[x]);
        }
        slots.sort_unstable();
        for (&x, &r) in fwd.iter().chain(bwd.iter()).zip(slots.iter()) {
            rank[x] = r;
        }
        succ[u].push(v);
        pred[v].push(u);
    }
    cuts
}

/// Certified FAS weight lower bound via deterministic local-ratio cycle packing.
pub fn cycle_packing_lower_bound(graph: &CsrDigraph, cuts: &[Cut], budget: usize) -> i64 {
    let n = graph.n;
    let mut resid = graph.weights.clone();
    let mut parent_node = vec![usize::MAX; n];
    let mut parent_edge = vec![usize::MAX; n];
    let mut mark = vec![0u32; n];
    let mut stamp = 0u32;
    let mut work = 0usize;
    let mut bound = 0i64;
    let mut queue = VecDeque::with_capacity(n);
    let mut cycle_edges = Vec::new();

    for &(u32_u, u32_v, _) in cuts {
        let u = u32_u as usize;
        let v = u32_v as usize;
        let u_start = graph.offsets[u] as usize;
        let Ok(pos) = graph.neighbors(u).binary_search(&u32_v) else {
            continue;
        };
        let uv_edge = u_start + pos;
        while resid[uv_edge] > 0 && work < budget {
            stamp += 1;
            mark[v] = stamp;
            queue.clear();
            queue.push_back(v);
            let mut found = false;
            while let Some(x) = queue.pop_front() {
                let start = graph.offsets[x] as usize;
                let nbrs = graph.neighbors(x);
                for (offset, &y32) in nbrs.iter().enumerate() {
                    let ei = start + offset;
                    work += 1;
                    let y = y32 as usize;
                    if resid[ei] > 0 && mark[y] != stamp {
                        mark[y] = stamp;
                        parent_node[y] = x;
                        parent_edge[y] = ei;
                        if y == u {
                            found = true;
                            break;
                        }
                        queue.push_back(y);
                    }
                }
                if found {
                    break;
                }
            }
            if !found {
                break;
            }
            cycle_edges.clear();
            cycle_edges.push(uv_edge);
            let mut min_w = resid[uv_edge];
            let mut y = u;
            while y != v {
                let ei = parent_edge[y];
                cycle_edges.push(ei);
                if resid[ei] < min_w {
                    min_w = resid[ei];
                }
                y = parent_node[y];
            }
            bound += min_w;
            for &ei in &cycle_edges {
                resid[ei] -= min_w;
            }
        }
    }
    bound
}

/// Order cuts via reverse insertion so earliest cuts release the most modules from cycles.
pub fn order_for_early_release(graph: &CsrDigraph, cuts: &[Cut], budget: usize) -> Vec<Cut> {
    let k = cuts.len();
    let n = graph.n;
    if k <= 1 {
        return cuts.to_vec();
    }
    let est = k
        .saturating_mul(graph.targets.len() + n)
        .saturating_add(k.saturating_mul(k).saturating_mul(n / 64 + 1));
    if est > budget {
        let mut fallback = cuts.to_vec();
        fallback.sort_unstable_by_key(|&(u, v, w)| (w, u, v));
        return fallback;
    }

    let mut remaining = cuts.to_vec();
    let mut restored = Vec::with_capacity(k);
    while !remaining.is_empty() {
        let rem_pairs: Vec<(u32, u32)> = remaining.iter().map(|&(u, v, _)| (u, v)).collect();
        let filtered = graph.without_edges(&rem_pairs);
        let reach = reachability(&filtered);

        let mut best_i = 0usize;
        let mut best_key: Option<(usize, i64, u32, u32)> = None;
        for (i, &(u, v, w)) in remaining.iter().enumerate() {
            let damage = and_not_popcount(
                reach.desc.row(reach.comp_of[v as usize]),
                reach.anc.row(reach.comp_of[u as usize]),
                &reach.cyclic_words,
            );
            let key = (damage, -w, u, v);
            if best_key.is_none_or(|bk| key < bk) {
                best_key = Some(key);
                best_i = i;
            }
        }
        restored.push(remaining.remove(best_i));
    }
    restored.reverse();
    restored
}

/// Complete zero-cycle cut plan for a single strongly connected component.
pub fn plan_scc_cuts(graph: &CsrDigraph, config: PlanConfig) -> SccCutPlan {
    let n = graph.n;
    let exact = n <= config.exact_fas_max_nodes;
    let order = if exact {
        let all: Vec<u32> = (0..n as u32).collect();
        exact_feedback_order(graph, &all)
    } else {
        lower_triangular_order(graph).0
    };
    let cuts = minimal_feedback_cuts(graph, &order);
    let weight: i64 = cuts.iter().map(|&(_, _, w)| w).sum();
    let lower_bound = if exact {
        weight
    } else {
        weight.min(cycle_packing_lower_bound(graph, &cuts, config.lower_bound_budget))
    };
    let ordered = order_for_early_release(graph, &cuts, config.reverse_insertion_budget);
    SccCutPlan {
        cuts: ordered,
        weight,
        lower_bound,
        proven_optimal: lower_bound == weight,
    }
}

#[cfg(test)]
mod tests {
    use super::{plan_scc_cuts, PlanConfig};
    use crate::csr::CsrDigraph;
    use crate::scc::tarjan_scc;

    #[test]
    fn small_scc_plan_is_optimal_and_acyclic() {
        let g = CsrDigraph::from_edges(
            4,
            &[(0, 1, 3), (1, 2, 3), (2, 3, 3), (3, 0, 1), (3, 1, 1)],
        );
        let plan = plan_scc_cuts(&g, PlanConfig::default());
        assert!(plan.proven_optimal);
        assert_eq!(plan.weight, 2);
        assert_eq!(plan.lower_bound, 2);
        let rem: Vec<(u32, u32)> = plan.cuts.iter().map(|&(u, v, _)| (u, v)).collect();
        let after = g.without_edges(&rem);
        assert!(tarjan_scc(&after).iter().all(|c| c.len() == 1));
    }
}
