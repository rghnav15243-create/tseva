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
        _ => Err(format!("usage:\n{USAGE}").into()),
    }
}
