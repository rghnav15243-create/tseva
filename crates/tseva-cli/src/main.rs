use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use tseva_raw::{is_photo_extension, DevelopOptions, Preview, RawFile};

mod merge;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "\
tseva-cli: RAW file developer tool

USAGE:
  tseva-cli info <file>
  tseva-cli cameras [--list]    (how many cameras LibRaw decodes; --list prints them)
  tseva-cli video <file> [out.png]  (length, size, poster frame, 3 s playback test)
  tseva-cli preview <file> <out.jpg|out.png>
  tseva-cli decode <file> <out.png> [--half]
  tseva-cli bench <folder> [--decode]
  tseva-cli import <folder>     (catalog import + all thumbnails, timed;
                                 data in $TSEVA_DATA_DIR, default ./out/data)
  tseva-cli cull <folder>       (group bursts, rank shots, print suggestions)
  tseva-cli faces <folder> [n]  (find + describe faces in the first n photos, cluster, timed)
  tseva-cli vsearch <folder> <text>…  (CLIP-describe the photos, rank them for each text)
  tseva-cli export <raw> <out> [key=value…]
      format=jpeg|tiff|png|avif|jxl|dng|original  q=92  kb=500  bits=16 (AVIF: 10)  comp=none|deflate|lzw
      hdr=pq|hlg (AVIF, JPEG XL; JPEG: gain map)  lossless=1 (JPEG XL)  dng=edited|unedited
      color=srgb|p3|adobe|prophoto  long=N  short=N  fit=WxH  mp=N  pct=N  enlarge=1  ppi=N
      sharpen=screen|matte|glossy  amount=0|1|2  meta=all|copyright  nogps=1
      copyright=TEXT  rating=N  wm=TEXT  wmsize=%  wmopacity=0..1  wmpos=0..8  auto=1  edit=name=v;name=v";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // AI masks (Subject, People) use the local models when they're there.
    if let Some(dir) = tseva_ai::find_models(None) {
        let seg = tseva_ai::Segmenter::new(&dir);
        tseva_develop::set_segmenter(Box::new(move |rgb, w, h, k| seg.run_rgb(rgb, w, h, k)));
    }
    let model = tseva_ai::model_dirs(None).into_iter().map(|d| d.join(tseva_ai::DENOISE_FILE)).find(|p| p.is_file());
    if let Some(m) = model.clone() {
        tseva_develop::set_denoise_model(move || tseva_ai::load_denoise_weights(&m).map_err(|e| eprintln!("{e}")).ok());
    }
    tseva_develop::set_ai_denoise_dir(std::env::var_os("TSEVA_AI_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("lumen-denoise")));
    if let Some(dir) = tseva_ai::find_models(None) {
        register_ai(&dir);
    }
    let result = match args.first().map(String::as_str) {
        Some("aitry") if args.len() >= 3 => ai_try(Path::new(&args[1]), Path::new(&args[2]), args.get(3).map(|s| s.as_str()).unwrap_or("")),
        Some("merge") => merge::run(&args[1..]),
        Some("renderbench") if args.len() == 2 => render_bench(Path::new(&args[1])),
        Some("renderdump") if args.len() == 3 => render_dump(Path::new(&args[1]), Path::new(&args[2])),
        Some("renderdiff") if args.len() == 3 => render_diff(Path::new(&args[1]), Path::new(&args[2])),
        Some("aiops") if args.len() >= 2 => ai_ops(&args[1..]),
        Some("matchlook") if args.len() >= 4 => match_look_cmd(Path::new(&args[1]), &args[2], &args[3..]),
        Some("info") if args.len() == 2 => info(Path::new(&args[1])),
        Some("cameras") => cameras(args.get(1).is_some_and(|a| a == "--list")),
        Some("video") if args.len() >= 2 => video(Path::new(&args[1]), args.get(2).map(Path::new)),
        Some("preview") if args.len() == 3 => preview(Path::new(&args[1]), Path::new(&args[2])),
        Some("decode") if args.len() >= 3 => {
            decode(Path::new(&args[1]), Path::new(&args[2]), args.iter().any(|a| a == "--half"))
        }
        Some("bench") if args.len() >= 2 => {
            bench(Path::new(&args[1]), args.iter().any(|a| a == "--decode"))
        }
        Some("import") if args.len() == 2 => import(Path::new(&args[1])),
        Some("cull") if args.len() == 2 => cull(Path::new(&args[1])),
        Some("eyes") if args.len() >= 3 => eyes_sheet(Path::new(&args[1]), &args[2..]),
        Some("sheet") if args.len() >= 3 => photo_sheet(Path::new(&args[1]), &args[2..]),
        Some("aidenoise") if args.len() >= 2 => (|| {
            for f in &args[1..] {
                let t = std::time::Instant::now();
                tseva_develop::ai_denoise_file(Path::new(f), &|d, n| eprint!("\r  tile {d}/{n}   "))?;
                eprintln!();
                println!("{f}: AI Denoise in {:?}", t.elapsed());
            }
            Ok(())
        })(),
        Some("faces") if args.len() >= 2 => faces_cmd(&args[1..]),
        Some("vsearch") if args.len() >= 3 => vsearch_cmd(Path::new(&args[1]), &args[2..]),
        Some("aicheck") if args.len() == 2 => ai_check(Path::new(&args[1]), model.as_deref()),
        Some("crops") if args.len() >= 3 => crops_sheet(Path::new(&args[1]), &args[2..]),
        Some("compare") if args.len() >= 3 => compare_sheet(Path::new(&args[1]), &args[2..]),
        Some("straighten") if args.len() >= 2 => {
            for f in &args[1..] {
                let t = std::time::Instant::now();
                match tseva_develop::load(Path::new(f), 2400) {
                    Ok(img) => {
                        let t1 = t.elapsed();
                        let a = tseva_develop::auto_straighten(&img, &tseva_develop::Params::default());
                        println!("{f}: {a:?}  (load {:.0} ms, detect {:.0} ms)", t1.as_secs_f64() * 1e3, (t.elapsed() - t1).as_secs_f64() * 1e3);
                    }
                    Err(e) => println!("{f}: {e}"),
                }
            }
            Ok(())
        }
        // Debug: each person the People mask finds, in its own colour (out_dir, files…).
        Some(cmd @ ("people" | "animals")) if args.len() >= 3 => {
            let kind = if cmd == "animals" { 3 } else { 1 };
            for f in &args[2..] {
                let t = std::time::Instant::now();
                let img = match tseva_develop::load(Path::new(f), 1200) {
                    Ok(i) => i,
                    Err(e) => {
                        println!("{f}: {e}");
                        continue;
                    }
                };
                img.prepare_ai_mask(kind);
                let n = img.found(kind).map_or(0, |p| p.len());
                let (w, h) = (img.width, img.height);
                let mut rgba = vec![0u8; (w * h * 4) as usize];
                tseva_develop::render(&img, &tseva_develop::Params::default(), &mut rgba);
                const COLS: [[u8; 3]; 6] = [[255, 60, 60], [60, 200, 255], [255, 220, 40], [80, 255, 120], [220, 90, 255], [255, 150, 40]];
                for y in 0..h {
                    for x in 0..w {
                        if let Some(i) = img.found_under(kind, [(x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32]) {
                            let o = ((y * w + x) * 4) as usize;
                            for c in 0..3 {
                                rgba[o + c] = ((rgba[o + c] as u32 + COLS[i % 6][c] as u32 * 2) / 3) as u8;
                            }
                        }
                    }
                }
                let name = Path::new(f).file_stem().unwrap_or_default().to_string_lossy().to_string();
                let out = Path::new(&args[1]).join(format!("{name}.png"));
                image::RgbaImage::from_raw(w, h, rgba).unwrap().save(&out).unwrap_or_else(|e| eprintln!("{e}"));
                println!("{f}: {n} {cmd}  ({:.0} ms)", t.elapsed().as_secs_f64() * 1e3);
            }
            Ok(())
        }
        Some("export") if args.len() >= 3 => export_cmd(Path::new(&args[1]), Path::new(&args[2]), &args[3..]),
        Some("edit") if args.len() >= 3 => edit_export(Path::new(&args[1]), Path::new(&args[2]), args.get(3).map(|s| s.as_str())),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn info(path: &Path) -> Result<()> {
    let raw = RawFile::open(path)?;
    let i = raw.info();
    println!("LibRaw     {}", tseva_raw::libraw_version());
    println!("Camera     {} {}", i.make, i.model);
    println!("Lens       {}", if i.lens.is_empty() { "-" } else { &i.lens });
    println!("Exposure   ISO {}  {}  f/{:.1}  {:.0}mm", i.iso, fmt_shutter(i.shutter), i.aperture, i.focal_len);
    println!("Timestamp  {}", i.timestamp);
    println!("Image      {}x{} (raw {}x{}), flip {}", i.width, i.height, i.raw_width, i.raw_height, i.flip);
    println!("Camera WB  {:?}", i.camera_wb);
    let cam = format!("{} {}", i.make, i.model);
    println!("Crop       {:.2} (file), {:.2} (by name)", i.crop_factor, tseva_raw::crop_factor_guess(&cam));
    if i.duration > 0.0 {
        println!("Duration   {:.2} s", i.duration);
    }
    for a in raw.focus_areas() {
        println!("Focus      x {:.3} y {:.3}  {:.3}x{:.3}{}", a.x, a.y, a.w, a.h, if a.in_focus { "  in focus" } else { "" });
    }
    match tseva_develop::lens::LensProfile::from_raw(path) {
        Some(p) => println!("Lens prof. dist {:?}  vig {:?}  ca {}/{}", p.dist.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>(), p.vig.iter().map(|v| (v * 100.0).round() / 100.0).collect::<Vec<_>>(), p.ca_r.len(), p.ca_b.len()),
        None => println!("Lens prof. -"),
    }
    for (n, t) in raw.thumbnails().iter().enumerate() {
        println!("Preview {n}  format {} {}x{} {} KB", t.format, t.width, t.height, t.bytes / 1024);
    }
    Ok(())
}

fn cameras(list: bool) -> Result<()> {
    let cams = tseva_raw::supported_cameras();
    if list {
        for c in &cams {
            println!("{c}");
        }
    }
    println!("Supports {} cameras (LibRaw {})", cams.len(), tseva_raw::libraw_version());
    Ok(())
}

fn video(path: &Path, out: Option<&Path>) -> Result<()> {
    use tseva_raw::video;
    let t = Instant::now();
    let info = video::probe(path)?;
    println!("{info:?} (read in {:?})", t.elapsed());
    let t = Instant::now();
    let f = video::poster(path, 0.1, 1920)?;
    println!("Poster     {}x{} at {:.2} s in {:?}", f.width, f.height, f.time, t.elapsed());
    if let Some(out) = out {
        image::RgbaImage::from_raw(f.width, f.height, f.rgba).ok_or("bad frame")?.save(out)?;
    }
    let p = video::Player::open(path, 1920, Box::new(|| {}));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let seq0 = p.state.lock().unwrap().seq;
    p.send(video::Cmd::Play);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let s = p.state.lock().unwrap();
    println!("Playback   {} frames in 3 s ({:.1} fps of {:.2}), at {:.2} s, gpu {}, sound {}, error {:?}", s.seq - seq0, (s.seq - seq0) as f64 / 3.0, s.fps, s.time, s.gpu, s.has_audio, s.error);
    Ok(())
}

fn fmt_shutter(s: f32) -> String {
    if s > 0.0 && s < 1.0 {
        format!("1/{:.0}s", 1.0 / s)
    } else {
        format!("{s}s")
    }
}

fn ensure_parent(out: &Path) -> Result<()> {
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    Ok(())
}

fn preview(path: &Path, out: &Path) -> Result<()> {
    let t = Instant::now();
    let mut raw = RawFile::open(path)?;
    let p = raw.preview()?;
    let elapsed = t.elapsed();
    ensure_parent(out)?;
    match p {
        Preview::Jpeg(bytes) => {
            fs::write(out, &bytes)?;
            println!("JPEG preview, {} KB, extracted in {:.1} ms", bytes.len() / 1024, ms(elapsed));
        }
        Preview::Rgb8 { width, height, data } => {
            write_png8(out, width, height, &data)?;
            println!("Bitmap preview {width}x{height}, extracted in {:.1} ms", ms(elapsed));
        }
    }
    Ok(())
}

fn decode(path: &Path, out: &Path, half: bool) -> Result<()> {
    let t = Instant::now();
    let mut raw = RawFile::open(path)?;
    let img = raw.develop(&DevelopOptions { half_size: half, ..Default::default() })?;
    let elapsed = t.elapsed();
    ensure_parent(out)?;
    write_png16(out, img.width, img.height, &img.data)?;
    println!("Decoded {}x{} in {:.0} ms -> {}", img.width, img.height, ms(elapsed), out.display());
    Ok(())
}

fn bench(dir: &Path, full_decode: bool) -> Result<()> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(is_photo_extension))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("no RAW files in {}", dir.display()).into());
    }

    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    let start = Instant::now();

    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(path) = files.get(i) else { break };
                let res = RawFile::open(path).and_then(|mut raw| {
                    if full_decode {
                        raw.develop(&DevelopOptions { half_size: true, ..Default::default() }).map(|_| ())
                    } else {
                        raw.preview().map(|_| ())
                    }
                });
                if let Err(e) = res {
                    failures.lock().unwrap().push(format!("{}: {e}", path.display()));
                }
            });
        }
    });

    let total = start.elapsed();
    let failures = failures.into_inner().unwrap();
    let what = if full_decode { "half-size RAW decodes" } else { "preview extractions" };
    println!(
        "{} {what} on {threads} threads in {:.2} s ({:.1} ms/file, {:.0} files/s)",
        files.len(),
        total.as_secs_f64(),
        ms(total) / files.len() as f64,
        files.len() as f64 / total.as_secs_f64()
    );
    for f in &failures {
        println!("FAILED {f}");
    }
    if failures.is_empty() { Ok(()) } else { Err(format!("{} file(s) failed", failures.len()).into()) }
}

