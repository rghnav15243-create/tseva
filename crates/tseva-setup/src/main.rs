//! TSEVA installer. One exe: the app's files are appended after the program itself
//! (see `payload`), so no installer toolkit is needed.
//!
//! - `tseva-setup --pack <folder> <out.exe>` writes an installer holding every file in <folder>.
//! - Run normally: a small window installs per user (no admin) into
//!   %LOCALAPPDATA%\Programs\Tseva, adds Start menu (and optionally desktop) shortcuts and an
//!   entry in Windows' Installed apps.
//! - `--uninstall` (the copy saved as uninstall.exe) removes all of that. Catalogs, previews and
//!   settings in the user's data folder are kept.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod payload;
mod system;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};

pub const APP: &str = "TSEVA";
pub const TAGLINE: &str = "Tone · Saturation · Exposure · Vision · Adjustment";
pub const APP_EXE: &str = "tseva.exe";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const ACCENT: Color32 = Color32::from_rgb(10, 132, 255);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--pack") {
        let (Some(dir), Some(out)) = (args.get(2), args.get(3)) else {
            eprintln!("usage: tseva-setup --pack <folder> <out.exe>");
            std::process::exit(2);
        };
        match payload::pack(Path::new(dir), Path::new(out)) {
            Ok(n) => println!("packed {n} files into {out}"),
            Err(e) => {
                eprintln!("pack failed: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("--uninstall") {
        system::uninstall(args.iter().any(|a| a == "--quiet"));
        return;
    }
    run_installer();
}

#[derive(Clone, PartialEq)]
enum Stage {
    Ready,
    Installing,
    Done,
    Failed(String),
}

struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    stage: Mutex<Stage>,
}

struct Setup {
    dir: PathBuf,
    desktop: bool,
    /// The Magnets extension.
    magnets: bool,
    launch: bool,
    progress: Arc<Progress>,
    icon: Option<egui::TextureHandle>,
    payload: Option<payload::Payload>,
    /// Test only: $TSEVA_SETUP_SCREENSHOT saves the window as a PNG and closes.
    frames: u32,
}

fn icon_image() -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(include_bytes!("../../../assets/tseva-256.png")).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}

fn run_installer() {
    let payload = payload::Payload::open_self().ok();
    let mut viewport = egui::ViewportBuilder::default().with_title(format!("Install {APP}")).with_inner_size([560.0, 400.0]).with_resizable(false).with_maximize_button(false);
    if let Some((rgba, width, height)) = icon_image() {
        viewport = viewport.with_icon(egui::IconData { rgba, width, height });
    }
    let options = eframe::NativeOptions { viewport, centered: true, ..Default::default() };
    let _ = eframe::run_native(
        &format!("{APP} Setup"),
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            let icon = icon_image().map(|(rgba, w, h)| {
                cc.egui_ctx.load_texture("icon", egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba), egui::TextureOptions::LINEAR)
            });
            Ok(Box::new(Setup {
                dir: system::default_dir(),
                desktop: true,
                magnets: true,
                launch: true,
                progress: Arc::new(Progress { done: AtomicU64::new(0), total: AtomicU64::new(1), stage: Mutex::new(Stage::Ready) }),
                icon,
                payload,
                frames: 0,
            }))
        }),
    );
}

impl Setup {
    fn start(&mut self) {
        let Some(payload) = self.payload.clone() else { return };
        let progress = self.progress.clone();
        let (dir, desktop, magnets) = (self.dir.clone(), self.desktop, self.magnets);
        *progress.stage.lock().unwrap() = Stage::Installing;
        std::thread::spawn(move || {
            progress.total.store(payload.total_bytes().max(1), Ordering::Relaxed);
            let result = system::install(&payload, &dir, desktop, magnets, &|n| {
                progress.done.fetch_add(n, Ordering::Relaxed);
            });
            *progress.stage.lock().unwrap() = match result {
                Ok(()) => Stage::Done,
                Err(e) => Stage::Failed(e),
            };
        });
    }
}

