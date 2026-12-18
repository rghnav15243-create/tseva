//! Sheet packing (MaxRects, fixed grid), fit counts, utilisation and validation.

use crate::*;

const EPS: f64 = 1e-3;

/// Usable area: (x, y, w, h) in mm.
pub(crate) fn usable(opts: &LayoutOptions) -> (f64, f64, f64, f64) {
    let s = opts.paper.oriented();
    let m = opts.paper.margins;
    let (w, h) = (s.w as f64, s.h as f64);
    let (t, r, b, l) = (m[0] as f64, m[1] as f64, m[2] as f64, m[3] as f64);
    (l, t, (w - l - r).max(0.0), (h - t - b).max(0.0))
}

#[derive(Clone, Copy)]
struct Entry {
    item: usize,
    copy: u32,
    /// Box (trim + bleed) size, unrotated.
    bw: f64,
    bh: f64,
}

/// Packed box relative to the usable origin.
#[derive(Clone, Copy)]
struct Pl {
    e: usize,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    rot: bool,
}

fn valid_size(s: SizeMm) -> bool {
    s.w.is_finite() && s.h.is_finite() && s.w > 0.0 && s.h > 0.0
}

fn fits_sheet(bw: f64, bh: f64, uw: f64, uh: f64, rot: bool) -> bool {
    (bw <= uw + EPS && bh <= uh + EPS) || (rot && bh <= uw + EPS && bw <= uh + EPS)
}

fn build_entries(items: &[Item], opts: &LayoutOptions) -> Vec<Entry> {
    let (_, _, uw, uh) = usable(opts);
    let b = opts.bleed.max(0.0) as f64;
    let mut order: Vec<(usize, f64, f64)> = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if it.quantity == 0 || !valid_size(it.size) {
            continue;
        }
        let bw = it.size.w as f64 + 2.0 * b;
        let bh = it.size.h as f64 + 2.0 * b;
        if !fits_sheet(bw, bh, uw, uh, opts.allow_rotate) {
            continue;
        }
        order.push((i, bw, bh));
    }
    if opts.grid.is_none() {
        // Big first (stable, so equal sizes keep their order).
        order.sort_by(|a, b| (b.1 * b.2).partial_cmp(&(a.1 * a.2)).unwrap_or(std::cmp::Ordering::Equal));
    }
    let mut v = Vec::new();
    for (i, bw, bh) in order {
        for c in 0..items[i].quantity {
            v.push(Entry { item: i, copy: c, bw, bh });
        }
    }
    v
}

#[derive(Clone, Copy)]
struct R {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

fn contains(a: &R, b: &R) -> bool {
    b.x >= a.x - 1e-9 && b.y >= a.y - 1e-9 && b.x + b.w <= a.x + a.w + 1e-9 && b.y + b.h <= a.y + a.h + 1e-9
}

struct MaxRects {
    free: Vec<R>,
    min_dim: f64,
}

impl MaxRects {
    fn new(w: f64, h: f64, min_dim: f64) -> Self {
        Self { free: vec![R { x: 0.0, y: 0.0, w, h }], min_dim }
    }

    /// Best short-side fit; ties by long side, then top-left.
    fn insert(&self, w: f64, h: f64, rot: bool) -> Option<(R, bool)> {
        let mut best: Option<((i64, i64, i64, i64), R, bool)> = None;
        let q = |v: f64| (v * 1e4).round() as i64;
        let square = (w - h).abs() < 1e-9;
        for f in &self.free {
            for &(rw, rh, rd) in &[(w, h, false), (h, w, true)] {
                if rd && (!rot || square) {
                    continue;
                }
                if rw <= f.w + EPS && rh <= f.h + EPS {
                    let a = f.w - rw;
                    let b = f.h - rh;
                    let (s, l) = if a < b { (a, b) } else { (b, a) };
                    let key = (q(s), q(l), q(f.y), q(f.x));
                    if best.as_ref().map_or(true, |b| key < b.0) {
                        best = Some((key, R { x: f.x, y: f.y, w: rw, h: rh }, rd));
                    }
                }
            }
        }
        best.map(|(_, r, rd)| (r, rd))
    }

