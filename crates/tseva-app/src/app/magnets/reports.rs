//! The numbers after (and during) an event: costs and profit, the CSV with one row per
//! magnet, a one-page PDF summary and the watermark on gallery pictures.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use image::RgbImage;

use super::project::{self, Magnet, Project};

/// Spoilage reasons for a printed magnet or sheet.
pub const SPOIL_REASONS: [&str; 4] = ["Misprint", "Cut error", "Guest rejected", "Test"];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Costs {
    pub sheets: u32,
    /// Magnets that came out of the printer (reprints and spares included).
    pub slots: u32,
    pub waste: u32,
    pub waste_pct: f32,
    pub cogs: f32,
    pub revenue: f32,
    pub profit: f32,
    /// Copies the guests have, for the revenue.
    pub sold: u32,
}

pub fn costs(p: &Project) -> Costs {
    let e = &p.ev;
    let sheets: u32 = e.log.iter().map(|l| l.sheets).sum();
    let slots: u32 = e.log.iter().map(|l| if l.slots > 0 { l.slots } else { l.magnets }).sum();
    let waste: u32 = p.magnets.iter().map(|m| m.spoiled).sum();
    let sold: u32 = p.magnets.iter().filter(|m| m.printed_n > 0).map(|m| m.qty).sum();
    let cogs = sheets as f32 * (e.cost_paper + e.cost_ink) + slots as f32 * e.cost_blank;
    let revenue = e.price * sold as f32;
    Costs { sheets, slots, waste, waste_pct: if slots > 0 { waste as f32 * 100.0 / slots as f32 } else { 0.0 }, cogs, revenue, profit: revenue - cogs, sold }
}

/// One CSV field: quoted when it needs to be, and a leading = + @ is defused so a
/// spreadsheet does not run it as a formula.
pub fn csv_escape(s: &str) -> String {
    let mut t = s.to_string();
    if t.starts_with(['=', '+', '@', '\t', '\r']) || (t.starts_with('-') && !t[1..].starts_with(|c: char| c.is_ascii_digit() || c == '.')) {
        t.insert(0, '\'');
    }
    if t.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", t.replace('"', "\"\""))
    } else {
        t
    }
}

pub fn csv_row(fields: &[String]) -> String {
    fields.iter().map(|f| csv_escape(f)).collect::<Vec<_>>().join(",")
}

/// One row per magnet.
pub fn report_csv(p: &Project) -> String {
    let mut out = csv_row(&["Guest".into(), "Name".into(), "File".into(), "Order".into(), "Source".into(), "Copies".into(), "Printed".into(), "Reprints".into(), "Spoiled copies".into(), "Spoiled reason".into()]) + "\r\n";
    for m in p.magnets.iter().filter(|m| !m.hidden || m.printed_n > 0) {
        let row = [
            if m.num > 0 { m.num.to_string() } else { String::new() },
            m.caption.clone(),
            m.name.clone(),
            m.order.clone(),
            if m.source.is_empty() { "Photographer".into() } else { m.source.clone() },
            m.qty.to_string(),
            if m.printed_n > 0 { project::stamp(m.printed_at) } else { String::new() },
            m.printed_n.saturating_sub(1).to_string(),
            m.spoiled.to_string(),
            m.spoil_reason.clone(),
        ];
        out += &csv_row(&row);
        out += "\r\n";
    }
    out
}

fn pdf_text(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' | '(' | ')' => {
                o.push('\\');
                o.push(c);
            }
            c if (c as u32) < 32 => o.push(' '),
            c if (c as u32) < 256 => o.push(c),
            _ => o.push('?'),
        }
    }
    o
}

/// A one page PDF: a title, text lines and a bar chart (the lines use the standard fonts,
/// so letters outside Western European ones show as ?).
pub fn pdf_summary(title: &str, lines: &[String], bars: &[(String, u32)]) -> Vec<u8> {
    let mut c = String::new();
    c += &format!("BT /F2 22 Tf 50 790 Td ({}) Tj ET\n", pdf_text(title));
    let mut y: f32 = 756.0;
    for l in lines {
        c += &format!("BT /F1 11 Tf 50 {y:.0} Td ({}) Tj ET\n", pdf_text(l));
        y -= 16.0;
    }
    if !bars.is_empty() {
        y -= 18.0;
        c += &format!("BT /F2 13 Tf 50 {y:.0} Td (Magnets printed per hour) Tj ET\n");
        let max = bars.iter().map(|b| b.1).max().unwrap_or(1).max(1) as f32;
        let base = (y - 150.0).max(60.0);
        let bw = (495.0 / bars.len() as f32).min(40.0);
        for (i, (label, n)) in bars.iter().enumerate() {
            let x = 50.0 + i as f32 * bw;
            let h = 110.0 * *n as f32 / max;
            c += &format!("0.04 0.52 1 rg {:.1} {base:.1} {:.1} {h:.1} re f 0 g\n", x + 2.0, bw - 4.0);
            c += &format!("BT /F1 8 Tf {:.1} {:.1} Td ({}) Tj ET\n", x + 2.0, base - 11.0, pdf_text(label));
            c += &format!("BT /F1 8 Tf {:.1} {:.1} Td ({n}) Tj ET\n", x + 2.0, base + h + 3.0);
        }
    }
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> /Contents 4 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{c}endstream", c.chars().count()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_string(),
    ];
    // Latin-1 text goes out as single bytes.
    let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(o.chars().map(|ch| if (ch as u32) < 256 { ch as u32 as u8 } else { b'?' }));
        out.extend(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in &offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
    out
}

