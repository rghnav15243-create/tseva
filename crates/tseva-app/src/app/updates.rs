//! Check for Updates (About menu). TSEVA never goes online by itself: only when you click
//! Check Now does it ask GitHub for the latest release of TSEVA. If there is a newer one, it
//! downloads the installer (checking its size and SHA-256 fingerprint against what GitHub
//! lists), then closes and starts the installer, which keeps your catalogs and settings.
//!
//! The requests go through Windows' own curl.exe, so TSEVA carries no web code of its own.

use eframe::egui::{self, vec2, Color32, Id, RichText};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

use super::TsevaApp;
use crate::theme;

const REPO: &str = "rghnav15243-create/tseva";

/// A release on GitHub, with its Windows installer.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Release {
    pub version: String,
    pub page: String,
    pub url: String,
    pub file: String,
    pub size: u64,
    /// "sha256:…" when GitHub lists one.
    pub digest: Option<String>,
}

#[derive(Default)]
pub(super) enum Update {
    #[default]
    Idle,
    Checking(Receiver<Result<Release, String>>),
    UpToDate,
    Available(Release),
    Downloading { rel: Release, child: Child, path: PathBuf },
    Verifying { rel: Release, rx: Receiver<Result<PathBuf, String>> },
    Ready(Release, PathBuf),
    Failed(String),
}

/// "v1.2.0" / "1.2" → (1, 2, 0).
fn parse_version(v: &str) -> Option<(u32, u32, u32)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let mut it = v.split(['.', '-', '+']).map(|p| p.parse::<u32>());
    let major = it.next()?.ok()?;
    let minor = it.next().and_then(Result::ok).unwrap_or(0);
    let patch = it.next().and_then(Result::ok).unwrap_or(0);
    Some((major, minor, patch))
}

/// This build's version (screenshot runs can pretend to be another).
fn current_version() -> String {
    match (std::env::var("TSEVA_SCREENSHOT"), std::env::var("TSEVA_SCREENSHOT_APP_VERSION")) {
        (Ok(_), Ok(v)) => v,
        _ => env!("CARGO_PKG_VERSION").to_string(),
    }
}

pub(super) fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Reads GitHub's "latest release" answer: the version and the setup .exe.
pub(super) fn parse_release(json: &str) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| "GitHub's answer couldn't be read".to_string())?;
    let version = v["tag_name"].as_str().ok_or("GitHub lists no release yet")?.trim_start_matches(['v', 'V']).to_string();
    let page = v["html_url"].as_str().unwrap_or("").to_string();
    let asset = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"].as_str().is_some_and(|n| n.to_ascii_lowercase().ends_with(".exe") && n.to_ascii_lowercase().contains("setup")))
        .ok_or("the latest release has no Windows installer")?;
    let url = asset["browser_download_url"].as_str().unwrap_or("").to_string();
    if !url.starts_with("https://github.com/") {
        return Err("the installer link isn't on GitHub".into());
    }
    let file: String = asset["name"].as_str().unwrap_or("TSEVA-Setup.exe").chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
    Ok(Release { version, page, url, file, size: asset["size"].as_u64().unwrap_or(0), digest: asset["digest"].as_str().map(str::to_string) })
}

/// curl.exe from Windows, without a console window.
fn curl() -> Command {
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let mut c = Command::new(sys.join("System32").join("curl.exe"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.stdin(Stdio::null());
    c
}

fn check() -> Result<Release, String> {
    let out = curl()
        .args(["-sSfL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: TSEVA-update-check"])
        .arg(format!("https://api.github.com/repos/{REPO}/releases/latest"))
        .output()
        .map_err(|_| "Windows' curl.exe wasn't found".to_string())?;
    if !out.status.success() {
        return Err("couldn't reach GitHub. Check your internet connection".into());
    }
    parse_release(&String::from_utf8_lossy(&out.stdout))
}

/// SHA-256 of a file in lowercase hex, with Windows' certutil.
fn sha256(path: &Path) -> Option<String> {
    let mut c = Command::new("certutil");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.arg("-hashfile").arg(path).arg("SHA256").stdin(Stdio::null()).output().ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase())
        .find(|l| l.len() == 64 && l.chars().all(|c| c.is_ascii_hexdigit()))
}

fn verify(rel: &Release, path: &Path) -> Result<(), String> {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if rel.size > 0 && len != rel.size {
        return Err("the download is incomplete. Try again".into());
    }
    if let Some(want) = rel.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")) {
        match sha256(path) {
            Some(got) if got.eq_ignore_ascii_case(want) => {}
            Some(_) => return Err("the download doesn't match the release on GitHub, so it wasn't used".into()),
            None => return Err("couldn't check the download".into()),
        }
    }
    Ok(())
}

