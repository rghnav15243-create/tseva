use super::*;

struct Flat;
impl ArtSource for Flat {
    fn art(&self, item: u64, w: u32, h: u32) -> Option<image::RgbImage> {
        let c = (item as u8).wrapping_mul(40).wrapping_add(30);
        Some(image::RgbImage::from_pixel(w, h, image::Rgb([c, 90, 160])))
    }
}

fn a4() -> Paper {
    Paper::presets().into_iter().find(|p| p.name == "A4").unwrap()
}

fn opts() -> LayoutOptions {
    LayoutOptions { paper: a4(), spacing: 0.0, bleed: 0.0, allow_rotate: true, grid: None, center: false, crop_marks: false, cut_lines: false, numbering: false, shape: Shape::Rect, reg_ticks: false }
}

fn item(id: u64, w: f32, h: f32, q: u32) -> Item {
    Item { id, size: SizeMm { w, h }, quantity: q }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
}

#[test]
fn presets_and_orientation() {
    let p = Paper::presets();
    assert_eq!(p.len(), 9);
    assert!(p.iter().all(|p| p.margins == [5.0; 4]));
    let mut a = a4();
    assert_eq!(a.oriented(), SizeMm { w: 210.0, h: 297.0 });
    a.landscape = true;
    assert_eq!(a.oriented(), SizeMm { w: 297.0, h: 210.0 });
}

#[test]
fn packing_count_grid_like() {
    let o = opts();
    let l = auto_layout(&[item(1, 50.0, 50.0, 25)], &o);
    assert_eq!(l.sheets.len(), 2);
    assert_eq!(l.sheets[0].placements.len(), 20);
    assert_eq!(l.sheets[1].placements.len(), 5);
    assert!(validate(&l, &o).is_empty());
    assert_eq!(fit_count(SizeMm { w: 50.0, h: 50.0 }, &o).0, 20);
    assert!(utilisation(&l.sheets[0], &o) > 0.8);
}

#[test]
fn rotation_gains() {
    let mut o = opts();
    o.allow_rotate = false;
    let s = SizeMm { w: 95.0, h: 40.0 };
    let (a, _) = fit_count(s, &o);
    o.allow_rotate = true;
    let (b, _) = fit_count(s, &o);
    assert!(b >= a);
    // A 100 x 280 strip only fits the usable area when turned on landscape paper.
    let mut o2 = opts();
    o2.paper.landscape = true;
    o2.allow_rotate = false;
    assert_eq!(fit_count(SizeMm { w: 100.0, h: 280.0 }, &o2).0, 0);
    o2.allow_rotate = true;
    let (n, r) = fit_count(SizeMm { w: 100.0, h: 190.0 }, &o2);
    assert!(n >= 1);
    let _ = r;
    let l = auto_layout(&[item(1, 40.0, 190.0, 4)], &o2);
    assert!(validate(&l, &o2).is_empty());
    // 190 x 40 on portrait A4: only fits turned.
    let mut o3 = opts();
    o3.allow_rotate = false;
    assert_eq!(fit_count(SizeMm { w: 40.0, h: 280.0 }, &o3).0, 5);
    let items = [item(1, 290.0, 40.0, 3)];
    o3.allow_rotate = false;
    assert!(auto_layout(&items, &o3).sheets.is_empty());
    assert_eq!(too_big_items(&items, &o3), vec![1]);
    o3.allow_rotate = true;
    assert!(auto_layout(&items, &o3).sheets.is_empty());
    let items = [item(1, 250.0, 40.0, 3)];
    let l = auto_layout(&items, &o3);
    assert_eq!(l.sheets.iter().map(|s| s.placements.len()).sum::<usize>(), 3);
    assert!(l.sheets[0].placements[0].rotated);
    assert!(validate(&l, &o3).is_empty());
}

#[test]
fn random_mixed_sizes_valid() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for case in 0..300 {
        let mut o = opts();
        o.spacing = (rng.next() * 4.0 * (case % 2) as f32).round();
        o.bleed = if case % 3 == 0 { 3.0 } else { 0.0 };
        o.allow_rotate = case % 5 != 0;
        o.center = case % 4 == 0;
        if case % 7 == 0 {
            o.paper.landscape = true;
        }
        let n = 1 + (rng.next() * 6.0) as usize;
        let items: Vec<Item> = (0..n).map(|i| item(i as u64 + 1, 15.0 + rng.next() * 100.0, 15.0 + rng.next() * 100.0, 1 + (rng.next() * 8.0) as u32)).collect();
        let l = auto_layout(&items, &o);
        let total: usize = l.sheets.iter().map(|s| s.placements.len()).sum();
        let want: u32 = items.iter().map(|i| i.quantity).sum();
        assert_eq!(total as u32, want, "case {case}");
        let issues = validate(&l, &o);
        assert!(issues.is_empty(), "case {case}: {issues:?}");
    }
}