/// Simulates opening a folder in the app: catalog import, then every thumbnail.
fn import(folder: &Path) -> Result<()> {
    let data = std::env::var("TSEVA_DATA_DIR").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("out/data"));
    let folder = fs::canonicalize(folder)?;
    let start = Instant::now();
    let mut catalog = tseva_catalog::Catalog::open(&data.join("catalog.sqlite"))?;
    let report = catalog.import_folder(&folder, &|_, _| {})?;
    let t_import = start.elapsed();
    let images = catalog.images_in_folder(&folder)?;
    println!(
        "Catalog: {} photos ({} new, {} changed, {} unchanged, {} removed, {} failed) in {:.0} ms",
        images.len(), report.added, report.updated, report.unchanged, report.removed, report.failed.len(), ms(t_import)
    );
    for (p, e) in &report.failed {
        println!("  FAILED {}: {e}", p.display());
    }

    let cache = tseva_preview::ThumbCache::new(data.join("thumbs"));
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let next = AtomicUsize::new(0);
    let from_cache = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    let t0 = Instant::now();
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(r) = images.get(i) else { break };
                let src = tseva_preview::Source {
                    path: r.path.clone(),
                    file_size: r.file_size,
                    mtime: r.mtime,
                    flip: r.flip,
                };
                match cache.get(&src) {
                    Ok((_, true)) => {
                        from_cache.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(e) => failures.lock().unwrap().push(format!("{}: {e}", r.path.display())),
                }
            });
        }
    });
    let t_thumbs = t0.elapsed();
    let cached = from_cache.load(Ordering::Relaxed);
    println!(
        "Thumbnails: {} ({} from cache, {} generated) in {:.0} ms on {threads} threads",
        images.len(), cached, images.len() - cached, ms(t_thumbs)
    );
    for f in failures.into_inner().unwrap() {
        println!("  FAILED {f}");
    }
    println!("Total: {:.2} s", start.elapsed().as_secs_f64());
    Ok(())
}

