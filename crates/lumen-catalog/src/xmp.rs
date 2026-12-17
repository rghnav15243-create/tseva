//! XMP sidecars: the small text files next to a RAW that Lightroom, Bridge, Capture One
//! and darktable read. Lumen writes rating, colour label, keywords, title and caption
//! (xmp:Rating, xmp:Label, dc:subject, dc:title, dc:description), the main IPTC fields
//! (dc:creator, dc:rights, photoshop:Headline/City/State/Country, Iptc4xmpCore:Location)
//! and the capture time (exif:DateTimeOriginal), and reads them back.
//! A sidecar written by another program keeps everything else it holds (develop
//! settings and so on): only these fields are replaced.

use std::path::{Path, PathBuf};

/// What Lumen keeps in a sidecar.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct XmpData {
    /// -1 = rejected, 0 = no stars, 1..5 = stars.
    pub rating: Option<i32>,
    /// Lightroom's label names: Red, Yellow, Green, Blue, Purple.
    pub label: Option<String>,
    pub keywords: Vec<String>,
    pub title: Option<String>,
    pub caption: Option<String>,
    pub creator: Option<String>,
    /// Copyright notice.
    pub rights: Option<String>,
    pub headline: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    /// Sublocation.
    pub location: Option<String>,
    /// "2026-12-15T14:03:22".
    pub date_time_original: Option<String>,
}

const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
const NS_PS: &str = "http://ns.adobe.com/photoshop/1.0/";
const NS_IPTC: &str = "http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/";
const NS_EXIF: &str = "http://ns.adobe.com/exif/1.0/";

/// Fields written as plain attributes besides rating and label.
const SIMPLE: [&str; 6] = ["photoshop:Headline", "photoshop:City", "photoshop:State", "photoshop:Country", "Iptc4xmpCore:Location", "exif:DateTimeOriginal"];

fn simple_values(d: &XmpData) -> [&Option<String>; 6] {
    [&d.headline, &d.city, &d.state, &d.country, &d.location, &d.date_time_original]
}

/// The sidecar Lumen writes: the photo's name with .xmp (as Lightroom names it).
pub fn sidecar_path(raw: &Path) -> PathBuf {
    raw.with_extension("xmp")
}

/// An existing sidecar: name.xmp (Lightroom), else name.ext.xmp (darktable).
pub fn find_sidecar(raw: &Path) -> Option<PathBuf> {
    let a = sidecar_path(raw);
    if a.is_file() {
        return Some(a);
    }
    let mut b = raw.as_os_str().to_owned();
    b.push(".xmp");
    let b = PathBuf::from(b);
    b.is_file().then_some(b)
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|&e| e <= 10) else {
            o.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                o.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                o.push('&');
                rest = &rest[1..];
            }
        }
    }
    o.push_str(rest);
    o
}

/// Value of attribute `name="…"` (or '…') anywhere in the text.
fn attr(xml: &str, name: &str) -> Option<String> {
    let mut from = 0;
    while let Some(i) = xml[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        // A whole attribute name: preceded by whitespace, followed by = and a quote.
        if !xml[..at].ends_with(|c: char| c.is_whitespace()) {
            continue;
        }
        let rest = xml[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        let q = rest.chars().next()?;
        if q != '"' && q != '\'' {
            continue;
        }
        let body = &rest[1..];
        let end = body.find(q)?;
        return Some(unescape(&body[..end]));
    }
    None
}

/// Inner text of the first `<tag …>…</tag>`.
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let at = from + i + open.len();
        from = at;
        // `<dc:subject` but not `<dc:subjectX`.
        let next = xml[at..].chars().next()?;
        if !(next == '>' || next == '/' || next.is_whitespace()) {
            continue;
        }
        let gt = at + xml[at..].find('>')?;
        if xml[..gt].ends_with('/') {
            return Some("");
        }
        let close = format!("</{tag}>");
        let end = gt + 1 + xml[gt + 1..].find(&close)?;
        return Some(&xml[gt + 1..end]);
    }
    None
}

