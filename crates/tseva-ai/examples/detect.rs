//! Runs the models on a JPEG/PNG and writes a copy with boxes drawn.
//! cargo run --release -p tseva-ai --example detect -- in.jpg out.png
use image::{Rgb, RgbImage};
fn rect(img: &mut RgbImage, b: &tseva_ai::BBox, c: Rgb<u8>, t: i32) {
    let (w, h) = (img.width() as i32, img.height() as i32);
    for k in 0..t {
        let (x1, y1, x2, y2) = (b.x as i32 - k, b.y as i32 - k, (b.x + b.w) as i32 + k, (b.y + b.h) as i32 + k);
        for x in x1..=x2 { for y in [y1, y2] { if x >= 0 && x < w && y >= 0 && y < h { img.put_pixel(x as u32, y as u32, c); } } }
        for y in y1..=y2 { for x in [x1, x2] { if x >= 0 && x < w && y >= 0 && y < h { img.put_pixel(x as u32, y as u32, c); } } }
    }
}
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = tseva_ai::find_models(None).expect("models not found");
    let t = std::time::Instant::now();
    let m = tseva_ai::Models::load(&dir).unwrap();
    println!("load {:?}", t.elapsed());
    let mut img = image::open(&a[1]).unwrap().to_rgb8();
    let t = std::time::Instant::now();
    let faces = m.faces(&img).unwrap();
    println!("faces {:?}", t.elapsed());
    let t = std::time::Instant::now();
    let subs = m.subjects(&img).unwrap();
    println!("subjects {:?}", t.elapsed());
    let th = (img.width() / 400).max(1) as i32;
    for s in &subs { println!("  {:<10} {:.2} {:?}", s.class, s.score, s.bbox); rect(&mut img, &s.bbox, Rgb([255, 200, 0]), th); }
    for f in &faces {
        println!("  face {:.2} eyes_open {:.2}/{:.2} smile {:.2} closed={} {:?}", f.score, f.eyes_open[0], f.eyes_open[1], f.smile, f.eyes_closed(), f.bbox);
        rect(&mut img, &f.bbox, if f.eyes_closed() { Rgb([255, 40, 40]) } else { Rgb([40, 255, 80]) }, th);
        for p in f.points { rect(&mut img, &tseva_ai::BBox { x: p[0] - 2.0, y: p[1] - 2.0, w: 4.0, h: 4.0 }, Rgb([0, 160, 255]), th); }
    }
    if let Some(o) = a.get(2) { img.save(o).unwrap(); }
}
