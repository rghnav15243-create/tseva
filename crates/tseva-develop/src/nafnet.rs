//! AI Denoise: the NAFNet network (trained on real camera noise) run on the graphics card.
//!
//! The network is a U-Net of "NAF blocks" (layer norm, 1×1 convolutions, a 3×3 depthwise
//! convolution, a gate and channel attention). Every layer is a small WGSL kernel here; the
//! weights come from the ONNX file (read by tseva-ai) through [`set_denoise_model`].
//! The photo is processed in overlapping 1024 px tiles, blended with soft edges.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use wgpu::util::DeviceExt;

use crate::gpu::{gpu, Gpu};

const SHADER: &str = r#"
struct P { cin: u32, cout: u32, w: u32, h: u32, woff: u32, boff: u32, soff: u32, roff: u32, flags: u32, x1: u32, x2: u32, x3: u32 }
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> wts: array<f32>;
@group(0) @binding(2) var<storage, read> src: array<f32>;
@group(0) @binding(3) var<storage, read> src2: array<f32>;
@group(0) @binding(4) var<storage, read_write> aux: array<f32>;
@group(0) @binding(5) var<storage, read_write> dst: array<f32>;

const NONE: u32 = 0xffffffffu;

fn flat(id: vec3<u32>) -> u32 { return id.x + id.y * 65535u * 256u; }

// Full 3×3 convolution, zero padding. flags 1: add src2 (the network's final residual).
@compute @workgroup_size(256)
fn conv3(@builtin(global_invocation_id) id: vec3<u32>) {
    let hw = p.w * p.h;
    let i = flat(id);
    if (i >= p.cout * hw) { return; }
    let co = i / hw;
    let px = i % hw;
    let y = i32(px / p.w);
    let x = i32(px % p.w);
    var acc = wts[p.boff + co];
    for (var ci = 0u; ci < p.cin; ci++) {
        let wb = p.woff + (co * p.cin + ci) * 9u;
        let sb = ci * hw;
        for (var ky = 0; ky < 3; ky++) {
            let yy = y + ky - 1;
            if (yy < 0 || yy >= i32(p.h)) { continue; }
            for (var kx = 0; kx < 3; kx++) {
                let xx = x + kx - 1;
                if (xx < 0 || xx >= i32(p.w)) { continue; }
                acc += wts[wb + u32(ky * 3 + kx)] * src[sb + u32(yy) * p.w + u32(xx)];
            }
        }
    }
    if ((p.flags & 1u) != 0u) { acc += src2[i]; }
    dst[i] = acc;
}

// Layer norm across the channels of each pixel.
@compute @workgroup_size(256)
fn norm(@builtin(global_invocation_id) id: vec3<u32>) {
    let hw = p.w * p.h;
    let i = flat(id);
    if (i >= hw) { return; }
    var m = 0.0;
    for (var c = 0u; c < p.cin; c++) { m += src[c * hw + i]; }
    m /= f32(p.cin);
    var v = 0.0;
    for (var c = 0u; c < p.cin; c++) { let d = src[c * hw + i] - m; v += d * d; }
    let r = 1.0 / sqrt(v / f32(p.cin) + 1e-6);
    for (var c = 0u; c < p.cin; c++) {
        dst[c * hw + i] = (src[c * hw + i] - m) * r * wts[p.woff + c] + wts[p.boff + c];
    }
}

