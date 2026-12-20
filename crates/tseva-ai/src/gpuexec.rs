//! Runs an ONNX model on the graphics card, whatever the card's make (Vulkan / DirectX 12 through
//! wgpu), with the CPU as the fallback.
//!
//! tract loads the model at a fixed input size and simplifies it into a typed graph (all shapes
//! known, constants folded). This walks that graph in order and runs each node as a WGSL kernel
//! when one covers its operation (convolutions, matrix products, norms, softmax, resizes, shape
//! changes, element-wise maths). A node nothing covers runs on the CPU with tract's own code;
//! tensors cross between the card and the CPU only at such nodes. Weights stay on the card
//! between runs. The kernels are in gpuexec.wgsl.
//!
//! Any failure (no card, a missing capability, out of memory, a lost device) makes
//! [`GpuModel::run`] return `None`, and the caller runs its CPU plan instead.
//! `TSEVA_AI_GPU=0` turns this off; `TSEVA_AI_GPU_CHECK=1` compares every GPU node with the CPU's
//! result; `TSEVA_AI_GPU_PROFILE=1` times each kind of node.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tract_onnx::prelude::*;
use tract_onnx::tract_core::ops::array::{MultiBroadcastTo, Pad, PadMode, Slice, TypedConcat};
use tract_onnx::tract_core::ops::binary::TypedBinOp;
use tract_onnx::tract_core::ops::cast::Cast;
use tract_onnx::tract_core::ops::change_axes::AxisOp;
use tract_onnx::tract_core::ops::cnn::{Conv, Deconv, MaxPool, PaddingSpec};
use tract_onnx::tract_core::ops::downsample::Downsample;
use tract_onnx::tract_core::ops::einsum::EinSum;
use tract_onnx::tract_core::ops::element_wise::ElementWiseOp;
use tract_onnx::tract_core::ops::konst::Const;
use tract_onnx::tract_core::ops::nn::{CoordTransformer, DataFormat, GroupNorm, Interpolator, LayerNorm, Nearest, Resize, Softmax};
use tract_onnx::tract_core::ops::source::TypedSource;
use tract_onnx::tract_hir::internal::DimLike;
use wgpu::util::DeviceExt;

use crate::Result;

macro_rules! bail {
    ($($t:tt)*) => {
        return Err(TractError::msg(format!($($t)*)))
    };
}
macro_rules! format_err {
    ($($t:tt)*) => {
        TractError::msg(format!($($t)*))
    };
}

const SHADER: &str = include_str!("gpuexec.wgsl");

/// Why a node didn't run on the card: nothing covers it (use the CPU), or something broke.
enum Fail {
    No,
    Err(String),
}
type G<T> = std::result::Result<T, Fail>;

impl<E: std::fmt::Display> From<E> for Fail {
    fn from(e: E) -> Self {
        Fail::Err(e.to_string())
    }
}

fn no<T>() -> G<T> {
    Err(Fail::No)
}

// ---------------------------------------------------------------------------------------------
// The card

struct Pool {
    free: Mutex<HashMap<usize, Vec<wgpu::Buffer>>>,
}

struct BufInner {
    buf: Option<wgpu::Buffer>,
    len: usize,
    pool: Option<Arc<Pool>>,
}

impl Drop for BufInner {
    fn drop(&mut self) {
        if let (Some(b), Some(p)) = (self.buf.take(), &self.pool) {
            if let Ok(mut f) = p.free.lock() {
                f.entry(self.len).or_default().push(b);
            }
        }
    }
}

/// A float tensor's storage on the card; goes back to the pool when dropped.
#[derive(Clone)]
struct Buf(Arc<BufInner>);

impl Buf {
    fn raw(&self) -> &wgpu::Buffer {
        self.0.buf.as_ref().unwrap()
    }
}

struct Ctx {
    dev: &'static wgpu::Device,
    queue: &'static wgpu::Queue,
    max_bytes: u64,
    layout: wgpu::BindGroupLayout,
    pipes: HashMap<&'static str, wgpu::ComputePipeline>,
    pool: Arc<Pool>,
    dummy: wgpu::Buffer,
}

static CTX: OnceLock<Option<Ctx>> = OnceLock::new();

fn ctx() -> Option<&'static Ctx> {
    CTX.get_or_init(|| {
        if std::env::var("TSEVA_AI_GPU").is_ok_and(|v| v == "0") {
            return None;
        }
        std::panic::catch_unwind(Ctx::new).ok().flatten()
    })
    .as_ref()
}

/// True when models can run on the card (a usable card, and not switched off).
pub fn available() -> bool {
    ctx().is_some()
}

impl Ctx {
    fn new() -> Option<Self> {
        let (dev, queue, max_bytes) = tseva_develop::compute_device()?;
        if dev.limits().max_storage_buffers_per_shader_stage < 5 || dev.limits().max_compute_workgroup_storage_size < 8192 {
            return None;
        }
        let entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let ro = wgpu::BufferBindingType::Storage { read_only: true };
        let scope = dev.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, ro),
                entry(2, ro),
                entry(3, ro),
                entry(4, wgpu::BufferBindingType::Storage { read_only: false }),
            ],
        });
        let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("gpuexec"), source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let mut pipes = HashMap::new();
        for name in ["bin", "un", "copy", "pad", "bmm", "conv", "gconv", "deconv", "maxpool", "resize", "rows"] {
            let pipe = dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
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
            eprintln!("AI on the graphics card unavailable: {e}");
            return None;
        }
        let dummy = dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        Some(Self { dev, queue, max_bytes, layout, pipes, pool: Arc::new(Pool { free: Mutex::new(HashMap::new()) }), dummy })
    }

    fn wrap(&self, buf: wgpu::Buffer, len: usize, pooled: bool) -> Buf {
        Buf(Arc::new(BufInner { buf: Some(buf), len, pool: pooled.then(|| self.pool.clone()) }))
    }

    fn new_buffer(&self, len: usize) -> wgpu::Buffer {
        self.dev.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (len.max(1) * 4) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// A buffer for `len` floats (contents undefined), recycled when one of that size is free.
    fn alloc(&self, len: usize) -> G<Buf> {
        if len == 0 || (len as u64) * 4 > self.max_bytes {
            return no();
        }
        let reuse = self.pool.free.lock().ok().and_then(|mut f| f.get_mut(&len).and_then(|v| v.pop()));
        Ok(self.wrap(reuse.unwrap_or_else(|| self.new_buffer(len)), len, true))
    }

    fn upload(&self, data: &[f32], pooled: bool) -> G<Buf> {
        if data.is_empty() || (data.len() as u64) * 4 > self.max_bytes {
            return no();
        }
        let buf = self.dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
        });
        Ok(self.wrap(buf, data.len(), pooled))
    }
}

/// The settings block of one kernel call: 48 words.
struct Pm([u32; 48]);

impl Pm {
    fn new() -> Self {
        Pm([0; 48])
    }
    fn u(mut self, i: usize, v: usize) -> Self {
        self.0[i] = v as u32;
        self
    }
    fn f(mut self, i: usize, v: f32) -> Self {
        self.0[i] = v.to_bits();
        self
    }
    /// Six values (right-aligned, padded in front with `fill`) from word `base` on.
    fn six(mut self, base: usize, v: &[usize], fill: usize) -> Self {
        for k in 0..6 {
            let j = (k + v.len()) as isize - 6;
            self.0[base + k] = if j >= 0 { v[j as usize] as u32 } else { fill as u32 };
        }
        self
    }
    /// The same for strides, which may be negative.
    fn six_s(mut self, base: usize, v: &[isize]) -> Self {
        for k in 0..6 {
            let j = (k + v.len()) as isize - 6;
            self.0[base + k] = if j >= 0 { v[j as usize] as i32 as u32 } else { 0 };
        }
        self
    }
}

