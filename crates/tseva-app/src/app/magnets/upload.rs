//! Guest uploads over Wi-Fi: a tiny web server that is only there while the operator has
//! switched it on. It serves one upload page and takes one POST, both under a random path,
//! so only people who scanned the QR code can use it. Only JPEG, PNG and HEIC files up to
//! 25 MB are kept; they are written with a generated name into the event's own folder.
//! Everything runs on its own threads; the app never waits for it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::ingest::{Arrival, SRC_GUEST};

pub const MAX_BYTES: usize = 25 * 1024 * 1024;
const MAX_HEADER: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 6;

pub struct UploadServer {
    stop: Arc<AtomicBool>,
    /// The address guests open: http://<lan ip>:<port>/<token>/
    pub url: String,
    pub accepted: Arc<AtomicUsize>,
    pub rejected: Arc<AtomicUsize>,
}

impl Drop for UploadServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Page,
    Upload,
    NotFound,
}

/// The only two things the server answers.
pub fn route(method: &str, path: &str, token: &str) -> Route {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let base = format!("/{token}");
    match (method, path) {
        ("GET", p) if p == base || p == format!("{base}/") => Route::Page,
        ("POST", p) if p == format!("{base}/up") => Route::Upload,
        _ => Route::NotFound,
    }
}

/// The picture type from the first bytes, so a renamed file is not accepted.
pub fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("png")
    } else if b.len() > 12 && &b[4..8] == b"ftyp" && [b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1"].iter().any(|k| &b[8..12] == *k) {
        Some("heic")
    } else {
        None
    }
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() || from > hay.len() - needle.len() {
        return None;
    }
    let first = needle[0];
    let mut i = from;
    let last = hay.len() - needle.len();
    while i <= last {
        i += hay[i..=last].iter().position(|b| *b == first)?;
        if &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub struct Form {
    pub guest: String,
    pub photo: Vec<u8>,
}

/// Takes the guest name and the photo out of a multipart/form-data body.
pub fn parse_multipart(body: &[u8], boundary: &str) -> Option<Form> {
    let delim = format!("--{boundary}");
    let delim = delim.as_bytes();
    let mut guest = String::new();
    let mut photo: Option<Vec<u8>> = None;
    let mut pos = find(body, delim, 0)? + delim.len();
    loop {
        if pos + 2 > body.len() || body[pos..].starts_with(b"--") {
            break;
        }
        let head_start = pos + 2;
        let head_end = find(body, b"\r\n\r\n", head_start)? + 4;
        let head = String::from_utf8_lossy(&body[head_start..head_end - 4]).to_ascii_lowercase();
        let next = find(body, delim, head_end)?;
        let content = body.get(head_end..next.checked_sub(2)?)?;
        if head.contains("name=\"photo\"") {
            photo = Some(content.to_vec());
        } else if head.contains("name=\"guest\"") {
            guest = clean_name(&String::from_utf8_lossy(content));
        }
        pos = next + delim.len();
    }
    Some(Form { guest, photo: photo? })
}

/// A name from a guest: no control characters, at most 40 letters.
pub fn clean_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>' | '"' | '\\')).take(40).collect::<String>().trim().to_string()
}

fn page(token: &str) -> String {
    format!(
        "<!doctype html><html dir=\"auto\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Photo magnet</title>\
<style>body{{font-family:sans-serif;margin:0;padding:24px;background:#f4f4f6;color:#111}}main{{max-width:420px;margin:auto}}\
h1{{font-size:24px}}label{{display:block;margin:16px 0 6px;font-weight:600}}input[type=text]{{width:100%;box-sizing:border-box;padding:12px;font-size:18px;border:1px solid #bbb;border-radius:10px}}\
input[type=file]{{width:100%;font-size:16px}}button{{margin-top:22px;width:100%;padding:16px;font-size:20px;border:0;border-radius:12px;background:#0a84ff;color:#fff}}p{{color:#555}}</style></head>\
<body><main><h1>Send your photo / שלחו תמונה</h1><p>It will be printed as a magnet. JPEG or PNG, up to 25 MB.</p>\
<form method=\"post\" action=\"/{token}/up\" enctype=\"multipart/form-data\">\
<label for=\"g\">Your name / השם שלכם</label><input id=\"g\" type=\"text\" name=\"guest\" maxlength=\"40\" autocomplete=\"name\">\
<label for=\"p\">Photo / תמונה</label><input id=\"p\" type=\"file\" name=\"photo\" accept=\"image/jpeg,image/png,image/heic,image/*\" required>\
<button type=\"submit\">Send / שליחה</button></form></main></body></html>"
    )
}