/// The text of every `<rdf:li>` inside `xml`.
fn list_items(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<rdf:li") {
        rest = &rest[i + 7..];
        let Some(gt) = rest.find('>') else { break };
        if rest[..gt].ends_with('/') {
            rest = &rest[gt + 1..];
            continue;
        }
        rest = &rest[gt + 1..];
        let Some(end) = rest.find("</rdf:li>") else { break };
        let v = unescape(rest[..end].trim());
        if !v.is_empty() {
            out.push(v);
        }
        rest = &rest[end + 9..];
    }
    out
}

/// Reads Lumen's fields from a sidecar's text. Missing fields stay None / empty.
pub fn parse(xml: &str) -> XmpData {
    let field = |name: &str| attr(xml, name).or_else(|| element(xml, name).map(|s| unescape(s.trim())));
    let text = |name: &str| field(name).filter(|s| !s.is_empty());
    let first = |tag: &str| element(xml, tag).and_then(|s| list_items(s).into_iter().next());
    XmpData {
        rating: field("xmp:Rating").and_then(|v| v.trim().parse::<f32>().ok()).map(|v| (v.round() as i32).clamp(-1, 5)),
        label: text("xmp:Label"),
        keywords: element(xml, "dc:subject").map(list_items).unwrap_or_default(),
        title: first("dc:title"),
        caption: first("dc:description"),
        creator: first("dc:creator"),
        rights: first("dc:rights"),
        headline: text("photoshop:Headline"),
        city: text("photoshop:City"),
        state: text("photoshop:State"),
        country: text("photoshop:Country"),
        location: text("Iptc4xmpCore:Location"),
        date_time_original: text("exif:DateTimeOriginal"),
    }
}

fn attrs_text(d: &XmpData) -> String {
    let mut s = String::new();
    if let Some(r) = d.rating {
        s += &format!("\n   xmp:Rating=\"{r}\"");
    }
    if let Some(l) = d.label.as_ref().filter(|l| !l.is_empty()) {
        s += &format!("\n   xmp:Label=\"{}\"", escape(l));
    }
    for (name, v) in SIMPLE.iter().zip(simple_values(d)) {
        if let Some(v) = v.as_ref().filter(|v| !v.is_empty()) {
            s += &format!("\n   {name}=\"{}\"", escape(v));
        }
    }
    s
}

fn elements_text(d: &XmpData) -> String {
    let mut s = String::new();
    let alt = |tag: &str, v: &str| format!("\n   <{tag}>\n    <rdf:Alt>\n     <rdf:li xml:lang=\"x-default\">{}</rdf:li>\n    </rdf:Alt>\n   </{tag}>", escape(v));
    if let Some(t) = d.title.as_ref().filter(|t| !t.is_empty()) {
        s += &alt("dc:title", t);
    }
    if let Some(c) = d.caption.as_ref().filter(|c| !c.is_empty()) {
        s += &alt("dc:description", c);
    }
    if let Some(c) = d.rights.as_ref().filter(|c| !c.is_empty()) {
        s += &alt("dc:rights", c);
    }
    if let Some(c) = d.creator.as_ref().filter(|c| !c.is_empty()) {
        s += &format!("\n   <dc:creator>\n    <rdf:Seq>\n     <rdf:li>{}</rdf:li>\n    </rdf:Seq>\n   </dc:creator>", escape(c));
    }
    if !d.keywords.is_empty() {
        s += "\n   <dc:subject>\n    <rdf:Bag>";
        for k in &d.keywords {
            s += &format!("\n     <rdf:li>{}</rdf:li>", escape(k));
        }
        s += "\n    </rdf:Bag>\n   </dc:subject>";
    }
    s
}

/// A complete new sidecar.
pub fn render(d: &XmpData) -> String {
    format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\" x:xmptk=\"Lumen\">\n\
 <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
  <rdf:Description rdf:about=\"\"\n   xmlns:xmp=\"{NS_XMP}\"\n   xmlns:dc=\"{NS_DC}\"\n   xmlns:photoshop=\"{NS_PS}\"\n   xmlns:Iptc4xmpCore=\"{NS_IPTC}\"\n   xmlns:exif=\"{NS_EXIF}\"{}>{}\n\
  </rdf:Description>\n\
 </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n",
        attrs_text(d),
        elements_text(d)
    )
}

