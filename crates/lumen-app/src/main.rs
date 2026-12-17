#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod loader;
mod theme;
mod widgets;

use std::path::PathBuf;

/// Catalog and thumbnail cache location: $LUMEN_DATA_DIR, else the user's local app data.
fn data_dir() -> PathBuf {
    std::env::var("LUMEN_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("Lumen"))
}

/// Window size: 1400×900, or $LUMEN_WINDOW like "1600x1300" (used by screenshot tests).
fn window_size() -> [f32; 2] {
    std::env::var("LUMEN_WINDOW")
        .ok()
        .and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some([w.parse().ok()?, h.parse().ok()?])
        })
        .unwrap_or([1400.0, 900.0])
}

/// The fast graphics card, with buffers big enough for a full-size photo (the editing work
/// shares this connection).
fn gpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuSetup, WgpuSetupCreateNew};
    use lumen_develop::wgpu;
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.device_descriptor = std::sync::Arc::new(|adapter: &wgpu::Adapter| {
        let gl = adapter.get_info().backend == wgpu::Backend::Gl;
        let base = if gl { wgpu::Limits::downlevel_webgl2_defaults() } else { wgpu::Limits::default() };
        let a = adapter.limits();
        wgpu::DeviceDescriptor {
            label: Some("lumen"),
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: 8192.min(a.max_texture_dimension_2d),
                max_storage_buffer_binding_size: if gl { base.max_storage_buffer_binding_size } else { a.max_storage_buffer_binding_size },
                max_buffer_size: if gl { base.max_buffer_size } else { a.max_buffer_size },
                ..base
            },
            ..Default::default()
        }
    });
    eframe::egui_wgpu::WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() }
}

fn main() -> eframe::Result {
    let start_folder = std::env::args().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Lumen")
            .with_inner_size(window_size())
            .with_min_inner_size([640.0, 400.0]),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu_options(),
        ..Default::default()
    };
    eframe::run_native(
        "Lumen",
        options,
        Box::new(move |cc| Ok(Box::new(app::LumenApp::new(cc, data_dir(), start_folder)))),
    )
}