fn gb(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{} MB", bytes / (1 << 20))
    }
}

impl TsevaApp {
    fn updates_dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    fn start_check(&mut self) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(check());
        });
        self.update = Update::Checking(rx);
    }

    fn start_download(&mut self, rel: Release) {
        let dir = self.updates_dir();
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.update = Update::Failed(format!("couldn't make a folder for the download: {e}"));
            return;
        }
        let path = dir.join(&rel.file);
        match curl().args(["-sSfL", "--retry", "2", "-H", "User-Agent: TSEVA-update-check", "-o"]).arg(&path).arg(&rel.url).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(child) => self.update = Update::Downloading { rel, child, path },
            Err(_) => self.update = Update::Failed("Windows' curl.exe wasn't found".into()),
        }
    }

    /// Moves the check and download along (called every frame while the window is open).
    fn poll_update(&mut self, ctx: &egui::Context) {
        let next = match &mut self.update {
            Update::Checking(rx) => rx.try_recv().ok().map(|r| match r {
                Ok(rel) if is_newer(&rel.version, &current_version()) => Update::Available(rel),
                Ok(_) => Update::UpToDate,
                Err(e) => Update::Failed(e),
            }),
            Update::Downloading { rel, child, path } => match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    let (tx, rx) = channel();
                    let (r, p) = (rel.clone(), path.clone());
                    std::thread::spawn(move || {
                        let _ = tx.send(verify(&r, &p).map(|_| p));
                    });
                    Some(Update::Verifying { rel: rel.clone(), rx })
                }
                Ok(Some(_)) => Some(Update::Failed("the download stopped. Check your internet connection and try again".into())),
                Ok(None) => None,
                Err(_) => Some(Update::Failed("the download stopped".into())),
            },
            Update::Verifying { rel, rx } => rx.try_recv().ok().map(|r| match r {
                Ok(p) => Update::Ready(rel.clone(), p),
                Err(e) => Update::Failed(e),
            }),
            _ => None,
        };
        if let Some(n) = next {
            if let Update::Failed(_) = n {
                let _ = std::fs::remove_dir_all(self.updates_dir());
            }
            self.update = n;
        }
        if matches!(self.update, Update::Checking(_) | Update::Downloading { .. } | Update::Verifying { .. }) {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn cancel_download(&mut self) {
        if let Update::Downloading { child, .. } = &mut self.update {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(self.updates_dir());
        self.update = Update::Idle;
    }

    /// The Check for Updates window.
    pub(super) fn updates_window(&mut self, ctx: &egui::Context) {
        if !self.updates_open {
            return;
        }
        if matches!(self.update, Update::Idle) && std::env::var("TSEVA_SCREENSHOT_VIEW").is_ok_and(|m| m == "updates") {
            self.start_check();
        }
        self.poll_update(ctx);
        let mut open = true;
        let (mut check, mut download, mut cancel, mut install, mut page) = (false, None, false, None, None);
        egui::Window::new(RichText::new("Check for Updates").font(theme::semibold(15.0)))
            .id(Id::unique("updates"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(440.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(440.0);
                crate::widgets::dim_text(ui, "TSEVA only goes online when you click Check Now. It asks GitHub for the latest version; nothing about you or your photos is sent.");
                ui.add_space(10.0);
                egui::Frame::new().fill(theme::text().gamma_multiply(0.05)).corner_radius(10).inner_margin(14).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let line = |ui: &mut egui::Ui, title: &str, detail: &str| {
                        ui.label(RichText::new(title).font(theme::semibold(15.0)).color(theme::text()));
                        if !detail.is_empty() {
                            ui.add(egui::Label::new(RichText::new(detail).size(13.0).color(theme::text_dim())).wrap());
                        }
                    };
                    let current = format!("You have TSEVA {}.", current_version());
                    match &self.update {
                        Update::Idle => line(ui, "Updates", &current),
                        Update::Checking(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Checking GitHub…").color(theme::text()));
                            });
                        }
                        Update::UpToDate => line(ui, "TSEVA is up to date", &current),
                        Update::Available(rel) => line(ui, &format!("TSEVA {} is available", rel.version), &format!("{current} The installer is {} and keeps your catalogs, edits and presets.", gb(rel.size))),
                        Update::Downloading { rel, path, .. } => {
                            line(ui, &format!("Downloading TSEVA {}", rel.version), "");
                            let have = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                            let f = if rel.size > 0 { (have as f32 / rel.size as f32).min(1.0) } else { 0.0 };
                            ui.add_space(6.0);
                            ui.add(egui::ProgressBar::new(f).desired_height(8.0).fill(theme::ACCENT));
                            ui.label(RichText::new(format!("{} of {}", gb(have), gb(rel.size))).size(12.0).color(theme::text_dim()));
                        }
                        Update::Verifying { .. } => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Checking the download…").color(theme::text()));
                            });
                        }
                        Update::Ready(rel, _) => line(ui, &format!("TSEVA {} is ready to install", rel.version), "TSEVA closes and the installer opens. Your catalogs, edits and presets stay as they are."),
                        Update::Failed(e) => line(ui, "Couldn't update", &format!("{}{}.", e[..1].to_uppercase(), &e[1..])),
                    }
                    ui.add_space(8.0);
                    ui.allocate_ui_with_layout(vec2(ui.available_width(), 30.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let primary = |ui: &mut egui::Ui, text: &str| ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(theme::ACCENT).min_size(vec2(110.0, 28.0))).clicked();
                        match &self.update {
                            Update::Idle | Update::UpToDate | Update::Failed(_) => check = primary(ui, "Check Now"),
                            Update::Available(rel) => {
                                if primary(ui, "Download and Install") {
                                    download = Some(rel.clone());
                                }
                                if !rel.page.is_empty() && ui.add(egui::Button::new("What's New").min_size(vec2(90.0, 28.0))).on_hover_text("Opens the release notes in your browser").clicked() {
                                    page = Some(rel.page.clone());
                                }
                            }
                            Update::Downloading { .. } => cancel = ui.add(egui::Button::new("Cancel").min_size(vec2(90.0, 28.0))).clicked(),
                            Update::Ready(_, path) => {
                                if primary(ui, "Install Now") {
                                    install = Some(path.clone());
                                }
                            }
                            Update::Checking(_) | Update::Verifying { .. } => {}
                        }
                    });
                });
            });
        if check {
            self.start_check();
        }
        if let Some(rel) = download {
            self.start_download(rel);
        }
        if cancel {
            self.cancel_download();
        }
        if let Some(url) = page {
            let _ = Command::new("explorer").arg(url).spawn();
        }
        if let Some(path) = install {
            match Command::new(&path).spawn() {
                Ok(_) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Err(e) => self.update = Update::Failed(format!("couldn't start the installer: {e}")),
            }
        }
        if !open {
            if matches!(self.update, Update::Downloading { .. }) {
                self.cancel_download();
            }
            self.updates_open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert!(is_newer("1.2.0", "1.1.0"));
        assert!(is_newer("v1.10", "1.9.3"));
        assert!(is_newer("2.0.0", "1.99.99"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("v1.0.0", "1.1.0"));
        assert!(!is_newer("nightly", "1.1.0"));
    }

    #[test]
    fn reads_githubs_release_answer() {
        let json = r#"{"tag_name":"v1.2.0","html_url":"https://github.com/o/r/releases/tag/v1.2.0","assets":[
            {"name":"notes.txt","browser_download_url":"https://github.com/o/r/releases/download/v1.2.0/notes.txt","size":10},
            {"name":"TSEVA-Setup-1.2.0.exe","browser_download_url":"https://github.com/o/r/releases/download/v1.2.0/TSEVA-Setup-1.2.0.exe","size":1338000000,"digest":"sha256:abc"}]}"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.version, "1.2.0");
        assert_eq!(r.file, "TSEVA-Setup-1.2.0.exe");
        assert_eq!(r.size, 1_338_000_000);
        assert_eq!(r.digest.as_deref(), Some("sha256:abc"));
        assert!(parse_release(r#"{"tag_name":"v1","assets":[{"name":"TSEVA-Setup.exe","browser_download_url":"https://evil.example/x.exe"}]}"#).is_err());
        assert!(parse_release(r#"{"message":"Not Found"}"#).is_err());
    }
}