#[test]
fn thousand_magnets_fast() {
    let o = opts();
    let items = [item(1, 30.0, 30.0, 500), item(2, 25.0, 40.0, 300), item(3, 20.0, 20.0, 200)];
    let t = std::time::Instant::now();
    let l = auto_layout(&items, &o);
    let el = t.elapsed();
    assert_eq!(l.sheets.iter().map(|s| s.placements.len()).sum::<usize>(), 1000);
    assert!(validate(&l, &o).is_empty());
    eprintln!("1000 magnets packed in {el:?} on {} sheets", l.sheets.len());
    assert!(el.as_millis() < 500);
}

#[test]
fn fixed_grid() {
    let mut o = opts();
    o.grid = Some((3, 2));
    o.spacing = 2.0;
    o.center = true;
    let l = auto_layout(&[item(1, 50.0, 60.0, 7)], &o);
    assert_eq!(l.sheets.len(), 2);
    assert_eq!(l.sheets[0].placements.len(), 6);
    assert_eq!(l.sheets[1].placements.len(), 1);
    assert!(validate(&l, &o).is_empty());
    let p = &l.sheets[0].placements;
    assert_eq!(p[0].y, p[1].y);
    assert!(p[2].y > p[0].y);
    assert_eq!(p[0].copy, 0);
    assert_eq!(p[5].copy, 5);
}

#[test]
fn validate_detects_problems() {
    let o = opts();
    let pl = |x: f32, y: f32| Placement { item: 1, copy: 0, x, y, w: 50.0, h: 50.0, rotated: false, locked: false };
    let l = Layout { sheets: vec![Sheet { placements: vec![pl(5.0, 5.0), pl(40.0, 5.0), pl(0.0, 100.0), pl(60.0, 5.0)] }] };
    let v = validate(&l, &o);
    assert!(v.contains(&Issue::Overlap { sheet: 0, a: 0, b: 1 }));
    assert!(v.contains(&Issue::OutsidePrintable { sheet: 0, index: 2 }));
    let mut o2 = o.clone();
    o2.spacing = 3.0;
    let l2 = Layout { sheets: vec![Sheet { placements: vec![pl(5.0, 5.0), pl(56.0, 5.0)] }] };
    assert_eq!(validate(&l2, &o2), vec![Issue::TooClose { sheet: 0, a: 0, b: 1 }]);
    let big = Layout { sheets: vec![Sheet { placements: vec![Placement { w: 400.0, h: 400.0, ..pl(5.0, 5.0) }] }] };
    assert_eq!(validate(&big, &o), vec![Issue::TooBig { item: 1 }]);
}

#[test]
fn render_size_and_marks() {
    let mut o = opts();
    o.bleed = 2.0;
    o.spacing = 6.0;
    o.crop_marks = true;
    o.cut_lines = true;
    o.numbering = true;
    let l = auto_layout(&[item(1, 50.0, 50.0, 4)], &o);
    let img = render_sheet(&l, 0, &o, 300.0, &Flat);
    assert_eq!((img.width(), img.height()), (2480, 3508));
    // The art sits where it should: centre of the first magnet.
    let p = &l.sheets[0].placements[0];
    let cx = ((p.x + 25.0) / 25.4 * 300.0) as u32;
    let cy = ((p.y + 25.0) / 25.4 * 300.0) as u32;
    assert_eq!(img.get_pixel(cx, cy).0[1], 90);
    o.paper.landscape = true;
    let img = render_sheet(&l, 0, &o, 150.0, &Flat);
    assert_eq!((img.width(), img.height()), (1754, 1240));
    let t = test_sheet(&a4(), 300.0);
    assert_eq!((t.width(), t.height()), (2480, 3508));
}