/// Analyses every photo, groups bursts and prints the suggested pick of each.
fn cull(dir: &Path) -> Result<()> {
    let files = tseva_catalog::list_photo_files(dir)?;
    let load_start = Instant::now();
    let models = if std::env::var_os("TSEVA_NO_AI").is_some() {
        None
    } else {
        tseva_ai::find_models(None).map(|d| tseva_ai::Models::load(&d)).transpose()?
    };
    println!("AI models: {}", if models.is_some() { "on" } else { "off" });
    if tseva_ai::timing::enabled() {
        println!("Model load: {:.0} ms", ms(load_start.elapsed()));
    }
    let models = models.as_ref();
    let start = Instant::now();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::new());
    // TSEVA_THREADS overrides the worker count (for experiments).
    let threads = std::env::var("TSEVA_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(p) = files.get(i) else { break };
                let time = RawFile::open(p).map(|r| r.info().timestamp).unwrap_or(0);
                let a = tseva_cull::analyze_file(p, models);
                results.lock().unwrap().push((time, p.clone(), a));
            });
        }
    });
    let mut results = results.into_inner().unwrap();
    results.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let ok: Vec<(i64, PathBuf, tseva_cull::Analysis)> = results
        .into_iter()
        .filter_map(|(t, p, a)| match a {
            Ok(a) => Some((t, p, a)),
            Err(e) => {
                println!("FAILED {}: {e}", p.display());
                None
            }
        })
        .collect();
    println!("Analysed {} photos in {:.0} ms", ok.len(), ms(start.elapsed()));
    for (stage, secs, calls) in tseva_ai::timing::report() {
        println!("  stage {stage:<16} {secs:>8.2} cpu-s  {calls:>6} calls  {:>7.1} ms/call", secs * 1000.0 / calls as f64);
    }
    let items: Vec<(i64, &[u8; tseva_cull::LOOK_LEN])> = ok.iter().map(|(t, _, a)| (*t, &a.look)).collect();
    if std::env::var_os("TSEVA_PAIRS").is_some() {
        for w in ok.windows(2) {
            let (a, b) = (&w[0], &w[1]);
            println!("PAIR {} -> {}  gap {:>3}s  look {:>5.1}  faces {}->{}", a.1.file_name().unwrap().to_string_lossy(), b.1.file_name().unwrap().to_string_lossy(), b.0 - a.0, tseva_cull::look_distance(&a.2.look, &b.2.look), a.2.faces, b.2.faces);
        }
    }
    let mut params = tseva_cull::GroupParams::default();
    if let Some(v) = std::env::var("TSEVA_MAX_LOOK").ok().and_then(|v| v.parse().ok()) {
        params.max_look_distance = v;
    }
    if let Some(v) = std::env::var("TSEVA_MAX_GAP").ok().and_then(|v| v.parse().ok()) {
        params.max_gap_secs = v;
    }
    for range in tseva_cull::group(&items, params) {
        let prev_look = range.start.checked_sub(1).map(|i| ok[i].2.look);
        let members = &ok[range];
        let analyses: Vec<_> = members.iter().map(|m| m.2).collect();
        let split = prev_look.map(|l| tseva_cull::look_distance(&l, &members[0].2.look)).unwrap_or(0.0);
        println!("\n{} ({} photos)  [look change from previous: {split:.1}]", if members.len() > 1 { "Burst" } else { "Single" }, members.len());
        for ((_, p, a), v) in members.iter().zip(tseva_cull::rank(&analyses)) {
            println!(
                "  {} {:<14} detail {:>8.0}  subj {:<7} {:>7.0}  faces {} closed {} smile {}  score {:.2}  {}",
                if v.best { "BEST" } else { "    " },
                p.file_name().unwrap_or_default().to_string_lossy(),
                a.detail,
                a.subject.label(),
                a.subject_sharp,
                a.faces,
                a.eyes_closed,
                a.smiling,
                v.score,
                v.reasons.join("; ")
            );
        }
    }
    Ok(())
}

