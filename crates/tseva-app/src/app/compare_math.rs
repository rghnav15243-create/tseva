//! Pure geometry and bookkeeping for the Compare and Survey views: tiling, zoom that
//! several photos share, the sharpness bars, and stepping through photos. No drawing here,
//! so it is all unit-tested.

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};

/// Zooming beyond this (800%) is pointless.
pub const MAX_ZOOM: f32 = 8.0;

/// How a photo is zoomed: `scale` is physical screen pixels per image pixel of the photo's
/// full size (1.0 = 100%), `cx`/`cy` the point of the photo (0..1) at the middle of its tile.
/// A photo that isn't zoomed is `None` where an `Option<XForm>` is used: fitted to its tile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct XForm {
    pub scale: f32,
    pub cx: f32,
    pub cy: f32,
}

/// The scale at which `native` fits in `avail` (points), in physical pixels per image pixel.
pub fn fit_scale(native: Vec2, avail: Vec2, ppp: f32) -> f32 {
    if native.x <= 0.0 || native.y <= 0.0 {
        return 1.0;
    }
    (avail.x / native.x).min(avail.y / native.y) * ppp
}

/// Where the photo is drawn inside `area`. Fitted when `xf` is None; zoomed photos always
/// cover the area (or sit centred on an axis where they are smaller than it).
pub fn image_rect(xf: Option<XForm>, native: Vec2, area: Rect, ppp: f32) -> Rect {
    let Some(xf) = xf else {
        let s = fit_scale(native, area.size(), ppp) / ppp;
        return Rect::from_center_size(area.center(), native * s);
    };
    let size = native * xf.scale / ppp;
    let axis = |len: f32, view_min: f32, view_len: f32, c: f32| {
        if len <= view_len {
            view_min + (view_len - len) / 2.0
        } else {
            (view_min + view_len / 2.0 - c * len).clamp(view_min + view_len - len, view_min)
        }
    };
    let x = axis(size.x, area.min.x, area.width(), xf.cx);
    let y = axis(size.y, area.min.y, area.height(), xf.cy);
    Rect::from_min_size(pos2(x, y), size)
}

/// The transform that shows the photo at `rect` inside `area` (centre taken from where
/// `rect` really is, so a clamped pan is remembered as clamped).
fn from_rect(scale: f32, rect: Rect, area: Rect) -> XForm {
    let c = |view_c: f32, min: f32, len: f32| if len <= 0.0 { 0.5 } else { (view_c - min) / len };
    XForm { scale, cx: c(area.center().x, rect.min.x, rect.width()), cy: c(area.center().y, rect.min.y, rect.height()) }
}

/// Zooms to `target` (scale) keeping the point of the photo under `anchor` (screen) where it
/// is. Returns None (fitted) when the target is no bigger than the fitted size.
pub fn zoom_at(cur: Option<XForm>, target: f32, anchor: Pos2, native: Vec2, area: Rect, ppp: f32) -> Option<XForm> {
    let target = target.min(MAX_ZOOM);
    if target <= fit_scale(native, area.size(), ppp) * 1.01 {
        return None;
    }
    let old = image_rect(cur, native, area, ppp);
    let f = vec2(
        ((anchor.x - old.min.x) / old.width().max(1e-3)).clamp(0.0, 1.0),
        ((anchor.y - old.min.y) / old.height().max(1e-3)).clamp(0.0, 1.0),
    );
    let size = native * target / ppp;
    let left_top = anchor - vec2(f.x * size.x, f.y * size.y);
    let rect = image_rect(Some(from_rect(target, Rect::from_min_size(left_top, size), area)), native, area, ppp);
    Some(from_rect(target, rect, area))
}

/// Drags a zoomed photo by `delta` points.
pub fn pan_by(xf: XForm, delta: Vec2, native: Vec2, area: Rect, ppp: f32) -> XForm {
    let r = image_rect(Some(xf), native, area, ppp);
    let moved = image_rect(Some(from_rect(xf.scale, r.translate(delta), area)), native, area, ppp);
    from_rect(xf.scale, moved, area)
}

