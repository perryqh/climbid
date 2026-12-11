//! Compact descriptor storage and fast mutual-nearest-neighbour matching.
//!
//! Each `XFeat` descriptor is 64 floats, L2-normalized. The index used to keep each one
//! in its own `Vec<f32>` (about 280 bytes with the allocation header), so memory grew
//! by about 1.2 MB per reference photo. Here one photo's descriptors sit in one flat
//! array of `i8`, one byte per value, with one `f32` scale per descriptor: 68 bytes
//! each, about a quarter.
//!
//! Matching turns both sides back into f32 a block at a time and scores the block
//! with a matrix multiply (`matrixmultiply`, pure Rust, picks AVX/FMA at run time),
//! then keeps mutual nearest neighbours exactly as the old scalar loop did: the first
//! best on ties, a strict `>` against the threshold.

/// Values per descriptor.
pub use climbid_engine_extract::quant::DIM;

/// Rows of `a` scored per matrix multiply: 128 x 4096 scores is 2 MB.
const BLOCK: usize = 128;

/// One photo's descriptors, quantized to `i8` with a per-descriptor scale.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Descriptors {
    q: Vec<i8>,
    scale: Vec<f32>,
}

impl Descriptors {
    /// Quantizes `rows`, each [`DIM`] floats. Each row's largest magnitude maps to 127,
    /// so the rounding error is at most 1/254 of that value per entry.
    pub fn from_rows<'a>(rows: impl IntoIterator<Item = &'a [f32]>) -> Self {
        let mut d = Self::default();
        for r in rows {
            d.push(r);
        }
        d
    }

    pub fn push(&mut self, row: &[f32]) {
        let scale = climbid_engine_extract::quant::quantize_into(row, &mut self.q);
        self.scale.push(scale);
    }

    /// From values already quantized (by [`climbid_engine_extract::quant`]): `values`
    /// holds [`DIM`] per scale, row after row.
    pub fn from_quantized(values: Vec<i8>, scales: Vec<f32>) -> Self {
        assert_eq!(values.len(), scales.len() * DIM, "{DIM} values per scale");
        Self {
            q: values,
            scale: scales,
        }
    }

    pub fn len(&self) -> usize {
        self.scale.len()
    }

    /// The quantized values ([`DIM`] per descriptor, row after row) and the scales.
    pub fn raw(&self) -> (&[i8], &[f32]) {
        (&self.q, &self.scale)
    }

    pub fn is_empty(&self) -> bool {
        self.scale.is_empty()
    }

    /// Descriptor `i`, back as floats.
    pub fn row(&self, i: usize) -> [f32; DIM] {
        let s = self.scale[i];
        let q = &self.q[i * DIM..(i + 1) * DIM];
        std::array::from_fn(|k| f32::from(q[k]) * s)
    }

    /// Keeps descriptor `i` where `keep[i]` is true.
    pub fn retain_mask(&mut self, keep: &[bool]) {
        assert_eq!(keep.len(), self.len());
        let mut w = 0;
        for (i, &k) in keep.iter().enumerate() {
            if k {
                self.q.copy_within(i * DIM..(i + 1) * DIM, w * DIM);
                self.scale[w] = self.scale[i];
                w += 1;
            }
        }
        self.q.truncate(w * DIM);
        self.scale.truncate(w);
        self.q.shrink_to_fit();
        self.scale.shrink_to_fit();
    }

    /// Heap bytes held.
    pub fn heap_bytes(&self) -> usize {
        self.q.capacity() + self.scale.capacity() * 4
    }

    /// Rows `start..end` as row-major floats, appended to `out`.
    fn dequantize_into(&self, start: usize, end: usize, out: &mut Vec<f32>) {
        out.clear();
        out.reserve((end - start) * DIM);
        for i in start..end {
            let s = self.scale[i];
            out.extend(
                self.q[i * DIM..(i + 1) * DIM]
                    .iter()
                    .map(|&v| f32::from(v) * s),
            );
        }
    }

    fn dequantize(&self) -> Vec<f32> {
        let mut out = Vec::new();
        self.dequantize_into(0, self.len(), &mut out);
        out
    }
}

