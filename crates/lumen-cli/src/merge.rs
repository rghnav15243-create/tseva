//! `lumen-cli merge …`: Photo Merge from the command line (tests and timings).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use lumen_merge::hdr::{Deghost, HdrPlan};
use lumen_merge::pano::{PanoOptions, PanoPlan, Projection};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub const USAGE: &str = "\
  lumen-cli merge scan <folder>                 (exposure and time of each photo)
  lumen-cli merge hdr <out.dng> <files…> [deghost=none|low|medium|high] [align=0]
  lumen-cli merge pano <out.dng> <files…> [proj=sph|cyl|persp|auto] [warp=0..100] [fill=1] [crop=1] [hdr=1]
  lumen-cli merge flat <flat-frame> <out-folder> <files…>
  lumen-cli merge synth <photo> <out-folder>     (test sets from one photo: 3 brackets
      shifted/rotated, 3 panorama views, a vignetted flat field and a vignetted photo)
      Each result is also read back and saved as <out>.png (default look).";

fn opt<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.iter().find_map(|a| a.strip_prefix(key).and_then(|r| r.strip_prefix('=')))
}

fn files(args: &[String]) -> Vec<PathBuf> {
    args.iter().filter(|a| !a.contains('=')).map(PathBuf::from).collect()
}

fn progress(f: f32, what: &str) {
    eprint!("\r  {:3.0}%  {what:<50}", f * 100.0);
}