// 1×1 convolution as a tiled matrix product: dst[m, n] = Σk W[m, k]·src[k, n]·s[k] + b[m],
// then optionally dst = src2 + dst·r[m] (the blocks' scaled residuals).
var<workgroup> As: array<f32, 1024>;
var<workgroup> Bs: array<f32, 1024>;
@compute @workgroup_size(16, 16)
fn mm(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let N = p.w * p.h;
    let M = p.cout;
    let K = p.cin;
    let n0 = wg.x * 64u;
    let m0 = wg.y * 64u;
    let t = l.y * 16u + l.x;
    var acc: array<f32, 16>;
    for (var k0 = 0u; k0 < K; k0 += 16u) {
        for (var r = 0u; r < 4u; r++) {
            let e = t + r * 256u;
            let ka = e % 16u;
            let ma = e / 16u;
            var av = 0.0;
            if (m0 + ma < M && k0 + ka < K) { av = wts[p.woff + (m0 + ma) * K + k0 + ka]; }
            As[ka * 64u + ma] = av;
            let kb = e / 64u;
            let nb = e % 64u;
            var bv = 0.0;
            if (n0 + nb < N && k0 + kb < K) {
                bv = src[(k0 + kb) * N + n0 + nb];
                if (p.soff != NONE) { bv *= aux[p.soff + k0 + kb]; }
            }
            Bs[kb * 64u + nb] = bv;
        }
        workgroupBarrier();
        for (var k = 0u; k < 16u; k++) {
            var a: array<f32, 4>;
            var b: array<f32, 4>;
            for (var j = 0u; j < 4u; j++) {
                a[j] = As[k * 64u + l.y + j * 16u];
                b[j] = Bs[k * 64u + l.x + j * 16u];
            }
            for (var i = 0u; i < 4u; i++) {
                for (var j = 0u; j < 4u; j++) {
                    acc[i * 4u + j] += a[i] * b[j];
                }
            }
        }
        workgroupBarrier();
    }
    for (var i = 0u; i < 4u; i++) {
        let m = m0 + l.y + i * 16u;
        if (m >= M) { continue; }
        var bias = 0.0;
        if (p.boff != NONE) { bias = wts[p.boff + m]; }
        for (var j = 0u; j < 4u; j++) {
            let n = n0 + l.x + j * 16u;
            if (n >= N) { continue; }
            var v = acc[i * 4u + j] + bias;
            if (p.roff != NONE) { v = src2[m * N + n] + v * wts[p.roff + m]; }
            dst[m * N + n] = v;
        }
    }
}

fn dw(ch: u32, x: i32, y: i32, hw: u32) -> f32 {
    var acc = wts[p.boff + ch];
    let wb = p.woff + ch * 9u;
    for (var ky = 0; ky < 3; ky++) {
        let yy = y + ky - 1;
        if (yy < 0 || yy >= i32(p.h)) { continue; }
        for (var kx = 0; kx < 3; kx++) {
            let xx = x + kx - 1;
            if (xx < 0 || xx >= i32(p.w)) { continue; }
            acc += wts[wb + u32(ky * 3 + kx)] * src[ch * hw + u32(yy) * p.w + u32(xx)];
        }
    }
    return acc;
}

// 3×3 depthwise convolution of 2C channels, then the gate: channel c × channel c + C.
@compute @workgroup_size(256)
fn dwgate(@builtin(global_invocation_id) id: vec3<u32>) {
    let hw = p.w * p.h;
    let i = flat(id);
    if (i >= p.cout * hw) { return; }
    let c = i / hw;
    let px = i % hw;
    let x = i32(px % p.w);
    let y = i32(px / p.w);
    dst[i] = dw(c, x, y, hw) * dw(c + p.cout, x, y, hw);
}

// The gate alone.
@compute @workgroup_size(256)
fn gate(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = p.cout * p.w * p.h;
    let i = flat(id);
    if (i >= n) { return; }
    dst[i] = src[i] * src[i + n];
}

// Mean of each channel (one workgroup per channel) into aux[c].
var<workgroup> red: array<f32, 256>;
@compute @workgroup_size(256)
fn pool(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let hw = p.w * p.h;
    let c = wg.x;
    var s = 0.0;
    for (var i = l.x; i < hw; i += 256u) { s += src[c * hw + i]; }
    red[l.x] = s;
    workgroupBarrier();
    for (var k = 128u; k > 0u; k >>= 1u) {
        if (l.x < k) { red[l.x] += red[l.x + k]; }
        workgroupBarrier();
    }
    if (l.x == 0u) { aux[c] = red[0] / f32(hw); }
}

// Channel attention: aux[soff + co] = b[co] + Σ W[co, ci]·aux[ci].
@compute @workgroup_size(64)
fn sca(@builtin(global_invocation_id) id: vec3<u32>) {
    let co = id.x;
    if (co >= p.cout) { return; }
    var acc = wts[p.boff + co];
    for (var ci = 0u; ci < p.cin; ci++) { acc += wts[p.woff + co * p.cin + ci] * aux[ci]; }
    aux[p.soff + co] = acc;
}

