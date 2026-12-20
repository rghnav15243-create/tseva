//! The heavy, whole-photo steps on the graphics card: the blurs behind sharpening and
//! Texture, and the wavelet noise reduction (brightness and colour).
//!
//! Each function returns `None` when the GPU can't do it (no usable card, the photo is too
//! big for its buffers, or any error), and the caller then does the same work on the CPU.
//! Results match the CPU's to float rounding. `TSEVA_GPU=0` turns the GPU off.
//! The per-pixel colour work stays on the CPU: it's already ~80 ms for a 33 MP photo.

use std::sync::{Arc, OnceLock};
use wgpu::util::DeviceExt;

/// Photos smaller than this aren't worth the trip to the card.
pub(crate) const MIN_PIXELS: usize = 1_000_000;

const SHADER_A: &str = r#"
struct P { w: u32, h: u32, step: u32, r: u32, t2: array<vec4<f32>, 3> }
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> src: array<f32>;
@group(0) @binding(2) var<storage, read_write> dst: array<f32>;

// Box blur along a row: one thread per row, running sum (window [x - r, x + r], clamped).
@compute @workgroup_size(64)
fn blur_h(@builtin(global_invocation_id) id: vec3<u32>) {
    let y = id.x;
    if (y >= p.h) { return; }
    let w = p.w; let r = p.r; let base = y * w;
    var sum = 0.0;
    for (var x = 0u; x <= min(r, w - 1u); x++) { sum += src[base + x]; }
    for (var x = 0u; x < w; x++) {
        let a = select(0u, x - r, x >= r);
        let b = min(x + r, w - 1u);
        dst[base + x] = sum / f32(b - a + 1u);
        if (b + 1u < w) { sum += src[base + b + 1u]; }
        if (x >= r) { sum -= src[base + a]; }
    }
}

// The same down a column: one thread per column (neighbouring threads read neighbouring memory).
@compute @workgroup_size(64)
fn blur_v(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    if (x >= p.w) { return; }
    let w = p.w; let h = p.h; let r = p.r;
    var sum = 0.0;
    for (var y = 0u; y <= min(r, h - 1u); y++) { sum += src[y * w + x]; }
    for (var y = 0u; y < h; y++) {
        let a = select(0u, y - r, y >= r);
        let b = min(y + r, h - 1u);
        dst[y * w + x] = sum / f32(b - a + 1u);
        if (b + 1u < h) { sum += src[(b + 1u) * w + x]; }
        if (y >= r) { sum -= src[a * w + x]; }
    }
}

const K = array<f32, 5>(0.0625, 0.25, 0.375, 0.25, 0.0625);

// À trous smoothing: 1-4-6-4-1 with holes of `step`, edges clamped.
@compute @workgroup_size(16, 16)
fn atrous_h(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w || id.y >= p.h) { return; }
    let s = i32(p.step); let last = i32(p.w) - 1;
    var acc = 0.0;
    for (var k = 0; k < 5; k++) {
        let x = clamp(i32(id.x) + (k - 2) * s, 0, last);
        acc += K[k] * src[id.y * p.w + u32(x)];
    }
    dst[id.y * p.w + id.x] = acc;
}

@compute @workgroup_size(16, 16)
fn atrous_v(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w || id.y >= p.h) { return; }
    let s = i32(p.step); let last = i32(p.h) - 1;
    var acc = 0.0;
    for (var k = 0; k < 5; k++) {
        let y = clamp(i32(id.y) + (k - 2) * s, 0, last);
        acc += K[k] * src[u32(y) * p.w + id.x];
    }
    dst[id.y * p.w + id.x] = acc;
}

// dst += src (the coarsest layer back onto the kept detail).
@compute @workgroup_size(256)
fn add(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x + id.y * 65535u * 256u;
    if (i >= p.w * p.h) { return; }
    dst[i] += src[i];
}
"#;

