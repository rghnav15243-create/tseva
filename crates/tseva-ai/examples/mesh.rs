use image::Rgb;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let m = tseva_ai::Models::load(&tseva_ai::find_models(None).unwrap()).unwrap();
    let mut img = image::open(&a[1]).unwrap().to_rgb8();
    let faces = m.faces(&img).unwrap();
    for (i, f) in faces.iter().enumerate() {
        println!("face {i} x={:>5.0}: open {:.2}/{:.2} smile {:.2} closed={}", f.bbox.x, f.eyes_open[0], f.eyes_open[1], f.smile, f.eyes_closed());
    }
    if let Some(out) = a.get(2) {
        for f in &faces {
            if let Some(mesh) = m.face_mesh(&img, f).unwrap() {
                for p in mesh { let (x, y) = (p[0] as u32, p[1] as u32); if x < img.width() && y < img.height() { img.put_pixel(x, y, Rgb([0, 255, 0])); } }
            }
        }
        let f = &faces[0];
        let b = f.bbox;
        let crop = image::imageops::crop_imm(&img, b.x.max(0.0) as u32, b.y.max(0.0) as u32, b.w as u32, b.h as u32).to_image();
        crop.save(out).unwrap();
    }
}
