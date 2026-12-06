//! Flat word-slice (`Vec<u64>`) bitset primitives for fast transitive reachability and Propagation Cost.

/// Count set bits in a word slice using hardware POPCNT.
#[inline]
pub fn popcount_slice(words: &[u64]) -> usize {
    let mut total = 0usize;
    for &w in words {
        total += w.count_ones() as usize;
    }
    total
}

/// Exact Python `round(total_ones / (n * n), 4)` (IEEE-754 decimal ties-to-even).
pub fn round_propagation_cost(total_ones: u64, n: usize) -> f64 {
    if n == 0 {
        return 0.0;
    }
    let denom = (n as f64) * (n as f64);
    let val = (total_ones as f64) / denom;
    let scaled = val * 10_000.0;
    let frac_from_half = (scaled - scaled.floor() - 0.5).abs();
    if frac_from_half > 1e-9 {
        return scaled.round_ties_even() / 10_000.0;
    }
    format!("{val:.4}").parse::<f64>().unwrap_or(0.0)
}

/// Contiguous row-major bitset matrix (`rows x words` of `u64`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitMatrix {
    pub rows: usize,
    pub words: usize,
    pub data: Vec<u64>,
}

impl BitMatrix {
    pub fn new(rows: usize, num_bits: usize) -> Self {
        let words = num_bits.div_ceil(64);
        Self {
            rows,
            words,
            data: vec![0u64; rows * words],
        }
    }

    #[inline]
    pub fn row(&self, r: usize) -> &[u64] {
        let off = r * self.words;
        &self.data[off..off + self.words]
    }

    #[inline]
    pub fn row_mut(&mut self, r: usize) -> &mut [u64] {
        let off = r * self.words;
        &mut self.data[off..off + self.words]
    }

    /// OR row `src_r` into row `dst_r` without extra allocation.
    #[inline]
    pub fn or_row_into(&mut self, dst_r: usize, src_r: usize) {
        if dst_r == src_r || self.words == 0 {
            return;
        }
        let d_off = dst_r * self.words;
        let s_off = src_r * self.words;
        for w in 0..self.words {
            self.data[d_off + w] |= self.data[s_off + w];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{popcount_slice, round_propagation_cost, BitMatrix};

    #[test]
    fn bit_matrix_ops_and_rounding() {
        let mut m = BitMatrix::new(3, 130);
        m.row_mut(0)[0] |= 1u64;
        m.row_mut(0)[1] |= 1u64 << 1;
        m.row_mut(1)[2] |= 1u64 << 1;
        m.or_row_into(2, 0);
        m.or_row_into(2, 1);
        assert_eq!(popcount_slice(m.row(2)), 3);
        assert_eq!(round_propagation_cost(0, 0), 0.0);
        assert_eq!(round_propagation_cost(10, 4), 0.625);
        assert_eq!(round_propagation_cost(5, 1000), 0.0);
        assert_eq!(round_propagation_cost(12345, 1000), 0.0123);
    }
}