const SHADER_B: &str = r#"
struct P { w: u32, h: u32, step: u32, r: u32, t2: array<vec4<f32>, 3> }
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> c: array<f32>;
@group(0) @binding(2) var<storage, read> next: array<f32>;
@group(0) @binding(3) var<storage, read> guide: array<f32>;
@group(0) @binding(4) var<storage, read_write> acc: array<f32>;

// One layer's detail (c − next), noise shrunk away (garrote), added to the result.
@compute @workgroup_size(256)
fn shrink(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x + id.y * 65535u * 256u;
    if (i >= p.w * p.h) { return; }
    let d = c[i] - next[i];
    let b = min(u32(max(guide[i] * 10.0, 0.0)), 11u);
    let tt = p.t2[b / 4u][b % 4u];
    let d2 = d * d;
    if (d2 > tt) { acc[i] += d * (1.0 - tt / d2); }
}
"#;

pub(crate) struct Gpu {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    layout_a: wgpu::BindGroupLayout,
    layout_b: wgpu::BindGroupLayout,
    blur_h: wgpu::ComputePipeline,
    blur_v: wgpu::ComputePipeline,
    atrous_h: wgpu::ComputePipeline,
    atrous_v: wgpu::ComputePipeline,
    add: wgpu::ComputePipeline,
    shrink: wgpu::ComputePipeline,
    max_bytes: u64,
    pub(crate) name: String,
}

static G: OnceLock<Option<Gpu>> = OnceLock::new();

const NVIDIA: u32 = 0x10DE;
const AMD: u32 = 0x1002;
const INTEL: u32 = 0x8086;

/// How good a graphics card and driver path is for this app; higher is better, `None` = never.
///
/// A dedicated card beats an integrated one (hybrid laptops: NVIDIA Optimus, AMD switchable
/// graphics). Per vendor, the backend with the better driver and shader compiler wins: Vulkan on
/// NVIDIA, AMD and Intel Arc; DirectX 12 on Intel integrated graphics, whose Vulkan driver is the
/// less tested path. OpenGL is the last resort. `TSEVA_GPU_BACKEND=vulkan|dx12|gl` and
/// `TSEVA_GPU_NAME=<part of the card's name>` override the choice.
pub fn adapter_score(info: &wgpu::AdapterInfo) -> Option<i32> {
    use wgpu::{Backend, DeviceType};
    if info.device_type == DeviceType::Cpu {
        return None; // a software renderer is slower than our own CPU code
    }
    let mut score = match info.device_type {
        DeviceType::DiscreteGpu => 3000,
        DeviceType::IntegratedGpu => 2000,
        DeviceType::VirtualGpu => 1000,
        _ => 500,
    };
    let integrated = info.device_type == DeviceType::IntegratedGpu;
    score += match (info.vendor, info.backend) {
        (INTEL, Backend::Dx12) if integrated => 30,
        (INTEL, Backend::Vulkan) if integrated => 20,
        (NVIDIA | AMD | INTEL, Backend::Vulkan) => 30,
        (_, Backend::Dx12) => 20,
        (_, Backend::Vulkan) => 25,
        (_, Backend::Metal) => 30,
        _ => 0, // GL
    };
    if let Ok(want) = std::env::var("TSEVA_GPU_BACKEND") {
        let hit = match want.to_ascii_lowercase().as_str() {
            "vulkan" | "vk" => info.backend == Backend::Vulkan,
            "dx12" | "d3d12" | "directx" => info.backend == Backend::Dx12,
            "gl" | "opengl" => info.backend == Backend::Gl,
            _ => false,
        };
        if hit {
            score += 10_000;
        }
    }
    if let Ok(want) = std::env::var("TSEVA_GPU_NAME") {
        if !want.is_empty() && info.name.to_lowercase().contains(&want.to_lowercase()) {
            score += 20_000;
        }
    }
    Some(score)
}

/// The best of `adapters` by [`adapter_score`] that `usable` accepts (e.g. can draw to the window).
pub fn pick_adapter(adapters: &[wgpu::Adapter], usable: impl Fn(&wgpu::Adapter) -> bool) -> Option<wgpu::Adapter> {
    adapters.iter().filter(|a| usable(a)).filter_map(|a| adapter_score(&a.get_info()).map(|s| (s, a))).max_by_key(|(s, _)| *s).map(|(_, a)| a.clone())
}

