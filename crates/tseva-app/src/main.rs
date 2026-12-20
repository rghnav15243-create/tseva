#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod crash;
mod loader;
mod theme;
mod widgets;

use std::path::PathBuf;

/// Catalog and thumbnail cache location: $TSEVA_DATA_DIR, else the user's local app data.
fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("TSEVA_DATA_DIR") {
        return PathBuf::from(d);
    }
    let local = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("."));
    let (new, old) = (local.join("TSEVA"), local.join("Lumen"));
    // The app was called Lumen before: move its catalogs, previews and settings across once.
    if !new.exists() && old.is_dir() {
        if std::fs::rename(&old, &new).is_err() {
            return old;
        }
        let list = new.join("catalogs.txt");
        if let Ok(text) = std::fs::read_to_string(&list) {
            let _ = std::fs::write(&list, text.replace(&old.to_string_lossy().to_string(), &new.to_string_lossy()));
        }
    }
    new
}

/// The window and taskbar icon.
fn icon() -> Option<eframe::egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../../../assets/tseva-256.png")).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(eframe::egui::IconData { rgba: img.into_raw(), width, height })
}

/// Window size: 1400×900, or $TSEVA_WINDOW like "1600x1300" (used by screenshot tests).
fn window_size() -> [f32; 2] {
    std::env::var("TSEVA_WINDOW")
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
    use tseva_develop::wgpu;
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    // Vulkan, DirectX 12 (Metal elsewhere) and OpenGL as the last resort; the best card and
    // driver path for each vendor is picked below.
    setup.instance_descriptor.backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY | wgpu::Backends::GL);
    setup.native_adapter_selector = Some(std::sync::Arc::new(|adapters: &[wgpu::Adapter], surface: Option<&wgpu::Surface<'_>>| {
        tseva_develop::pick_adapter(adapters, |a| surface.is_none_or(|s| a.is_surface_supported(s))).ok_or_else(|| "no usable graphics card".to_string())
    }));
    setup.device_descriptor = std::sync::Arc::new(|adapter: &wgpu::Adapter| {
        let gl = adapter.get_info().backend == wgpu::Backend::Gl;
        let base = if gl { wgpu::Limits::downlevel_webgl2_defaults() } else { wgpu::Limits::default() };
        let a = adapter.limits();
        wgpu::DeviceDescriptor {
            label: Some("tseva"),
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

/// Hybrid laptops: ask the NVIDIA (Optimus) and AMD (PowerXpress) drivers to run TSEVA on the
/// dedicated card. The drivers look these names up in the exe's export table (see build.rs).
#[cfg(windows)]
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static NvOptimusEnablement: u32 = 1;
#[cfg(windows)]
#[no_mangle]
#[used]
#[allow(non_upper_case_globals)]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

fn main() -> eframe::Result {
    crash::install(&data_dir());
    let start_folder = std::env::args().nth(1).map(PathBuf::from);
    let mut viewport = eframe::egui::ViewportBuilder::default()
            .with_title("TSEVA")
            .with_inner_size(window_size())
            .with_min_inner_size([640.0, 400.0]);
    if let Some(i) = icon() {
        viewport = viewport.with_icon(i);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu_options(),
        ..Default::default()
    };
    eframe::run_native(
        "TSEVA",
        options,
        Box::new(move |cc| Ok(Box::new(app::TsevaApp::new(cc, data_dir(), start_folder)))),
    )
}

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;