// 2×2 convolution with stride 2 (half size, twice the channels). w, h: the output's size.
@compute @workgroup_size(256)
fn down(@builtin(global_invocation_id) id: vec3<u32>) {
    let hw = p.w * p.h;
    let i = flat(id);
    if (i >= p.cout * hw) { return; }
    let co = i / hw;
    let px = i % hw;
    let x = px % p.w;
    let y = px / p.w;
    let sw = p.w * 2u;
    let shw = hw * 4u;
    var acc = wts[p.boff + co];
    for (var ci = 0u; ci < p.cin; ci++) {
        let wb = p.woff + (co * p.cin + ci) * 4u;
        let sb = ci * shw + (2u * y) * sw + 2u * x;
        acc += wts[wb] * src[sb] + wts[wb + 1u] * src[sb + 1u] + wts[wb + 2u] * src[sb + sw] + wts[wb + 3u] * src[sb + sw + 1u];
    }
    dst[i] = acc;
}

// Pixel shuffle (4C channels at half size → C at full size) plus the skip connection.
@compute @workgroup_size(256)
fn shuffle(@builtin(global_invocation_id) id: vec3<u32>) {
    let hw = p.w * p.h;
    let i = flat(id);
    if (i >= p.cout * hw) { return; }
    let c = i / hw;
    let px = i % hw;
    let x = px % p.w;
    let y = px / p.w;
    let hw2 = hw / 4u;
    let s = (c * 4u + (y % 2u) * 2u + (x % 2u)) * hw2 + (y / 2u) * (p.w / 2u) + x / 2u;
    dst[i] = src[s] + src2[i];
}
"#;

const NONE: u32 = u32::MAX;

/// Where the weights come from (set by the app: reading the ONNX file needs tseva-ai).
type Loader = Box<dyn Fn() -> Option<HashMap<String, Vec<f32>>> + Send + Sync>;
static LOADER: OnceLock<Loader> = OnceLock::new();
static NET: OnceLock<Option<Net>> = OnceLock::new();

/// Tells the editing engine how to load the AI Denoise model (once, at start-up).
pub fn set_denoise_model(loader: impl Fn() -> Option<HashMap<String, Vec<f32>>> + Send + Sync + 'static) {
    let _ = LOADER.set(Box::new(loader));
}

/// True when AI Denoise can run: a model is available and there's a usable graphics card.
pub fn ai_denoise_available() -> bool {
    net().is_some()
}

fn net() -> Option<&'static Net> {
    NET.get_or_init(|| {
        let g = gpu()?;
        let w = LOADER.get()?()?;
        Net::new(g, &w)
    })
    .as_ref()
}

struct Net {
    wts: wgpu::Buffer,
    offs: HashMap<String, u32>,
    layout: wgpu::BindGroupLayout,
    pipes: HashMap<&'static str, wgpu::ComputePipeline>,
    /// Blocks per encoder level, in the middle, per decoder level.
    enc: Vec<usize>,
    mid: usize,
    dec: Vec<usize>,
    /// The prepared run for the current tile size (buffers and every step).
    plan: Mutex<Option<Plan>>,
}

struct Step {
    pipe: &'static str,
    group: wgpu::BindGroup,
    groups: (u32, u32),
}

struct Plan {
    t: usize,
    input: wgpu::Buffer,
    output: wgpu::Buffer,
    staging: wgpu::Buffer,
    steps: Vec<Step>,
}

#[derive(Clone, Copy)]
struct Pm {
    cin: u32,
    cout: u32,
    w: u32,
    h: u32,
    woff: u32,
    boff: u32,
    soff: u32,
    roff: u32,
    flags: u32,
}

