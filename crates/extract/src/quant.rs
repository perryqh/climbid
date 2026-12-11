//! One `XFeat` descriptor as 64 `i8` values and one `f32` scale: 68 bytes instead
//! of 256. The matcher stores every descriptor this way, and the wire format sends
//! exactly these values, so features made on a phone match as the server's own do.

/// Values per descriptor.
pub const DIM: usize = 64;

/// Quantizes `row` ([`DIM`] floats), appending the values to `out` and returning the
/// scale. The largest magnitude maps to 127, so each value is off by at most 1/254 of
/// it. A zero or non-finite row gets scale 0 and all zeros.
pub fn quantize_into(row: &[f32], out: &mut Vec<i8>) -> f32 {
    assert_eq!(row.len(), DIM, "a descriptor has {DIM} values");
    let max = row.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let scale = if max > 0.0 && max.is_finite() {
        max / 127.0
    } else {
        0.0
    };
    let inv = if scale > 0.0 { 1.0 / scale } else { 0.0 };
    out.extend(
        row.iter()
            .map(|v| (v * inv).round().clamp(-127.0, 127.0) as i8),
    );
    scale
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_value_is_within_half_a_step() {
        let row: Vec<f32> = (0..DIM).map(|i| ((i as f32) * 0.37).sin() / 8.0).collect();
        let mut q = Vec::new();
        let s = quantize_into(&row, &mut q);
        assert_eq!(q.len(), DIM);
        assert!(q.iter().any(|&v| v.unsigned_abs() == 127));
        for (v, &k) in row.iter().zip(&q) {
            assert!((v - f32::from(k) * s).abs() <= s / 2.0 + 1e-7);
        }
    }

    #[test]
    fn zero_and_broken_rows_become_zero() {
        for row in [
            vec![0.0; DIM],
            vec![f32::NAN; DIM],
            vec![f32::INFINITY; DIM],
        ] {
            let mut q = Vec::new();
            assert_eq!(quantize_into(&row, &mut q), 0.0);
            assert!(q.iter().all(|&v| v == 0));
        }
    }

    #[test]
    #[should_panic(expected = "64 values")]
    fn refuses_a_short_row() {
        quantize_into(&[1.0; 3], &mut Vec::new());
    }
}