/// Debug: contact sheet of every face judged to have closed eyes (or all faces with
/// TSEVA_ALL_FACES), 8 per row, in file order. Prints what each tile is.
fn eyes_sheet(out: &Path, files: &[String]) -> Result<()> {
    let models = tseva_ai::Models::load(&tseva_ai::find_models(None).ok_or("models not found")?)?;
    let all = std::env::var_os("TSEVA_ALL_FACES").is_some();
    let mut tiles = Vec::new();
    for f in files {
        let img = tseva_cull::load_analysis_image(Path::new(f))?.to_rgb8();
        let gray = image::DynamicImage::ImageRgb8(img.clone()).to_luma8();
        let found = models.faces(&img)?;
        let found = if all { found } else { tseva_cull::key_faces(found, &gray) };
        for (i, face) in found.iter().enumerate() {
            if !all && (!face.eyes_closed() || face.turn() > 0.5) {
                continue;
            }
            let b = face.bbox;
            let crop = image::imageops::crop_imm(&img, b.x.max(0.0) as u32, b.y.max(0.0) as u32, b.w as u32, b.h as u32).to_image();
            println!("tile {:>3}: {} face {i}  open {:.2}/{:.2}  smile {:.2}  turn {:.2}  w {:.0}  score {:.3}", tiles.len(), Path::new(f).file_name().unwrap().to_string_lossy(), face.eyes_open[0], face.eyes_open[1], face.smile, face.turn(), face.bbox.w, face.score);
            tiles.push(image::imageops::resize(&crop, 160, 160, image::imageops::FilterType::Triangle));
        }
    }
    let cols = 8u32;
    let rows = (tiles.len() as u32).div_ceil(cols).max(1);
    let mut sheet = image::RgbImage::new(cols * 160, rows * 160);
    for (k, t) in tiles.iter().enumerate() {
        image::imageops::replace(&mut sheet, t, (k as u32 % cols * 160) as i64, (k as u32 / cols * 160) as i64);
    }
    sheet.save(out)?;
    Ok(())
}

fn ms(d: std::time::Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn write_png8(out: &Path, w: u32, h: u32, rgb: &[u8]) -> Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(fs::File::create(out)?), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()?.write_image_data(rgb)?;
    Ok(())
}

fn write_png16(out: &Path, w: u32, h: u32, rgb: &[u16]) -> Result<()> {
    let mut enc = png::Encoder::new(BufWriter::new(fs::File::create(out)?), w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Sixteen);
    enc.set_compression(png::Compression::Fast);
    let be: Vec<u8> = rgb.iter().flat_map(|v| v.to_be_bytes()).collect();
    enc.write_header()?.write_image_data(&be)?;
    Ok(())
}

/// Debug: a contact sheet of whole photos (upright previews), 6 per row, 240 px wide.
fn photo_sheet(out: &Path, files: &[String]) -> Result<()> {
    const W: u32 = 240;
    const H: u32 = 160;
    let cols = 6u32;
    let rows = (files.len() as u32).div_ceil(cols).max(1);
    let mut sheet = image::RgbImage::new(cols * W, rows * H);
    for (k, f) in files.iter().enumerate() {
        let img = tseva_cull::load_analysis_image(Path::new(f))?;
        let t = img.thumbnail(W, H).to_rgb8();
        let (x, y) = (k as u32 % cols * W + (W - t.width()) / 2, k as u32 / cols * H + (H - t.height()) / 2);
        image::imageops::replace(&mut sheet, &t, x as i64, y as i64);
    }
    sheet.save(out)?;
    Ok(())
}

/// Debug: per photo, a row of camera JPEG | TSEVA default | TSEVA auto (WB + tone), 480 px each.
/// Prints timings and the mean brightness of each version.
/// Contact sheet: camera JPEG | default | Auto, one row per file. With $TSEVA_FX set to ("#" between sets)
/// settings separated by `|` (e.g. `clarity=50|dehaze=40`), those replace the Auto column.
fn compare_sheet(out: &Path, files: &[String]) -> Result<()> {
    const W: u32 = 480;
    const H: u32 = 320;
    let fx: Option<Vec<tseva_develop::Params>> = std::env::var("TSEVA_FX").ok().map(|v| v.split('#').map(tseva_develop::Params::from_text).collect());
    let cols = 2 + fx.as_ref().map_or(1, |v| v.len()) as u32;
    let mut sheet = image::RgbImage::new(cols * W, H * files.len() as u32);
    let mean = |im: &image::RgbImage| im.pixels().map(|p| p.0.iter().map(|&v| v as f64).sum::<f64>() / 3.0).sum::<f64>() / (im.width() * im.height()) as f64;
    for (row, f) in files.iter().enumerate() {
        let cam = tseva_cull::load_analysis_image(Path::new(f))?.thumbnail(W, H).to_rgb8();
        let t0 = std::time::Instant::now();
        let lin = tseva_develop::load(Path::new(f), 2400)?;
        let t_load = t0.elapsed();
        let mut set = vec![tseva_develop::Params::default()];
        match &fx {
            Some(v) => set.extend(v.iter().cloned()),
            None => {
                let t = std::time::Instant::now();
                let (temp, tint) = tseva_develop::auto_wb(&lin);
                let wb = tseva_develop::Params { temp, tint, ..Default::default() };
                let mut a = tseva_develop::auto_tone(&lin, &wb);
                println!("  auto took {:?}", t.elapsed());
                a.temp = temp;
                a.tint = tint;
                set.push(a);
            }
        }
        let mut imgs = vec![cam];
        let mut times = Vec::new();
        for p in &set {
            let (ow, oh) = tseva_develop::output_size(&lin, p);
            let mut rgba = vec![0u8; (ow * oh * 4) as usize];
            let t1 = std::time::Instant::now();
            tseva_develop::render(&lin, p, &mut rgba);
            let first = t1.elapsed();
            let t2 = std::time::Instant::now();
            tseva_develop::render(&lin, p, &mut rgba);
            times.push(format!("{:.0}/{:.0}ms", first.as_secs_f32() * 1e3, t2.elapsed().as_secs_f32() * 1e3));
            let im = image::RgbaImage::from_raw(ow, oh, rgba).unwrap();
            imgs.push(image::DynamicImage::ImageRgba8(im).thumbnail(W, H).to_rgb8());
        }
        println!(
            "{}  {}x{}  load {:?}  as shot {:.0} K  render (first/again) {}  brightness {}  {}",
            Path::new(f).file_name().unwrap().to_string_lossy(), lin.width, lin.height, t_load,
            tseva_develop::kelvin(&lin, 0.0).unwrap_or(0.0), times.join(" "),
            imgs.iter().map(|i| format!("{:.0}", mean(i))).collect::<Vec<_>>().join("/"),
            set[1..].iter().map(|p| p.to_text()).collect::<Vec<_>>().join(" | ")
        );
        for (k, im) in imgs.iter().enumerate() {
            let (x, y) = (k as u32 * W + (W - im.width()) / 2, row as u32 * H + (H - im.height()) / 2);
            image::imageops::replace(&mut sheet, im, x as i64, y as i64);
        }
    }
    sheet.save(out)?;
    Ok(())
}

