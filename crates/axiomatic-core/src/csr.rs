//! Compact Compressed Sparse Row (CSR) weighted digraph representation (Layer 0).

/// Weighted directed graph stored in CSR layout over `0..n` node indices.
///
/// Parallel edges are summed, self-loops and out-of-range edges are dropped, and each node's
/// outgoing neighbor slice is strictly ascending by target index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CsrDigraph {
    pub n: usize,
    pub offsets: Vec<u32>,
    pub targets: Vec<u32>,
    pub weights: Vec<i64>,
}

impl CsrDigraph {
    /// Construct from arbitrary `(src, dst, weight)` edge triples.
    pub fn from_edges(n: usize, edges: &[(u32, u32, i64)]) -> Self {
        let mut adj: Vec<Vec<(u32, i64)>> = vec![Vec::new(); n];
        for &(u, v, w) in edges {
            let ui = u as usize;
            let vi = v as usize;
            if ui < n && vi < n && ui != vi {
                adj[ui].push((v, w));
            }
        }
        let mut offsets = Vec::with_capacity(n + 1);
        let mut targets = Vec::new();
        let mut weights = Vec::new();
        offsets.push(0u32);
        for row in &mut adj {
            row.sort_unstable_by_key(|&(v, _)| v);
            let mut prev: Option<u32> = None;
            for &(v, w) in row.iter() {
                if prev == Some(v) {
                    if let Some(last) = weights.last_mut() {
                        *last += w;
                    }
                } else {
                    targets.push(v);
                    weights.push(w);
                    prev = Some(v);
                }
            }
            offsets.push(targets.len() as u32);
        }
        Self {
            n,
            offsets,
            targets,
            weights,
        }
    }

    /// Construct from per-node `(target, weight)` lists (fast path when already sorted, in-range,
    /// and self-loop-free; safely normalizes malformed inputs via `from_edges`).
    pub fn from_sorted_adj(n: usize, adj: &[Vec<(u32, i64)>]) -> Self {
        if adj.len() == n && is_valid_sorted_adj(n, adj) {
            let total_edges: usize = adj.iter().map(Vec::len).sum();
            let mut offsets = Vec::with_capacity(n + 1);
            let mut targets = Vec::with_capacity(total_edges);
            let mut weights = Vec::with_capacity(total_edges);
            offsets.push(0u32);
            for row in adj {
                for &(v, w) in row {
                    targets.push(v);
                    weights.push(w);
                }
                offsets.push(targets.len() as u32);
            }
            return Self {
                n,
                offsets,
                targets,
                weights,
            };
        }
        let mut flat = Vec::new();
        for (u, row) in adj.iter().take(n).enumerate() {
            for &(v, w) in row {
                flat.push((u as u32, v, w));
            }
        }
        Self::from_edges(n, &flat)
    }

    #[inline]
    pub fn neighbors(&self, u: usize) -> &[u32] {
        &self.targets[self.offsets[u] as usize..self.offsets[u + 1] as usize]
    }

    #[inline]
    pub fn weights_of(&self, u: usize) -> &[i64] {
        &self.weights[self.offsets[u] as usize..self.offsets[u + 1] as usize]
    }

    /// Return a copy of this graph with every `(u, v)` in `removed` dropped.
    pub fn without_edges(&self, removed: &[(u32, u32)]) -> Self {
        if removed.is_empty() {
            return self.clone();
        }
        let mut sorted_rem: Vec<(u32, u32)> = removed.to_vec();
        sorted_rem.sort_unstable();
        sorted_rem.dedup();

        let mut offsets = Vec::with_capacity(self.n + 1);
        let mut targets = Vec::with_capacity(self.targets.len());
        let mut weights = Vec::with_capacity(self.weights.len());
        offsets.push(0u32);

        let mut ri = 0usize;
        let rlen = sorted_rem.len();
        for u in 0..self.n {
            let u32_u = u as u32;
            while ri < rlen && sorted_rem[ri].0 < u32_u {
                ri += 1;
            }
            let r_start = ri;
            while ri < rlen && sorted_rem[ri].0 == u32_u {
                ri += 1;
            }
            let row_start = self.offsets[u] as usize;
            let row_end = self.offsets[u + 1] as usize;
            if r_start == ri {
                targets.extend_from_slice(&self.targets[row_start..row_end]);
                weights.extend_from_slice(&self.weights[row_start..row_end]);
            } else {
                let mut rj = r_start;
                for ei in row_start..row_end {
                    let v = self.targets[ei];
                    while rj < ri && sorted_rem[rj].1 < v {
                        rj += 1;
                    }
                    if rj < ri && sorted_rem[rj].1 == v {
                        rj += 1;
                        continue;
                    }
                    targets.push(v);
                    weights.push(self.weights[ei]);
                }
            }
            offsets.push(targets.len() as u32);
        }
        Self {
            n: self.n,
            offsets,
            targets,
            weights,
        }
    }