#[test]
fn rotated_art_is_turned() {
    struct Tall;
    impl ArtSource for Tall {
        fn art(&self, _: u64, w: u32, h: u32) -> Option<image::RgbImage> {
            assert!(h > w);
            Some(image::RgbImage::from_pixel(w, h, image::Rgb([0, 200, 0])))
        }
    }
    let o = opts();
    let l = Layout { sheets: vec![Sheet { placements: vec![Placement { item: 1, copy: 0, x: 10.0, y: 10.0, w: 100.0, h: 40.0, rotated: true, locked: false }] }] };
    let img = render_sheet(&l, 0, &o, 100.0, &Tall);
    assert_eq!(img.get_pixel(60, 60).0, [0, 200, 0]);
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tseva-print-test-{}-{}", std::process::id(), name));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn pdf_structure() {
    let o = opts();
    let l = auto_layout(&[item(1, 50.0, 50.0, 45)], &o);
    assert_eq!(l.sheets.len(), 3);
    let dir = tmp("pdf");
    let path = dir.join("m.pdf");
    let count = std::sync::atomic::AtomicUsize::new(0);
    export_pdf(&l, &o, 72.0, &Flat, &path, &|_, _| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    })
    .unwrap();
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 3);
    let b = std::fs::read(&path).unwrap();
    assert!(b.starts_with(b"%PDF-1.4"));
    let s = String::from_utf8_lossy(&b).to_string();
    assert!(s.contains("/Count 3"));
    assert_eq!(s.matches("/Type /Page ").count(), 3);
    assert!(s.contains("/MediaBox [0 0 595.276 841.890]"));
    assert!(s.trim_end().ends_with("%%EOF"));
    // xref offsets point at the objects.
    let xr = b.windows(10).rposition(|w| w == b"startxref\n").unwrap();
    let tail = String::from_utf8_lossy(&b[xr + 10..]).to_string();
    let start: usize = tail.lines().next().unwrap().parse().unwrap();
    assert!(b[start..].starts_with(b"xref\n"));
    let table = String::from_utf8_lossy(&b[start..]).to_string();
    for (i, line) in table.lines().skip(2).take(11).enumerate().skip(1) {
        let off: usize = line[..10].parse().unwrap();
        assert!(b[off..].starts_with(format!("{} 0 obj", i).as_bytes()), "object {i}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn image_exports_carry_dpi() {
    let o = opts();
    let l = auto_layout(&[item(1, 50.0, 50.0, 2)], &o);
    let dir = tmp("img");
    for (f, ext) in [(SheetFormat::Jpeg, "jpg"), (SheetFormat::Png, "png"), (SheetFormat::Tiff, "tif")] {
        let paths = export_sheets(&l, &o, 100.0, &Flat, &dir, "magnets", f, &|_, _| {}).unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].file_name().unwrap().to_str().unwrap(), format!("magnets sheet 01.{ext}"));
        let img = image::open(&paths[0]).unwrap();
        assert_eq!((img.width(), img.height()), (827, 1169));
        let b = std::fs::read(&paths[0]).unwrap();
        match f {
            SheetFormat::Jpeg => assert!(b.windows(5).any(|w| w == b"JFIF\0") && b[13] == 1 && u16::from_be_bytes([b[14], b[15]]) == 100),
            SheetFormat::Png => assert!(b.windows(4).any(|w| w == b"pHYs")),
            SheetFormat::Tiff => assert!(b.starts_with(b"II*\0")),
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn enumerating_printers_does_not_crash() {
    let p = printers();
    assert!(p.iter().filter(|p| p.is_default).count() <= 1);
}

#[test]
fn printable_area_does_not_crash() {
    for p in printers().iter().take(4) {
        let m = printable_area(&p.name, &a4());
        if let Some(m) = m {
            assert!(m.iter().all(|v| v.is_finite() && *v >= 0.0 && *v < 100.0), "{m:?}");
        }
    }
    assert!(printable_area("", &a4()).is_none());
}

#[test]
fn shapes_and_rotation() {
    assert!(Shape::Ellipse.inside(50.0, 50.0, 100.0, 100.0) && !Shape::Ellipse.inside(2.0, 2.0, 100.0, 100.0));
    assert!(!Shape::Rounded(10.0).inside(0.5, 0.5, 100.0, 100.0) && Shape::Rounded(10.0).inside(50.0, 0.5, 100.0, 100.0));
    let mut o = opts();
    o.shape = Shape::Ellipse;
    o.cut_lines = true;
    let items = [Item { id: 1, size: SizeMm { w: 60.0, h: 60.0 }, quantity: 1 }];
    let l = auto_layout(&items, &o);
    struct White;
    impl ArtSource for White {
        fn art(&self, _: u64, w: u32, h: u32) -> Option<image::RgbImage> {
            Some(image::RgbImage::from_pixel(w, h, image::Rgb([0, 0, 0])))
        }
    }
    let img = render_sheet(&l, 0, &o, 100.0, &White);
    let p = &l.sheets[0].placements[0];
    let px = |x: f32, y: f32| img.get_pixel((x / 25.4 * 100.0) as u32, (y / 25.4 * 100.0) as u32)[0];
    assert_eq!(px(p.x + p.w / 2.0, p.y + p.h / 2.0), 0);
    assert_eq!(px(p.x + 1.0, p.y + 1.0), 255);
    let r = render::rotate_small(&img, 1.0);
    assert_eq!(r.dimensions(), img.dimensions());
    let m = mirror_layout(&l, &o);
    assert!((m.sheets[0].placements[0].x - (210.0 - p.x - p.w)).abs() < 1e-3);
    assert!(Paper::presets().iter().any(|p| p.name == "Legal") && Paper::presets()[1].name == "A4");
}