/// Opens the written DNG as Lumen would and saves a PNG of it.
fn check_back(out: &Path) -> Result<()> {
    let t = Instant::now();
    let lin = lumen_develop::load(out, 1600)?;
    let p = lumen_develop::Params::default();
    let (w, h) = lumen_develop::output_size(&lin, &p);
    let mut px = vec![0u8; (w * h * 4) as usize];
    lumen_develop::render(&lin, &p, &mut px);
    let png = out.with_extension("png");
    image::RgbaImage::from_raw(w, h, px).ok_or("bad size")?.save(&png)?;
    let full = Instant::now();
    let lin = lumen_develop::load(out, 0)?;
    println!("  read back: {}x{} preview in {:?}, full {}x{} in {:?} -> {}", w, h, full - t, lin.width, lin.height, full.elapsed(), png.display());
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let cancel = AtomicBool::new(false);
    match args.first().map(String::as_str) {
        Some("scan") if args.len() == 2 => {
            let mut fs: Vec<PathBuf> = std::fs::read_dir(&args[1])?.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(lumen_raw::is_photo_extension)).collect();
            fs.sort();
            for f in fs {
                if let Ok(s) = lumen_merge::Source::read(&f) {
                    println!("{}\t{}\tev={:.2}\tt={:.4}s f/{} iso{} {}mm\t{}", lumen_merge::name(&f), s.info.timestamp, s.ev(), s.info.shutter, s.info.aperture, s.info.iso, s.info.focal_len, s.info.lens);
                }
            }
            Ok(())
        }
        Some("hdr") if args.len() >= 4 => {
            let out = PathBuf::from(&args[1]);
            let paths = files(&args[2..]);
            let deghost = match opt(args, "deghost") {
                Some("low") => Deghost::Low,
                Some("medium") => Deghost::Medium,
                Some("high") => Deghost::High,
                _ => Deghost::None,
            };
            let t = Instant::now();
            let plan = HdrPlan::analyse(&paths, opt(args, "align") != Some("0"), &progress, &cancel)?;
            eprintln!();
            println!("analysed in {:?}: reference {}, stops {:?}", t.elapsed(), lumen_merge::name(&plan.reference_source().path), plan.stops());
            for n in &plan.notes {
                println!("  note: {n}");
            }
            let t = Instant::now();
            let (prev, _) = plan.preview(deghost);
            println!("preview {}x{} in {:?}", prev.w, prev.h, t.elapsed());
            let t = Instant::now();
            let img = plan.merge_full(deghost, &progress, &cancel)?;
            eprintln!();
            let merged = Instant::now();
            let r = lumen_merge::write_result(&img, &plan.look, plan.reference_source(), "HDR Merge", &plan.paths(), &out, true)?;
            println!("merged {}x{} in {:?}, written in {:?} ({:.0} MB)", r.width, r.height, merged - t, merged.elapsed(), std::fs::metadata(&out)?.len() as f64 / 1e6);
            check_back(&out)
        }
        Some("pano") if args.len() >= 4 => {
            let out = PathBuf::from(&args[1]);
            let paths = files(&args[2..]);
            let t = Instant::now();
            let plan = PanoPlan::analyse(&paths, opt(args, "hdr") == Some("1"), &progress, &cancel)?;
            eprintln!();
            println!("analysed {} positions in {:?}, span {:.0}° x {:.0}°", plan.len(), t.elapsed(), plan.span.0, plan.span.1);
            for n in &plan.notes {
                println!("  note: {n}");
            }
            let projection = match opt(args, "proj") {
                Some("sph") => Projection::Spherical,
                Some("cyl") => Projection::Cylindrical,
                Some("persp") => Projection::Perspective,
                _ => plan.auto_projection(),
            };
            let o = PanoOptions {
                projection,
                boundary_warp: opt(args, "warp").and_then(|v| v.parse().ok()).unwrap_or(0.0),
                fill_edges: opt(args, "fill") == Some("1"),
                auto_crop: opt(args, "crop") == Some("1"),
                deghost: Deghost::None,
            };
            let t = Instant::now();
            let (prev, _) = plan.preview(&o, 1600);
            println!("{:?}: preview {}x{} in {:?}", projection, prev.w, prev.h, t.elapsed());
            let t = Instant::now();
            let img = plan.merge_full(&o, &progress, &cancel)?;
            eprintln!();
            let merged = Instant::now();
            let r = lumen_merge::write_result(&img, &plan.look, plan.first_source(), "Panorama Merge", &plan.paths(), &out, true)?;
            println!("stitched {}x{} in {:?}, written in {:?} ({:.0} MB)", r.width, r.height, merged - t, merged.elapsed(), std::fs::metadata(&out)?.len() as f64 / 1e6);
            check_back(&out)
        }
        Some("flat") if args.len() >= 4 => {
            let t = Instant::now();
            let prof = lumen_merge::flatfield::FlatProfile::from_flat(Path::new(&args[1]))?;
            println!("profile {} in {:?}", prof.name(), t.elapsed());
            let dir = PathBuf::from(&args[2]);
            std::fs::create_dir_all(&dir)?;
            for f in files(&args[3..]) {
                let t = Instant::now();
                let src = lumen_merge::Source::read(&f)?;
                let (_, look) = lumen_merge::load_half(&src)?;
                let mut img = lumen_merge::load_full(&src)?;
                prof.apply(&mut img, src.info.flip, true, true);
                let out = dir.join(format!("{}-FlatField.dng", f.file_stem().unwrap().to_string_lossy()));
                lumen_merge::write_result(&img, &look, &src, "Flat-Field Correction", std::slice::from_ref(&f), &out, false)?;
                println!("{} in {:?}", out.display(), t.elapsed());
                check_back(&out)?;
            }
            Ok(())
        }
        Some("synth") if args.len() == 3 => synth(Path::new(&args[1]), Path::new(&args[2])),
        _ => Err(format!("usage:\n{USAGE}").into()),
    }
}