fn contiguous(shape: &[usize]) -> Vec<isize> {
    let mut s = vec![1isize; shape.len()];
    for k in (0..shape.len().saturating_sub(1)).rev() {
        s[k] = s[k + 1] * shape[k + 1] as isize;
    }
    s
}

/// Merges neighbouring axes that step the same way in every tensor and drops size-1 axes, so
/// the kernels index fewer axes. `None` if more than six remain.
fn collapse(dims: &[usize], strides: &[&[isize]]) -> Option<(Vec<usize>, Vec<Vec<isize>>)> {
    let mut d: Vec<usize> = Vec::new();
    let mut s: Vec<Vec<isize>> = vec![Vec::new(); strides.len()];
    for k in 0..dims.len() {
        if dims[k] == 1 {
            continue;
        }
        if let Some(last) = d.last_mut() {
            if (0..strides.len()).all(|t| *s[t].last().unwrap() == strides[t][k] * dims[k] as isize) {
                *last *= dims[k];
                for t in 0..strides.len() {
                    *s[t].last_mut().unwrap() = strides[t][k];
                }
                continue;
            }
        }
        d.push(dims[k]);
        for t in 0..strides.len() {
            s[t].push(strides[t][k]);
        }
    }
    (d.len() <= 6).then_some((d, s))
}

/// Workgroups for `n` threads of a 256-wide kernel.
fn flat_groups(n: usize) -> (u32, u32, u32) {
    let g = n.div_ceil(256) as u32;
    (g.min(65535), g.div_ceil(65535).max(1), 1)
}

// ---------------------------------------------------------------------------------------------
// The model

/// A model at fixed input shapes that runs on the graphics card when it can and otherwise on
/// the CPU (tract's optimised plan, built the first time it's needed).
pub struct Runner {
    gpu: Option<GpuModel>,
    failed: std::sync::atomic::AtomicBool,
    cpu: OnceLock<Option<crate::Plan>>,
    load_cpu: Box<dyn Fn() -> Result<crate::Plan> + Send + Sync>,
}

impl Runner {
    /// `path` and `inputs` describe the model for the card; `load_cpu` builds the CPU plan.
    pub fn new(path: &std::path::Path, inputs: &[(DatumType, &[usize])], load_cpu: impl Fn() -> Result<crate::Plan> + Send + Sync + 'static) -> Self {
        let gpu = crate::timing::time("ai gpu load", || GpuModel::load(path, inputs));
        Runner { gpu, failed: Default::default(), cpu: OnceLock::new(), load_cpu: Box::new(load_cpu) }
    }

    pub fn run(&self, inputs: TVec<TValue>) -> TractResult<TVec<TValue>> {
        if let Some(g) = &self.gpu {
            if !self.failed.load(std::sync::atomic::Ordering::Relaxed) {
                match crate::timing::time("ai gpu run", || g.run(inputs.clone())) {
                    Some(o) => return Ok(o),
                    None => self.failed.store(true, std::sync::atomic::Ordering::Relaxed),
                }
            }
        }
        let plan = self.cpu.get_or_init(|| crate::timing::time("ai cpu load", || (self.load_cpu)()).map_err(|e| eprintln!("model: {e}")).ok());
        crate::timing::time("ai cpu run", || plan.as_ref().ok_or_else(|| format_err!("model not available"))?.run(inputs))
    }
}

/// A model prepared for the card. Cheap to share; runs one at a time.
pub struct GpuModel {
    model: TypedModel,
    order: Vec<usize>,
    /// Per node: the position in `order` of its last reader (usize::MAX: it's a model output).
    last: Vec<usize>,
    is_const: Vec<bool>,
    consts: Mutex<HashMap<usize, Buf>>,
    prepared: Mutex<HashMap<(usize, usize), Buf>>,
    busy: Mutex<()>,
}

#[derive(Clone)]
struct Slot {
    shape: TVec<usize>,
    dt: DatumType,
    cpu: Option<TValue>,
    gpu: Option<Buf>,
}

impl GpuModel {
    /// Loads `path` at fixed input shapes into the form the card runs. `None` when there is no
    /// usable card, or the model can't be prepared.
    pub fn load(path: &std::path::Path, inputs: &[(DatumType, &[usize])]) -> Option<Self> {
        ctx()?;
        let mut m = tract_onnx::onnx().with_ignore_output_shapes(true).with_ignore_value_info(true).model_for_path(path).ok()?;
        for (i, (dt, shape)) in inputs.iter().enumerate() {
            m = m.with_input_fact(i, InferenceFact::dt_shape(*dt, *shape)).ok()?;
        }
        Self::new(m.into_typed().ok()?.into_decluttered().ok()?)
    }

    fn new(model: TypedModel) -> Option<Self> {
        let order = model.eval_order().ok()?;
        let n = model.nodes().len();
        let mut pos = vec![0usize; n];
        for (p, &id) in order.iter().enumerate() {
            pos[id] = p;
        }
        let mut last: Vec<usize> = (0..n).map(|id| pos[id]).collect();
        for node in model.nodes() {
            for o in &node.inputs {
                last[o.node] = last[o.node].max(pos[node.id]);
            }
        }
        for o in model.output_outlets().ok()? {
            last[o.node] = usize::MAX;
        }
        let is_const = model.nodes().iter().map(|n| n.op_is::<Const>()).collect();
        Some(Self { model, order, last, is_const, consts: Mutex::new(HashMap::new()), prepared: Mutex::new(HashMap::new()), busy: Mutex::new(()) })
    }

    /// Runs the model; `None` if the card couldn't (the caller then uses the CPU).
    pub fn run(&self, inputs: TVec<TValue>) -> Option<TVec<TValue>> {
        let cx = ctx()?;
        let _one = self.busy.lock().ok()?;
        let mut run = Run::new(self, cx);
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run.go(inputs)));
        let out = match out {
            Ok(Ok(v)) => Some(v),
            Ok(Err(e)) => {
                eprintln!("AI on the graphics card failed, using the CPU: {e}");
                None
            }
            Err(_) => None,
        };
        run.finish(out.is_some());
        out
    }

    /// How many nodes of each kind the card covers: (operation, nodes) for the nodes it can't.
    pub fn uncovered(&self) -> Vec<(String, usize)> {
        let mut c: HashMap<String, usize> = HashMap::new();
        for n in self.model.nodes() {
            if !(n.op_is::<Const>() || n.op_is::<TypedSource>() || covered_kind(&*n.op)) {
                *c.entry(n.op().name().to_string()).or_default() += 1;
            }
        }
        let mut v: Vec<_> = c.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        v
    }
}

fn covered_kind(op: &dyn TypedOp) -> bool {
    op.is::<TypedBinOp>()
        || op.is::<ElementWiseOp>()
        || op.is::<EinSum>()
        || op.is::<AxisOp>()
        || op.is::<Slice>()
        || op.is::<TypedConcat>()
        || op.is::<Pad>()
        || op.is::<MultiBroadcastTo>()
        || op.is::<Downsample>()
        || op.is::<Conv>()
        || op.is::<Deconv>()
        || op.is::<MaxPool>()
        || op.is::<Resize>()
        || op.is::<Softmax>()
        || op.is::<LayerNorm>()
        || op.is::<GroupNorm>()
        || op.is::<Cast>()
}