/// Scores rows `0..rows` of `a` against every row of `b` (`b` as floats, row-major),
/// a block at a time, and hands each block's first row index and its
/// `block_rows x b_rows` cosine similarities to `f`.
fn for_each_block(a: &Descriptors, rows: usize, b: &[f32], mut f: impl FnMut(usize, &[f32])) {
    let m = b.len() / DIM;
    if rows == 0 || m == 0 {
        return;
    }
    let mut a_blk = Vec::new();
    let mut c = vec![0.0f32; BLOCK.min(rows) * m];
    for start in (0..rows).step_by(BLOCK) {
        let end = (start + BLOCK).min(rows);
        let n = end - start;
        a.dequantize_into(start, end, &mut a_blk);
        // C (n x m) = A (n x DIM) * B^T (DIM x m). Strides are in elements.
        // SAFETY: a_blk holds n * DIM floats, b holds m * DIM, c holds at least n * m,
        // and the strides below stay inside those bounds.
        unsafe {
            matrixmultiply::sgemm(
                n,
                DIM,
                m,
                1.0,
                a_blk.as_ptr(),
                DIM as isize,
                1,
                b.as_ptr(),
                1,
                DIM as isize,
                0.0,
                c.as_mut_ptr(),
                m as isize,
                1,
            );
        }
        f(start, &c[..n * m]);
    }
}

/// Mutual nearest neighbours by cosine similarity above `min_cossim`, as
/// `(index in a, index in b, similarity)`, in order of `a`.
pub fn mutual_nearest(
    a: &Descriptors,
    b: &Descriptors,
    min_cossim: f32,
) -> Vec<(usize, usize, f32)> {
    let m = b.len();
    let bf = b.dequantize();
    let mut best_ab = vec![(usize::MAX, f32::MIN); a.len()];
    // Best row for each column, as two plain arrays so the update below vectorizes.
    let mut col_score = vec![f32::MIN; m];
    let mut col_row = vec![u32::MAX; m];
    for_each_block(a, a.len(), &bf, |start, c| {
        for (r, scores) in c.chunks_exact(m).enumerate() {
            let i = start + r;
            best_ab[i] = first_max(scores);
            // A strict `>` keeps the first row on ties, as rows come in order.
            for ((s, cs), cr) in scores.iter().zip(&mut col_score).zip(&mut col_row) {
                let better = *s > *cs;
                *cs = if better { *s } else { *cs };
                *cr = if better { i as u32 } else { *cr };
            }
        }
    });
    best_ab
        .iter()
        .enumerate()
        .filter(|(i, (j, s))| *j != usize::MAX && *s > min_cossim && col_row[*j] == *i as u32)
        .map(|(i, &(j, s))| (i, j, s))
        .collect()
}

/// Index and value of the largest score, the first one on ties; `(usize::MAX, f32::MIN)`
/// when `scores` is empty or holds nothing above `f32::MIN`. Finds the maximum in 16
/// independent lanes (which vectorizes), then its first position.
// Exact on purpose: finds the lane holding the max we just took from it.
#[allow(clippy::float_cmp)]
fn first_max(scores: &[f32]) -> (usize, f32) {
    const LANES: usize = 16;
    let mut lanes = [f32::MIN; LANES];
    let (chunks, rest) = scores.as_chunks::<LANES>();
    for ch in chunks {
        for (l, &v) in lanes.iter_mut().zip(ch) {
            *l = if v > *l { v } else { *l };
        }
    }
    let max = rest
        .iter()
        .chain(&lanes)
        .fold(f32::MIN, |m, &v| if v > m { v } else { m });
    match scores.iter().position(|&s| s == max) {
        Some(j) if max > f32::MIN => (j, max),
        _ => (usize::MAX, f32::MIN),
    }
}

