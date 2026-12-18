fn main() {
    let m = tseva_ai::Models::load(&tseva_ai::find_models(None).unwrap()).unwrap();
    for path in std::env::args().skip(1) {
        let img = image::open(&path).unwrap().to_rgb8();
        for (i, f) in m.faces(&img).unwrap().iter().enumerate() {
            let p = |w: usize, mir: bool| [0.6f32, 0.7, 0.8].iter().map(|&c| m.eye_probe(&img, &f.points, w, c, false, mir).unwrap()).sum::<f32>() / 3.0;
            println!("{:<10} face {i}: eye0 {:.2} mirrored {:.2} | eye1 {:.2} mirrored {:.2}", std::path::Path::new(&path).file_stem().unwrap().to_string_lossy(), p(0, false), p(0, true), p(1, false), p(1, true));
        }
    }
}
