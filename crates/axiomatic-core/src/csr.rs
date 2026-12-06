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

    /// Construct directly from already-sorted, deduplicated per-node `(target, weight)` lists.
    pub fn from_sorted_adj(n: usize, adj: &[Vec<(u32, i64)>]) -> Self {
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
        Self {
            n,
            offsets,
            targets,
            weights,
        }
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

    /// Induced subgraph over ascending node indices `members` (local indices `0..members.len()`).
    pub fn subgraph(&self, members: &[u32]) -> Self {
        let k = members.len();
        let mut local = vec![u32::MAX; self.n];
        for (i, &u) in members.iter().enumerate() {
            local[u as usize] = i as u32;
        }
        let mut offsets = Vec::with_capacity(k + 1);
        let mut targets = Vec::new();
        let mut weights = Vec::new();
        offsets.push(0u32);
        for &u in members {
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
}