/// Shares an existing GPU connection (the app's window's) for the editing work, instead of
/// opening a second one. Call before any editing; a later call has no effect.
pub fn use_gpu(device: wgpu::Device, queue: wgpu::Queue, name: String) {
    let off = std::env::var("TSEVA_GPU").is_ok_and(|v| v == "0");
    let _ = G.set(if off { None } else { std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || Gpu::from_device(device, queue, name))).ok().flatten() });
}

/// The graphics card, set up on first use; `None` if there's none (or TSEVA_GPU=0).
pub(crate) fn gpu() -> Option<&'static Gpu> {
    G.get_or_init(|| {
        if std::env::var("TSEVA_GPU").is_ok_and(|v| v == "0") {
            return None;
        }
        // A driver that misbehaves must not take the app down: any panic here means "no GPU".
        let g = std::panic::catch_unwind(Gpu::new).ok().flatten();
        if std::env::var_os("TSEVA_TIMING").is_some() {
            eprintln!("  compute GPU: {}", g.as_ref().map_or("none (CPU)", |g| g.name.as_str()));
        }
        g
    })
    .as_ref()
}

/// The card's name, or None when editing runs on the CPU.
pub fn compute_gpu_name() -> Option<String> {
    gpu().map(|g| g.name.clone())
}

