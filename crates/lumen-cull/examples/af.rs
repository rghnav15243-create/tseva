//! Prints the focus areas of RAW files and draws them on the preview: `af <out_dir> <files…>`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let out = std::path::PathBuf::from(&args[0]);
    for f in &args[1..] {
        let mut r = lumen_raw::RawFile::open(f).unwrap();
        let info = r.info();
        let areas = r.focus_areas();
        println!("{f}: flip {} {}x{} areas {:?}", info.flip, info.width, info.height, areas);
        let Ok(p) = r.preview() else { continue };
        let lumen_raw::Preview::Jpeg(bytes) = p else { continue };
        let Ok(img) = image::load_from_memory(&bytes) else { continue };
        let mut img = img.to_rgb8();
        // Previews are stored unrotated for these cameras.
        let (w, h) = (img.width() as f32, img.height() as f32);
        for a in &areas {
            let (x0, y0) = (((a.x - a.w / 2.0) * w) as i32, ((a.y - a.h / 2.0) * h) as i32);
            let (x1, y1) = (((a.x + a.w / 2.0) * w) as i32, ((a.y + a.h / 2.0) * h) as i32);
            for x in x0..=x1 {
                for y in [y0, y1] {
                    for t in 0..3 {
                        if let Some(p) = img.get_pixel_mut_checked((x) as u32, (y + t) as u32) { *p = image::Rgb([255, 0, 0]); }
                    }
                }
            }
            for y in y0..=y1 {
                for x in [x0, x1] {
                    for t in 0..3 {
                        if let Some(p) = img.get_pixel_mut_checked((x + t) as u32, y as u32) { *p = image::Rgb([255, 0, 0]); }
                    }
                }
            }
        }
        let name = std::path::Path::new(f).file_stem().unwrap().to_string_lossy().into_owned();
        img.save(out.join(format!("af_{name}.jpg"))).unwrap();
    }
}