    /// Induced subgraph over in-range node indices `members` (local indices `0..k`, ignoring OOB entries).
    pub fn subgraph(&self, members: &[u32]) -> Self {
        let mut clean: Vec<u32> = members
            .iter()
            .copied()
            .filter(|&u| (u as usize) < self.n)
            .collect();
        if clean.windows(2).any(|w| w[0] >= w[1]) {
            clean.sort_unstable();
            clean.dedup();
        }
        let k = clean.len();
        let mut local = vec![u32::MAX; self.n];
        for (i, &u) in clean.iter().enumerate() {
            local[u as usize] = i as u32;
        }
        let mut offsets = Vec::with_capacity(k + 1);
        let mut targets = Vec::new();
        let mut weights = Vec::new();
        offsets.push(0u32);
        for &u in &clean {
            let start = self.offsets[u as usize] as usize;
            let end = self.offsets[u as usize + 1] as usize;
            for ei in start..end {
                let lv = local[self.targets[ei] as usize];
                if lv != u32::MAX {
                    targets.push(lv);
                    weights.push(self.weights[ei]);
                }
            }
            offsets.push(targets.len() as u32);
        }
        Self {
            n: k,
            offsets,
            targets,
            weights,
        }
    }
}

fn is_valid_sorted_adj(n: usize, adj: &[Vec<(u32, i64)>]) -> bool {
    for (u, row) in adj.iter().enumerate() {
        let u32_u = u as u32;
        let mut prev: Option<u32> = None;
        for &(v, _) in row {
            if (v as usize) >= n || v == u32_u || prev.is_some_and(|p| v <= p) {
                return false;
            }
            prev = Some(v);
        }
    }
    true
}

/// Iterative Tarjan SCC over a `CsrDigraph`; each component comes out sorted ascending by node index.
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

#[cfg(test)]
mod tests {
    use super::CsrDigraph;

    #[test]
    fn csr_dedup_remove_and_subgraph() {
        let g = CsrDigraph::from_edges(4, &[(0, 1, 2), (0, 1, 3), (1, 2, 1), (2, 0, 1), (1, 1, 9)]);
        assert_eq!(g.targets.len(), 3);
        assert_eq!(g.neighbors(0), &[1]);
        assert_eq!(g.weights_of(0), &[5]);

        let g2 = g.without_edges(&[(0, 1), (2, 0)]);
        assert_eq!(g2.targets.len(), 1);
        assert_eq!(g2.neighbors(1), &[2]);

        let sub = g.subgraph(&[0, 2]);
        assert_eq!(sub.n, 2);
        assert_eq!(sub.neighbors(1), &[0]);
    }

    #[test]
    fn csr_handles_malformed_inputs_without_panicking() {
        let g_short = CsrDigraph::from_sorted_adj(3, &[]);
        assert_eq!(g_short.n, 3);
        assert_eq!(g_short.offsets.len(), 4);
        assert_eq!(g_short.targets.len(), 0);

        let g_oob = CsrDigraph::from_sorted_adj(2, &[vec![(99, 1), (1, 2), (1, 3), (0, 5)], vec![]]);
        assert_eq!(g_oob.neighbors(0), &[1]);
        assert_eq!(g_oob.weights_of(0), &[5]);

        let sub_oob = g_oob.subgraph(&[99, 1, 0, 1, 100]);
        assert_eq!(sub_oob.n, 2);
        assert_eq!(sub_oob.neighbors(0), &[1]);
    }
}