/// Removes attribute `name="…"` wherever it appears (with the space before it).
fn strip_attr(xml: &mut String, name: &str) {
    loop {
        let mut found = None;
        let mut from = 0;
        while let Some(i) = xml[from..].find(name) {
            let at = from + i;
            from = at + name.len();
            if !xml[..at].ends_with(|c: char| c.is_whitespace()) {
                continue;
            }
            let after = xml[from..].trim_start();
            let Some(v) = after.strip_prefix('=') else { continue };
            let v = v.trim_start();
            let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'') else { continue };
            let vstart = xml.len() - v.len() + 1;
            let Some(end) = xml[vstart..].find(q) else { continue };
            let start = xml[..at].trim_end().len();
            found = Some(start..vstart + end + 1);
            break;
        }
        match found {
            Some(r) => xml.replace_range(r, ""),
            None => return,
        }
    }
}

/// Removes every `<tag …>…</tag>` and `<tag …/>` (with the whitespace before it).
fn strip_element(xml: &mut String, tag: &str) {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut from = 0;
    while let Some(i) = xml[from..].find(&open) {
        let at = from + i;
        let after = at + open.len();
        let Some(next) = xml[after..].chars().next() else { return };
        if !(next == '>' || next == '/' || next.is_whitespace()) {
            from = after;
            continue;
        }
        let Some(gt) = xml[after..].find('>').map(|g| after + g) else { return };
        let end = if xml[..gt].ends_with('/') {
            gt + 1
        } else {
            match xml[gt..].find(&close) {
                Some(c) => gt + c + close.len(),
                None => return,
            }
        };
        let start = xml[..at].trim_end().len();
        xml.replace_range(start..end, "");
        from = start;
    }
}

/// End of the opening tag that starts at `start` (index of its `>`), skipping quoted values.
fn tag_end(xml: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (i, c) in xml[start..].char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(start + i),
            _ => {}
        }
    }
    None
}

/// Puts Lumen's fields into an existing sidecar, keeping everything else.
/// None if the file has no rdf:Description to put them in.
pub fn merge(existing: &str, d: &XmpData) -> Option<String> {
    let mut xml = existing.to_string();
    for a in ["xmp:Rating", "xmp:Label"].into_iter().chain(SIMPLE) {
        strip_attr(&mut xml, a);
    }
    for t in ["xmp:Rating", "xmp:Label", "dc:subject", "dc:title", "dc:description", "dc:creator", "dc:rights"].into_iter().chain(SIMPLE) {
        strip_element(&mut xml, t);
    }
    let start = xml.find("<rdf:Description")?;
    let gt = tag_end(&xml, start)?;
    let self_closing = xml[..gt].ends_with('/');
    let head_end = if self_closing { gt - 1 } else { gt };
    let head = &xml[start..head_end];
    let mut add = String::new();
    if !head.contains("xmlns:xmp=") {
        add += &format!("\n   xmlns:xmp=\"{NS_XMP}\"");
    }
    for (prefix, ns) in [("dc", NS_DC), ("photoshop", NS_PS), ("Iptc4xmpCore", NS_IPTC), ("exif", NS_EXIF)] {
        if !head.contains(&format!("xmlns:{prefix}=")) {
            add += &format!("\n   xmlns:{prefix}=\"{ns}\"");
        }
    }
    add += &attrs_text(d);
    let body = elements_text(d);
    let tail = if self_closing { format!(">{body}\n  </rdf:Description>") } else { format!(">{body}") };
    xml.replace_range(head_end..gt + 1, &format!("{add}{tail}"));
    Some(xml)
}