/// The shared graphics device, its queue and the largest buffer it takes (bytes), for compute
/// work outside this crate (the AI models). `None` when there's no usable card or TSEVA_GPU=0.
pub fn compute_device() -> Option<(&'static wgpu::Device, &'static wgpu::Queue, u64)> {
    gpu().map(|g| (&g.device, &g.queue, g.max_bytes))
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

impl Gpu {
    fn new() -> Option<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::PRIMARY, ..wgpu::InstanceDescriptor::new_without_display_handle() });
        let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::PRIMARY));
        let adapter = pick_adapter(&adapters, |_| true)?;
        let info = adapter.get_info();
        let lim = adapter.limits();
        let required_limits = wgpu::Limits {
            max_storage_buffer_binding_size: lim.max_storage_buffer_binding_size,
            max_buffer_size: lim.max_buffer_size,
            max_storage_buffers_per_shader_stage: 8.min(lim.max_storage_buffers_per_shader_stage),
            ..wgpu::Limits::downlevel_defaults()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("tseva compute"), required_limits, ..Default::default() })).ok()?;
        // Errors are caught per job (error scopes); anything else is just logged, never a crash.
        device.on_uncaptured_error(Arc::new(|e| eprintln!("GPU error: {e}")));
        Self::from_device(device, queue, info.name)
    }

    fn from_device(device: wgpu::Device, queue: wgpu::Queue, name: String) -> Option<Self> {
        let lim = device.limits();
        // OpenGL-level devices have no compute storage buffers: edit on the CPU, quietly.
        if lim.max_storage_buffers_per_shader_stage < 4 || lim.max_compute_workgroup_size_x < 256 {
            return None;
        }
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let layout_a = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[uniform, storage_entry(1, true), storage_entry(2, false)] });
        let layout_b = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[uniform, storage_entry(1, true), storage_entry(2, true), storage_entry(3, true), storage_entry(4, false)],
        });
        let module_a = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(SHADER_A.into()) });
        let module_b = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(SHADER_B.into()) });
        let pl = |l: &wgpu::BindGroupLayout| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(l)], immediate_size: 0 });
        let (pla, plb) = (pl(&layout_a), pl(&layout_b));
        let pipe = |layout: &wgpu::PipelineLayout, module: &wgpu::ShaderModule, entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(layout),
                module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let g = Self {
            blur_h: pipe(&pla, &module_a, "blur_h"),
            blur_v: pipe(&pla, &module_a, "blur_v"),
            atrous_h: pipe(&pla, &module_a, "atrous_h"),
            atrous_v: pipe(&pla, &module_a, "atrous_v"),
            add: pipe(&pla, &module_a, "add"),
            shrink: pipe(&plb, &module_b, "shrink"),
            max_bytes: lim.max_storage_buffer_binding_size.min(lim.max_buffer_size),
            name,
            device,
            queue,
            layout_a,
            layout_b,
        };
        if pollster::block_on(scope.pop()).is_some() {
            return None;
        }
        Some(g)
    }

    fn params(&self, w: usize, h: usize, step: u32, r: u32, t2: &[f32; 12]) -> wgpu::Buffer {
        let mut bytes = Vec::with_capacity(64);
        for v in [w as u32, h as u32, step, r] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        for v in t2 {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: &bytes, usage: wgpu::BufferUsages::UNIFORM })
    }

    pub(crate) fn storage(&self, n: usize) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (n * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub(crate) fn upload(&self, data: &[f32]) -> wgpu::Buffer {
        self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        })
    }

    fn group_a(&self, p: &wgpu::Buffer, src: &wgpu::Buffer, dst: &wgpu::Buffer) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout_a,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: p.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: src.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: dst.as_entire_binding() },
            ],
        })
    }

    /// Runs `record` (which adds compute passes), copies `result` back and returns it.
    fn run(&self, n: usize, result: impl FnOnce(&mut wgpu::CommandEncoder) -> wgpu::Buffer) -> Option<Vec<f32>> {
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        let out = result(&mut enc);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (n * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(&out, 0, &staging, 0, (n * 4) as u64);
        self.queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let mapped_ok = rx.recv().unwrap_or(false);
        let failed = pollster::block_on(oom.pop()).is_some() | pollster::block_on(scope.pop()).is_some();
        if failed || !mapped_ok {
            return None;
        }
        let view = staging.slice(..).get_mapped_range().ok()?;
        let v: Vec<f32> = bytemuck::cast_slice(&view).to_vec();
        drop(view);
        staging.unmap();
        Some(v)
    }

    fn fits(&self, n: usize) -> bool {
        n >= 1 && (n as u64) * 4 <= self.max_bytes
    }

    fn pass(enc: &mut wgpu::CommandEncoder, pipe: &wgpu::ComputePipeline, group: &wgpu::BindGroup, x: u32, y: u32) {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, group, &[]);
        pass.dispatch_workgroups(x.max(1), y.max(1), 1);
    }

    /// Workgroups for a flat pass over `n` pixels (256 per group, rows of 65535 groups).
    pub(crate) fn flat(n: usize) -> (u32, u32) {
        let groups = n.div_ceil(256) as u32;
        (groups.min(65535), groups.div_ceil(65535))
    }

    /// Box blur twice (≈ Gaussian) of radius `r`, like the CPU `blur`.
    pub(crate) fn blur(&self, data: &[f32], w: usize, h: usize, r: usize) -> Option<Vec<f32>> {
        let n = w * h;
        if !self.fits(n) {
            return None;
        }
        let a = self.upload(data);
        let b = self.storage(n);
        let p = self.params(w, h, 1, r as u32, &[0.0; 12]);
        let ab = self.group_a(&p, &a, &b);
        let ba = self.group_a(&p, &b, &a);
        self.run(n, |enc| {
            for _ in 0..2 {
                Self::pass(enc, &self.blur_h, &ab, (h as u32).div_ceil(64), 1);
                Self::pass(enc, &self.blur_v, &ba, (w as u32).div_ceil(64), 1);
            }
            a
        })
    }

    /// The wavelet noise reduction of `denoise::denoise`: `t2[j]` are layer j's squared
    /// thresholds per brightness bin; bins from `guide` if given, else the smoothed layer.
    pub(crate) fn denoise(&self, chan: &[f32], guide: Option<&[f32]>, w: usize, h: usize, t2: &[[f32; 12]]) -> Option<Vec<f32>> {
        let n = w * h;
        if !self.fits(n) {
            return None;
        }
        let mut c = self.upload(chan);
        let mut next = self.storage(n);
        let tmp = self.storage(n);
        let acc = self.storage(n);
        let guide = guide.map(|g| self.upload(g));
        let (fx, fy) = Self::flat(n);
        let (gx, gy) = ((w as u32).div_ceil(16), (h as u32).div_ceil(16));
        self.run(n, |enc| {
            enc.clear_buffer(&acc, 0, None);
            for (j, t) in t2.iter().enumerate() {
                let p = self.params(w, h, 1 << j, 0, t);
                Self::pass(enc, &self.atrous_h, &self.group_a(&p, &c, &tmp), gx, gy);
                Self::pass(enc, &self.atrous_v, &self.group_a(&p, &tmp, &next), gx, gy);
                let g = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &self.layout_b,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: p.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 1, resource: c.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 2, resource: next.as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 3, resource: guide.as_ref().unwrap_or(&next).as_entire_binding() },
                        wgpu::BindGroupEntry { binding: 4, resource: acc.as_entire_binding() },
                    ],
                });
                Self::pass(enc, &self.shrink, &g, fx, fy);
                std::mem::swap(&mut c, &mut next);
            }
            let p = self.params(w, h, 1, 0, &[0.0; 12]);
            Self::pass(enc, &self.add, &self.group_a(&p, &c, &acc), fx, fy);
            acc
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noisy(w: usize, h: usize) -> Vec<f32> {
        let mut seed = 99u32;
        (0..w * h)
            .map(|i| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let base = if (i % w) < w / 2 { 0.3 } else { 0.7 };
                base + 0.1 * (seed as f32 / u32::MAX as f32 - 0.5)
            })
            .collect()
    }

    /// The GPU gives the CPU's results (skipped on machines without a usable card).
    #[test]
    fn gpu_matches_cpu() {
        let Some(g) = gpu() else {
            eprintln!("no GPU: skipped");
            return;
        };
        let (w, h) = (1300usize, 900usize);
        let data = noisy(w, h);
        let mut cpu = data.clone();
        crate::blur_cpu(&mut cpu, w, h, 7);
        let gpu_b = g.blur(&data, w, h, 7).expect("gpu blur");
        let worst = cpu.iter().zip(&gpu_b).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        assert!(worst < 1e-3, "blur differs by {worst}");

        use crate::denoise::*;
        let guide: Vec<f32> = data.iter().map(|v| v * 0.9).collect();
        for gd in [None, Some(&guide[..])] {
            let prof = measure(&data, gd, w, h, LUMA_LEVELS);
            let (k, wts) = luma_weights(0.6, 0.5);
            let cpu = denoise_cpu(&data, gd, w, h, &prof, k, &wts);
            let gpu_d = denoise(&data, gd, w, h, &prof, k, &wts);
            let worst = cpu.iter().zip(&gpu_d).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
            assert!(worst < 1e-3, "denoise differs by {worst}");
        }
    }

    /// Timing at full photo size: `cargo test --release -p tseva-develop gpu_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn gpu_speed() {
        let Some(g) = gpu() else { return };
        let (w, h) = (7028usize, 4688usize);
        let data = noisy(w, h);
        let t = |name: &str, f: &mut dyn FnMut()| {
            f();
            let s = std::time::Instant::now();
            for _ in 0..3 {
                f();
            }
            eprintln!("{name}: {:?}", s.elapsed() / 3);
        };
        t("blur gpu", &mut || drop(g.blur(&data, w, h, 8)));
        t("blur cpu", &mut || { let mut d = data.clone(); crate::blur_cpu(&mut d, w, h, 8); });
        use crate::denoise::*;
        let prof = measure(&data[..1300 * 900], None, 1300, 900, LUMA_LEVELS);
        let (k, wts) = luma_weights(0.6, 0.5);
        t("denoise gpu", &mut || drop(denoise(&data, None, w, h, &prof, k, &wts)));
        t("denoise cpu", &mut || drop(denoise_cpu(&data, None, w, h, &prof, k, &wts)));
        t("upload+download only", &mut || drop(g.run(w * h, |_| g.upload(&data))));
    }
}