/// 100% crops from the middle of each photo, one column per settings set in $TSEVA_FX
/// ('#'-separated; "auto" = Auto noise reduction for the photo's ISO). Prints noise and times.
fn crops_sheet(out: &Path, files: &[String]) -> Result<()> {
    const S: u32 = 360;
    let sets: Vec<String> = std::env::var("TSEVA_FX").unwrap_or_else(|_| "#auto".into()).split('#').map(String::from).collect();
    let mut sheet = image::RgbImage::new(S * sets.len() as u32, S * files.len() as u32);
    for (row, f) in files.iter().enumerate() {
        let t0 = std::time::Instant::now();
        let lin = tseva_develop::load(Path::new(f), 0)?;
        let t_load = t0.elapsed();
        let iso = tseva_raw::RawFile::open(Path::new(f)).map(|r| r.info().iso).unwrap_or(100.0);
        let t1 = std::time::Instant::now();
        let noise = lin.noise_level();
        let t_measure = t1.elapsed();
        let mut times = Vec::new();
        for (k, s) in sets.iter().enumerate() {
            let p = if s == "auto" {
                let mut p = tseva_develop::Params::default();
                tseva_develop::auto_noise(&mut p.look, iso, 1.0);
                p
            } else {
                tseva_develop::Params::from_text(s)
            };
            let own = (p.look.get("nr.ai") > 0.0).then(|| tseva_develop::load_edit(Path::new(f), 0, &p)).transpose()?;
            let lin = own.as_ref().unwrap_or(&lin);
            let (w, h) = tseva_develop::output_size(lin, &p);
            let mut rgba = vec![0u8; (S * S * 4) as usize];
            let t = std::time::Instant::now();
            tseva_develop::render_region(lin, &p, (w - S) / 2, (h - S) / 2, S, S, &mut rgba);
            times.push(format!("{:.0}ms", t.elapsed().as_secs_f32() * 1e3));
            let im = image::RgbaImage::from_raw(S, S, rgba).unwrap();
            let im = image::DynamicImage::ImageRgba8(im).to_rgb8();
            image::imageops::replace(&mut sheet, &im, (k as u32 * S) as i64, (row as u32 * S) as i64);
            if s == "auto" {
                times.push(format!("[{}]", p.to_text()));
            }
        }
        println!("{}  ISO {iso}  noise {noise:.4} (measured in {t_measure:?})  load {t_load:?}  {}", Path::new(f).file_name().unwrap().to_string_lossy(), times.join(" "));
    }
    sheet.save(out)?;
    Ok(())
}

/// AI Denoise on the graphics card vs the ONNX model run by tract on the CPU, on a crop.
fn ai_check(raw: &Path, model: Option<&Path>) -> Result<()> {
    use tseva_ai::tract::*;
    let model = model.ok_or("AI Denoise model not found")?;
    const T: usize = 128;
    let lin = tseva_develop::load(raw, 0)?;
    let (w, h) = (lin.width as usize, lin.height as usize);
    let (x0, y0) = (w / 2, h / 2);
    let mut planar = vec![0f32; 3 * T * T];
    for y in 0..T {
        for x in 0..T {
            let i = ((y0 + y) * w + x0 + x) * 3;
            for c in 0..3 {
                planar[c * T * T + y * T + x] = (lin.data[i + c] * 4.0).clamp(0.0, 1.0).powf(1.0 / 2.2);
            }
        }
    }
    let t = std::time::Instant::now();
    let gpu = tseva_develop::denoise_planar(&planar, T, T).ok_or("GPU run failed")?;
    println!("GPU: {:?}", t.elapsed());
    let t = std::time::Instant::now();
    // Fix the model's symbolic height and width to the crop's (tract can't solve them here).
    let mut proto = onnx().proto_model_for_path(model)?;
    let g = proto.graph.as_mut().ok_or("no graph")?;
    g.value_info.clear();
    for io in g.input.iter_mut().chain(g.output.iter_mut()) {
        if let Some(tseva_ai::tract::pb::type_proto::Value::TensorType(tt)) = io.r#type.as_mut().and_then(|t| t.value.as_mut()) {
            if let Some(shape) = tt.shape.as_mut() {
                for (k, d) in shape.dim.iter_mut().enumerate() {
                    d.value = Some(tseva_ai::tract::pb::tensor_shape_proto::dimension::Value::DimValue([1, 3, T as i64, T as i64][k]));
                }
            }
        }
    }
    let plan = onnx().model_for_proto_model(&proto).map_err(|e| format!("{e:?}"))?.into_optimized().map_err(|e| format!("{e:?}"))?.into_runnable()?;
    let input: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, T, T), planar.clone())?.into();
    let out = plan.run(tvec!(input.into()))?;
    let cpu: Vec<f32> = out[0].to_plain_array_view::<f32>()?.iter().copied().collect();
    println!("tract (CPU): {:?}", t.elapsed());
    let max = gpu.iter().zip(&cpu).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    let mean = gpu.iter().zip(&cpu).map(|(a, b)| (a - b).abs()).sum::<f32>() / cpu.len() as f32;
    let change = planar.iter().zip(&cpu).map(|(a, b)| (a - b).abs()).sum::<f32>() / cpu.len() as f32;
    println!("GPU vs reference: max {max:.5}, mean {mean:.6} (the network changes pixels by {change:.4} on average)");
    Ok(())
}