impl eframe::App for Setup {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        let stage = self.progress.stage.lock().unwrap().clone();
        if let Ok(out) = std::env::var("TSEVA_SETUP_SCREENSHOT") {
            self.frames += 1;
            ctx.request_repaint();
            if self.frames == 8 {
                let ctx2 = ctx.clone();
                ctx.request_screenshot(move |img| {
                    let [w, h] = img.resolution();
                    let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                    if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                        let _ = buf.save(&out);
                    }
                    ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx2.request_repaint();
                });
            }
        }
        if stage == Stage::Installing {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::from_rgb(28, 28, 30)).inner_margin(28)).show(root, |ui| {
            ui.horizontal(|ui| {
                if let Some(t) = &self.icon {
                    ui.add(egui::Image::new(t).fit_to_exact_size(egui::vec2(72.0, 72.0)));
                }
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.add_space(10.0);
                    ui.label(RichText::new(APP).size(26.0).strong().color(Color32::WHITE));
                    ui.label(RichText::new(format!("{TAGLINE}\nFree photo organiser and editor, version {VERSION}")).size(13.0).color(Color32::from_gray(150)));
                });
            });
            ui.add_space(22.0);
            if self.payload.is_none() {
                ui.label(RichText::new("This installer is damaged or incomplete. Download it again.").color(Color32::from_rgb(255, 120, 100)));
                return;
            }
            match &stage {
                Stage::Ready => {
                    ui.label(RichText::new("Install location").size(12.0).color(Color32::from_gray(150)));
                    ui.horizontal(|ui| {
                        let path = self.dir.display().to_string();
                        ui.allocate_ui_with_layout(egui::vec2(400.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(400.0);
                            ui.add(egui::Label::new(RichText::new(path).size(13.0)).truncate());
                        });
                        if ui.button("Change…").clicked() {
                            if let Some(d) = rfd::FileDialog::new().set_directory(&self.dir).pick_folder() {
                                self.dir = if d.ends_with(APP) { d } else { d.join(APP) };
                            }
                        }
                    });
                    ui.add_space(10.0);
                    ui.checkbox(&mut self.desktop, "Add a desktop shortcut");
                    ui.checkbox(&mut self.magnets, "Magnets extension: design and print photo magnets")
                        .on_hover_text("You can add or remove it later in TSEVA: About TSEVA > Extensions");
                    ui.checkbox(&mut self.launch, format!("Open {APP} when done"));
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("Installs for your Windows account only; no administrator rights needed. Size: {} MB.", self.payload.as_ref().map_or(0, |p| p.total_bytes() / 1_000_000))).size(12.0).color(Color32::from_gray(130)));
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                        let b = egui::Button::new(RichText::new("Install").size(14.0).color(Color32::WHITE)).fill(ACCENT).min_size(egui::vec2(110.0, 30.0));
                        if ui.add(b).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            self.start();
                        }
                    });
                }
                Stage::Installing => {
                    let done = self.progress.done.load(Ordering::Relaxed) as f32;
                    let total = self.progress.total.load(Ordering::Relaxed) as f32;
                    ui.label(RichText::new(format!("Installing {APP}…")).size(14.0));
                    ui.add_space(8.0);
                    ui.add(egui::ProgressBar::new(done / total).fill(ACCENT).desired_height(8.0));
                }
                Stage::Done => {
                    ui.label(RichText::new(format!("{APP} is installed.")).size(16.0).color(Color32::WHITE));
                    ui.add_space(4.0);
                    ui.label(RichText::new("Find it in the Start menu. Remove it any time from Settings > Apps > Installed apps.").size(12.0).color(Color32::from_gray(150)));
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                        let label = if self.launch { format!("Open {APP}") } else { "Close".to_string() };
                        let b = egui::Button::new(RichText::new(label).size(14.0).color(Color32::WHITE)).fill(ACCENT).min_size(egui::vec2(110.0, 30.0));
                        if ui.add(b).clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            if self.launch {
                                let _ = std::process::Command::new(self.dir.join(APP_EXE)).current_dir(&self.dir).spawn();
                            }
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                }
                Stage::Failed(e) => {
                    ui.label(RichText::new("The installation did not finish.").size(15.0).color(Color32::from_rgb(255, 120, 100)));
                    ui.add_space(4.0);
                    ui.label(RichText::new(e).size(12.0).color(Color32::from_gray(170)));
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Max), |ui| {
                        if ui.button("Try Again").clicked() {
                            self.progress.done.store(0, Ordering::Relaxed);
                            *self.progress.stage.lock().unwrap() = Stage::Ready;
                        }
                    });
                }
            }
        });
    }
}
