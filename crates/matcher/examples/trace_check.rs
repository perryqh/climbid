//! Draws traced segments on a photo, to check line following by eye.
//!
//! cargo run -p climbid-engine-matcher --example `trace_check` -- photo.jpg out.png x1,y1,x2,y2 [...]
//!
//! Coordinates are 0-1 fractions of the upright photo. Straight segments are drawn
//! white, traced ones green (red where the trace stayed straight). Also writes the
//! cost map next to `out` as `<out>.cost.png`.
use climbid_engine_matcher::features::load_upright;
use climbid_engine_matcher::trace;
use image::Rgb;
use imageproc::drawing::draw_line_segment_mut;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [photo, out, segs @ ..] = args.as_slice() else {
        anyhow::bail!("usage: trace_check photo.jpg out.png x1,y1,x2,y2 ...");
    };
    let img = load_upright(photo.as_ref())?;
    let t0 = std::time::Instant::now();
    let map = trace::from_image(&img);
    eprintln!("edge map {:?} in {:?}", map.size(), t0.elapsed());
    trace::cost_image(&map).save(format!("{out}.cost.png"))?;
    let mut rgb = img.to_rgb8();
    let (w, h) = (rgb.width() as f32, rgb.height() as f32);
    let px = |p: [f64; 2]| (p[0] as f32 * w, p[1] as f32 * h);
    for s in segs {
        let v: Vec<f64> = s.split(',').map(str::parse).collect::<Result<_, _>>()?;
        let (a, b) = ([v[0], v[1]], [v[2], v[3]]);
        let t1 = std::time::Instant::now();
        let t = map.trace(a, b);
        let cost = trace::cost_image(&map);
        let (cw, ch) = (f64::from(cost.width()), f64::from(cost.height()));
        let mut samples = Vec::new();
        for q in t.points.windows(2) {
            let n = (((q[1][0] - q[0][0]) * cw).hypot((q[1][1] - q[0][1]) * ch))
                .ceil()
                .max(1.0) as usize;
            for k in 0..n {
                let f = k as f64 / n as f64;
                let x = ((q[0][0] + f * (q[1][0] - q[0][0])) * cw).min(cw - 1.0) as u32;
                let y = ((q[0][1] + f * (q[1][1] - q[0][1])) * ch).min(ch - 1.0) as u32;
                samples.push(1.0 - f64::from(cost.get_pixel(x, y)[0]) / 255.0);
            }
        }
        let at = |l: f64| {
            samples.iter().filter(|&&v| v >= l).count() as f64 / samples.len().max(1) as f64
        };
        eprintln!(
            "   cover@.35 {:.2} @.5 {:.2} @.6 {:.2} mean {:.2}",
            at(0.35),
            at(0.5),
            at(0.6),
            samples.iter().sum::<f64>() / samples.len().max(1) as f64
        );
        let plen: f64 = t
            .points
            .windows(2)
            .map(|q| ((q[1][0] - q[0][0]) * cw).hypot((q[1][1] - q[0][1]) * ch))
            .sum();
        let slen = ((b[0] - a[0]) * cw).hypot((b[1] - a[1]) * ch);
        eprintln!(
            "{s}: followed {} coverage {:.2} points {} tort {:.2} in {:?}",
            t.followed,
            t.coverage,
            t.points.len(),
            plen / slen,
            t1.elapsed()
        );
        draw_line_segment_mut(&mut rgb, px(a), px(b), Rgb([255, 255, 255]));
        let c = if t.followed {
            Rgb([0, 255, 0])
        } else {
            Rgb([255, 0, 0])
        };
        for p in t.points.windows(2) {
            for d in [-1.0f32, 0.0, 1.0] {
                let (a, b) = (px(p[0]), px(p[1]));
                draw_line_segment_mut(&mut rgb, (a.0 + d, a.1), (b.0 + d, b.1), c);
            }
        }
    }
    rgb.save(out)?;
    Ok(())
}