struct Run<'a> {
    m: &'a GpuModel,
    cx: &'static Ctx,
    enc: Option<wgpu::CommandEncoder>,
    passes: usize,
    slots: Vec<TVec<Option<Slot>>>,
    check: bool,
    profile: bool,
    stats: HashMap<String, (usize, f32, f32, f64)>,
    on_gpu: usize,
    on_cpu: HashMap<String, usize>,
    scopes: Option<(wgpu::ErrorScopeGuard, wgpu::ErrorScopeGuard)>,
}

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

impl<'a> Run<'a> {
    fn new(m: &'a GpuModel, cx: &'static Ctx) -> Self {
        let scopes = Some((cx.dev.push_error_scope(wgpu::ErrorFilter::Validation), cx.dev.push_error_scope(wgpu::ErrorFilter::OutOfMemory)));
        Run {
            m,
            cx,
            enc: None,
            passes: 0,
            slots: vec![tvec!(); m.model.nodes().len()],
            check: env_on("TSEVA_AI_GPU_CHECK"),
            profile: env_on("TSEVA_AI_GPU_PROFILE"),
            stats: HashMap::new(),
            on_gpu: 0,
            on_cpu: HashMap::new(),
            scopes,
        }
    }

    /// Ends the run: waits for the card, frees the recycled buffers and reports.
    fn finish(&mut self, ok: bool) {
        let _ = self.flush();
        let _ = self.cx.dev.poll(wgpu::PollType::wait_indefinitely());
        // Pop in reverse order of pushing; an error here only matters through `go`'s checks.
        if let Some((validation, oom)) = self.scopes.take() {
            let _ = (pollster::block_on(oom.pop()), pollster::block_on(validation.pop()));
        }
        if let Ok(mut f) = self.cx.pool.free.lock() {
            f.clear();
        }
        if crate::timing::enabled() && (ok || self.check) {
            eprintln!("  AI on the card: {} nodes, on the CPU: {:?}", self.on_gpu, self.on_cpu);
            let mut s: Vec<_> = self.stats.iter().collect();
            s.sort_by(|a, b| b.1 .3.total_cmp(&a.1 .3));
            for (name, (n, diff, mag, secs)) in s {
                if self.check {
                    eprintln!("    {name:<18} x{n:<4} max diff {diff:.2e} (values up to {mag:.2e})");
                } else {
                    eprintln!("    {name:<18} x{n:<4} {:.1} ms", secs * 1e3);
                }
            }
        }
    }

    fn go(&mut self, inputs: TVec<TValue>) -> TractResult<TVec<TValue>> {
        let m = self.m;
        let model = &m.model;
        let inlets: Vec<usize> = model.input_outlets()?.iter().map(|o| o.node).collect();
        if inputs.len() != inlets.len() {
            bail!("expected {} inputs", inlets.len());
        }
        for (p, &id) in m.order.iter().enumerate() {
            let node = model.node(id);
            let started = std::time::Instant::now();
            if let Some(i) = inlets.iter().position(|&n| n == id) {
                let t = inputs[i].clone();
                self.slots[id] = tvec!(Some(Slot { shape: t.shape().into(), dt: t.datum_type(), cpu: Some(t), gpu: None }));
            } else if let Some(c) = node.op_as::<Const>() {
                let t = c.val().clone();
                self.slots[id] = tvec!(Some(Slot { shape: t.shape().into(), dt: t.datum_type(), cpu: Some(TValue::from_const(t)), gpu: None }));
            } else {
                let name = node.op().name().to_string();
                match self.gpu_node(node) {
                    Ok(()) => {
                        self.on_gpu += 1;
                        if self.check {
                            self.compare(node, &name)?;
                        }
                    }
                    Err(Fail::Err(e)) => bail!("{name}: {e}"),
                    Err(Fail::No) => {
                        *self.on_cpu.entry(name.clone()).or_default() += 1;
                        self.cpu_node(node)?;
                    }
                }
                if self.profile {
                    self.flush()?;
                    self.cx.dev.poll(wgpu::PollType::wait_indefinitely())?;
                    let e = self.stats.entry(name).or_insert((0, 0.0, 0.0, 0.0));
                    e.0 += 1;
                    e.3 += started.elapsed().as_secs_f64();
                }
            }
            // Free what nothing reads any more.
            let mut done: Vec<usize> = node.inputs.iter().map(|o| o.node).collect();
            done.push(id);
            for n in done {
                if m.last[n] <= p && !m.is_const[n] {
                    self.slots[n] = tvec!();
                }
            }
        }
        let outs = model.output_outlets()?.to_vec();
        let mut res = tvec!();
        for o in outs {
            res.push(self.tvalue(o)?);
        }
        // Errors the card reported (a bad kernel, out of memory) invalidate everything.
        if let Some((validation, oom)) = self.scopes.take() {
            self.flush()?;
            self.cx.dev.poll(wgpu::PollType::wait_indefinitely())?;
            let o = pollster::block_on(oom.pop());
            let v = pollster::block_on(validation.pop());
            if let Some(e) = o.or(v) {
                bail!("graphics card error: {e}");
            }
        }
        Ok(res)
    }

    // --- moving data ---------------------------------------------------------------------------

    fn flush(&mut self) -> TractResult<()> {
        if let Some(enc) = self.enc.take() {
            self.cx.queue.submit([enc.finish()]);
        }
        self.passes = 0;
        Ok(())
    }