/// Semi-transparent text in the bottom right corner (Hebrew is turned for display).
pub fn watermark(img: &mut RgbImage, text: &str, font: &FontRef) {
    let text = super::bidi::visual(text);
    if text.trim().is_empty() {
        return;
    }
    let (iw, ih) = img.dimensions();
    let size = (ih as f32 * 0.035).max(12.0);
    let sf = font.as_scaled(PxScale::from(size));
    let w: f32 = text.chars().map(|c| sf.h_advance(sf.glyph_id(c))).sum();
    let (x0, base) = (iw as f32 - w - size, ih as f32 - size * 0.9);
    for (dx, col, alpha) in [(1.5, 0.0, 0.35), (0.0, 255.0, 0.6)] {
        let mut gx = x0 + dx;
        for c in text.chars() {
            let id = sf.glyph_id(c);
            let g = id.with_scale_and_position(size, ab_glyph::point(gx, base + dx));
            if let Some(o) = font.outline_glyph(g) {
                let b = o.px_bounds();
                o.draw(|px, py, cov| {
                    let (x, y) = (b.min.x as i32 + px as i32, b.min.y as i32 + py as i32);
                    if x >= 0 && y >= 0 && (x as u32) < iw && (y as u32) < ih {
                        let p = img.get_pixel_mut(x as u32, y as u32);
                        let a = cov * alpha;
                        for ch in p.0.iter_mut() {
                            *ch = (*ch as f32 * (1.0 - a) + col * a) as u8;
                        }
                    }
                });
            }
            gx += sf.h_advance(id);
        }
    }
}

/// Searches the history: a guest number ("12" or "#12"), part of the file name, the name
/// on the magnet, the date or the guest's name.
pub fn history_matches(m: &Magnet, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    if let Ok(n) = q.trim_start_matches('#').parse::<u32>() {
        if m.num == n {
            return true;
        }
    }
    m.name.to_lowercase().contains(&q) || m.caption.to_lowercase().contains(&q) || m.order.to_lowercase().contains(&q) || (m.printed_at > 0 && project::stamp(m.printed_at).contains(&q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_fields_are_quoted_and_formulas_defused() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_escape("two\nlines"), "\"two\nlines\"");
        assert_eq!(csv_escape("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(csv_escape("-5"), "-5");
        assert_eq!(csv_row(&["1".into(), "דנה, בן".into()]), "1,\"דנה, בן\"");
    }

    #[test]
    fn the_csv_has_a_row_per_magnet() {
        let mut p = Project::default();
        let u = p.add(std::path::Path::new("C:/x/IMG_1.jpg"), 0, String::new());
        p.get_mut(u).unwrap().num = 7;
        p.get_mut(u).unwrap().caption = "Dana, Ben".into();
        let csv = report_csv(&p);
        assert_eq!(csv.lines().count(), 2);
        assert!(csv.lines().nth(1).unwrap().starts_with("7,\"Dana, Ben\",IMG_1.jpg"));
    }

    #[test]
    fn the_pdf_is_well_formed() {
        let pdf = pdf_summary("Party (Anna)", &["Sheets used: 3".into(), "Price \\ 4".into()], &[("13".into(), 4), ("14".into(), 9)]);
        let text = String::from_utf8_lossy(&pdf).into_owned();
        assert!(text.starts_with("%PDF-1.4") && text.trim_end().ends_with("%%EOF"));
        let start: usize = text.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
        assert!(text[start..].starts_with("xref"));
        assert!(text.contains("(Sheets used: 3)") && text.contains("Price \\\\ 4"));
    }

    #[test]
    fn costs_and_waste() {
        let mut p = Project::default();
        p.ev.cost_paper = 2.0;
        p.ev.cost_ink = 1.0;
        p.ev.cost_blank = 0.5;
        p.ev.price = 10.0;
        p.ev.log.push(project::PrintLog { t: 1, magnets: 8, sheets: 1, reprint: false, slots: 8, printer: String::new() });
        let u = p.add(std::path::Path::new("a.jpg"), 0, String::new());
        let m = p.get_mut(u).unwrap();
        m.printed_n = 1;
        m.qty = 2;
        m.spoiled = 1;
        let c = costs(&p);
        assert_eq!((c.sheets, c.slots, c.waste, c.sold), (1, 8, 1, 2));
        assert!((c.cogs - 7.0).abs() < 1e-4 && (c.revenue - 20.0).abs() < 1e-4 && (c.profit - 13.0).abs() < 1e-4);
        assert!((c.waste_pct - 12.5).abs() < 1e-4);
    }

    #[test]
    fn history_search() {
        let mut m = Magnet { num: 12, name: "IMG_0042.jpg".into(), caption: "Dana".into(), ..Default::default() };
        assert!(history_matches(&m, "#12") && history_matches(&m, "0042") && history_matches(&m, "dana") && history_matches(&m, ""));
        assert!(!history_matches(&m, "13") && !history_matches(&m, "tom"));
        m.num = 0;
        assert!(!history_matches(&m, "12"));
    }
}