/// Writes test sets made from one real photo (the scene is the photo, sampled through
/// known transforms), so alignment and stitching can be checked against the truth.
fn synth(src_path: &Path, dir: &Path) -> Result<()> {
    use lumen_merge::geom;
    use lumen_merge::image::Img;
    std::fs::create_dir_all(dir)?;
    let src = lumen_merge::Source::read(src_path)?;
    let (img, _) = lumen_merge::load_half(&src)?;
    let white = img.data.iter().cloned().fold(0.0, f32::max);
    let write = |name: &str, out: &Img, shutter: f32, flip_meta: bool| -> Result<()> {
        let mut s = src.clone();
        s.info.shutter = shutter;
        let _ = flip_meta;
        let (_, look) = (0, lumen_develop::CameraLook::model());
        lumen_merge::write_result(out, &look, &s, "Test", &[], &dir.join(name), false)?;
        Ok(())
    };
    // Brackets: -2, 0, +2 EV, clipped at the sensor white; the others shifted and turned.
    let (w, h) = (img.w * 3 / 4, img.h * 3 / 4);
    let (ox, oy) = ((img.w - w) as f64 / 2.0, (img.h - h) as f64 / 2.0);
    for (i, (ev, dx, dy, rot)) in [(-2.0f32, 11.3, -6.6, 0.4f64), (0.0, 0.0, 0.0, 0.0), (2.0, -8.2, 9.7, -0.3)].into_iter().enumerate() {
        let (c, s) = (rot.to_radians().cos(), rot.to_radians().sin());
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let g = 2f32.powf(ev);
        let mut out = Img::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f64 - cx, y as f64 - cy);
                let (sx, sy) = (c * px - s * py + cx + ox + dx, s * px + c * py + cy + oy + dy);
                let v = img.sample(sx, sy).unwrap_or([0.0; 3]);
                for k in 0..3 {
                    out.data[(y * w + x) * 3 + k] = (v[k] * g).min(white);
                }
            }
        }
        write(&format!("bracket{i}.dng"), &out, src.info.shutter.max(1e-3) * g, false)?;
    }
    // Panorama: three cameras turned by 14 degrees, looking at the photo as a flat scene.
    let f_src = img.w as f64 * 0.9;
    let (vw, vh) = (img.w / 2, img.h * 2 / 3);
    let f_view = vw as f64 * 1.1;
    for (i, yaw) in [-14.0f64, 0.0, 14.0].into_iter().enumerate() {
        let r = geom::rodrigues([0.0, yaw.to_radians(), 0.02 * i as f64]);
        let rt = geom::transpose(&r);
        let mut out = Img::new(vw, vh);
        for y in 0..vh {
            for x in 0..vw {
                let d = geom::mv(&rt, [(x as f64 - vw as f64 / 2.0) / f_view, (y as f64 - vh as f64 / 2.0) / f_view, 1.0]);
                if d[2] <= 0.0 {
                    continue;
                }
                let (sx, sy) = (f_src * d[0] / d[2] + img.w as f64 / 2.0, f_src * d[1] / d[2] + img.h as f64 / 2.0);
                let v = img.sample(sx, sy).unwrap_or([0.0; 3]);
                out.data[(y * vw + x) * 3..(y * vw + x) * 3 + 3].copy_from_slice(&v);
            }
        }
        write(&format!("pano{i}.dng"), &out, src.info.shutter, false)?;
    }
    // Flat field: an even grey card with strong vignetting and a magenta cast to the right.
    let vig = |x: usize, y: usize, w: usize, h: usize| -> [f32; 3] {
        let (u, v) = (x as f32 / w as f32 - 0.5, y as f32 / h as f32 - 0.5);
        let l = 1.0 - 1.2 * (u * u + v * v);
        [l * (1.0 + 0.15 * u), l, l * (1.0 + 0.1 * u)]
    };
    let (fw, fh) = (img.w, img.h);
    let mut flat = Img::new(fw, fh);
    let mut photo = Img::new(fw, fh);
    for y in 0..fh {
        for x in 0..fw {
            let g = vig(x, y, fw, fh);
            for k in 0..3 {
                flat.data[(y * fw + x) * 3 + k] = 0.5 * white * g[k];
                photo.data[(y * fw + x) * 3 + k] = img.data[(y * fw + x) * 3 + k] * g[k];
            }
        }
    }
    write("flat.dng", &flat, src.info.shutter, false)?;
    write("vignetted.dng", &photo, src.info.shutter, false)?;
    println!("test sets written to {}", dir.display());
    Ok(())
}