/// Export with all the options, as key=value arguments (see USAGE). Timed.
fn export_cmd(raw: &Path, out: &Path, kv: &[String]) -> Result<()> {
    use tseva_develop::{ColorSpace, ExportOptions, Format, HdrOut, Resize, SharpenFor, TiffCompression, Watermark, WatermarkPos};
    // The format follows the output's extension unless format= says otherwise.
    let ext = out.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let format = match ext.as_str() {
        "tif" | "tiff" => Format::Tiff,
        "png" => Format::Png,
        "avif" => Format::Avif,
        "jxl" => Format::Jxl,
        "dng" => Format::Dng,
        _ => Format::Jpeg,
    };
    let mut o = ExportOptions { format, ..Default::default() };
    let mut wm = Watermark { text: String::new(), size: 4.0, opacity: 0.6, pos: WatermarkPos::BottomRight, padding: 3.0 };
    let mut auto = false;
    let mut edit = None;
    for a in kv {
        let (k, v) = a.split_once('=').ok_or_else(|| format!("expected key=value, got {a}"))?;
        let num = |v: &str| v.parse::<f32>().map_err(|_| format!("bad number for {k}: {v}"));
        match k {
            "format" => o.format = match v { "jpeg" | "jpg" => Format::Jpeg, "tiff" | "tif" => Format::Tiff, "png" => Format::Png, "avif" => Format::Avif, "jxl" => Format::Jxl, "dng" => Format::Dng, "original" => Format::Original, _ => return Err(format!("unknown format {v}").into()) },
            "q" => o.quality = num(v)? as u8,
            "kb" => o.max_kb = num(v)? as u32,
            "bits" => o.bits16 = v == "16" || v == "10",
            "hdr" => o.hdr = match v { "pq" => HdrOut::Pq, "hlg" => HdrOut::Hlg, _ => HdrOut::Off },
            "lossless" => o.lossless = v == "1",
            "dng" => o.dng_edits = v != "unedited",
            "comp" => o.tiff_compression = match v { "none" => TiffCompression::None, "lzw" => TiffCompression::Lzw, _ => TiffCompression::Deflate },
            "color" => o.color = match v { "p3" => ColorSpace::DisplayP3, "adobe" => ColorSpace::AdobeRgb, "prophoto" => ColorSpace::ProPhoto, _ => ColorSpace::Srgb },
            "long" => o.resize = Resize::LongEdge(num(v)? as u32),
            "short" => o.resize = Resize::ShortEdge(num(v)? as u32),
            "fit" => {
                let (w, h) = v.split_once('x').ok_or("fit=WxH")?;
                o.resize = Resize::Fit(num(w)? as u32, num(h)? as u32);
            }
            "mp" => o.resize = Resize::Megapixels(num(v)?),
            "pct" => o.resize = Resize::Percent(num(v)?),
            "enlarge" => o.dont_enlarge = v != "1",
            "ppi" => o.ppi = num(v)? as u32,
            "sharpen" => o.sharpen = match v { "screen" => SharpenFor::Screen, "matte" => SharpenFor::Matte, "glossy" => SharpenFor::Glossy, _ => SharpenFor::Off },
            "amount" => o.sharpen_amount = num(v)? as u8,
            "meta" => o.all_metadata = v != "copyright",
            "nogps" => o.remove_location = v == "1",
            "copyright" => o.copyright = v.to_string(),
            "rating" => o.rating = num(v)? as u8,
            "wm" => wm.text = v.to_string(),
            "wmsize" => wm.size = num(v)?,
            "wmopacity" => wm.opacity = num(v)?,
            "wmpos" => wm.pos = WatermarkPos::ALL[(num(v)? as usize).min(8)],
            "auto" => auto = v == "1",
            // Edit settings in the text format, e.g. edit="exposure=0.5;pt.hue=50".
            "edit" => edit = Some(tseva_develop::Params::from_text(v)),
            _ => return Err(format!("unknown option {k}").into()),
        }
    }
    if !wm.text.is_empty() {
        o.watermark = Some(wm);
    }
    let t0 = std::time::Instant::now();
    let base = edit.unwrap_or_default();
    let p = if auto { tseva_develop::auto_tone(&tseva_develop::load(raw, 2400)?, &base) } else { base };
    let (w, h) = tseva_develop::export(raw, &p, out, &o)?;
    let size = std::fs::metadata(out)?.len();
    println!("{} -> {} {}x{} {} KB in {:?}", raw.display(), out.display(), w, h, size / 1024, t0.elapsed());
    if o.format == Format::Dng {
        // Structure check: every tag and strip inside the file, tags in order, the DNG tags there.
        let tags = tseva_develop::read_tiff_tags(out)?;
        let has = |t: u16| tags.iter().any(|e| e.0 == t);
        let missing: Vec<u16> = [254, 256, 257, 258, 262, 273, 277, 279, 50706, 50708, 50721, 50728, 50778].into_iter().filter(|t| !has(*t)).collect();
        if !missing.is_empty() {
            return Err(format!("DNG is missing tags {missing:?}").into());
        }
        println!("DNG structure OK: {} tags", tags.len());
    }
    Ok(())
}

/// Full-size export, with Auto settings when the third argument is "auto" (or the RAW's
/// lens profile for "lens"). Timed.
fn edit_export(raw: &Path, out: &Path, mode: Option<&str>) -> Result<()> {
    let t0 = std::time::Instant::now();
    let p = if mode == Some("auto") {
        let lin = tseva_develop::load(raw, 2400)?;
        tseva_develop::auto_tone(&lin, &tseva_develop::Params::default())
    } else if mode == Some("lens") {
        tseva_develop::Params { lens_profile: 1.0, ..Default::default() }
    } else if let Some(text) = mode.filter(|m| m.contains('=')) {
        // Any settings text, as presets store it ("contrast=20;hue.red=5").
        tseva_develop::Params::from_text(text)
    } else {
        tseva_develop::Params::default()
    };
    tseva_develop::export_jpeg(raw, &p, out, 92, std::env::var("TSEVA_EDGE").ok().and_then(|v| v.parse().ok()).unwrap_or(0))?;
    let (w, h) = image::image_dimensions(out)?;
    println!("{} -> {}x{} in {:?}  [{}]", raw.display(), w, h, t0.elapsed(), p.to_text());
    Ok(())
}

/// Times the editing preview render (3000 px) with different settings on: median of 7.
/// The parameter sets `renderbench` times and `renderdump` writes out.
fn render_sets() -> Vec<(&'static str, tseva_develop::Params)> {
    use tseva_develop::Params;
    let mut tone = Params { exposure: 0.3, contrast: 20.0, highlights: -40.0, shadows: 30.0, vibrance: 15.0, ..Default::default() };
    tone.hsl[4] = [10.0, -20.0, 0.0];
    let local = Params { texture: 20.0, clarity: 25.0, dehaze: 15.0, ..tone.clone() };
    let lens = Params { lens_profile: 1.0, ..tone.clone() };
    let turned = Params { angle: 2.0, ..tone.clone() };
    let mut point = tone.clone();
    for (n, v) in [("pt.hue", 50.0), ("pt.sat", 70.0), ("pt.val", 80.0), ("pt.dhue", 20.0)] {
        *point.look.get_mut(n).unwrap() = v;
    }
    vec![("default", Params::default()), ("tone+hsl", tone), ("texture/clarity/dehaze", local), ("lens profile", lens), ("straighten 2deg", turned), ("point color", point)]
}

/// Like `render_sets`, plus one with curves, a gradient mask and a radial mask (output check only).
fn dump_sets() -> Vec<(String, tseva_develop::Params)> {
    use tseva_develop::{Mask, MaskKind};
    let mut v: Vec<(String, tseva_develop::Params)> = render_sets().into_iter().map(|(n, p)| (n.replace(['/', ' ', '+'], "_"), p)).collect();
    let mut p = v[1].1.clone();
    p.curve.set_points(&[[0.0, 0.05], [0.3, 0.25], [0.7, 0.8], [1.0, 1.0]]);
    p.curve_r.set_points(&[[0.0, 0.0], [0.5, 0.55], [1.0, 1.0]]);
    p.curve_b.set_points(&[[0.0, 0.02], [0.5, 0.45], [1.0, 0.97]]);
    let mut lin = Mask::new(MaskKind::Linear { a: [0.5, 0.2], b: [0.5, 0.6] });
    lin.adj.exposure = -0.8;
    lin.adj.saturation = 20.0;
    lin.adj.temp = 15.0;
    let mut rad = Mask::new(MaskKind::Radial { c: [0.4, 0.5], r: [0.25, 0.18], angle: 20.0, feather: 60.0 });
    rad.adj.exposure = 0.6;
    rad.adj.clarity = 30.0;
    rad.adj.hue = 10.0;
    p.masks = vec![lin, rad];
    v.push(("curves_masks".into(), p));
    v
}