impl Net {
    fn new(g: &Gpu, w: &HashMap<String, Vec<f32>>) -> Option<Self> {
        let count = |prefix: &str| (0..).take_while(|j| w.contains_key(&format!("{prefix}.{j}.beta"))).count();
        let enc: Vec<usize> = (0..).map(|i| count(&format!("encoders.{i}"))).take_while(|&n| n > 0).collect();
        let dec: Vec<usize> = (0..).map(|i| count(&format!("decoders.{i}"))).take_while(|&n| n > 0).collect();
        let mid = count("middle_blks");
        if enc.len() != 4 || dec.len() != 4 || mid == 0 {
            return None;
        }
        let mut all = Vec::new();
        let mut offs = HashMap::new();
        let mut names: Vec<&String> = w.keys().collect();
        names.sort();
        for n in names {
            offs.insert(n.clone(), all.len() as u32);
            all.extend_from_slice(&w[n]);
        }
        let d = &g.device;
        let wts = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("nafnet weights"), contents: bytemuck::cast_slice(&all), usage: wgpu::BufferUsages::STORAGE });
        let entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let ro = wgpu::BufferBindingType::Storage { read_only: true };
        let rw = wgpu::BufferBindingType::Storage { read_only: false };
        let scope = d.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[entry(0, wgpu::BufferBindingType::Uniform), entry(1, ro), entry(2, ro), entry(3, ro), entry(4, rw), entry(5, rw)],
        });
        let module = d.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("nafnet"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let pl = d.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let mut pipes = HashMap::new();
        for name in ["conv3", "norm", "mm", "dwgate", "gate", "pool", "sca", "down", "shuffle"] {
            let pipe = d.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(name),
                layout: Some(&pl),
                module: &module,
                entry_point: Some(name),
                compilation_options: Default::default(),
                cache: None,
            });
            pipes.insert(name, pipe);
        }
        if let Some(e) = pollster::block_on(scope.pop()) {
            eprintln!("AI Denoise unavailable: {e}");
            return None;
        }
        Some(Self { wts, offs, layout, pipes, enc, mid, dec, plan: Mutex::new(None) })
    }

    fn off(&self, name: &str) -> u32 {
        *self.offs.get(name).unwrap_or_else(|| panic!("missing weight {name}"))
    }

    /// Builds every buffer and step for tiles of t×t pixels.
    fn plan(&self, g: &Gpu, t: usize) -> Plan {
        let d = &g.device;
        let levels = 5;
        let chans = |l: usize| 32u32 << l;
        let dims = |l: usize| ((t >> l) as u32, (t >> l) as u32);
        let px = |l: usize| (t >> l) * (t >> l);
        let buf = |n: usize| g.storage(n.max(4));
        // Per level: A (block in/out), B, Y (scratch), T (2C), S (encoder output kept for the skip).
        let a: Vec<_> = (0..levels).map(|l| buf(chans(l) as usize * px(l))).collect();
        let b: Vec<_> = (0..levels).map(|l| buf(chans(l) as usize * px(l))).collect();
        let y: Vec<_> = (0..levels).map(|l| buf(chans(l) as usize * px(l))).collect();
        let tt: Vec<_> = (0..levels).map(|l| buf(2 * chans(l) as usize * px(l))).collect();
        let s: Vec<_> = (0..levels - 1).map(|l| buf(chans(l) as usize * px(l))).collect();
        let input = buf(3 * t * t);
        let output = buf(3 * t * t);
        let aux = buf(2048);
        let dummy = buf(4);
        let staging = d.create_buffer(&wgpu::BufferDescriptor { label: None, size: (3 * t * t * 4) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut steps = Vec::new();
        let mut step = |pipe: &'static str, pm: Pm, src: &wgpu::Buffer, src2: Option<&wgpu::Buffer>, dst: &wgpu::Buffer, groups: (u32, u32)| {
            let words = [pm.cin, pm.cout, pm.w, pm.h, pm.woff, pm.boff, pm.soff, pm.roff, pm.flags, 0, 0, 0];
            let ubuf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&words), usage: wgpu::BufferUsages::UNIFORM });
            let group = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: self.wts.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: src.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: src2.unwrap_or(&dummy).as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: aux.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: dst.as_entire_binding() },
                ],
            });
            steps.push(Step { pipe, group, groups });
        };
        let flat = |n: usize| Gpu::flat(n);
        let mmg = |m: u32, n: usize| ((n as u32).div_ceil(64), m.div_ceil(64));
        let pm = |cin: u32, cout: u32, l: usize| {
            let (w, h) = dims(l);
            Pm { cin, cout, w, h, woff: 0, boff: NONE, soff: NONE, roff: NONE, flags: 0 }
        };
        // One NAF block at level l: input `a`, output `out`, scratch b, y, tt.
        let block = |step: &mut dyn FnMut(&'static str, Pm, &wgpu::Buffer, Option<&wgpu::Buffer>, &wgpu::Buffer, (u32, u32)), name: &str, l: usize, a: &wgpu::Buffer, out: &wgpu::Buffer| {
            let c = chans(l);
            let n = px(l);
            let o = |w: &str| self.off(&format!("{name}.{w}"));
            step("norm", Pm { woff: o("norm1.weight"), boff: o("norm1.bias"), ..pm(c, c, l) }, a, None, &b[l], flat(n));
            step("mm", Pm { woff: o("conv1.weight"), boff: o("conv1.bias"), ..pm(c, 2 * c, l) }, &b[l], None, &tt[l], mmg(2 * c, n));
            step("dwgate", Pm { woff: o("conv2.weight"), boff: o("conv2.bias"), ..pm(2 * c, c, l) }, &tt[l], None, &b[l], flat(c as usize * n));
            step("pool", pm(c, c, l), &b[l], None, &y[l], (c, 1));
            step("sca", Pm { woff: o("sca.1.weight"), boff: o("sca.1.bias"), soff: c, ..pm(c, c, l) }, &dummy, None, &y[l], (c.div_ceil(64), 1));
            step("mm", Pm { woff: o("conv3.weight"), boff: o("conv3.bias"), soff: c, roff: o("beta"), ..pm(c, c, l) }, &b[l], Some(a), &y[l], mmg(c, n));
            step("norm", Pm { woff: o("norm2.weight"), boff: o("norm2.bias"), ..pm(c, c, l) }, &y[l], None, &b[l], flat(n));
            step("mm", Pm { woff: o("conv4.weight"), boff: o("conv4.bias"), ..pm(c, 2 * c, l) }, &b[l], None, &tt[l], mmg(2 * c, n));
            step("gate", pm(2 * c, c, l), &tt[l], None, &b[l], flat(c as usize * n));
            step("mm", Pm { woff: o("conv5.weight"), boff: o("conv5.bias"), roff: o("gamma"), ..pm(c, c, l) }, &b[l], Some(&y[l]), out, mmg(c, n));
        };
        let mut st = |pipe: &'static str, pm: Pm, src: &wgpu::Buffer, src2: Option<&wgpu::Buffer>, dst: &wgpu::Buffer, groups: (u32, u32)| step(pipe, pm, src, src2, dst, groups);
        st("conv3", Pm { woff: self.off("intro.weight"), boff: self.off("intro.bias"), ..pm(3, 32, 0) }, &input, None, &a[0], flat(32 * px(0)));
        for (l, &nb) in self.enc.iter().enumerate() {
            for j in 0..nb {
                let out = if j + 1 == nb { &s[l] } else { &a[l] };
                block(&mut st, &format!("encoders.{l}.{j}"), l, &a[l], out);
            }
            let (c, c2) = (chans(l), chans(l + 1));
            st("down", Pm { woff: self.off(&format!("downs.{l}.weight")), boff: self.off(&format!("downs.{l}.bias")), ..pm(c, c2, l + 1) }, &s[l], None, &a[l + 1], flat(c2 as usize * px(l + 1)));
        }
        for j in 0..self.mid {
            block(&mut st, &format!("middle_blks.{j}"), 4, &a[4], &a[4]);
        }
        for (i, &nb) in self.dec.iter().enumerate() {
            let l = 3 - i;
            let (c, c2) = (chans(l), chans(l + 1));
            st("mm", Pm { woff: self.off(&format!("ups.{i}.0.weight")), ..pm(c2, 2 * c2, l + 1) }, &a[l + 1], None, &tt[l], mmg(2 * c2, px(l + 1)));
            st("shuffle", pm(4 * c, c, l), &tt[l], Some(&s[l]), &a[l], flat(c as usize * px(l)));
            for j in 0..nb {
                block(&mut st, &format!("decoders.{i}.{j}"), l, &a[l], &a[l]);
            }
        }
        st("conv3", Pm { woff: self.off("ending.weight"), boff: self.off("ending.bias"), flags: 1, ..pm(32, 3, 0) }, &a[0], Some(&input), &output, flat(3 * px(0)));
        drop(st);
        Plan { t, input, output, staging, steps }
    }

    /// Runs the network on one t×t tile (planar RGB, 0..1, gamma-encoded).
    fn run(&self, g: &Gpu, plan: &Plan, tile: &[f32]) -> Option<Vec<f32>> {
        let scope = g.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let oom = g.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        g.queue.write_buffer(&plan.input, 0, bytemuck::cast_slice(tile));
        let mut enc = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: None });
            for s in &plan.steps {
                pass.set_pipeline(&self.pipes[s.pipe]);
                pass.set_bind_group(0, &s.group, &[]);
                pass.dispatch_workgroups(s.groups.0.max(1), s.groups.1.max(1), 1);
            }
        }
        let bytes = (3 * plan.t * plan.t * 4) as u64;
        enc.copy_buffer_to_buffer(&plan.output, 0, &plan.staging, 0, bytes);
        g.queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        plan.staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        g.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        let ok = rx.recv().unwrap_or(false);
        let failed = pollster::block_on(oom.pop()).is_some() | pollster::block_on(scope.pop()).is_some();
        if failed || !ok {
            return None;
        }
        let v = bytemuck::cast_slice(&plan.staging.slice(..).get_mapped_range().ok()?).to_vec();
        plan.staging.unmap();
        Some(v)
    }

    /// Runs one tile, preparing (or re-preparing) buffers for its size.
    fn tile(&self, g: &Gpu, t: usize, tile: &[f32]) -> Option<Vec<f32>> {
        let mut plan = self.plan.lock().ok()?;
        if plan.as_ref().is_none_or(|p| p.t != t) {
            *plan = None; // free the old buffers first
            let scope = g.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
            let p = self.plan(g, t);
            if pollster::block_on(scope.pop()).is_some() {
                return None;
            }
            *plan = Some(p);
        }
        self.run(g, plan.as_ref()?, tile)
    }
}

