//! Sanity check on a real photo: warp it with a known perspective change, then see
//! whether matching + RANSAC recovers the warp.
//! `cargo run --release -p climbid-engine-project --example warp_check -- photo.jpg`
use climbid_engine_project::features::load_upright;
use climbid_engine_project::homography::{Homography, ransac};
use climbid_engine_project::matcher::{Extracted, Kind, match_pair};
use climbid_engine_project::transfer::Params;
use image::DynamicImage;
use imageproc::geometric_transformations::{Border, Interpolation, Projection, warp};
use nalgebra::Matrix3;

fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("photo path");
    let a = load_upright(std::path::Path::new(&path))?;
    let (w, h) = (a.width() as f64, a.height() as f64);
    for (name, m) in [
        (
            "step left, 10% closer",
            Matrix3::new(1.08, 0.04, -60.0, -0.02, 1.1, -40.0, 0.00006, 0.00002, 1.0),
        ),
        (
            "strong perspective",
            Matrix3::new(0.8, 0.12, 120.0, -0.06, 0.95, 60.0, 0.00018, 0.00006, 1.0),
        ),
        (
            "half size",
            Matrix3::new(0.55, 0.0, 200.0, 0.0, 0.55, 300.0, 0.0, 0.0, 1.0),
        ),
    ] {
        let p: [f32; 9] = std::array::from_fn(|i| m[(i / 3, i % 3)] as f32);
        let mut b = warp(
            &a.to_rgb8(),
            Projection::from_matrix(p).unwrap(),
            Interpolation::Bilinear,
            Border::Constant(image::Rgb([0, 0, 0])),
        );
        for px in b.pixels_mut() {
            for c in px.0.iter_mut() {
                *c = ((*c as f32) * 0.8 + 20.0) as u8; // different light
            }
        }
        let b = DynamicImage::ImageRgb8(b);
        for kind in [Kind::Brief, Kind::Xfeat] {
            let (fa, fb) = (
                Extracted::from_image(a.clone(), kind)?,
                Extracted::from_image(b.clone(), kind)?,
            );
            let ms = match_pair(&fa, &fb, &Params::default());
            let pairs: Vec<_> = ms
                .iter()
                .map(|m| ([m.a[0] * w, m.a[1] * h], [m.b[0] * w, m.b[1] * h]))
                .collect();
            let fit = ransac(&pairs, 6.0, 2000, 1);
            let truth = Homography(m);
            let err = fit.as_ref().map(|f| {
                [[0.3, 0.3], [0.7, 0.5], [0.5, 0.8]]
                    .iter()
                    .map(|q| {
                        let p = [q[0] * w, q[1] * h];
                        f.h.error(p, truth.apply(p).unwrap())
                    })
                    .fold(0.0, f64::max)
            });
            println!(
                "{kind:?} {name}: {} matches, {} inliers, max error {:?} px",
                ms.len(),
                fit.map_or(0, |f| f.inliers.len()),
                err
            );
        }
    }
    Ok(())
}
