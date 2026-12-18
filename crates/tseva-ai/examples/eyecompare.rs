//! Compares eye/smile results at analysis size vs full size, and saves face crops.
use image::imageops::FilterType;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let m = tseva_ai::Models::load(&tseva_ai::find_models(None).unwrap()).unwrap();
    let full = image::open(&a[1]).unwrap().to_rgb8();
    let k = 1620.0 / full.width().max(full.height()) as f32;
    let small = image::imageops::resize(&full, (full.width() as f32 * k) as u32, (full.height() as f32 * k) as u32, FilterType::Triangle);
    for (label, img, s) in [("small", &small, k), ("full ", &full, 1.0)] {
        for (i, f) in m.faces(img).unwrap().iter().enumerate() {
            let d = ((f.points[0][0] - f.points[1][0]).powi(2) + (f.points[0][1] - f.points[1][1]).powi(2)).sqrt();
            println!("{label} face {i} x={:>5.0} eyedist {:>5.1}px  open {:.2}/{:.2}  smile {:.2}", f.bbox.x / s, d, f.eyes_open[0], f.eyes_open[1], f.smile);
            if label == "full " {
                let b = f.bbox;
                let crop = image::imageops::crop_imm(&full, b.x.max(0.0) as u32, b.y.max(0.0) as u32, b.w as u32, b.h as u32).to_image();
                let crop = image::imageops::resize(&crop, 200, (200.0 * b.h / b.w) as u32, FilterType::Triangle);
                crop.save(format!("{}_face{i}.png", a[2])).unwrap();
            }
        }
    }
}