/// Runs the network on a planar RGB image (w×h, both multiples of 16, values 0..1).
/// Used by the parity check against the ONNX reference.
pub fn denoise_planar(rgb: &[f32], w: usize, h: usize) -> Option<Vec<f32>> {
    let n = net()?;
    let g = gpu()?;
    if w != h || w % 16 != 0 {
        return None;
    }
    n.tile(g, w, rgb)
}

/// sRGB transfer curve (the network was trained on camera JPEG-like images).
fn encode(v: f32) -> f32 {
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

fn decode(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

/// The network's input for a photo: gamma-encoded, brightened so the image's middle
/// greys sit where a camera JPEG would put them, clipped to 0..1. Returns (gain, values).
pub(crate) fn network_gain(data: &[f32]) -> f32 {
    let mut l: Vec<f32> = data.chunks_exact(3).step_by(97).map(|c| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).collect();
    let mut peak: Vec<f32> = data.chunks_exact(3).step_by(97).map(|c| c[0].max(c[1]).max(c[2])).collect();
    if l.is_empty() {
        return 1.0;
    }
    let mid = l.len() / 2;
    let med = *l.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    let top = peak.len() * 998 / 1000;
    let hi = *peak.select_nth_unstable_by(top, |a, b| a.total_cmp(b)).1;
    // Middle greys up towards a JPEG's, but not so far that real highlights clip.
    (0.18 / med.max(1e-5)).min(0.95 / hi.max(1e-5)).clamp(1.0, 16.0)
}

/// AI Denoise of a whole linear-light photo (interleaved RGB). `progress(done, total)` is
/// called after each tile. Returns the network's output (gamma-encoded, 0..1, interleaved)
/// and the gain used, or `None` when it can't run.
pub(crate) fn denoise_image(data: &[f32], w: usize, h: usize, progress: &dyn Fn(usize, usize)) -> Option<(f32, Vec<f32>)> {
    let n = net()?;
    let g = gpu()?;
    let gain = network_gain(data);
    const PAD: usize = 64;
    const OVERLAP: usize = 64;
    for t in [1024usize, 512] {
        if let Some(out) = tiles(n, g, data, w, h, gain, t, PAD, OVERLAP, progress) {
            return Some((gain, out));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn tiles(n: &Net, g: &Gpu, data: &[f32], w: usize, h: usize, gain: f32, t: usize, pad: usize, overlap: usize, progress: &dyn Fn(usize, usize)) -> Option<Vec<f32>> {
    use rayon::prelude::*;
    let (pw, ph) = (w + 2 * pad, h + 2 * pad);
    let t = t.min(pw.max(ph).next_multiple_of(16));
    let step = t - overlap;
    let starts = |len: usize| -> Vec<usize> {
        if len <= t {
            return vec![0];
        }
        let mut v: Vec<usize> = (0..).map(|i| i * step).take_while(|&s| s + t < len).collect();
        v.push(len - t);
        v
    };
    let (xs, ys) = (starts(pw), starts(ph));
    let total = xs.len() * ys.len();
    // Mirror the edges so tiles at the border see plausible content.
    let refl = |i: isize, len: usize| -> usize {
        let len = len as isize;
        let mut i = i;
        if i < 0 {
            i = -i;
        }
        if i >= len {
            i = 2 * len - 2 - i;
        }
        i.clamp(0, len - 1) as usize
    };
    let mut acc = vec![0f32; w * h * 3];
    let mut wsum = vec![0f32; w * h];
    // Tile weight: zero in the outer 16 px (padding effects), ramping to 1 over the overlap.
    let ramp = |d: usize| ((d as f32 - 16.0) / (overlap as f32 / 2.0 - 16.0)).clamp(0.001, 1.0);
    let mut done = 0;
    for &ty in &ys {
        for &tx in &xs {
            let mut tile = vec![0f32; 3 * t * t];
            let tt = t * t;
            // Fill planar tile (rows in parallel).
            let rows: Vec<Vec<[f32; 3]>> = (0..t)
                .into_par_iter()
                .map(|yy| {
                    let sy = refl(ty as isize + yy as isize - pad as isize, h);
                    (0..t)
                        .map(|xx| {
                            let sx = refl(tx as isize + xx as isize - pad as isize, w);
                            let i = (sy * w + sx) * 3;
                            [0, 1, 2].map(|c| encode((data[i + c] * gain).clamp(0.0, 1.0)))
                        })
                        .collect()
                })
                .collect();
            for (yy, row) in rows.iter().enumerate() {
                for (xx, v) in row.iter().enumerate() {
                    for c in 0..3 {
                        tile[c * tt + yy * t + xx] = v[c];
                    }
                }
            }
            let out = n.tile(g, t, &tile)?;
            for yy in 0..t {
                let py = ty + yy;
                if py < pad || py >= pad + h {
                    continue;
                }
                let wy = if ys.len() == 1 { 1.0 } else { ramp(yy.min(t - 1 - yy)) };
                let oy = py - pad;
                for xx in 0..t {
                    let px = tx + xx;
                    if px < pad || px >= pad + w {
                        continue;
                    }
                    let wx = if xs.len() == 1 { 1.0 } else { ramp(xx.min(t - 1 - xx)) };
                    let wt = wx * wy;
                    let o = oy * w + (px - pad);
                    for c in 0..3 {
                        acc[o * 3 + c] += out[c * tt + yy * t + xx] * wt;
                    }
                    wsum[o] += wt;
                }
            }
            done += 1;
            progress(done, total);
        }
    }
    acc.par_chunks_mut(3).zip(wsum.par_iter()).for_each(|(px, &s)| {
        for v in px {
            *v = (*v / s.max(1e-6)).clamp(0.0, 1.0);
        }
    });
    Some(acc)
}

/// Back to linear light, mixed with the original by `amount` (0..1). Where the original was
/// brighter than the network could see (clipped by the gain), the original is kept.
pub(crate) fn mix(orig: &mut [f32], net_out: &[f32], gain: f32, amount: f32) {
    use rayon::prelude::*;
    orig.par_chunks_mut(3).zip(net_out.par_chunks(3)).for_each(|(o, d)| {
        let peak = o[0].max(o[1]).max(o[2]) * gain;
        let keep = ((peak - 0.9) / 0.08).clamp(0.0, 1.0);
        // Amount 50 removes about three quarters of the noise (like Lightroom's default).
        let a = (1.0 - (1.0 - amount) * (1.0 - amount)) * (1.0 - keep);
        for c in 0..3 {
            let den = decode(d[c]) / gain;
            o[c] += (den - o[c]) * a;
        }
    });
}