fn render_bench(raw: &Path) -> Result<()> {
    let t0 = Instant::now();
    let edge = std::env::var("TSEVA_EDGE").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    let img = tseva_develop::load(raw, edge)?;
    println!("load {}x{} in {:?}", img.width, img.height, t0.elapsed());
    for (name, p) in render_sets() {
        let (w, h) = tseva_develop::output_size(&img, &p);
        let mut out = vec![0u8; (w * h * 4) as usize];
        tseva_develop::render(&img, &p, &mut out); // warm caches
        let mut t: Vec<f64> = (0..7)
            .map(|_| {
                let s = Instant::now();
                tseva_develop::render(&img, &p, &mut out);
                s.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        t.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!("{name:>24}: {:6.1} ms", t[3]);
    }
    Ok(())
}

/// Writes every `dump_sets` render as raw RGBA8 (`name.rgba`) and float RGB (`name.f32`) so a
/// later build can be compared with `renderdiff`.
fn render_dump(raw: &Path, out_dir: &Path) -> Result<()> {
    let edge = std::env::var("TSEVA_EDGE").ok().and_then(|v| v.parse().ok()).unwrap_or(3000);
    let img = tseva_develop::load(raw, edge)?;
    std::fs::create_dir_all(out_dir)?;
    for (name, p) in dump_sets() {
        let (w, h) = tseva_develop::output_size(&img, &p);
        let mut o8 = vec![0u8; (w * h * 4) as usize];
        tseva_develop::render(&img, &p, &mut o8);
        let mut of = vec![0f32; (w * h * 3) as usize];
        tseva_develop::render_f32(&img, &p, &mut of);
        std::fs::write(out_dir.join(format!("{name}.rgba")), &o8)?;
        let bytes: Vec<u8> = of.iter().flat_map(|f| f.to_le_bytes()).collect();
        std::fs::write(out_dir.join(format!("{name}.f32")), bytes)?;
        println!("{name}: {w}x{h}");
    }
    Ok(())
}

/// Compares two `renderdump` folders: max difference in 8-bit levels, how many bytes differ.
fn render_diff(a: &Path, b: &Path) -> Result<()> {
    let mut names: Vec<String> = std::fs::read_dir(a)?.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.ends_with(".rgba")).collect();
    names.sort();
    for n in names {
        let (x, y) = (std::fs::read(a.join(&n))?, std::fs::read(b.join(&n))?);
        if x.len() != y.len() {
            println!("{n}: SIZE DIFFERS");
            continue;
        }
        let mut hist = [0usize; 4];
        let mut max = 0u8;
        for (p, q) in x.iter().zip(&y) {
            let d = p.abs_diff(*q);
            max = max.max(d);
            hist[(d as usize).min(3)] += 1;
        }
        let f = n.replace(".rgba", ".f32");
        let (fx, fy) = (std::fs::read(a.join(&f))?, std::fs::read(b.join(&f))?);
        let mut fmax = 0f32;
        for (p, q) in fx.chunks_exact(4).zip(fy.chunks_exact(4)) {
            let (p, q) = (f32::from_le_bytes(p.try_into().unwrap()), f32::from_le_bytes(q.try_into().unwrap()));
            fmax = fmax.max((p - q).abs());
        }
        let tot = x.len() as f64;
        println!(
            "{n:>26}: max {max} level(s); equal {:.4}%  off-by-1 {:.4}%  >=2 {}  | f32 max diff {:.5} ({:.2} levels)",
            hist[0] as f64 / tot * 100.0,
            hist[1] as f64 / tot * 100.0,
            hist[2] + hist[3],
            fmax,
            fmax * 255.0
        );
    }
    Ok(())
}

/// The first `n` photos of a folder.
fn some_photos(dir: &Path, n: usize) -> Result<Vec<PathBuf>> {
    let mut files = tseva_catalog::list_photo_files(dir)?;
    files.truncate(n);
    Ok(files)
}

fn faces_cmd(args: &[String]) -> Result<()> {
    let n = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(40);
    let files = some_photos(Path::new(&args[0]), n)?;
    let t = std::time::Instant::now();
    let rec = tseva_ai::FaceRecognizer::load(None)?;
    println!("models loaded in {:?}", t.elapsed());
    let mut all = Vec::new();
    let (mut t_load, mut t_find) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    for f in &files {
        let t = std::time::Instant::now();
        let img = tseva_cull::load_analysis_image(f)?.to_rgb8();
        t_load += t.elapsed();
        let t = std::time::Instant::now();
        let found = rec.find(&img)?;
        t_find += t.elapsed();
        println!("{}: {} faces", f.file_name().unwrap().to_string_lossy(), found.len());
        for x in found {
            all.push((f.file_name().unwrap().to_string_lossy().into_owned(), x));
        }
    }
    println!("{} photos: load {:?}/photo, find+describe {:?}/photo", files.len(), t_load / files.len().max(1) as u32, t_find / files.len().max(1) as u32);
    let embs: Vec<&[f32]> = all.iter().map(|(_, f)| f.embedding.as_slice()).collect();
    let t = std::time::Instant::now();
    let groups = tseva_ai::recognize::cluster(&embs, 0.45);
    println!("clustered {} faces in {:?}", embs.len(), t.elapsed());
    let k = groups.iter().max().map_or(0, |m| m + 1);
    for g in 0..k.min(15) {
        let members: Vec<String> = all.iter().zip(&groups).filter(|(_, x)| **x == g).map(|((n, f), _)| format!("{n}@{:.0},{:.0}", f.bbox.x, f.bbox.y)).collect();
        println!("group {g} ({}): {}", members.len(), members.join(" "));
    }
    Ok(())
}

fn vsearch_cmd(dir: &Path, queries: &[String]) -> Result<()> {
    let files = some_photos(dir, std::env::var("TSEVA_N").ok().and_then(|s| s.parse().ok()).unwrap_or(60))?;
    let t = std::time::Instant::now();
    let (img, txt) = (tseva_ai::ClipImage::load(None)?, tseva_ai::ClipText::load(None)?);
    println!("models loaded in {:?}", t.elapsed());
    let mut embs = Vec::new();
    let t = std::time::Instant::now();
    for f in &files {
        let thumb = tseva_preview::generate_thumbnail(f, 0)?;
        let rgb = image::DynamicImage::ImageRgba8(thumb).to_rgb8();
        embs.push(img.embed(&rgb)?);
    }
    println!("{} photos described in {:?} ({:?}/photo incl. thumbnail)", files.len(), t.elapsed(), t.elapsed() / files.len().max(1) as u32);
    for q in queries {
        let t = std::time::Instant::now();
        let e = txt.embed(q)?;
        let el = t.elapsed();
        let mut ranked: Vec<(f32, &PathBuf)> = embs.iter().zip(&files).map(|(v, f)| (tseva_ai::recognize::cosine(v, &e), f)).collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let top: Vec<String> = ranked.iter().take(6).map(|(s, f)| format!("{}={s:.3}", f.file_name().unwrap().to_string_lossy())).collect();
        println!("\"{q}\" ({el:?}): {}  … lowest {:.3}", top.join(" "), ranked.last().map_or(0.0, |r| r.0));
    }
    Ok(())
}

/// Depth, Landscape, Objects and Generative Remove models for the editing engine.
fn register_ai(dir: &Path) {
    if let Some(m) = tseva_ai::DepthModel::new(dir) {
        tseva_develop::set_depth_model(Box::new(move |rgb, w, h| m.run_rgb(rgb, w, h)));
    }
    if let Some(m) = tseva_ai::Landscape::new(dir) {
        tseva_develop::set_landscape_model(Box::new(move |rgb, w, h| m.run_rgb(rgb, w, h)));
    }
    let seg = tseva_ai::Segmenter::new(dir);
    tseva_develop::set_object_segmenter(Box::new(move |rgb, w, h, b| seg.object(rgb, w, h, b)));
    if let Some(m) = tseva_ai::Inpainter::new(dir) {
        tseva_develop::set_inpainter(Box::new(move |rgb, hole| m.run(rgb, hole)));
    }
}

/// Tries the AI editing tools on one photo and writes PNGs into `out`: the depth map, Lens
/// Blur, each Landscape mask, an Objects mask (box in the middle), a Generative Remove fill
/// (middle) and the dust spots found. `extra`: more settings (text format) for the blur.
fn ai_try(raw: &Path, out: &Path, extra: &str) -> Result<()> {
    use tseva_develop::{Mask, MaskKind, Params};
    std::fs::create_dir_all(out)?;
    let img = tseva_develop::load(raw, 1600)?;
    let save = |name: &str, p: &Params| -> Result<()> {
        let (w, h) = tseva_develop::output_size(&img, p);
        let mut px = vec![0u8; (w * h * 4) as usize];
        let t = Instant::now();
        tseva_develop::render(&img, p, &mut px);
        println!("{name}: render {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        image::save_buffer(out.join(format!("{name}.png")), &px, w, h, image::ColorType::Rgba8)?;
        Ok(())
    };
    let t = Instant::now();
    println!("depth ready: {} in {:?}", img.prepare_depth(), t.elapsed());
    println!("auto focus: {:?}", tseva_develop::auto_focus_range(&img));
    tseva_develop::set_depth_view(true);
    save("depth", &Params::default())?;
    tseva_develop::set_depth_view(false);
    let mut p = Params::from_text(extra);
    if p.look.get("lb.amount") == 0.0 {
        *p.look.get_mut("lb.amount").unwrap() = 70.0;
    }
    save("lensblur", &p)?;
    save("lensblur-again", &p)?;
    let t = Instant::now();
    for k in tseva_develop::LANDSCAPE_FIRST..tseva_develop::AI_KINDS.len() as u8 {
        img.prepare_ai_mask(k);
        let mut m = Mask::new(MaskKind::Ai { what: k, exclude: Vec::new() });
        m.adj.exposure = 0.01;
        let p = Params { masks: vec![m], ..Default::default() };
        tseva_develop::set_mask_overlay(Some((0, [1.0, 0.2, 0.2])));
        save(&format!("landscape-{}", tseva_develop::AI_KINDS[k as usize].replace(' ', "_")), &p)?;
        tseva_develop::set_mask_overlay(None);
    }
    println!("landscape total {:?}", t.elapsed());
    let t = Instant::now();
    let (a, b) = ([0.35, 0.3], [0.65, 0.85]);
    img.prepare_object(a, b);
    println!("object in {:?}", t.elapsed());
    let mut m = Mask::new(MaskKind::Object { a, b });
    m.adj.exposure = 0.01;
    tseva_develop::set_mask_overlay(Some((0, [1.0, 0.2, 0.2])));
    save("object", &Params { masks: vec![m], ..Default::default() })?;
    tseva_develop::set_mask_overlay(None);
    let fill = tseva_develop::Fill { dabs: (0..12).map(|i| tseva_develop::Dab { x: 0.45 + i as f32 * 0.01, y: 0.5, r: 0.02, flow: 1.0, density: 1.0, erase: false, auto: false }).collect() };
    let t = Instant::now();
    println!("fill made: {} in {:?}", img.prepare_fill(&fill), t.elapsed());
    save("fill-before", &Params::default())?;
    save("fill", &Params { fills: vec![fill], ..Default::default() })?;
    let t = Instant::now();
    let dust = tseva_develop::find_dust(&img);
    println!("dust: {} spots in {:?}: {:?}", dust.len(), t.elapsed(), &dust[..dust.len().min(5)]);
    for (stage, secs, calls) in tseva_ai::timing::report() {
        println!("  {stage}: {secs:.2} s over {calls} call(s)");
    }
    Ok(())
}

/// Match Look: `matchlook <reference> <settings> <photo...>` prints each photo's matched
/// Exposure / Temp / Tint and how close its look got to the reference's.
fn match_look_cmd(reference: &Path, settings: &str, photos: &[String]) -> Result<()> {
    use tseva_develop::matchlook::{look_stats, match_to};
    let edit = tseva_develop::Params::from_text(settings);
    let r = tseva_develop::load(reference, 384)?;
    let goal = look_stats(&r, &edit);
    println!("reference {}: {goal:?}", reference.display());
    for f in photos {
        let t = Instant::now();
        let img = tseva_develop::load(Path::new(f), 384)?;
        let copied = look_stats(&img, &edit);
        let exp = |p: &Path| RawFile::open(p).ok().map(|r| r.info()).map(|e| tseva_develop::matchlook::Exposure { shutter: e.shutter, aperture: e.aperture, iso: e.iso });
        let m = if std::env::var_os("TSEVA_RENDER_MATCH").is_some() { match_to(&img, edit.clone(), goal) } else { tseva_develop::matchlook::adapt(&r, &edit, &img, edit.clone(), exp(Path::new(f)).zip(exp(reference))) };
        let got = look_stats(&img, &m);
        println!(
            "{f}: exposure {:+.2} temp {:+.0} tint {:+.0} | key {:.2} -> {:.2} (goal {:.2}) | temp {:.3} -> {:.3} (goal {:.3}) | {:?}",
            m.exposure - edit.exposure, m.temp - edit.temp, m.tint - edit.tint, copied.key, got.key, goal.key, copied.temp, got.temp, goal.temp, t.elapsed()
        );
    }
    Ok(())
}

/// The operations in ONNX models, with counts: what a GPU runner would need to cover.
fn ai_ops(files: &[String]) -> Result<()> {
    use tseva_ai::tract::*;
    for f in files {
        let m = onnx().proto_model_for_path(f)?;
        let g = m.graph.as_ref().ok_or("no graph")?;
        let mut ops: std::collections::BTreeMap<&str, usize> = Default::default();
        for n in &g.node {
            *ops.entry(n.op_type.as_str()).or_default() += 1;
        }
        let list: Vec<String> = ops.iter().map(|(k, v)| format!("{k}:{v}")).collect();
        println!("{} ({} nodes): {}", Path::new(f).file_name().unwrap().to_string_lossy(), g.node.len(), list.join(" "));
    }
    Ok(())
}

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;