/// How many columns and rows tile `n` photos of the given aspect (width / height) best in
/// a `w` x `h` area: the grid where the photos come out biggest. `caption` is the height each
/// tile needs besides its photo.
pub fn best_grid(n: usize, w: f32, h: f32, gap: f32, aspect: f32, caption: f32) -> (usize, usize) {
    let n = n.max(1);
    let mut best = (1, n, -1.0f32, usize::MAX);
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let cw = (w - gap * (cols - 1) as f32) / cols as f32;
        let ch = (h - gap * (rows - 1) as f32) / rows as f32 - caption;
        if cw <= 0.0 || ch <= 0.0 {
            continue;
        }
        let fw = cw.min(ch * aspect);
        let area = fw * fw / aspect;
        let empty = cols * rows - n;
        // Bigger photos win; with equal size, fewer empty cells.
        if area > best.2 * 1.001 || (area >= best.2 * 0.999 && empty < best.3) {
            best = (cols, rows, area, empty);
        }
    }
    (best.0, best.1)
}

/// The tile cells (photo plus caption) for `n` photos in `area`, row by row; a short last
/// row is centred. Returns the cells and the number of columns.
pub fn tile_layout(n: usize, area: Rect, gap: f32, aspect: f32, caption: f32) -> (Vec<Rect>, usize) {
    if n == 0 {
        return (Vec::new(), 1);
    }
    let (cols, rows) = best_grid(n, area.width(), area.height(), gap, aspect, caption);
    let cw = (area.width() - gap * (cols - 1) as f32) / cols as f32;
    let ch = (area.height() - gap * (rows - 1) as f32) / rows as f32;
    let cells = (0..n)
        .map(|i| {
            let (r, c) = (i / cols, i % cols);
            let in_row = if r == rows - 1 { n - r * cols } else { cols };
            let shift = (cols - in_row) as f32 * (cw + gap) / 2.0;
            Rect::from_min_size(area.min + vec2(shift + c as f32 * (cw + gap), r as f32 * (ch + gap)), vec2(cw, ch))
        })
        .collect();
    (cells, cols)
}

/// What the sharpness bars need from a photo's analysis.
#[derive(Clone, Copy, Debug)]
pub struct SharpIn {
    pub detail: f32,
    pub subject: f32,
    pub ai: bool,
}

/// Sharpness of each photo relative to the sharpest shown (0..1), measured the way culling
/// ranks a burst: on the subject when every photo has one, else on the most detailed part.
/// None for photos that haven't been analysed.
pub fn sharp_scores(items: &[Option<SharpIn>]) -> Vec<Option<f32>> {
    let on_subject = items.iter().flatten().all(|a| a.ai && a.subject >= 0.0);
    let value = |a: &SharpIn| if on_subject { a.subject } else { a.detail };
    let max = items.iter().flatten().map(value).fold(0.0f32, f32::max);
    items.iter().map(|a| a.as_ref().map(|a| if max > 1e-6 { (value(a) / max).clamp(0.0, 1.0) } else { 0.0 })).collect()
}

/// The sharpest photo, if one clearly is (at least two scored, the runner-up under 99%).
pub fn sharpest(scores: &[Option<f32>]) -> Option<usize> {
    let mut v: Vec<(usize, f32)> = scores.iter().enumerate().filter_map(|(i, s)| s.map(|s| (i, s))).collect();
    if v.len() < 2 {
        return None;
    }
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    (v[1].1 < 0.99).then_some(v[0].0)
}

/// The candidate after stepping `delta` places through `pool`, skipping the select photo;
/// stops at the ends. None if there's nowhere to go.
pub fn step_candidate(pool: &[i64], current: Option<i64>, select: i64, delta: isize) -> Option<i64> {
    let list: Vec<i64> = pool.iter().copied().filter(|id| *id != select).collect();
    if list.is_empty() {
        return None;
    }
    let at = current.and_then(|c| list.iter().position(|id| *id == c));
    let next = match at {
        Some(i) => (i as isize + delta).clamp(0, list.len() as isize - 1) as usize,
        None => 0,
    };
    Some(list[next])
}