fn thanks(ok: bool, msg: &str) -> String {
    let (title, col) = if ok { ("Thank you! / תודה!", "#248a3d") } else { ("Sorry / מצטערים", "#d73a32") };
    format!("<!doctype html><html dir=\"auto\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head><body style=\"font-family:sans-serif;padding:32px;text-align:center\"><h1 style=\"color:{col}\">{title}</h1><p>{msg}</p></body></html>")
}

fn respond(s: &mut TcpStream, code: u16, text: &str, body: &str) {
    let head = format!("HTTP/1.1 {code} {text}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\r\n", body.len());
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body.as_bytes());
    let _ = s.flush();
}

/// This PC's address on the local network (no packet is sent).
pub fn lan_ip() -> Option<std::net::IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified())
}

fn random_token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let ms = super::project::unix_ms();
    let mut s = String::new();
    for i in 0..2u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(ms.wrapping_add(i));
        s += &format!("{:016x}", h.finish());
    }
    s.truncate(20);
    s
}

struct Ctx {
    token: String,
    dir: PathBuf,
    tx: Sender<Arrival>,
    n: AtomicUsize,
    accepted: Arc<AtomicUsize>,
    rejected: Arc<AtomicUsize>,
    ui: eframe::egui::Context,
}

pub fn start(dir: PathBuf, tx: Sender<Arrival>, ui: eframe::egui::Context) -> Result<UploadServer, String> {
    let ip = lan_ip().ok_or("This PC is not on a network")?;
    let listener = TcpListener::bind("0.0.0.0:8787").or_else(|_| TcpListener::bind("0.0.0.0:0")).map_err(|e| format!("Cannot open a port: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = random_token();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let (accepted, rejected) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let url = format!("http://{ip}:{port}/{token}/");
    let cx = Arc::new(Ctx { token, dir, tx, n: AtomicUsize::new(0), accepted: accepted.clone(), rejected: rejected.clone(), ui });
    let (stop2, live) = (stop.clone(), Arc::new(AtomicUsize::new(0)));
    std::thread::Builder::new()
        .name("tseva-upload".into())
        .spawn(move || {
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        if live.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                            drop(s);
                            continue;
                        }
                        live.fetch_add(1, Ordering::Relaxed);
                        let (cx, live, stop) = (cx.clone(), live.clone(), stop2.clone());
                        std::thread::spawn(move || {
                            handle(s, &cx, &stop);
                            live.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                    Err(_) => std::thread::sleep(Duration::from_millis(200)),
                }
            }
            // The listener is dropped here: the port is closed.
        })
        .map_err(|e| e.to_string())?;
    Ok(UploadServer { stop, url, accepted, rejected })
}

fn handle(mut s: TcpStream, cx: &Ctx, stop: &AtomicBool) {
    let _ = s.set_nonblocking(false);
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let started = Instant::now();
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let head_end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n", 0) {
            break i + 4;
        }
        if buf.len() > MAX_HEADER || stop.load(Ordering::Relaxed) {
            return;
        }
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let header = |name: &str| lines.clone().find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string()));
    match route(method, path, &cx.token) {
        Route::NotFound => respond(&mut s, 404, "Not Found", "Not found"),
        Route::Page => respond(&mut s, 200, "OK", &page(&cx.token)),
        Route::Upload => {
            let len: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
            let boundary = header("content-type").and_then(|v| v.split("boundary=").nth(1).map(|b| b.trim().trim_matches('"').to_string()));
            let (Some(boundary), true) = (boundary, len <= MAX_BYTES + 64 * 1024) else {
                cx.rejected.fetch_add(1, Ordering::Relaxed);
                return respond(&mut s, 413, "Payload Too Large", &thanks(false, "The photo is too big (25 MB at most)."));
            };
            if boundary.len() > 100 {
                return respond(&mut s, 400, "Bad Request", "Bad request");
            }
            let mut body = buf[head_end..].to_vec();
            while body.len() < len {
                if started.elapsed() > Duration::from_secs(180) || stop.load(Ordering::Relaxed) {
                    return;
                }
                match s.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => body.extend_from_slice(&chunk[..n]),
                }
            }
            body.truncate(len);
            let reject = |s: &mut TcpStream, code: u16, text: &str, msg: &str| {
                cx.rejected.fetch_add(1, Ordering::Relaxed);
                respond(s, code, text, &thanks(false, msg));
            };
            let Some(form) = parse_multipart(&body, &boundary) else { return reject(&mut s, 400, "Bad Request", "The form could not be read.") };
            if form.photo.len() > MAX_BYTES {
                return reject(&mut s, 413, "Payload Too Large", "The photo is too big (25 MB at most).");
            }
            let Some(ext) = sniff(&form.photo) else { return reject(&mut s, 415, "Unsupported Media Type", "Only JPEG, PNG and HEIC photos are accepted.") };
            let ms = super::project::unix_ms();
            let path = cx.dir.join(format!("guest-{ms}-{}.{ext}", cx.n.fetch_add(1, Ordering::Relaxed)));
            if std::fs::write(&path, &form.photo).is_err() {
                return reject(&mut s, 500, "Server Error", "The photo could not be saved.");
            }
            cx.accepted.fetch_add(1, Ordering::Relaxed);
            let _ = cx.tx.send(Arrival { path, ms, source: SRC_GUEST, guest: form.guest });
            cx.ui.request_repaint();
            respond(&mut s, 200, "OK", &thanks(true, "Your photo is on its way to the printer."));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_token_paths_answer() {
        assert_eq!(route("GET", "/abc/", "abc"), Route::Page);
        assert_eq!(route("GET", "/abc", "abc"), Route::Page);
        assert_eq!(route("POST", "/abc/up", "abc"), Route::Upload);
        assert_eq!(route("GET", "/", "abc"), Route::NotFound);
        assert_eq!(route("GET", "/abd/", "abc"), Route::NotFound);
        assert_eq!(route("POST", "/abc/", "abc"), Route::NotFound);
        assert_eq!(route("GET", "/abc/../../etc", "abc"), Route::NotFound);
    }

    #[test]
    fn only_real_pictures_pass() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0]), Some("jpg"));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nabc"), Some("png"));
        let mut heic = vec![0, 0, 0, 24];
        heic.extend_from_slice(b"ftypheic0000");
        assert_eq!(sniff(&heic), Some("heic"));
        assert_eq!(sniff(b"MZ\x90\x00 this is a program"), None);
        assert_eq!(sniff(b"<html></html>"), None);
    }

    #[test]
    fn a_multipart_form_gives_name_and_photo() {
        let b = "XyZ";
        let mut body = Vec::new();
        body.extend_from_slice(b"--XyZ\r\nContent-Disposition: form-data; name=\"guest\"\r\n\r\nDana\r\n");
        body.extend_from_slice(b"--XyZ\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"../../evil.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n");
        body.extend_from_slice(&[0xFF, 0xD8, 0xFF, 1, 2, 3, 13, 10, 4]);
        body.extend_from_slice(b"\r\n--XyZ--\r\n");
        let f = parse_multipart(&body, b).unwrap();
        assert_eq!(f.guest, "Dana");
        assert_eq!(f.photo, vec![0xFF, 0xD8, 0xFF, 1, 2, 3, 13, 10, 4]);
        assert!(parse_multipart(b"garbage", b).is_none());
        assert_eq!(clean_name("  <b>Dana\u{7}</b> "), "bDana/b");
    }
}