/// Writes (or updates) the sidecar of `raw`. Returns where it went.
pub fn write(raw: &Path, d: &XmpData) -> std::io::Result<PathBuf> {
    let path = find_sidecar(raw).unwrap_or_else(|| sidecar_path(raw));
    let text = match std::fs::read_to_string(&path) {
        Ok(old) => merge(&old, d).unwrap_or_else(|| render(d)),
        Err(_) => render(d),
    };
    // Write a temporary file first, so a crash never leaves half a sidecar.
    let tmp = path.with_extension("xmp.lumen-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Reads the sidecar of `raw`, if it has one.
pub fn read(raw: &Path) -> Option<XmpData> {
    let path = find_sidecar(raw)?;
    let text = std::fs::read_to_string(path).ok()?;
    Some(parse(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> XmpData {
        XmpData {
            rating: Some(4),
            label: Some("Red".into()),
            keywords: vec!["Beach".into(), "Tom & Ann".into()],
            title: Some("Sunset <1>".into()),
            caption: Some("At the \"pier\"".into()),
            creator: Some("Ann Lee".into()),
            rights: Some("(c) 2026 Ann Lee".into()),
            headline: Some("Evening".into()),
            city: Some("Ghent".into()),
            state: Some("East Flanders".into()),
            country: Some("Belgium".into()),
            location: Some("Graslei".into()),
            date_time_original: Some("2026-12-15T14:03:22".into()),
        }
    }

    #[test]
    fn roundtrip_new() {
        let d = sample();
        assert_eq!(parse(&render(&d)), d);
        let empty = XmpData { rating: Some(0), ..Default::default() };
        assert_eq!(parse(&render(&empty)), empty);
    }

    #[test]
    fn merge_keeps_other_fields() {
        let lr = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/" x:xmptk="Adobe XMP Core">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about=""
    xmlns:xmp="http://ns.adobe.com/xap/1.0/"
    xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    xmlns:dc="http://purl.org/dc/elements/1.1/"
   xmp:Rating="2"
   xmp:Label="Blue"
   crs:Exposure2012="+0.50">
   <dc:subject>
    <rdf:Bag>
     <rdf:li>Old</rdf:li>
    </rdf:Bag>
   </dc:subject>
   <crs:ToneCurvePV2012><rdf:Seq><rdf:li>0, 0</rdf:li></rdf:Seq></crs:ToneCurvePV2012>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;
        let before = parse(lr);
        assert_eq!(before.rating, Some(2));
        assert_eq!(before.label.as_deref(), Some("Blue"));
        assert_eq!(before.keywords, vec!["Old".to_string()]);
        let out = merge(lr, &sample()).unwrap();
        assert_eq!(parse(&out), sample());
        assert!(out.contains("crs:Exposure2012=\"+0.50\""));
        assert!(out.contains("<crs:ToneCurvePV2012>"));
        assert!(!out.contains("Old"));
        assert_eq!(out.matches("xmlns:xmp=").count(), 1);
        // Clearing fields removes them.
        let cleared = merge(&out, &XmpData { rating: Some(0), ..Default::default() }).unwrap();
        let p = parse(&cleared);
        assert_eq!((p.rating, p.label, p.keywords.len(), p.title), (Some(0), None, 0, None));
        assert!(cleared.contains("crs:Exposure2012"));
    }

    #[test]
    fn merge_self_closing_and_elements() {
        let s = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:tiff="http://ns.adobe.com/tiff/1.0/" tiff:Make="Sony"/></rdf:RDF></x:xmpmeta>"#;
        let out = merge(s, &sample()).unwrap();
        assert_eq!(parse(&out), sample());
        assert!(out.contains("tiff:Make=\"Sony\""));
        let el = r#"<rdf:Description><xmp:Rating>3</xmp:Rating><xmp:Label>Green</xmp:Label></rdf:Description>"#;
        let p = parse(el);
        assert_eq!((p.rating, p.label.as_deref()), (Some(3), Some("Green")));
    }

    #[test]
    fn entities() {
        assert_eq!(unescape("a &amp; b &#65;&#x42; &bogus c&"), "a & b AB &bogus c&");
    }
}