/// Index after moving `dx` columns and `dy` rows in a grid of `cols` columns holding `n`
/// photos; stays put where there's nothing to move to.
pub fn grid_step(i: usize, dx: isize, dy: isize, cols: usize, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let cols = cols.max(1) as isize;
    let mut j = i as isize;
    if dx != 0 {
        j = (j + dx).clamp(0, n as isize - 1);
    }
    if dy != 0 {
        let k = j + dy * cols;
        if (0..n as isize).contains(&k) {
            j = k;
        }
    }
    j as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { min: Pos2 { x: 0.0, y: 0.0 }, max: Pos2 { x: 800.0, y: 600.0 } };
    const NATIVE: Vec2 = Vec2 { x: 6000.0, y: 4000.0 };

    #[test]
    fn fitted_photo_is_centred_and_keeps_aspect() {
        let r = image_rect(None, NATIVE, AREA, 1.0);
        assert!((r.width() - 800.0).abs() < 0.01 && (r.height() - 533.33).abs() < 0.01);
        assert!((r.center().y - 300.0).abs() < 0.01);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_cursor() {
        let anchor = pos2(600.0, 200.0);
        let fitted = image_rect(None, NATIVE, AREA, 1.0);
        let before = (anchor - fitted.min) / fitted.size();
        let xf = zoom_at(None, 1.0, anchor, NATIVE, AREA, 1.0).unwrap();
        let r = image_rect(Some(xf), NATIVE, AREA, 1.0);
        let after = (anchor - r.min) / r.size();
        assert!((before.x - after.x).abs() < 1e-3 && (before.y - after.y).abs() < 1e-3);
        assert!((r.width() - 6000.0).abs() < 0.1);
    }

    #[test]
    fn zoom_out_to_fit_clears_the_transform() {
        assert!(zoom_at(None, 0.1, AREA.center(), NATIVE, AREA, 1.0).is_none());
        let xf = zoom_at(None, 2.0, AREA.center(), NATIVE, AREA, 1.0);
        assert!(zoom_at(xf, 0.13, AREA.center(), NATIVE, AREA, 1.0).is_none());
    }

    #[test]
    fn zoomed_photo_always_covers_the_tile() {
        let xf = XForm { scale: 1.0, cx: 0.0, cy: 1.0 };
        let r = image_rect(Some(xf), NATIVE, AREA, 1.0);
        assert!(r.min.x <= AREA.min.x && r.max.x >= AREA.max.x && r.min.y <= AREA.min.y && r.max.y >= AREA.max.y);
        // Dragging far past the edge stops at the edge, and the stored centre says so.
        let p = pan_by(xf, vec2(5000.0, 5000.0), NATIVE, AREA, 1.0);
        let r = image_rect(Some(p), NATIVE, AREA, 1.0);
        assert!((r.min.x - 0.0).abs() < 0.01 && (r.min.y - 0.0).abs() < 0.01);
        let back = pan_by(p, vec2(-10.0, -10.0), NATIVE, AREA, 1.0);
        let r2 = image_rect(Some(back), NATIVE, AREA, 1.0);
        assert!((r2.min.x + 10.0).abs() < 0.01, "pan must not be stuck behind the edge");
    }

    #[test]
    fn synced_zoom_shows_the_same_part_of_each_photo() {
        // Two tiles of different sizes share one transform: both show the point (cx, cy) in the middle.
        let small = Rect::from_min_size(pos2(10.0, 10.0), vec2(400.0, 300.0));
        let xf = zoom_at(None, 1.0, AREA.center(), NATIVE, AREA, 1.0).unwrap();
        for area in [AREA, small] {
            let r = image_rect(Some(xf), NATIVE, area, 1.0);
            let mid = (area.center() - r.min) / r.size();
            assert!((mid.x - xf.cx).abs() < 0.01 && (mid.y - xf.cy).abs() < 0.01);
            assert!((r.width() - 6000.0).abs() < 0.1, "same scale: 100% in both");
        }
    }

    #[test]
    fn high_dpi_screens_scale_points() {
        // At 2 pixels per point, 100% is half as many points.
        let xf = zoom_at(None, 1.0, AREA.center(), NATIVE, AREA, 2.0).unwrap();
        let r = image_rect(Some(xf), NATIVE, AREA, 2.0);
        assert!((r.width() - 3000.0).abs() < 0.1);
    }

    #[test]
    fn grids_for_two_to_twelve_photos() {
        let wide = (1400.0, 900.0);
        let g = |n| best_grid(n, wide.0, wide.1, 8.0, 1.5, 24.0);
        assert_eq!(g(1), (1, 1));
        assert_eq!(g(2), (2, 1));
        assert_eq!(g(4), (2, 2));
        assert_eq!(g(6), (3, 2));
        assert_eq!(g(9), (3, 3));
        assert_eq!(g(12), (4, 3));
        // A tall window stacks two photos.
        assert_eq!(best_grid(2, 600.0, 1400.0, 8.0, 1.5, 24.0), (1, 2));
        // Three wide photos in a wide window go side by side or 2 + 1, never a column.
        assert_ne!(g(3).0, 1);
    }

    #[test]
    fn tiles_fill_the_area_without_overlap_and_centre_the_last_row() {
        for n in 1..=16 {
            let (cells, cols) = tile_layout(n, AREA, 8.0, 1.5, 24.0);
            assert_eq!(cells.len(), n);
            for (i, a) in cells.iter().enumerate() {
                assert!(AREA.expand(0.01).contains_rect(*a), "n={n} cell {i} outside");
                for b in &cells[i + 1..] {
                    assert!(!a.shrink(0.5).intersects(*b.shrink(0.5)), "n={n} overlap");
                }
            }
            assert!(cols >= 1);
        }
        // 5 photos in 3 columns: the two on the last row sit in the middle.
        let (cells, cols) = tile_layout(5, Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 600.0)), 0.0, 1.5, 0.0);
        if cols == 3 {
            assert!((cells[3].min.x - 150.0).abs() < 0.01);
        }
    }

    #[test]
    fn sharpness_is_relative_to_the_sharpest() {
        let a = |detail, subject, ai| Some(SharpIn { detail, subject, ai });
        // All have a subject: judged on it.
        let s = sharp_scores(&[a(10.0, 50.0, true), a(99.0, 100.0, true)]);
        assert_eq!(s, vec![Some(0.5), Some(1.0)]);
        // One has none: everybody is judged on detail.
        let s = sharp_scores(&[a(10.0, -1.0, true), a(40.0, 100.0, true)]);
        assert_eq!(s, vec![Some(0.25), Some(1.0)]);
        // Not analysed stays unknown.
        let s = sharp_scores(&[None, a(40.0, 100.0, true)]);
        assert_eq!(s[0], None);
        assert_eq!(sharpest(&[Some(0.5), Some(1.0), None]), Some(1));
        assert_eq!(sharpest(&[Some(1.0), Some(1.0)]), None, "a tie has no sharpest");
        assert_eq!(sharpest(&[None, Some(1.0)]), None);
    }

    #[test]
    fn candidate_steps_through_the_pool_skipping_the_select() {
        let pool = [1, 2, 3, 4, 5];
        assert_eq!(step_candidate(&pool, Some(2), 3, 1), Some(4));
        assert_eq!(step_candidate(&pool, Some(4), 3, -1), Some(2));
        assert_eq!(step_candidate(&pool, Some(5), 3, 1), Some(5), "stops at the end");
        assert_eq!(step_candidate(&pool, Some(1), 3, -1), Some(1), "stops at the start");
        assert_eq!(step_candidate(&pool, None, 1, 1), Some(2));
        assert_eq!(step_candidate(&[7], Some(7), 7, 1), None);
        // The candidate was the select (after a swap): start from the first other photo.
        assert_eq!(step_candidate(&pool, Some(3), 3, 1), Some(1));
    }

    #[test]
    fn focus_moves_across_a_grid() {
        // 3 columns, 7 photos: rows of 3, 3, 1.
        assert_eq!(grid_step(0, 1, 0, 3, 7), 1);
        assert_eq!(grid_step(2, 1, 0, 3, 7), 3);
        assert_eq!(grid_step(0, -1, 0, 3, 7), 0);
        assert_eq!(grid_step(1, 0, 1, 3, 7), 4);
        assert_eq!(grid_step(4, 0, 1, 3, 7), 4, "nothing below the short last row");
        assert_eq!(grid_step(6, 0, -1, 3, 7), 3);
        assert_eq!(grid_step(6, 1, 0, 3, 7), 6);
    }
}
