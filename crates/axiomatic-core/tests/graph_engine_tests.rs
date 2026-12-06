//! Comprehensive Rust test suite for the CSR digraph, Tarjan SCC, feedback-arc ordering,
//! Propagation Cost, Pearce-Kelly minimal cuts, and incremental local-SCC replay engine.

use std::collections::{HashMap, HashSet};

use axiomatic_core::csr::{tarjan_scc, CsrDigraph};
use axiomatic_core::cut_plan::{
    cycle_packing_lower_bound, minimal_feedback_cuts, order_for_early_release, plan_scc_cuts,
    PlanConfig,
};
use axiomatic_core::replay::{compute_zero_cycle_plan, simulate_what_if_batch};
use axiomatic_core::rounding::{posix_normpath, round_py, tree_distance};
use axiomatic_core::scc::{
    analyze_dsm, condense, cut_stats, exact_feedback_order, exact_order_scc,
    lower_triangular_order, order_members, propagation_cost, reachability,
};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn usize(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn brute_force_reachability(n: usize, edges: &[(u32, u32, i64)]) -> (Vec<Vec<bool>>, f64) {
    let mut reach = vec![vec![false; n]; n];
    for (i, row) in reach.iter_mut().enumerate() {
        row[i] = true;
    }
    for &(u, v, _) in edges {
        reach[u as usize][v as usize] = true;
    }
    for k in 0..n {
        for i in 0..n {
            if reach[i][k] {
                for j in 0..n {
                    if reach[k][j] {
                        reach[i][j] = true;
                    }
                }
            }
        }
    }
    let ones: usize = reach.iter().flat_map(|r| r.iter()).filter(|&&b| b).count();
    let pc = if n == 0 {
        0.0
    } else {
        round_py((ones as f64) / ((n * n) as f64), 4)
    };
    (reach, pc)
}

fn next_perm(a: &mut [usize]) -> bool {
    let n = a.len();
    if n < 2 {
        return false;
    }
    let mut i = n - 2;
    while a[i] >= a[i + 1] {
        if i == 0 {
            return false;
        }
        i -= 1;
    }
    let mut j = n - 1;
    while a[j] <= a[i] {
        j -= 1;
    }
    a.swap(i, j);
    a[i + 1..].reverse();
    true
}

fn upper_weight(order: &[u32], edges: &[(u32, u32, i64)]) -> i64 {
    let mut pos: HashMap<u32, usize> = HashMap::new();
    for (idx, &u) in order.iter().enumerate() {
        pos.insert(u, idx);
    }
    edges
        .iter()
        .filter(|&&(u, v, _)| pos[&u] < pos[&v])
        .map(|&(_, _, w)| w)
        .sum()
}

#[test]
fn tarjan_scc_condensation_and_lower_triangular_order_on_mixed_graph() {
    // Leaf 0 <- Mid 1 <- Cycle {2, 3, 4} <- Top 5
    let edges = vec![
        (1, 0, 2),
        (2, 1, 1),
        (2, 3, 3),
        (3, 4, 2),
        (4, 2, 1),
        (5, 3, 4),
    ];
    let g = CsrDigraph::from_edges(6, &edges);
    let sccs = tarjan_scc(&g);
    let cond = condense(&g, &sccs);
    assert_eq!(cond.ordered_cids.len(), 4);

    let (order, cycles, layers) = lower_triangular_order(&g);
    assert_eq!(order.len(), 6);
    assert_eq!(cycles.len(), 1);
    let mut c0 = cycles[0].clone();
    c0.sort_unstable();
    assert_eq!(c0, vec![2, 3, 4]);

    let pos: HashMap<u32, usize> = order.iter().enumerate().map(|(i, &u)| (u, i)).collect();
    // Leaf 0 must precede 1, 1 must precede cycle {2,3,4}, cycle must precede 5
    assert!(pos[&0] < pos[&1]);
    assert!(pos[&1] < pos[&2]);
    assert!(pos[&2] < pos[&5]);
    assert_eq!(layers[0], 0);
    assert_eq!(layers[1], 1);
    assert_eq!(layers[2], 2);
    assert_eq!(layers[5], 3);
}

#[test]
fn exact_dp_feedback_order_matches_brute_force_all_permutations() {
    let mut rng = Rng(0xDEAD_BEEF_1234_5678);
    for case in 0..12 {
        let n = 5 + (case % 2); // 5 or 6 nodes -> 120 or 720 perms
        let mut edges = Vec::new();
        // Ensure strongly connected via base cycle + random chords
        for i in 0..n {
            edges.push((i as u32, ((i + 1) % n) as u32, 1 + (rng.usize(7) as i64)));
        }
        for u in 0..n {
            for v in 0..n {
                if u != v && rng.usize(3) == 0 {
                    edges.push((u as u32, v as u32, 1 + (rng.usize(9) as i64)));
                }
            }
        }
        let g = CsrDigraph::from_edges(n, &edges);
        let dedup_edges: Vec<(u32, u32, i64)> = (0..n)
            .flat_map(|u| {
                g.neighbors(u)
                    .iter()
                    .zip(g.weights_of(u).iter())
                    .map(move |(&v, &w)| (u as u32, v, w))
            })
            .collect();
        let members: Vec<u32> = (0..n as u32).collect();
        let dp_order = exact_feedback_order(&g, &members);
        let dp_cost = upper_weight(&dp_order, &dedup_edges);

        // Brute-force minimum upper-triangle weight across all n! permutations
        let mut perm: Vec<usize> = (0..n).collect();
        let mut best = i64::MAX;
        loop {
            let ord: Vec<u32> = perm.iter().map(|&x| x as u32).collect();
            best = best.min(upper_weight(&ord, &dedup_edges));
            if !next_perm(&mut perm) {
                break;
            }
        }
        assert_eq!(dp_cost, best, "case={case}: dp={dp_cost} vs brute={best}");
    }
}

#[test]
fn greedy_feedback_order_handles_large_scc_above_dp_cutoff() {
    // 20-node strongly connected ring with light back-edge and heavy forward edges
    let n = 20;
    let mut edges = Vec::new();
    for i in 0..n - 1 {
        edges.push(((i + 1) as u32, i as u32, 10));
    }
    edges.push((0, (n - 1) as u32, 1));
    let g = CsrDigraph::from_edges(n, &edges);
    let members: Vec<u32> = (0..n as u32).collect();
    let ord = order_members(&g, &members);
    assert_eq!(ord.len(), n);
    let unique: HashSet<u32> = ord.iter().copied().collect();
    assert_eq!(unique.len(), n);
    // Exact optimal single-cut cost is 1 (edge 0 -> 19); greedy should find a low feedback cost
    let cost = upper_weight(&ord, &edges);
    assert!(cost <= 10, "greedy cost unexpectedly high: {cost}");
}

#[test]
fn propagation_cost_and_reachability_match_brute_force_closure() {
    // Empty and singleton graphs
    let g0 = CsrDigraph::from_edges(0, &[]);
    assert_eq!(propagation_cost(&g0), 0.0);
    let g1 = CsrDigraph::from_edges(1, &[]);
    assert_eq!(propagation_cost(&g1), 1.0);

    // Random graphs compared against Floyd-Warshall oracle
    let mut rng = Rng(0xCAFE_BABE_9999);
    for n in [2usize, 5, 10, 18] {
        let mut edges = Vec::new();
        for u in 0..n {
            for v in 0..n {
                if u != v && rng.usize(4) == 0 {
                    edges.push((u as u32, v as u32, 1 + (rng.usize(4) as i64)));
                }
            }
        }
        let g = CsrDigraph::from_edges(n, &edges);
        let (reach_bf, pc_bf) = brute_force_reachability(n, &edges);
        assert_eq!(propagation_cost(&g), pc_bf);

        let rdata = reachability(&g);
        let analysis = analyze_dsm(&g);
        assert_eq!(analysis.propagation_cost, pc_bf);
        for u in 0..n {
            let cid = rdata.comp_of[u];
            let dep_cnt = axiomatic_core::bitset::popcount_slice(rdata.desc.row(cid)).saturating_sub(1);
            let rdep_cnt = axiomatic_core::bitset::popcount_slice(rdata.anc.row(cid)).saturating_sub(1);
            let expected_deps = (0..n).filter(|&v| v != u && reach_bf[u][v]).count();
            let expected_rdeps = (0..n).filter(|&v| v != u && reach_bf[v][u]).count();
            assert_eq!(dep_cnt, expected_deps);
            assert_eq!(rdep_cnt, expected_rdeps);
        }
    }
}

#[test]
fn minimal_feedback_cuts_are_acyclic_irredundant_and_lb_sound() {
    // Overlapping figure-8 + K4 clique with non-uniform weights
    let edges = vec![
        (0, 1, 5), (1, 2, 5), (2, 0, 1),
        (2, 3, 4), (3, 4, 4), (4, 2, 2),
        (0, 3, 3), (3, 1, 2), (4, 0, 6),
    ];
    let g = CsrDigraph::from_edges(5, &edges);
    let analysis = analyze_dsm(&g);
    let cuts = minimal_feedback_cuts(&g, &analysis.order);
    assert!(!cuts.is_empty());

    // Removing all cuts must yield an acyclic graph
    let cut_pairs: Vec<(u32, u32)> = cuts.iter().map(|&(u, v, _)| (u, v)).collect();
    let after = g.without_edges(&cut_pairs);
    assert!(tarjan_scc(&after).iter().all(|c| c.len() == 1), "graph still cyclic after cuts!");

    // Irredundancy: putting ANY single cut back must reintroduce a cycle
    for &(u, v, _) in &cuts {
        let mut without_one = cut_pairs.clone();
        without_one.retain(|&p| p != (u, v));
        let partial = g.without_edges(&without_one);
        assert!(
            tarjan_scc(&partial).iter().any(|c| c.len() >= 2),
            "cut ({u} -> {v}) is redundant!"
        );
    }

    // Cycle-packing lower bound must be <= total cut weight, and early-release keeps same cut set
    let total_w: i64 = cuts.iter().map(|c| c.2).sum();
    let lb = cycle_packing_lower_bound(&g, &cuts, 200);
    assert!(lb <= total_w, "lb={lb} > total_w={total_w}");

    let ordered = order_for_early_release(&g, &cuts, 200);
    let s1: HashSet<(u32, u32, i64)> = cuts.iter().copied().collect();
    let s2: HashSet<(u32, u32, i64)> = ordered.iter().copied().collect();
    assert_eq!(s1, s2);

    // Small SCC plan_scc_cuts must be proven optimal (exact DP)
    let plan = plan_scc_cuts(&g, PlanConfig::default());
    assert!(plan.proven_optimal);
    assert_eq!(plan.lower_bound, plan.weight);
}

#[test]
fn incremental_replay_matches_full_graph_oracle_on_random_multi_scc_graphs() {
    let mut rng = Rng(0x2026_0505_ABCD);
    for trial in 0..25 {
        let n = 10 + rng.usize(8);
        let mut edges = Vec::new();
        // Create 2..3 SCC blocks connected by DAG bridges
        let split = n / 2;
        for i in 0..split {
            edges.push((i as u32, ((i + 1) % split) as u32, 1 + (rng.usize(4) as i64)));
        }
        for i in split..n {
            let nxt = split + ((i - split + 1) % (n - split));
            edges.push((i as u32, nxt as u32, 1 + (rng.usize(4) as i64)));
        }
        // DAG bridge from upper block to lower block
        edges.push((split as u32, 0, 2));
        // Random extra chords inside each block and downward bridges
        for _ in 0..n {
            let u = rng.usize(n);
            let v = rng.usize(n);
            if u != v && !(u < split && v >= split) {
                edges.push((u as u32, v as u32, 1 + (rng.usize(5) as i64)));
            }
        }

        let g = CsrDigraph::from_edges(n, &edges);
        let base = analyze_dsm(&g);

        // 1. Check batch what-if simulation against brute-force cut_stats on every edge
        let all_pairs: Vec<(u32, u32)> = (0..n)
            .flat_map(|u| g.neighbors(u).iter().map(move |&v| (u as u32, v)))
            .collect();
        let fast = simulate_what_if_batch(&g, &base, &all_pairs);
        for (idx, &(u, v)) in all_pairs.iter().enumerate() {
            let oracle = cut_stats(&g.without_edges(&[(u, v)]), true);
            assert_eq!(
                fast[idx], oracle,
                "trial={trial} what-if mismatch on ({u}->{v}): fast={:?} oracle={:?}",
                fast[idx], oracle
            );
        }

        // 2. Check zero-cycle replay step-by-step against brute-force cut_stats
        if let Some(plan) = compute_zero_cycle_plan(&g, &base, 64, PlanConfig::default()) {
            assert!(plan.lower_bound <= plan.total_weight);
            let mut removed = Vec::new();
            for &(u, v, _, ns, nc, nu, npc) in &plan.steps {
                removed.push((u, v));
                let oracle = cut_stats(&g.without_edges(&removed), true);
                assert_eq!(
                    (ns, nc, nu, npc),
                    oracle,
                    "trial={trial} replay step mismatch after removing {removed:?}"
                );
            }
            let all_cuts: Vec<(u32, u32)> = plan.cuts.iter().map(|&(u, v, _)| (u, v)).collect();
            let final_oracle = cut_stats(&g.without_edges(&all_cuts), true);
            assert_eq!(final_oracle.0, 0, "trial={trial}: SCCs remain after zero-cycle plan!");
            assert_eq!(final_oracle.1, 0);
            assert_eq!(final_oracle.2, 0);
            assert_eq!(plan.final_propagation_cost, final_oracle.3);
        }
    }
}

#[test]
fn large_scc_scale_600_nodes_3000_edges_reaches_zero_cycles() {
    let n = 600usize;
    let mut rng = Rng(0x7777_8888_9999);
    let mut edges = Vec::with_capacity(3000);
    for i in 0..n {
        edges.push((i as u32, ((i + 1) % n) as u32, 1 + (rng.usize(3) as i64)));
    }
    while edges.len() < 3000 {
        let u = rng.usize(n) as u32;
        let v = rng.usize(n) as u32;
        if u != v {
            edges.push((u, v, 1 + (rng.usize(5) as i64)));
        }
    }
    let g = CsrDigraph::from_edges(n, &edges);
    let analysis = analyze_dsm(&g);
    assert_eq!(analysis.cycles.len(), 1);
    assert_eq!(analysis.cycles[0].len(), n);

    let plan = compute_zero_cycle_plan(&g, &analysis, 16, PlanConfig::default()).expect("plan");
    assert!(!plan.cuts.is_empty());
    assert!(plan.lower_bound <= plan.total_weight);
    assert!(plan.steps.len() <= 16);
    let cut_pairs: Vec<(u32, u32)> = plan.cuts.iter().map(|&(u, v, _)| (u, v)).collect();
    let after = g.without_edges(&cut_pairs);
    assert!(tarjan_scc(&after).iter().all(|c| c.len() == 1));
}

#[test]
fn exact_order_and_rounding_utilities_edge_cases() {
    // Empty / singleton exact_order_scc
    assert!(exact_order_scc(&[], &[]).is_empty());
    assert_eq!(exact_order_scc(&[42], &[vec![0]]), vec![42]);

    // Rounding ties-to-even & non-finite safety
    assert_eq!(round_py(0.5, 0), 0.0);
    assert_eq!(round_py(1.5, 0), 2.0);
    assert_eq!(round_py(2.5, 0), 2.0);
    assert_eq!(round_py(-0.0, 4), 0.0);
    assert!(round_py(f64::NAN, 2).is_nan());
    assert!(round_py(f64::INFINITY, 2).is_infinite());

    // Tree distance & posix_normpath edge cases
    assert_eq!(tree_distance("pkg/a/b", "pkg/a/b"), 0);
    assert_eq!(tree_distance("pkg/a/b", "pkg/c/d"), 4);
    assert_eq!(tree_distance("a::b::c", "a/b/d"), 2);
    assert_eq!(posix_normpath("//a/b/../c"), "//a/c");
    assert_eq!(posix_normpath("///a//b/."), "/a/b");
    assert_eq!(posix_normpath("../../a/../b"), "../../b");
}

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
