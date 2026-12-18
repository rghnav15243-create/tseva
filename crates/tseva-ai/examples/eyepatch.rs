fn main() {
    let a: Vec<String> = std::env::args().collect();
    let m = tseva_ai::Models::load(&tseva_ai::find_models(None).unwrap()).unwrap();
    let img = image::open(&a[1]).unwrap().to_rgb8();
    let faces = m.faces(&img).unwrap();
    let pick: Vec<usize> = a[3].split(',').map(|s| s.parse().unwrap()).collect();
    let mut sheet = image::RgbImage::new(128 * 6, 128 * pick.len() as u32);
    for (row, &fi) in pick.iter().enumerate() {
        let f = &faces[fi];
        let r0 = tseva_ai::Models::refine_eye(&img, &f.points, 0);
        let r1 = tseva_ai::Models::refine_eye(&img, &r0, 1);
        for (col, (w, c)) in [(0, 0.5f32), (0, 0.7), (0, 1.0), (1, 0.5), (1, 0.7), (1, 1.0)].iter().enumerate() {
            let p = tseva_ai::Models::eye_patch(&img, &r1, *w, *c, 128);
            image::imageops::replace(&mut sheet, &p, col as i64 * 128, row as i64 * 128);
        }
    }
    sheet.save(&a[2]).unwrap();
}

