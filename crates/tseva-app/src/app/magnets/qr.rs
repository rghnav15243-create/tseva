//! QR codes: for the guest upload page and for the QR card that fills empty sheet slots.

use eframe::egui::{self, Color32, Rect};
use image::RgbImage;

/// The code for `text` as rows of dark modules, or `None` if the text is too long.
pub fn modules(text: &str) -> Option<Vec<Vec<bool>>> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let n = qr.size();
    Some((0..n).map(|y| (0..n).map(|x| qr.get_module(x, y)).collect()).collect())
}

/// A picture of the code at about `px` pixels, with the quiet border.
pub fn image(text: &str, px: u32) -> Option<RgbImage> {
    let m = modules(text)?;
    let n = m.len() as u32 + 8;
    let k = (px / n).max(1);
    let mut img = RgbImage::from_pixel(n * k, n * k, image::Rgb([255, 255, 255]));
    for (y, row) in m.iter().enumerate() {
        for (x, dark) in row.iter().enumerate() {
            if *dark {
                for dy in 0..k {
                    for dx in 0..k {
                        img.put_pixel((x as u32 + 4) * k + dx, (y as u32 + 4) * k + dy, image::Rgb([0, 0, 0]));
                    }
                }
            }
        }
    }
    Some(img)
}

/// Paints the code in `rect` (white square with a border).
pub fn paint(p: &egui::Painter, rect: Rect, m: &[Vec<bool>]) {
    p.rect_filled(rect, 6.0, Color32::WHITE);
    let n = m.len() as f32 + 4.0;
    let k = rect.width().min(rect.height()) / n;
    let o = rect.min + egui::vec2(2.0 * k, 2.0 * k);
    for (y, row) in m.iter().enumerate() {
        for (x, dark) in row.iter().enumerate() {
            if *dark {
                p.rect_filled(Rect::from_min_size(o + egui::vec2(x as f32 * k, y as f32 * k), egui::vec2(k + 0.5, k + 0.5)), 0.0, Color32::BLACK);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_url_makes_a_square_code() {
        let m = super::modules("http://192.168.1.20:8080/abc123/").unwrap();
        assert!(m.len() >= 21 && m.iter().all(|r| r.len() == m.len()));
        // The finder pattern: a dark corner module.
        assert!(m[0][0] && m[0][6] && m[6][0]);
        let img = super::image("hello", 200).unwrap();
        assert!(img.width() >= 100);
    }
}