    fn download(&mut self, buf: &Buf, len: usize) -> TractResult<Vec<f32>> {
        self.flush()?;
        let cx = self.cx;
        let staging = cx.dev.create_buffer(&wgpu::BufferDescriptor { label: None, size: (len * 4) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut enc = cx.dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_buffer_to_buffer(buf.raw(), 0, &staging, 0, (len * 4) as u64);
        cx.queue.submit([enc.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        cx.dev.poll(wgpu::PollType::wait_indefinitely())?;
        if !rx.recv().unwrap_or(false) {
            bail!("reading back from the graphics card failed");
        }
        let view = staging.slice(..).get_mapped_range()?;
        let v: Vec<f32> = bytemuck::cast_slice(&view).to_vec();
        drop(view);
        staging.unmap();
        Ok(v)
    }

    /// The tensor at `o` on the CPU (downloaded from the card if needed).
    fn tvalue(&mut self, o: OutletId) -> TractResult<TValue> {
        let slot = self.slots[o.node][o.slot].clone().ok_or_else(|| format_err!("value of node {} is gone", o.node))?;
        if let Some(t) = slot.cpu {
            return Ok(t);
        }
        let buf = slot.gpu.ok_or_else(|| format_err!("empty value"))?;
        let len: usize = slot.shape.iter().product();
        let data = self.download(&buf, len)?;
        let t = Tensor::from_shape(&slot.shape, &data)?.into_tvalue();
        self.slots[o.node][o.slot].as_mut().unwrap().cpu = Some(t.clone());
        Ok(t)
    }

    /// The tensor at `o` on the card (uploaded if needed); constants stay there between runs.
    fn gbuf(&mut self, o: OutletId) -> G<Buf> {
        let slot = self.slots[o.node][o.slot].clone().ok_or(Fail::No)?;
        if slot.dt != f32::datum_type() {
            return no();
        }
        if let Some(b) = slot.gpu {
            return Ok(b);
        }
        let t = slot.cpu.ok_or(Fail::No)?;
        let buf = if self.m.is_const[o.node] {
            let cached = self.m.consts.lock().map_err(|e| e.to_string())?.get(&o.node).cloned();
            match cached {
                Some(b) => b,
                None => {
                    let b = self.cx.upload(t.try_as_plain_ram()?.as_slice::<f32>()?, false)?;
                    self.m.consts.lock().map_err(|e| e.to_string())?.insert(o.node, b.clone());
                    b
                }
            }
        } else {
            self.cx.upload(t.try_as_plain_ram()?.as_slice::<f32>()?, true)?
        };
        self.slots[o.node][o.slot].as_mut().unwrap().gpu = Some(buf.clone());
        Ok(buf)
    }

    fn shape(&self, o: OutletId) -> G<TVec<usize>> {
        Ok(self.slots[o.node][o.slot].as_ref().ok_or(Fail::No)?.shape.clone())
    }

    fn put(&mut self, node: &TypedNode, buf: Buf, shape: TVec<usize>) {
        self.slots[node.id] = tvec!(Some(Slot { shape, dt: f32::datum_type(), cpu: None, gpu: Some(buf) }));
    }

    fn out_shape(&self, node: &TypedNode) -> G<TVec<usize>> {
        if node.outputs.len() != 1 || node.outputs[0].fact.datum_type != f32::datum_type() {
            return no();
        }
        node.outputs[0].fact.shape.as_concrete().map(|s| s.into()).ok_or(Fail::No)
    }

    /// Runs `node` with tract on the CPU.
    fn cpu_node(&mut self, node: &TypedNode) -> TractResult<()> {
        let mut ins = tvec!();
        for o in &node.inputs {
            ins.push(self.tvalue(*o)?);
        }
        let outs = node.op.eval_out_of_plan(ins)?.ok_or_else(|| format_err!("{} can't run outside a plan", node.op().name()))?;
        self.slots[node.id] = outs.into_iter().map(|t| Some(Slot { shape: t.shape().into(), dt: t.datum_type(), cpu: Some(t), gpu: None })).collect();
        Ok(())
    }

    /// Check mode: runs the node again on the CPU from the same inputs and records the difference.
    fn compare(&mut self, node: &TypedNode, name: &str) -> TractResult<()> {
        let mut ins = tvec!();
        for o in &node.inputs {
            ins.push(self.tvalue(*o)?);
        }
        let want = node.op.eval_out_of_plan(ins)?.ok_or_else(|| format_err!("no CPU version"))?;
        let got = self.tvalue(OutletId::new(node.id, 0))?;
        let (a, b) = (got.to_plain_array_view::<f32>()?, want[0].cast_to::<f32>()?.into_owned());
        let b = b.to_plain_array_view::<f32>()?;
        if a.shape() != b.shape() {
            bail!("{name}: shape {:?} instead of {:?}", a.shape(), b.shape());
        }
        let mut diff = 0f32;
        let mut mag = 0f32;
        for (x, y) in a.iter().zip(b.iter()) {
            diff = diff.max((x - y).abs());
            mag = mag.max(y.abs());
        }
        if !(diff.is_finite()) || diff > 1e-3 * mag.max(1.0) {
            eprintln!("    MISMATCH {name} node {} {:?}: max diff {diff:.3e}, values up to {mag:.3e}", node.id, a.shape());
        }
        let e = self.stats.entry(name.to_string()).or_insert((0, 0.0, 0.0, 0.0));
        e.0 += 1;
        e.1 = e.1.max(diff);
        e.2 = e.2.max(mag);
        Ok(())
    }

    // --- running kernels -----------------------------------------------------------------------

    fn dispatch(&mut self, kernel: &'static str, pm: Pm, ins: [Option<&Buf>; 3], out: &Buf, groups: (u32, u32, u32)) {
        let cx = self.cx;
        let ubuf = cx.dev.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&pm.0), usage: wgpu::BufferUsages::UNIFORM });
        fn get<'b>(d: &'b wgpu::Buffer, b: Option<&'b Buf>) -> &'b wgpu::Buffer {
            b.map_or(d, |b| b.raw())
        }
        let group = cx.dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &cx.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: get(&cx.dummy, ins[0]).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: get(&cx.dummy, ins[1]).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: get(&cx.dummy, ins[2]).as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: out.raw().as_entire_binding() },
            ],
        });
        let enc = self.enc.get_or_insert_with(|| cx.dev.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None }));
        {
            let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some(kernel), timestamp_writes: None });
            pass.set_pipeline(&cx.pipes[kernel]);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(groups.0.max(1), groups.1.max(1), groups.2.max(1));
        }
        self.passes += 1;
        if self.passes >= 300 {
            let _ = self.flush();
        }
    }

    /// Strided copy of `dims` elements from `src` to `dst` (see the `copy` kernel).
    #[allow(clippy::too_many_arguments)]
    fn copy_region(&mut self, src: &Buf, soff: usize, sstr: &[isize], dst: &Buf, doff: usize, dstr: &[isize], dims: &[usize]) -> G<()> {
        let n: usize = dims.iter().product();
        let Some((d, s)) = collapse(dims, &[sstr, dstr]) else { return no() };
        let pm = Pm::new().u(0, n).u(2, soff).u(3, doff).six(8, &d, 1).six_s(14, &s[0]).six_s(26, &s[1]);
        self.dispatch("copy", pm, [Some(src), None, None], dst, flat_groups(n));
        Ok(())
    }

    fn gpu_node(&mut self, node: &TypedNode) -> G<()> {
        let op = &*node.op;
        if let Some(b) = op.downcast_ref::<TypedBinOp>() {
            return self.binary(node, b);
        }
        if op.is::<ElementWiseOp>() {
            return self.unary(node);
        }
        if let Some(e) = op.downcast_ref::<EinSum>() {
            return self.einsum(node, e);
        }
        if let Some(a) = op.downcast_ref::<AxisOp>() {
            return self.axis_op(node, a);
        }
        if let Some(s) = op.downcast_ref::<Slice>() {
            return self.slice(node, s);
        }
        if let Some(c) = op.downcast_ref::<TypedConcat>() {
            return self.concat(node, c);
        }
        if let Some(p) = op.downcast_ref::<Pad>() {
            return self.pad(node, p);
        }
        if op.is::<MultiBroadcastTo>() {
            return self.broadcast(node);
        }
        if let Some(d) = op.downcast_ref::<Downsample>() {
            return self.downsample(node, d);
        }
        if let Some(c) = op.downcast_ref::<Conv>() {
            return self.conv(node, c);
        }
        if let Some(d) = op.downcast_ref::<Deconv>() {
            return self.deconv(node, d);
        }
        if let Some(m) = op.downcast_ref::<MaxPool>() {
            return self.maxpool(node, m);
        }
        if let Some(r) = op.downcast_ref::<Resize>() {
            return self.resize(node, r);
        }
        if let Some(s) = op.downcast_ref::<Softmax>() {
            if s.axes.len() != 1 || s.quant_output_dt.is_some() || format!("{:?}", s.kind) != "Softmax" {
                return no();
            }
            return self.rows(node, s.axes[0], 0, 0.0);
        }
        if let Some(l) = op.downcast_ref::<LayerNorm>() {
            if node.inputs.len() != 1 {
                return no();
            }
            return self.rows(node, l.axis, 1, l.eps.cast_to_scalar::<f32>()?);
        }
        if let Some(g) = op.downcast_ref::<GroupNorm>() {
            return self.group_norm(node, g);
        }
        if let Some(c) = op.downcast_ref::<Cast>() {
            if c.to == f32::datum_type() && self.slots[node.inputs[0].node][node.inputs[0].slot].as_ref().is_some_and(|s| s.dt == f32::datum_type()) {
                let buf = self.gbuf(node.inputs[0])?;
                let shape = self.shape(node.inputs[0])?;
                self.put(node, buf, shape);
                return Ok(());
            }
        }
        no()
    }

    fn binary(&mut self, node: &TypedNode, b: &TypedBinOp) -> G<()> {
        let code = match &*b.0.name() {
            "Add" => 0,
            "Sub" => 1,
            "Mul" => 2,
            "Div" => 3,
            "Max" => 4,
            "Min" => 5,
            "Pow" => 6,
            _ => return no(),
        };
        let osh = self.out_shape(node)?;
        let (a, bb) = (self.gbuf(node.inputs[0])?, self.gbuf(node.inputs[1])?);
        let (ash, bsh) = (self.shape(node.inputs[0])?, self.shape(node.inputs[1])?);
        let strides = |sh: &[usize]| -> G<Vec<isize>> {
            if sh.len() > osh.len() {
                return no();
            }
            let pad = osh.len() - sh.len();
            let c = contiguous(sh);
            Ok((0..osh.len()).map(|k| if k < pad || sh[k - pad] == 1 { 0 } else { c[k - pad] }).collect())
        };
        let (sa, sb) = (strides(&ash)?, strides(&bsh)?);
        let n: usize = osh.iter().product();
        let Some((d, s)) = collapse(&osh, &[&sa, &sb]) else { return no() };
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, n).u(1, code).six(8, &d, 1).six_s(14, &s[0]).six_s(20, &s[1]);
        self.dispatch("bin", pm, [Some(&a), Some(&bb), None], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }

    fn unary(&mut self, node: &TypedNode) -> G<()> {
        let code = match &*node.op().name() {
            "GeluExact" => 0,
            "Sigmoid" => 1,
            "Neg" => 2,
            "Recip" => 3,
            "Sin" => 4,
            "Cos" => 5,
            "Sqrt" => 6,
            "Exp" => 7,
            "Tanh" => 8,
            "Abs" => 9,
            "Erf" => 10,
            "Square" => 11,
            _ => return no(),
        };
        let osh = self.out_shape(node)?;
        let a = self.gbuf(node.inputs[0])?;
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        self.dispatch("un", Pm::new().u(0, n).u(1, code), [Some(&a), None, None], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }

    fn axis_op(&mut self, node: &TypedNode, a: &AxisOp) -> G<()> {
        let osh = self.out_shape(node)?;
        let src = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        if let AxisOp::Move(from, to) = a {
            let mut perm: Vec<usize> = (0..ish.len()).collect();
            let v = perm.remove(*from);
            perm.insert(*to, v);
            let cs = contiguous(&ish);
            let sstr: Vec<isize> = perm.iter().map(|&p| cs[p]).collect();
            let n: usize = osh.iter().product();
            let out = self.cx.alloc(n)?;
            self.copy_region(&src, 0, &sstr, &out, 0, &contiguous(&osh), &osh)?;
            self.put(node, out, osh);
        } else {
            // Adding, removing and regrouping axes leave the data where it is.
            self.put(node, src, osh);
        }
        Ok(())
    }

    fn slice(&mut self, node: &TypedNode, s: &Slice) -> G<()> {
        let osh = self.out_shape(node)?;
        let src = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        let cs = contiguous(&ish);
        let start = s.start.to_usize()?;
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        self.copy_region(&src, start * cs[s.axis] as usize, &cs, &out, 0, &contiguous(&osh), &osh)?;
        self.put(node, out, osh);
        Ok(())
    }

    fn concat(&mut self, node: &TypedNode, c: &TypedConcat) -> G<()> {
        let osh = self.out_shape(node)?;
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        let ostr = contiguous(&osh);
        let mut at = 0;
        for o in node.inputs.clone() {
            let src = self.gbuf(o)?;
            let ish = self.shape(o)?;
            self.copy_region(&src, 0, &contiguous(&ish), &out, at * ostr[c.axis] as usize, &ostr, &ish)?;
            at += ish[c.axis];
        }
        self.put(node, out, osh);
        Ok(())
    }

    fn pad(&mut self, node: &TypedNode, p: &Pad) -> G<()> {
        let mode = match &p.mode {
            PadMode::Constant(_) => 0,
            PadMode::Reflect => 1,
            PadMode::Edge => 2,
        };
        let value = match &p.mode {
            PadMode::Constant(t) => t.cast_to_scalar::<f32>()?,
            _ => 0.0,
        };
        let osh = self.out_shape(node)?;
        let src = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        if osh.len() > 6 {
            return no();
        }
        let before: Vec<usize> = p.pads.iter().map(|x| x.0).collect();
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, n).u(1, mode).f(2, value).six(8, &osh, 1).six(14, &ish, 1).six(20, &before, 0);
        self.dispatch("pad", pm, [Some(&src), None, None], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }

    fn broadcast(&mut self, node: &TypedNode) -> G<()> {
        let osh = self.out_shape(node)?;
        let src = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        if ish.len() > osh.len() {
            return no();
        }
        let pad = osh.len() - ish.len();
        let c = contiguous(&ish);
        let sstr: Vec<isize> = (0..osh.len()).map(|k| if k < pad || ish[k - pad] == 1 { 0 } else { c[k - pad] }).collect();
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        self.copy_region(&src, 0, &sstr, &out, 0, &contiguous(&osh), &osh)?;
        self.put(node, out, osh);
        Ok(())
    }

    fn downsample(&mut self, node: &TypedNode, d: &Downsample) -> G<()> {
        let osh = self.out_shape(node)?;
        let src = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        let mut sstr = contiguous(&ish);
        let off: isize;
        if d.stride > 0 {
            off = d.modulo as isize * sstr[d.axis];
            sstr[d.axis] *= d.stride;
        } else if d.stride == -1 {
            off = (ish[d.axis] as isize - 1) * sstr[d.axis];
            sstr[d.axis] = -sstr[d.axis];
        } else {
            return no();
        }
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        self.copy_region(&src, off as usize, &sstr, &out, 0, &contiguous(&osh), &osh)?;
        self.put(node, out, osh);
        Ok(())
    }

    /// Softmax (mode 0) or plain normalisation (mode 1) along `axis`.
    fn rows(&mut self, node: &TypedNode, axis: usize, mode: usize, eps: f32) -> G<()> {
        let osh = self.out_shape(node)?;
        let a = self.gbuf(node.inputs[0])?;
        let ish = self.shape(node.inputs[0])?;
        let (outer, len, inner): (usize, usize, usize) = (ish[..axis].iter().product(), ish[axis], ish[axis + 1..].iter().product());
        self.rows_raw(node, a, osh, outer * inner, len, inner, mode, eps)
    }

    #[allow(clippy::too_many_arguments)]
    fn rows_raw(&mut self, node: &TypedNode, a: Buf, osh: TVec<usize>, rows: usize, len: usize, inner: usize, mode: usize, eps: f32) -> G<()> {
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, rows).u(1, len).u(2, inner).u(3, mode).f(4, eps);
        self.dispatch("rows", pm, [Some(&a), None, None], &out, ((rows as u32).min(65535), (rows as u32).div_ceil(65535).max(1), 1));
        self.put(node, out, osh);
        Ok(())
    }

    fn group_norm(&mut self, node: &TypedNode, g: &GroupNorm) -> G<()> {
        let osh = self.out_shape(node)?;
        let ish = self.shape(node.inputs[0])?;
        let rank = ish.len();
        if node.inputs.len() != 1 || g.axis != 1 || rank < 2 || g.reduced_axes.iter().copied().collect::<Vec<_>>() != (2..rank).collect::<Vec<_>>() || ish[1] % g.groups != 0 {
            return no();
        }
        let a = self.gbuf(node.inputs[0])?;
        let len = ish[1] / g.groups * ish[2..].iter().product::<usize>();
        self.rows_raw(node, a, osh, ish[0] * g.groups, len, 1, 1, g.eps.cast_to_scalar::<f32>()?)
    }

    // --- matrix products -----------------------------------------------------------------------

    fn einsum(&mut self, node: &TypedNode, e: &EinSum) -> G<()> {
        if e.q_params.is_some() || node.inputs.len() != 2 || e.operating_dt != f32::datum_type() {
            return no();
        }
        let osh = self.out_shape(node)?;
        let (ash, bsh) = (self.shape(node.inputs[0])?, self.shape(node.inputs[1])?);
        struct Ax {
            a: Option<usize>,
            b: Option<usize>,
            o: Option<usize>,
            size: usize,
        }
        let mut axes = Vec::new();
        for ax in e.axes.iter_all_axes() {
            if ax.inputs[0].len() > 1 || ax.inputs[1].len() > 1 || ax.outputs[0].len() > 1 {
                return no();
            }
            let (a, b, o) = (ax.inputs[0].first().copied(), ax.inputs[1].first().copied(), ax.outputs[0].first().copied());
            let sizes: Vec<usize> = [a.map(|i| ash[i]), b.map(|i| bsh[i]), o.map(|i| osh[i])].into_iter().flatten().collect();
            if sizes.iter().any(|s| *s != sizes[0]) {
                return no();
            }
            if sizes[0] != 1 {
                axes.push(Ax { a, b, o, size: sizes[0] });
            }
        }
        let class = |x: &Ax| match (x.a.is_some(), x.b.is_some(), x.o.is_some()) {
            (true, true, true) => Some(0),  // batch
            (true, false, true) => Some(1), // m
            (false, true, true) => Some(2), // n
            (true, true, false) => Some(3), // k
            _ => None,
        };
        let mut groups: [Vec<&Ax>; 4] = Default::default();
        for x in &axes {
            groups[class(x).ok_or(Fail::No)?].push(x);
        }
        for g in groups.iter_mut().take(3) {
            g.sort_by_key(|x| x.o);
        }
        groups[3].sort_by_key(|x| x.a);
        let size = |g: &Vec<&Ax>| g.iter().map(|x| x.size).product::<usize>();
        let (nb, m, n, k) = (size(&groups[0]), size(&groups[1]), size(&groups[2]), size(&groups[3]));
        if nb > 65535 || m * n * nb == 0 {
            return no();
        }
        let (ac, bc, oc) = (contiguous(&ash), contiguous(&bsh), contiguous(&osh));
        // The (size, stride) of a class of axes in one tensor, if they can be walked as one axis.
        let merged = |g: &Vec<&Ax>, pos: &dyn Fn(&Ax) -> Option<usize>, st: &[isize]| -> Option<isize> {
            let mut prev: Option<(usize, isize)> = None;
            for x in g {
                let s = st[pos(x)?];
                if let Some((psize, pstride)) = prev {
                    let _ = psize;
                    if pstride != s * x.size as isize {
                        return None;
                    }
                }
                prev = Some((x.size, s));
            }
            Some(prev.map_or(0, |p| p.1))
        };
        let pa = |x: &Ax| x.a;
        let pb = |x: &Ax| x.b;
        let po = |x: &Ax| x.o;
        // Each tensor either already has the layout the kernel can walk, or is copied to one.
        let a_buf = self.gbuf(node.inputs[0])?;
        let b_buf = self.gbuf(node.inputs[1])?;
        let a_direct = (merged(&groups[0], &pa, &ac), merged(&groups[1], &pa, &ac), merged(&groups[3], &pa, &ac));
        let (a_buf, a_str) = match a_direct {
            (Some(sb), Some(sm), Some(sk)) => (a_buf, (sb, sm, sk)),
            _ => {
                let list: Vec<&&Ax> = groups[0].iter().chain(&groups[1]).chain(&groups[3]).collect();
                let dims: Vec<usize> = list.iter().map(|x| x.size).collect();
                let sstr: Vec<isize> = list.iter().map(|x| ac[x.a.unwrap()]).collect();
                let tmp = self.prepare(node, 0, &a_buf, &dims, &sstr)?;
                (tmp, ((m * k) as isize, k as isize, 1))
            }
        };
        let b_direct = (merged(&groups[0], &pb, &bc), merged(&groups[3], &pb, &bc), merged(&groups[2], &pb, &bc));
        let (b_buf, b_str) = match b_direct {
            (Some(sb), Some(sk), Some(sn)) => (b_buf, (sb, sk, sn)),
            _ => {
                let list: Vec<&&Ax> = groups[0].iter().chain(&groups[3]).chain(&groups[2]).collect();
                let dims: Vec<usize> = list.iter().map(|x| x.size).collect();
                let sstr: Vec<isize> = list.iter().map(|x| bc[x.b.unwrap()]).collect();
                let tmp = self.prepare(node, 1, &b_buf, &dims, &sstr)?;
                (tmp, ((k * n) as isize, n as isize, 1))
            }
        };
        let o_direct = (merged(&groups[0], &po, &oc), merged(&groups[1], &po, &oc), merged(&groups[2], &po, &oc));
        let total: usize = osh.iter().product();
        let out = self.cx.alloc(total)?;
        let flags = (a_str.1 == 1 && a_str.2 != 1) as usize | (((b_str.1 == 1 && b_str.2 != 1) as usize) << 1);
        let call = |run: &mut Self, o: &Buf, os: (isize, isize, isize)| {
            let pm = Pm::new()
                .u(0, m)
                .u(1, n)
                .u(2, k)
                .u(5, a_str.0 as usize)
                .u(6, a_str.1 as usize)
                .u(7, a_str.2 as usize)
                .u(9, b_str.0 as usize)
                .u(10, b_str.1 as usize)
                .u(11, b_str.2 as usize)
                .u(13, os.0 as usize)
                .u(14, os.1 as usize)
                .u(15, os.2 as usize)
                .u(16, flags);
            run.dispatch("bmm", pm, [Some(&a_buf), Some(&b_buf), None], o, (n.div_ceil(64) as u32, m.div_ceil(64) as u32, nb as u32));
        };
        match o_direct {
            (Some(sb), Some(sm), Some(sn)) => call(self, &out, (sb, sm, sn)),
            _ => {
                // Compute in (batch, m, n) order, then copy into the output's layout.
                let tmp = self.cx.alloc(nb * m * n)?;
                call(self, &tmp, ((m * n) as isize, n as isize, 1));
                let list: Vec<&&Ax> = groups[0].iter().chain(&groups[1]).chain(&groups[2]).collect();
                let dims: Vec<usize> = list.iter().map(|x| x.size).collect();
                let dstr: Vec<isize> = list.iter().map(|x| oc[x.o.unwrap()]).collect();
                self.copy_region(&tmp, 0, &contiguous(&dims), &out, 0, &dstr, &dims)?;
            }
        }
        self.put(node, out, osh);
        Ok(())
    }

    /// `src` rearranged into a contiguous tensor of `dims` (constants are rearranged once).
    fn prepare(&mut self, node: &TypedNode, input: usize, src: &Buf, dims: &[usize], sstr: &[isize]) -> G<Buf> {
        let is_const = self.m.is_const[node.inputs[input].node];
        if is_const {
            if let Some(b) = self.m.prepared.lock().map_err(|e| e.to_string())?.get(&(node.id, input)) {
                return Ok(b.clone());
            }
        }
        let n: usize = dims.iter().product();
        let tmp = if is_const { self.cx.wrap(self.cx.new_buffer(n), n, false) } else { self.cx.alloc(n)? };
        self.copy_region(src, 0, sstr, &tmp, 0, &contiguous(dims), dims)?;
        if is_const {
            self.m.prepared.lock().map_err(|e| e.to_string())?.insert((node.id, input), tmp.clone());
        }
        Ok(tmp)
    }

    // --- convolutions and pooling ------------------------------------------------------------

    /// (batch, channels, height, width, channels last) of a spatial tensor.
    fn chw(shape: &[usize], format: &DataFormat) -> G<(usize, usize, usize, usize, bool)> {
        match (format, shape.len()) {
            (DataFormat::NCHW, 4) => Ok((shape[0], shape[1], shape[2], shape[3], false)),
            (DataFormat::CHW, 3) => Ok((1, shape[0], shape[1], shape[2], false)),
            (DataFormat::NHWC, 4) => Ok((shape[0], shape[3], shape[1], shape[2], true)),
            (DataFormat::HWC, 3) => Ok((1, shape[2], shape[0], shape[1], true)),
            _ => no(),
        }
    }

    fn const_data(&mut self, o: OutletId) -> G<Arc<Tensor>> {
        if !self.m.is_const[o.node] {
            return no();
        }
        self.m.model.node(o.node).op_as::<Const>().map(|c| c.val().clone()).ok_or(Fail::No)
    }

    /// The bias as `cout` floats on the card (a scalar is spread out), or none.
    fn bias(&mut self, node: &TypedNode, input: usize, cout: usize) -> G<Option<Buf>> {
        let Some(&o) = node.inputs.get(input) else { return Ok(None) };
        let t = self.const_data(o)?;
        if t.datum_type() != f32::datum_type() {
            return no();
        }
        let v = t.try_as_plain_ram()?.as_slice::<f32>()?.to_vec();
        if v.len() == cout {
            return Ok(Some(self.gbuf(o)?));
        }
        if v.len() == 1 {
            if let Some(b) = self.m.prepared.lock().map_err(|e| e.to_string())?.get(&(node.id, input)) {
                return Ok(Some(b.clone()));
            }
            let b = self.cx.upload(&vec![v[0]; cout], false)?;
            self.m.prepared.lock().map_err(|e| e.to_string())?.insert((node.id, input), b.clone());
            return Ok(Some(b));
        }
        no()
    }

    fn spec(spec: &tract_onnx::tract_core::ops::cnn::PoolSpec) -> G<([usize; 2], [usize; 2], [usize; 2], [usize; 2])> {
        if spec.kernel_shape.len() != 2 {
            return no();
        }
        let get = |v: &Option<TVec<usize>>| -> G<[usize; 2]> {
            match v {
                None => Ok([1, 1]),
                Some(v) if v.len() == 2 => Ok([v[0], v[1]]),
                _ => no(),
            }
        };
        let pads = match &spec.padding {
            PaddingSpec::Explicit(b, _) if b.len() == 2 => [b[0], b[1]],
            PaddingSpec::Valid => [0, 0],
            _ => return no(),
        };
        Ok(([spec.kernel_shape[0], spec.kernel_shape[1]], get(&spec.strides)?, pads, get(&spec.dilations)?))
    }

    fn conv(&mut self, node: &TypedNode, c: &Conv) -> G<()> {
        if c.q_params.is_some() || format!("{:?}", c.kernel_fmt) != "OIHW" || node.inputs.len() < 2 {
            return no();
        }
        let osh = self.out_shape(node)?;
        let ish = self.shape(node.inputs[0])?;
        let (nb, cin, ih, iw, last) = Self::chw(&ish, &c.pool_spec.data_format)?;
        let (_, cout, oh, ow, _) = Self::chw(&osh, &c.pool_spec.data_format)?;
        let ksh = self.shape(node.inputs[1])?;
        let ([kh, kw], [sy, sx], [py, px], [dy, dx]) = Self::spec(&c.pool_spec)?;
        if ksh.len() != 4 || ksh[0] != cout || ksh[1] * c.group != cin || ksh[2] != kh || ksh[3] != kw || (c.group != 1 && nb != 1) || nb > 65535 {
            return no();
        }
        self.const_data(node.inputs[1])?;
        let w = self.gbuf(node.inputs[1])?;
        let bias = self.bias(node, 2, cout)?;
        let mut a = self.gbuf(node.inputs[0])?;
        if last {
            // Channels-last data is turned to channels-first for the kernels, and back.
            let t = self.cx.alloc(nb * cin * ih * iw)?;
            self.copy_region(&a, 0, &[(ih * iw * cin) as isize, 1, (iw * cin) as isize, cin as isize], &t, 0, &contiguous(&[nb, cin, ih, iw]), &[nb, cin, ih, iw])?;
            a = t;
        }
        let total = nb * cout * oh * ow;
        let out = self.cx.alloc(total)?;
        let has_bias = bias.is_some() as usize;
        if c.group == 1 {
            let pm = Pm::new().u(0, cout).u(1, oh * ow).u(2, cin * kh * kw).u(3, ih).u(4, iw).u(5, ow).u(6, kh).u(7, kw).u(8, sy).u(9, sx).u(10, py).u(11, px).u(12, dy).u(13, dx).u(14, has_bias).u(15, cin * ih * iw).u(16, cout * oh * ow);
            self.dispatch("conv", pm, [Some(&a), Some(&w), bias.as_ref()], &out, ((oh * ow).div_ceil(64) as u32, cout.div_ceil(64) as u32, nb as u32));
        } else {
            let pm = Pm::new().u(0, total).u(1, cout).u(2, ksh[1]).u(3, ih).u(4, iw).u(5, oh).u(6, ow).u(7, kh).u(8, kw).u(9, sy).u(10, sx).u(11, py).u(12, px).u(13, dy).u(14, dx).u(15, has_bias).u(16, cout / c.group);
            self.dispatch("gconv", pm, [Some(&a), Some(&w), bias.as_ref()], &out, flat_groups(total));
        }
        if last {
            let t = self.cx.alloc(total)?;
            self.copy_region(&out, 0, &contiguous(&[nb, cout, oh, ow]), &t, 0, &[(oh * ow * cout) as isize, 1, (ow * cout) as isize, cout as isize], &[nb, cout, oh, ow])?;
            self.put(node, t, osh);
        } else {
            self.put(node, out, osh);
        }
        Ok(())
    }

    fn deconv(&mut self, node: &TypedNode, d: &Deconv) -> G<()> {
        if d.group != 1 || format!("{:?}", d.kernel_format) != "OIHW" || node.inputs.len() < 2 {
            return no();
        }
        let osh = self.out_shape(node)?;
        let ish = self.shape(node.inputs[0])?;
        let (nb, cin, ih, iw, last) = Self::chw(&ish, &d.pool_spec.data_format)?;
        let (_, cout, oh, ow, _) = Self::chw(&osh, &d.pool_spec.data_format)?;
        if nb != 1 || last {
            return no();
        }
        let ksh = self.shape(node.inputs[1])?;
        let ([kh, kw], [sy, sx], [py, px], [dy, dx]) = Self::spec(&d.pool_spec)?;
        if ksh.len() != 4 || ksh[2] != kh || ksh[3] != kw {
            return no();
        }
        // tract's own layout puts the input channels second; the ONNX layout puts them first.
        let swapped = if ksh[1] == cin && ksh[0] == cout { false } else if ksh[0] == cin && ksh[1] == cout { true } else { return no() };
        self.const_data(node.inputs[1])?;
        let w = self.gbuf(node.inputs[1])?;
        let bias = self.bias(node, 2, cout)?;
        let a = self.gbuf(node.inputs[0])?;
        let n = cout * oh * ow;
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, n).u(1, cin).u(2, cout).u(3, ih).u(4, iw).u(5, oh).u(6, ow).u(7, kh).u(8, kw).u(9, sy).u(10, sx).u(11, py).u(12, px).u(13, dy).u(14, dx).u(15, bias.is_some() as usize).u(16, swapped as usize);
        self.dispatch("deconv", pm, [Some(&a), Some(&w), bias.as_ref()], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }

    fn maxpool(&mut self, node: &TypedNode, m: &MaxPool) -> G<()> {
        if m.with_index_outputs.is_some() {
            return no();
        }
        let osh = self.out_shape(node)?;
        let ish = self.shape(node.inputs[0])?;
        let (nb, c, ih, iw, last) = Self::chw(&ish, &m.pool_spec.data_format)?;
        let (_, _, oh, ow, _) = Self::chw(&osh, &m.pool_spec.data_format)?;
        if last {
            return no();
        }
        let c = nb * c;
        let ([kh, kw], [sy, sx], [py, px], _) = Self::spec(&m.pool_spec)?;
        let a = self.gbuf(node.inputs[0])?;
        let n = c * oh * ow;
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, n).u(1, ih).u(2, iw).u(3, oh).u(4, ow).u(5, kh).u(6, kw).u(7, sy).u(8, sx).u(9, py).u(10, px);
        self.dispatch("maxpool", pm, [Some(&a), None, None], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }

    fn resize(&mut self, node: &TypedNode, r: &Resize) -> G<()> {
        let osh = self.out_shape(node)?;
        let ish = self.shape(node.inputs[0])?;
        let rank = ish.len();
        if rank < 2 || osh.len() != rank || ish[..rank - 2] != osh[..rank - 2] {
            return no();
        }
        let mode = match (&r.interpolator, &r.nearest) {
            (Interpolator::Linear, _) => 2,
            (Interpolator::Nearest, Nearest::Floor) => 0,
            (Interpolator::Nearest, Nearest::RoundPreferCeil) => 1,
            _ => return no(),
        };
        let coord = match r.coord_transformer {
            CoordTransformer::HalfPixel => 0,
            CoordTransformer::AlignCorners => 1,
            CoordTransformer::Asymmetric => 2,
            CoordTransformer::PytorchHalfPixel => 3,
            _ => return no(),
        };
        let (ih, iw, oh, ow) = (ish[rank - 2], ish[rank - 1], osh[rank - 2], osh[rank - 1]);
        let planes: usize = ish[..rank - 2].iter().product();
        let a = self.gbuf(node.inputs[0])?;
        let n: usize = osh.iter().product();
        let out = self.cx.alloc(n)?;
        let pm = Pm::new().u(0, n).u(1, planes).u(2, ih).u(3, iw).u(4, oh).u(5, ow).u(6, mode).u(7, coord).f(8, oh as f32 / ih as f32).f(9, ow as f32 / iw as f32);
        self.dispatch("resize", pm, [Some(&a), None, None], &out, flat_groups(n));
        self.put(node, out, osh);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbouring_axes_merge() {
        // Contiguous axes become one; a broadcast axis (stride 0) stays apart from a real one.
        let (d, s) = collapse(&[2, 3, 4], &[&[12, 4, 1], &[0, 4, 1]]).unwrap();
        assert_eq!(d, vec![2, 12]);
        assert_eq!(s, vec![vec![12, 1], vec![0, 1]]);
        let (d, _) = collapse(&[1, 5, 1], &[&[5, 1, 1]]).unwrap();
        assert_eq!(d, vec![5]);
        assert!(collapse(&[2, 2, 2, 2, 2, 2, 2], &[&[1000, 100, 10, 7, 5, 3, 1]]).is_none());
    }

    /// Runs `file` on the card and on the CPU at `inputs` and compares; skips quietly without a
    /// card or the model.
    fn same_as_cpu(file: &str, inputs: &[(DatumType, Vec<usize>)], tolerance: f32) {
        let Some(dir) = crate::find_models(None) else { return };
        let path = dir.join(file);
        if !path.is_file() || !available() {
            return;
        }
        let facts: Vec<(DatumType, &[usize])> = inputs.iter().map(|(d, s)| (*d, &s[..])).collect();
        let g = GpuModel::load(&path, &facts).expect("model for the card");
        let vals: TVec<TValue> = inputs
            .iter()
            .map(|(dt, s)| {
                let n: usize = s.iter().product();
                if *dt == i64::datum_type() {
                    Tensor::from_shape(s, &vec![1i64; n]).unwrap().into_tvalue()
                } else {
                    Tensor::from_shape(s, &(0..n).map(|i| (i as f32 * 0.37).sin() * 0.5 + 0.5).collect::<Vec<f32>>()).unwrap().into_tvalue()
                }
            })
            .collect();
        let got = g.run(vals.clone()).expect("run on the card");
        let want = crate::depth::load_fixed(&path, &facts).unwrap().run(vals).unwrap();
        for (a, b) in got.iter().zip(want.iter()) {
            let (a, b) = (a.to_plain_array_view::<f32>().unwrap(), b.to_plain_array_view::<f32>().unwrap());
            assert_eq!(a.shape(), b.shape());
            let worst = a.iter().zip(b.iter()).map(|(x, y)| (x - y).abs() / (1.0 + y.abs())).fold(0f32, f32::max);
            assert!(worst < tolerance, "{file}: relative difference {worst}");
        }
    }

    #[test]
    fn depth_model_matches_cpu() {
        same_as_cpu(crate::DEPTH_FILE, &[(f32::datum_type(), vec![1, 3, 126, 126])], 1e-3);
    }

    #[test]
    fn landscape_model_matches_cpu() {
        same_as_cpu(crate::LANDSCAPE_FILE, &[(f32::datum_type(), vec![1, 3, 64, 96]), (i64::datum_type(), vec![1, 64, 64])], 1e-3);
    }
}
