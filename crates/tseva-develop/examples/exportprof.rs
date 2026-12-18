//! Times each step of a full-size export: `exportprof <raw> <out.jpg> [settings]`.
use std::time::Instant;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = tseva_develop::Params::from_text(a.get(3).map(String::as_str).unwrap_or(""));
    let t = Instant::now();
    let img = tseva_develop::load(std::path::Path::new(&a[1]), 0).unwrap();
    let t_dec = t.elapsed();
    let (w, h) = tseva_develop::output_size(&img, &p);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let t = Instant::now();
    tseva_develop::render(&img, &p, &mut rgba);
    let t_ren = t.elapsed();
    let t = Instant::now();
    tseva_develop::write_jpeg(std::path::Path::new(&a[2]), &rgba, w, h, true, 92).unwrap();
    let t_enc = t.elapsed();
    println!("{w}x{h}: decode {t_dec:?}  render {t_ren:?}  jpeg {t_enc:?}");
}
