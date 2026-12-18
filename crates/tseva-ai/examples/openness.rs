//! Eye openness by measurement: height of the dark region (iris / lash line) at the eye
//! centre, in units of the distance between the eyes.
fn openness(img: &image::RgbImage, pts: &[[f32; 2]; 5], which: usize) -> f32 {
    const N: usize = 64;
    const SPAN: f32 = 0.6;
    let patch = tseva_ai::Models::eye_patch(img, pts, which, SPAN, N as u32);
    let lum: Vec<f32> = patch.pixels().map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32).collect();
    let mut sorted = lum.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let skin = sorted[N * N / 2];
    let dark = sorted[N * N / 50]; // 2nd percentile, robust minimum
    let thr = dark + 0.45 * (skin - dark);
    // For columns around the centre, the longest vertical run of dark pixels through the middle band.
    let mut heights = Vec::new();
    for x in (N / 2 - 6)..(N / 2 + 6) {
        let mut best = 0;
        let mut run = 0;
        for y in N / 4..3 * N / 4 {
            if lum[y * N + x] < thr { run += 1; best = best.max(run); } else { run = 0; }
        }
        heights.push(best);
    }
    heights.sort();
    let h = heights[heights.len() * 3 / 4] as f32; // upper quartile: the iris column
    h / N as f32 * SPAN
}

fn main() {
    let m = tseva_ai::Models::load(&tseva_ai::find_models(None).unwrap()).unwrap();
    for path in std::env::args().skip(1) {
        let img = image::open(&path).unwrap().to_rgb8();
        for (i, f) in m.faces(&img).unwrap().iter().enumerate() {
            let r0 = tseva_ai::Models::refine_eye(&img, &f.points, 0);
            let r1 = tseva_ai::Models::refine_eye(&img, &r0, 1);
            println!("{:<10} face {i}: openness {:.3} / {:.3}   model {:.2}/{:.2}", std::path::Path::new(&path).file_stem().unwrap().to_string_lossy(), openness(&img, &r1, 0), openness(&img, &r1, 1), f.eyes_open[0], f.eyes_open[1]);
        }
    }
}