/// How many of the first `k` descriptors of `a` have a neighbour in `b` above
/// `min_cossim`. About `k / a.len()` of the cost of [`mutual_nearest`]: a cheap
/// first look at whether two photos share anything.
pub fn count_close(a: &Descriptors, k: usize, b: &Descriptors, min_cossim: f32) -> usize {
    let m = b.len();
    let bf = b.dequantize();
    let mut n = 0;
    for_each_block(a, k.min(a.len()), &bf, |_, c| {
        n += c
            .chunks_exact(m)
            .filter(|scores| scores.iter().any(|&s| s > min_cossim))
            .count();
    });
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::XorShift;

    fn unit(rng: &mut XorShift) -> Vec<f32> {
        let v: Vec<f32> = (0..DIM).map(|_| rng.unit() as f32 - 0.5).collect();
        let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.into_iter().map(|x| x / n).collect()
    }

    fn rows(n: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut rng = XorShift(seed);
        (0..n).map(|_| unit(&mut rng)).collect()
    }

    fn quantize(r: &[Vec<f32>]) -> Descriptors {
        Descriptors::from_rows(r.iter().map(std::vec::Vec::as_slice))
    }

    /// The old scalar loop, kept as the reference the fast path must agree with.
    fn scalar(a: &Descriptors, b: &Descriptors, min: f32) -> Vec<(usize, usize, f32)> {
        let dot = |p: &[f32], q: &[f32]| p.iter().zip(q).map(|(x, y)| x * y).sum::<f32>();
        let (ar, br): (Vec<_>, Vec<_>) = (
            (0..a.len()).map(|i| a.row(i)).collect(),
            (0..b.len()).map(|i| b.row(i)).collect(),
        );
        let mut best_ab = vec![(usize::MAX, f32::MIN); a.len()];
        let mut best_ba = vec![(usize::MAX, f32::MIN); b.len()];
        for (i, fa) in ar.iter().enumerate() {
            for (j, fb) in br.iter().enumerate() {
                let s = dot(fa, fb);
                if s > best_ab[i].1 {
                    best_ab[i] = (j, s);
                }
                if s > best_ba[j].1 {
                    best_ba[j] = (i, s);
                }
            }
        }
        best_ab
            .iter()
            .enumerate()
            .filter(|(i, (j, s))| *j != usize::MAX && *s > min && best_ba[*j].0 == *i)
            .map(|(i, &(j, s))| (i, j, s))
            .collect()
    }

    #[test]
    fn quantizing_keeps_each_value_within_half_a_step() {
        let r = rows(200, 1);
        let d = quantize(&r);
        assert_eq!(d.len(), 200);
        for (i, v) in r.iter().enumerate() {
            let max = v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
            let back = d.row(i);
            for k in 0..DIM {
                assert!((back[k] - v[k]).abs() <= max / 254.0 + 1e-7);
            }
            // The largest entry is exact up to float rounding.
            let kmax = (0..DIM)
                .max_by(|&x, &y| v[x].abs().total_cmp(&v[y].abs()))
                .unwrap();
            assert!((back[kmax] - v[kmax]).abs() < 1e-6);
        }
    }

    #[test]
    fn a_zero_or_broken_row_quantizes_to_zero() {
        let mut d = Descriptors::default();
        d.push(&[0.0; DIM]);
        let mut nan = [0.1; DIM];
        nan[3] = f32::NAN;
        d.push(&nan);
        assert_eq!(d.row(0), [0.0; DIM]);
        assert!(d.row(1).iter().all(|v| v.is_finite()));
    }

    #[test]
    #[should_panic(expected = "64 values")]
    fn a_short_row_is_refused() {
        Descriptors::default().push(&[1.0; 10]);
    }

    #[test]
    fn uses_a_quarter_of_the_memory_of_one_vec_per_descriptor() {
        let d = quantize(&rows(4096, 2));
        assert_eq!(d.heap_bytes(), 4096 * (DIM + 4));
        let old = 4096 * (DIM * 4 + std::mem::size_of::<Vec<f32>>());
        assert!(d.heap_bytes() * 4 <= old, "{} vs {old}", d.heap_bytes());
    }

    #[test]
    fn retain_keeps_the_chosen_rows_in_order() {
        let r = rows(10, 3);
        let mut d = quantize(&r);
        let full = d.clone();
        let keep: Vec<bool> = (0..10).map(|i| i % 3 != 1).collect();
        d.retain_mask(&keep);
        let kept: Vec<usize> = (0..10).filter(|i| i % 3 != 1).collect();
        assert_eq!(d.len(), kept.len());
        for (w, &i) in kept.iter().enumerate() {
            assert_eq!(d.row(w), full.row(i));
        }
        d.retain_mask(&vec![false; d.len()]);
        assert!(d.is_empty());
    }

    #[test]
    #[allow(clippy::float_cmp)] // `min` is one of the literals it loops over
    fn agrees_with_the_scalar_loop() {
        // Noisy copies of a's rows in b, shuffled, plus unrelated rows: some pairs
        // land above the threshold, some below, some lose to a closer rival.
        let a_rows = rows(700, 4);
        let mut rng = XorShift(5);
        let mut b_rows: Vec<Vec<f32>> = a_rows
            .iter()
            .step_by(2)
            .map(|v| {
                let noise = 0.05 + 0.6 * rng.unit() as f32;
                let w: Vec<f32> = v
                    .iter()
                    .zip(unit(&mut rng))
                    .map(|(x, e)| x + noise * e)
                    .collect();
                let n = w.iter().map(|x| x * x).sum::<f32>().sqrt();
                w.into_iter().map(|x| x / n).collect()
            })
            .collect();
        b_rows.extend(rows(300, 6));
        for i in (1..b_rows.len()).rev() {
            b_rows.swap(i, rng.below(i + 1));
        }
        let (a, b) = (quantize(&a_rows), quantize(&b_rows));
        for min in [0.0, 0.5, 0.82, 0.95] {
            let fast = mutual_nearest(&a, &b, min);
            let slow = scalar(&a, &b, min);
            let pairs =
                |v: &[(usize, usize, f32)]| v.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>();
            assert_eq!(pairs(&fast), pairs(&slow), "min {min}");
            for (f, s) in fast.iter().zip(&slow) {
                assert!((f.2 - s.2).abs() < 1e-5);
            }
            if min == 0.82 {
                assert!(fast.len() > 100 && fast.len() < 350, "{}", fast.len());
            }
        }
    }

    #[test]
    fn ties_go_to_the_first_index_like_the_scalar_loop() {
        let r = rows(3, 7);
        // b has the same row twice: a's row 0 matches the first copy; a's row 0 twice
        // in a means b's copy picks a's first.
        let a = quantize(&[r[0].clone(), r[0].clone(), r[1].clone()]);
        let b = quantize(&[r[2].clone(), r[0].clone(), r[0].clone()]);
        let m = mutual_nearest(&a, &b, 0.5);
        assert_eq!(
            m.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(),
            vec![(0, 1)]
        );
        assert_eq!(
            m.iter().map(|x| (x.0, x.1)).collect::<Vec<_>>(),
            scalar(&a, &b, 0.5)
                .iter()
                .map(|x| (x.0, x.1))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn first_max_finds_the_first_largest() {
        assert_eq!(first_max(&[]), (usize::MAX, f32::MIN));
        assert_eq!(first_max(&[0.3]), (0, 0.3));
        assert_eq!(first_max(&[0.1, 0.5, 0.2, 0.5]), (1, 0.5));
        assert_eq!(first_max(&[-0.9, -0.2, -0.5]), (1, -0.2));
        // Past the 16 lanes, in the remainder, and in a later lane than its rival.
        for n in [15, 16, 17, 40, 4096] {
            for at in [0, n / 2, n - 1] {
                let mut v: Vec<f32> = (0..n).map(|k| (k % 7) as f32 * 0.01).collect();
                v[at] = 0.9;
                assert_eq!(first_max(&v), (at, 0.9), "n {n} at {at}");
                if at + 1 < n {
                    v[n - 1] = 0.9;
                    assert_eq!(first_max(&v).0, at, "tie, n {n} at {at}");
                }
            }
        }
    }

    #[test]
    fn spans_block_edges_and_handles_empty_sides() {
        // Sizes on and around the block size.
        for n in [1, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK + 3] {
            let r = rows(n, 8 + n as u64);
            let d = quantize(&r);
            let m = mutual_nearest(&d, &d, 0.82);
            assert_eq!(m.len(), n, "n {n}");
            assert!(m.iter().all(|&(i, j, _)| i == j));
        }
        let e = Descriptors::default();
        let d = quantize(&rows(5, 9));
        let left = mutual_nearest(&e, &d, 0.5);
        assert!(left.is_empty(), "{left:?}");
        let left = mutual_nearest(&d, &e, 0.5);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(count_close(&e, 10, &d, 0.5), 0);
        assert_eq!(count_close(&d, 10, &e, 0.5), 0);
    }

    #[test]
    fn count_close_looks_at_the_first_k_rows_only() {
        let a_rows = rows(300, 10);
        let a = quantize(&a_rows);
        // b holds a's rows 0..50 and 250..300.
        let b = quantize(
            &a_rows[..50]
                .iter()
                .chain(&a_rows[250..])
                .cloned()
                .collect::<Vec<_>>(),
        );
        assert_eq!(count_close(&a, 100, &b, 0.82), 50);
        assert_eq!(count_close(&a, 300, &b, 0.82), 100);
        assert_eq!(count_close(&a, 10_000, &b, 0.82), 100);
        assert_eq!(count_close(&a, 0, &b, 0.82), 0);
        let other = quantize(&rows(300, 11));
        assert_eq!(count_close(&a, 300, &other, 0.82), 0);
    }
}
