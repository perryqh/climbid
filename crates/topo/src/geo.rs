//! Plain geometry on GPS fixes.

/// Great-circle distance in metres between two [lat, lng] points.
pub fn metres(a: [f64; 2], b: [f64; 2]) -> f64 {
    let (la, lb) = (a[0].to_radians(), b[0].to_radians());
    let dlat = lb - la;
    let dlng = (b[1] - a[1]).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + la.cos() * lb.cos() * (dlng / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * h.sqrt().asin()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_thousandth_of_a_degree_of_latitude_is_about_111_metres() {
        let d = metres([43.4, -89.7], [43.401, -89.7]);
        assert!((d - 111.2).abs() < 0.5, "{d}");
        assert!(metres([43.4, -89.7], [43.4, -89.7]).abs() < 1e-9);
        assert!(
            (metres([43.4, -89.7], [43.401, -89.7]) - metres([43.401, -89.7], [43.4, -89.7])).abs()
                < 1e-9
        );
    }
}