    fn place(&mut self, p: R) {
        let mut new = Vec::new();
        let mut i = 0;
        while i < self.free.len() {
            let f = self.free[i];
            if p.x < f.x + f.w - EPS && p.x + p.w > f.x + EPS && p.y < f.y + f.h - EPS && p.y + p.h > f.y + EPS {
                if p.x > f.x + EPS {
                    new.push(R { x: f.x, y: f.y, w: p.x - f.x, h: f.h });
                }
                if p.x + p.w < f.x + f.w - EPS {
                    new.push(R { x: p.x + p.w, y: f.y, w: f.x + f.w - p.x - p.w, h: f.h });
                }
                if p.y > f.y + EPS {
                    new.push(R { x: f.x, y: f.y, w: f.w, h: p.y - f.y });
                }
                if p.y + p.h < f.y + f.h - EPS {
                    new.push(R { x: f.x, y: p.y + p.h, w: f.w, h: f.y + f.h - p.y - p.h });
                }
                self.free.swap_remove(i);
            } else {
                i += 1;
            }
        }
        let md = self.min_dim - EPS;
        self.free.extend(new.into_iter().filter(|r| r.w >= md && r.h >= md));
        // Prune rectangles contained in another.
        let mut i = 0;
        while i < self.free.len() {
            let mut j = i + 1;
            let mut remove_i = false;
            while j < self.free.len() {
                if contains(&self.free[j], &self.free[i]) {
                    remove_i = true;
                    break;
                } else if contains(&self.free[i], &self.free[j]) {
                    self.free.swap_remove(j);
                } else {
                    j += 1;
                }
            }
            if remove_i {
                self.free.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }
}

fn pack_maxrects(entries: &[Entry], uw: f64, uh: f64, s: f64, rot: bool, only_first: bool) -> Vec<Vec<Pl>> {
    let min_dim = entries.iter().map(|e| e.bw.min(e.bh)).fold(f64::MAX, f64::min) + s;
    let mut remaining: Vec<usize> = (0..entries.len()).collect();
    let mut sheets = Vec::new();
    while !remaining.is_empty() {
        let mut mr = MaxRects::new(uw + s, uh + s, min_dim);
        let mut placed = Vec::new();
        let mut next = Vec::new();
        let mut failed: Option<(f64, f64)> = None;
        for &ei in &remaining {
            let e = &entries[ei];
            if mr.free.is_empty() || failed == Some((e.bw, e.bh)) {
                next.push(ei);
                continue;
            }
            match mr.insert(e.bw + s, e.bh + s, rot) {
                Some((r, rd)) => {
                    placed.push(Pl { e: ei, x: r.x, y: r.y, w: r.w - s, h: r.h - s, rot: rd });
                    mr.place(r);
                }
                None => {
                    failed = Some((e.bw, e.bh));
                    next.push(ei);
                }
            }
        }
        if placed.is_empty() {
            break;
        }
        sheets.push(placed);
        if only_first {
            break;
        }
        remaining = next;
    }
    sheets
}

fn grid_dims(bw: f64, bh: f64, uw: f64, uh: f64, s: f64) -> (usize, usize) {
    let cols = ((uw + s + EPS) / (bw + s)).floor().max(0.0) as usize;
    let rows = ((uh + s + EPS) / (bh + s)).floor().max(0.0) as usize;
    (cols, rows)
}

/// Best plain grid for one box size: (cols, rows, rotated).
fn best_grid(bw: f64, bh: f64, uw: f64, uh: f64, s: f64, rot: bool) -> (usize, usize, bool) {
    let (c, r) = grid_dims(bw, bh, uw, uh, s);
    if rot && (bw - bh).abs() > 1e-9 {
        let (c2, r2) = grid_dims(bh, bw, uw, uh, s);
        if c2 * r2 > c * r {
            return (c2, r2, true);
        }
    }
    (c, r, false)
}

fn is_uniform(entries: &[Entry]) -> bool {
    entries.first().map_or(false, |f| entries.iter().all(|e| (e.bw - f.bw).abs() < 1e-6 && (e.bh - f.bh).abs() < 1e-6))
}

fn pack_uniform_grid(entries: &[Entry], uw: f64, uh: f64, s: f64, rot: bool) -> Vec<Vec<Pl>> {
    let (bw, bh) = (entries[0].bw, entries[0].bh);
    let (cols, rows, rd) = best_grid(bw, bh, uw, uh, s, rot);
    let per = cols * rows;
    if per == 0 {
        return Vec::new();
    }
    let (pw, ph) = if rd { (bh, bw) } else { (bw, bh) };
    let mut sheets: Vec<Vec<Pl>> = Vec::new();
    for k in 0..entries.len() {
        if k % per == 0 {
            sheets.push(Vec::with_capacity(per.min(entries.len() - k)));
        }
        let pos = k % per;
        let (r, c) = (pos / cols, pos % cols);
        sheets.last_mut().unwrap().push(Pl { e: k, x: c as f64 * (pw + s), y: r as f64 * (ph + s), w: pw, h: ph, rot: rd });
    }
    sheets
}

fn pack_fixed_grid(entries: &[Entry], uw: f64, uh: f64, s: f64, rot: bool, rows: usize, cols: usize) -> Vec<Vec<Pl>> {
    let _ = (uw, uh);
    if entries.is_empty() {
        return Vec::new();
    }
    let rows = rows.max(1);
    let cols = cols.max(1);
    // Cells are sized to the largest item; with rotation, items take the orientation of the
    // largest one so mixed portrait/landscape do not inflate the cell.
    let base = entries.iter().max_by(|a, b| (a.bw * a.bh).partial_cmp(&(b.bw * b.bh)).unwrap_or(std::cmp::Ordering::Equal)).unwrap();
    let base_wide = base.bw >= base.bh;
    let orient = |e: &Entry| -> (f64, f64, bool) {
        if rot && (e.bw >= e.bh) != base_wide {
            (e.bh, e.bw, true)
        } else {
            (e.bw, e.bh, false)
        }
    };
    let (mut cw, mut ch) = (0.0f64, 0.0f64);
    for e in entries {
        let (w, h, _) = orient(e);
        cw = cw.max(w);
        ch = ch.max(h);
    }
    let per = rows * cols;
    let mut sheets: Vec<Vec<Pl>> = Vec::new();
    for (k, e) in entries.iter().enumerate() {
        if k % per == 0 {
            sheets.push(Vec::new());
        }
        let pos = k % per;
        let (r, c) = (pos / cols, pos % cols);
        let (w, h, rd) = orient(e);
        let x = c as f64 * (cw + s) + (cw - w) / 2.0;
        let y = r as f64 * (ch + s) + (ch - h) / 2.0;
        sheets.last_mut().unwrap().push(Pl { e: k, x, y, w, h, rot: rd });
    }
    sheets
}

pub(crate) fn auto_layout(items: &[Item], opts: &LayoutOptions) -> Layout {
    let (ux, uy, uw, uh) = usable(opts);
    let s = opts.spacing.max(0.0) as f64;
    let b = opts.bleed.max(0.0) as f64;
    let entries = build_entries(items, opts);
    if entries.is_empty() {
        return Layout::default();
    }
    let packed = if let Some((r, c)) = opts.grid {
        pack_fixed_grid(&entries, uw, uh, s, opts.allow_rotate, r as usize, c as usize)
    } else {
        let general = pack_maxrects(&entries, uw, uh, s, opts.allow_rotate, false);
        if is_uniform(&entries) {
            let grid = pack_uniform_grid(&entries, uw, uh, s, opts.allow_rotate);
            if !grid.is_empty() && grid.len() <= general.len() {
                grid
            } else {
                general
            }
        } else {
            general
        }
    };
    let mut layout = Layout::default();
    for sheet in packed {
        let (mut dx, mut dy) = (0.0, 0.0);
        if opts.center && !sheet.is_empty() {
            let minx = sheet.iter().map(|p| p.x).fold(f64::MAX, f64::min);
            let miny = sheet.iter().map(|p| p.y).fold(f64::MAX, f64::min);
            let maxx = sheet.iter().map(|p| p.x + p.w).fold(f64::MIN, f64::max);
            let maxy = sheet.iter().map(|p| p.y + p.h).fold(f64::MIN, f64::max);
            dx = (uw - (maxx - minx)) / 2.0 - minx;
            dy = (uh - (maxy - miny)) / 2.0 - miny;
        }
        let placements = sheet
            .iter()
            .map(|p| {
                let e = &entries[p.e];
                Placement {
                    item: items[e.item].id,
                    copy: e.copy,
                    x: (ux + p.x + dx + b) as f32,
                    y: (uy + p.y + dy + b) as f32,
                    w: (p.w - 2.0 * b) as f32,
                    h: (p.h - 2.0 * b) as f32,
                    rotated: p.rot,
                    locked: false,
                }
            })
            .collect();
        layout.sheets.push(Sheet { placements });
    }
    layout
}

pub(crate) fn fit_count(size: SizeMm, opts: &LayoutOptions) -> (u32, bool) {
    if !valid_size(size) {
        return (0, false);
    }
    if let Some((r, c)) = opts.grid {
        return (r * c, false);
    }
    let (_, _, uw, uh) = usable(opts);
    let s = opts.spacing.max(0.0) as f64;
    let b = opts.bleed.max(0.0) as f64;
    let (bw, bh) = (size.w as f64 + 2.0 * b, size.h as f64 + 2.0 * b);
    if !fits_sheet(bw, bh, uw, uh, opts.allow_rotate) {
        return (0, false);
    }
    let (c, r, rd) = best_grid(bw, bh, uw, uh, s, opts.allow_rotate);
    let grid = (c * r) as u32;
    let n = (((uw + s) * (uh + s)) / ((bw + s) * (bh + s))).ceil().clamp(1.0, 4000.0) as usize + 1;
    let entries: Vec<Entry> = (0..n).map(|i| Entry { item: 0, copy: i as u32, bw, bh }).collect();
    let mr = pack_maxrects(&entries, uw, uh, s, opts.allow_rotate, true);
    if let Some(first) = mr.first() {
        if first.len() as u32 > grid {
            return (first.len() as u32, first.iter().all(|p| p.rot));
        }
    }
    (grid, rd)
}

pub(crate) fn utilisation(sheet: &Sheet, opts: &LayoutOptions) -> f32 {
    let (_, _, uw, uh) = usable(opts);
    if uw <= 0.0 || uh <= 0.0 {
        return 0.0;
    }
    let area: f64 = sheet.placements.iter().map(|p| p.w as f64 * p.h as f64).sum();
    (area / (uw * uh)).clamp(0.0, 1.0) as f32
}

pub(crate) fn validate(layout: &Layout, opts: &LayoutOptions) -> Vec<Issue> {
    const TOL: f64 = 0.01;
    const CLOSE_TOL: f64 = 0.05;
    let (ux, uy, uw, uh) = usable(opts);
    let s = opts.spacing.max(0.0) as f64;
    let b = opts.bleed.max(0.0) as f64;
    let mut issues = Vec::new();
    let mut too_big: Vec<u64> = Vec::new();
    for (si, sheet) in layout.sheets.iter().enumerate() {
        let boxes: Vec<(f64, f64, f64, f64)> = sheet
            .placements
            .iter()
            .map(|p| (p.x as f64 - b, p.y as f64 - b, p.x as f64 + p.w as f64 + b, p.y as f64 + p.h as f64 + b))
            .collect();
        let mut skip = vec![false; boxes.len()];
        for (i, bx) in boxes.iter().enumerate() {
            let (w, h) = (bx.2 - bx.0, bx.3 - bx.1);
            if !fits_sheet(w, h, uw, uh, true) {
                let id = sheet.placements[i].item;
                if !too_big.contains(&id) {
                    too_big.push(id);
                    issues.push(Issue::TooBig { item: id });
                }
                skip[i] = true;
                continue;
            }
            if bx.0 < ux - TOL || bx.1 < uy - TOL || bx.2 > ux + uw + TOL || bx.3 > uy + uh + TOL {
                issues.push(Issue::OutsidePrintable { sheet: si, index: i });
            }
        }
        for i in 0..boxes.len() {
            if skip[i] {
                continue;
            }
            for j in i + 1..boxes.len() {
                if skip[j] {
                    continue;
                }
                let (a, c) = (&boxes[i], &boxes[j]);
                let dx = (a.0 - c.2).max(c.0 - a.2);
                let dy = (a.1 - c.3).max(c.1 - a.3);
                if dx < -TOL && dy < -TOL {
                    issues.push(Issue::Overlap { sheet: si, a: i, b: j });
                } else if dx.max(dy) < s - CLOSE_TOL {
                    issues.push(Issue::TooClose { sheet: si, a: i, b: j });
                }
            }
        }
    }
    issues
}

/// Items that cannot fit on the paper at all, even turned (these are skipped by `auto_layout`).
pub fn too_big_items(items: &[Item], opts: &LayoutOptions) -> Vec<u64> {
    let (_, _, uw, uh) = usable(opts);
    let b = opts.bleed.max(0.0) as f64;
    items
        .iter()
        .filter(|it| it.quantity > 0 && valid_size(it.size))
        .filter(|it| !fits_sheet(it.size.w as f64 + 2.0 * b, it.size.h as f64 + 2.0 * b, uw, uh, opts.allow_rotate))
        .map(|it| it.id)
        .collect()
}
