//! Display colour management: finds the monitor's ICC profile, installs it for the photo
//! views (`tseva_develop::display`) and offers the setting in the Appearance menu.

use super::TsevaApp;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tseva_develop::display::{self, DisplayProfile};

/// The profile file Windows assigns to the monitor `win` is on (None elsewhere or on error).
#[cfg(windows)]
pub fn monitor_profile_path(win: &impl raw_window_handle::HasWindowHandle) -> Option<PathBuf> {
    use raw_window_handle::RawWindowHandle;
    use std::ffi::c_void;
    #[repr(C)]
    struct MonitorInfoEx {
        size: u32,
        monitor: [i32; 4],
        work: [i32; 4],
        flags: u32,
        device: [u16; 32],
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfoEx) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateDCW(driver: *const u16, device: *const u16, output: *const u16, init: *const c_void) -> isize;
        fn DeleteDC(dc: isize) -> i32;
        fn GetICMProfileW(dc: isize, size: *mut u32, name: *mut u16) -> i32;
    }
    let RawWindowHandle::Win32(w) = win.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: plain Win32 calls with valid buffers; the DC is deleted again.
    unsafe {
        let mon = MonitorFromWindow(w.hwnd.get(), 2); // MONITOR_DEFAULTTONEAREST
        if mon == 0 {
            return None;
        }
        let mut info = MonitorInfoEx { size: std::mem::size_of::<MonitorInfoEx>() as u32, monitor: [0; 4], work: [0; 4], flags: 0, device: [0; 32] };
        if GetMonitorInfoW(mon, &mut info) == 0 {
            return None;
        }
        let driver: Vec<u16> = "DISPLAY\0".encode_utf16().collect();
        let dc = CreateDCW(driver.as_ptr(), info.device.as_ptr(), std::ptr::null(), std::ptr::null());
        if dc == 0 {
            return None;
        }
        let mut len = 0u32;
        GetICMProfileW(dc, &mut len, std::ptr::null_mut()); // asks for the size
        let mut buf = vec![0u16; len.max(260) as usize];
        let mut len = buf.len() as u32;
        let ok = GetICMProfileW(dc, &mut len, buf.as_mut_ptr());
        DeleteDC(dc);
        if ok == 0 {
            return None;
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..n]);
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

#[cfg(not(windows))]
pub fn monitor_profile_path(_: &impl raw_window_handle::HasWindowHandle) -> Option<PathBuf> {
    None
}

/// The colour management setting and what it found.
pub struct Colour {
    pub on: bool,
    /// A profile file chosen by the user instead of the detected one.
    pub override_path: Option<PathBuf>,
    /// What Windows assigns to the monitor right now.
    pub detected: Option<PathBuf>,
    /// Name of the profile in use ("sRGB, not converting" when there is no transform).
    pub status: String,
    store: PathBuf,
    last_check: Option<Instant>,
    applied: Option<(Option<PathBuf>, Option<SystemTime>)>,
    seen_generation: u64,
    recheck: bool,
}

impl Colour {
    pub fn load(data_dir: &Path) -> Colour {
        let store = data_dir.join("colour.txt");
        let text = std::fs::read_to_string(&store).unwrap_or_default();
        let mut lines = text.lines();
        let on = lines.next().map(|l| l.trim() != "off").unwrap_or(true);
        let override_path = lines.next().map(|l| l.trim()).filter(|l| !l.is_empty()).map(PathBuf::from);
        Colour { on, override_path, detected: None, status: String::new(), store, last_check: None, applied: None, seen_generation: display::generation(), recheck: true }
    }

    fn save(&self) {
        let text = format!("{}\n{}\n", if self.on { "on" } else { "off" }, self.override_path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
        if let Some(d) = self.store.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&self.store, text);
    }

    /// $TSEVA_DISPLAY_ICC forces a profile file (also for tests).
    fn forced() -> Option<PathBuf> {
        std::env::var_os("TSEVA_DISPLAY_ICC").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
    }

    /// Cheap enough to call every frame: looks again at most every two seconds (the window
    /// may have moved to another monitor, or the profile been changed in Windows).
    /// True when the transform changed, so cached photo textures must be made again.
    pub fn tick(&mut self, win: &impl raw_window_handle::HasWindowHandle) -> bool {
        let due = self.recheck || self.last_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if !due {
            return false;
        }
        self.recheck = false;
        self.last_check = Some(Instant::now());
        self.detected = monitor_profile_path(win);
        let source = if let Some(f) = Self::forced() {
            Some(f)
        } else if !self.on {
            None
        } else {
            self.override_path.clone().or_else(|| self.detected.clone())
        };
        let key = (source.clone(), source.as_ref().and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()));
        if self.applied.as_ref() != Some(&key) {
            self.applied = Some(key);
            match &source {
                None => {
                    display::set_profile(None);
                    self.status = "Off".into();
                }
                Some(p) => match DisplayProfile::from_file(p) {
                    Ok(prof) => {
                        let active = display::set_profile(Some(&prof));
                        self.status = if active { prof.name } else { format!("{} (same as sRGB, no conversion)", prof.name) };
                    }
                    Err(e) => {
                        eprintln!("Display profile: {e}");
                        display::set_profile(None);
                        self.status = "sRGB (profile unreadable)".into();
                    }
                },
            }
        }
        let g = display::generation();
        let changed = g != self.seen_generation;
        self.seen_generation = g;
        changed
    }
}

impl TsevaApp {
    /// The photo views show new colours: drop the cached textures so they are made again.
    pub(super) fn refresh_photo_colours(&mut self) {
        self.thumbs.clear();
        self.displays.clear();
        self.full = None;
        self.edited_thumbs.clear();
        self.edited_thumb_rx = None;
        self.load_edited_thumbs();
        if let Some(d) = &mut self.dev {
            d.dirty = true;
            d.zkey = None;
            d.split.key = None;
        }
    }

    /// "Colour management" in the Appearance menu.
    pub(super) fn colour_menu(&mut self, ui: &mut eframe::egui::Ui) {
        ui.separator();
        crate::widgets::dim_text(ui, "Colour management");
        let mut changed = false;
        for (on, label) in [(true, "On (use the monitor profile)"), (false, "Off")] {
            if ui.add(eframe::egui::Button::selectable(self.colour.on == on, label)).clicked() && self.colour.on != on {
                self.colour.on = on;
                changed = true;
            }
        }
        crate::widgets::dim_text(ui, &format!("Display profile: {}", self.colour.status));
        let shown = self.colour.override_path.as_ref().or(self.colour.detected.as_ref());
        if let Some(p) = shown {
            crate::widgets::dim_text(ui, &p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        }
        if ui.button("Choose profile file…").clicked() {
            if let Some(p) = rfd::FileDialog::new().set_title("Display profile").add_filter("ICC profile", &["icc", "icm"]).pick_file() {
                self.colour.override_path = Some(p);
                changed = true;
            }
        }
        if self.colour.override_path.is_some() && ui.button("Use the detected profile").clicked() {
            self.colour.override_path = None;
            changed = true;
        }
        if changed {
            self.colour.save();
            self.colour.recheck = true;
        }
    }
}
