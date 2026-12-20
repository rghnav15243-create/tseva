//! Local AI models for assisted culling. Everything runs on the CPU of this computer
//! with tract (pure Rust); no data leaves the machine.
//!
//! * Faces + 5 points (eyes, nose, mouth corners): YuNet (MIT, OpenCV zoo)
//! * Eyes and smiles: MediaPipe face mesh V2 + blendshapes (Apache-2.0, Google; ONNX from
//!   PINTO's model zoo). Fallback if missing: open-closed-eye-0001 (Apache-2.0, Intel)
//! * Expression (smile = "happy"): MobileFaceNet FER (Apache-2.0, OpenCV zoo)
//! * Subjects (people, birds, animals…): NanoDet-Plus (Apache-2.0, OpenCV zoo)
//!
//! Pre/post-processing follows the reference demos in the OpenCV zoo.

use std::path::{Path, PathBuf};

use image::RgbImage;
use tract_onnx::prelude::*;

mod denoise_model;
pub mod gpuexec;
mod depth;
mod inpaint;
mod landscape;
mod segment;
pub mod timing;
pub mod recognize;
pub mod clip;
pub use recognize::{FaceRecognizer, FoundFace};
pub use clip::{ClipImage, ClipText};
pub use depth::{DepthModel, DEPTH_FILE};
pub use inpaint::{Inpainter, INPAINT_SIZE, LAMA_FILE, MIGAN_FILE};
pub use landscape::{Landscape, LANDSCAPE_FILE, LANDSCAPE_KINDS};
pub use denoise_model::{load_denoise_weights, DENOISE_FILE};
/// The ONNX runtime, for checks against reference models.
pub mod tract {
    pub use tract_onnx::prelude::*;
    pub use tract_onnx::onnx;
    pub use tract_onnx::pb;
}
pub use segment::{Segmenter, PERSON_FILE, SUBJECT_FILE};

pub const YUNET_FILE: &str = "face_detection_yunet_2023mar.onnx";
pub const EYE_FILE: &str = "open_closed_eye.onnx";
pub const FER_FILE: &str = "facial_expression_mobilefacenet.onnx";
pub const NANODET_FILE: &str = "object_detection_nanodet_2022nov.onnx";
pub const MESH_FILE: &str = "face_mesh_v2.onnx";
pub const BLEND_FILE: &str = "face_blendshapes.onnx";

/// The 146 mesh points MediaPipe feeds to its blendshape model (face_blendshapes_graph.cc).
const BLEND_POINTS: [usize; 146] = [
    0, 1, 4, 5, 6, 7, 8, 10, 13, 14, 17, 21, 33, 37, 39, 40, 46, 52, 53, 54, 55, 58, 61, 63, 65, 66, 67, 70, 78, 80,
    81, 82, 84, 87, 88, 91, 93, 95, 103, 105, 107, 109, 127, 132, 133, 136, 144, 145, 146, 148, 149, 150, 152, 153,
    154, 155, 157, 158, 159, 160, 161, 162, 163, 168, 172, 173, 176, 178, 181, 185, 191, 195, 197, 234, 246, 249,
    251, 263, 267, 269, 270, 276, 282, 283, 284, 285, 288, 291, 293, 295, 296, 297, 300, 308, 310, 311, 312, 314,
    317, 318, 321, 323, 324, 332, 334, 336, 338, 356, 361, 362, 365, 373, 374, 375, 377, 378, 379, 380, 381, 382,
    384, 385, 386, 387, 388, 389, 390, 397, 398, 400, 402, 405, 409, 415, 454, 466, 468, 469, 470, 471, 472, 473,
    474, 475, 476, 477,
];
/// Blendshape outputs used: eyeBlinkLeft, eyeBlinkRight, mouthSmileLeft, mouthSmileRight.
const BLINK_L: usize = 9;
const BLINK_R: usize = 10;
const SMILE_L: usize = 44;
const SMILE_R: usize = 45;

/// Eye crop sides as fractions of the distance between the eyes. Intel's reference crops
/// 1.8× the eye-corner distance, about 0.7× the eye distance; three sizes are averaged so
/// one unlucky crop can't flip the answer.
const EYE_CROPS: [f32; 3] = [0.6, 0.7, 0.8];

type Plan = std::sync::Arc<TypedSimplePlan>;

#[derive(Debug)]
pub struct AiError(pub String);

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for AiError {}

impl From<TractError> for AiError {
    fn from(e: TractError) -> Self {
        AiError(format!("{e:#}"))
    }
}

pub type Result<T> = std::result::Result<T, AiError>;

/// Axis-aligned box in image pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BBox {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl BBox {
    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
    fn iou(&self, o: &BBox) -> f32 {
        let x1 = self.x.max(o.x);
        let y1 = self.y.max(o.y);
        let x2 = (self.x + self.w).min(o.x + o.w);
        let y2 = (self.y + self.h).min(o.y + o.h);
        let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
        let u = self.area() + o.area() - inter;
        if u <= 0.0 { 0.0 } else { inter / u }
    }
    /// Whether the point is inside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    /// Fraction of o's area that lies inside self.
    pub fn overlap_of(&self, o: &BBox) -> f32 {
        let x1 = self.x.max(o.x);
        let y1 = self.y.max(o.y);
        let x2 = (self.x + self.w).min(o.x + o.w);
        let y2 = (self.y + self.h).min(o.y + o.h);
        let inter = (x2 - x1).max(0.0) * (y2 - y1).max(0.0);
        if o.area() <= 0.0 { 0.0 } else { inter / o.area() }
    }
    fn scaled(&self, s: f32, dx: f32, dy: f32) -> BBox {
        BBox { x: (self.x - dx) * s, y: (self.y - dy) * s, w: self.w * s, h: self.h * s }
    }
}

#[derive(Debug, Clone)]
pub struct Face {
    pub bbox: BBox,
    pub score: f32,
    /// Right eye, left eye (of the person), nose tip, right and left mouth corner.
    pub points: [[f32; 2]; 5],
    /// Probability each eye is open, 0..1 (image-left eye first).
    pub eyes_open: [f32; 2],
    /// Probability the expression is "happy" (smiling), 0..1.
    pub smile: f32,
}

impl Face {
    /// Eyes closed or mid-blink: both mostly shut, or one fully shut.
    pub fn eyes_closed(&self) -> bool {
        (self.eyes_open[0] + self.eyes_open[1]) / 2.0 < 0.5 || self.eyes_open[0].min(self.eyes_open[1]) < 0.25
    }

    pub fn smiling(&self) -> bool {
        self.smile >= 0.55
    }

    /// How far the head is turned, from the nose's offset between the eyes: 0 = facing
    /// the camera, ~1 = full profile (where the far eye can't be judged).
    pub fn turn(&self) -> f32 {
        let [r, l, n] = [self.points[0], self.points[1], self.points[2]];
        let (dx, dy) = (l[0] - r[0], l[1] - r[1]);
        let d2 = (dx * dx + dy * dy).max(1e-6);
        // Position of the nose along the eye line: 0.5 = centred.
        let t = ((n[0] - r[0]) * dx + (n[1] - r[1]) * dy) / d2;
        ((t - 0.5).abs() * 2.0).min(1.0)
    }

    pub fn eye_distance(&self) -> f32 {
        ((self.points[0][0] - self.points[1][0]).powi(2) + (self.points[0][1] - self.points[1][1]).powi(2)).sqrt()
    }
}

#[derive(Debug, Clone)]
pub struct Subject {
    pub bbox: BBox,
    pub score: f32,
    pub class: &'static str,
}

enum MeshResult {
    NoModel,
    /// Eyes open [image-left, image-right], mouth smile score.
    Face([f32; 2], f32),
}

pub struct Models {
    yunet: Plan,
    eye: Plan,
    fer: Plan,
    nanodet: Plan,
    /// MediaPipe face mesh + blendshapes (preferred for eyes and smiles when present).
    mesh: Option<(Plan, Plan)>,
}

/// Where the model files are looked for, in order: $TSEVA_MODELS, `models` next to the
/// program, `models` in the data folder, the source checkout's `models` folder.
pub fn model_dirs(data_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("TSEVA_MODELS") {
        v.push(PathBuf::from(d));
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("models"))) {
        v.push(d);
    }
    if let Some(d) = data_dir {
        v.push(d.join("models"));
    }
    v.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models"));
    v
}

pub fn find_models(data_dir: Option<&Path>) -> Option<PathBuf> {
    model_dirs(data_dir).into_iter().find(|d| d.join(YUNET_FILE).is_file() && d.join(NANODET_FILE).is_file())
}

fn load(dir: &Path, file: &str) -> Result<Plan> {
    let p = dir.join(file);
    if !p.is_file() {
        return Err(AiError(format!("model missing: {}", p.display())));
    }
    let onnx = tract_onnx::onnx();
    let mut proto = timing::time("load: read", || onnx.proto_model_for_path(&p))?;
    speed_up_prelu(&mut proto);
    let model = timing::time("load: parse", || onnx.model_for_proto_model(&proto))?;
    let model = timing::time("load: optimise", || model.into_optimized())?;
    Ok(model.into_runnable()?)
}

/// The values of an initializer (a stored constant) of the ONNX graph, if it holds floats.
fn initializer_floats(g: &tract_onnx::pb::GraphProto, name: &str) -> Option<Vec<f32>> {
    let t = g.initializer.iter().find(|t| t.name == name)?;
    if !t.float_data.is_empty() {
        return Some(t.float_data.clone());
    }
    if !t.raw_data.is_empty() {
        return Some(t.raw_data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect());
    }
    None
}

/// tract runs a PReLU activation as three passes over the data (compare, multiply, select).
/// With slopes all at most 1 it is the same as `max(x, slope * x)`, and with slopes all at
/// least 1 the same as `min(x, slope * x)`: two passes, with identical results. Rewrites
/// those PReLU nodes in the ONNX graph before tract sees it (about 15% faster on the face
/// mesh and expression models); any other PReLU is left alone.
fn speed_up_prelu(proto: &mut tract_onnx::pb::ModelProto) {
    use tract_onnx::pb::NodeProto;
    let Some(graph) = proto.graph.as_mut() else { return };
    let old = std::mem::take(&mut graph.node);
    let mut nodes = Vec::with_capacity(old.len() + 16);
    for n in old {
        if n.op_type == "PRelu" && n.input.len() == 2 && n.output.len() == 1 {
            let slopes = initializer_floats(graph, &n.input[1]);
            let pick = match &slopes {
                Some(v) if v.iter().all(|a| *a <= 1.0) => Some("Max"),
                Some(v) if v.iter().all(|a| *a >= 1.0) => Some("Min"),
                _ => None,
            };
            if let Some(op) = pick {
                let scaled = format!("{}_scaled", n.output[0]);
                let node = |name: String, op: &str, input: Vec<String>, output: Vec<String>| NodeProto {
                    name,
                    op_type: op.into(),
                    input,
                    output,
                    ..Default::default()
                };
                nodes.push(node(format!("{}_mul", n.output[0]), "Mul", vec![n.input[0].clone(), n.input[1].clone()], vec![scaled.clone()]));
                nodes.push(node(format!("{}_{}", n.output[0], op.to_lowercase()), op, vec![n.input[0].clone(), scaled], n.output.clone()));
                continue;
            }
        }
        nodes.push(n);
    }
    graph.node = nodes;
}

const COCO: [&str; 80] = [
    "person", "bicycle", "car", "motorcycle", "airplane", "bus", "train", "truck", "boat", "traffic light",
    "fire hydrant", "stop sign", "parking meter", "bench", "bird", "cat", "dog", "horse", "sheep", "cow",
    "elephant", "bear", "zebra", "giraffe", "backpack", "umbrella", "handbag", "tie", "suitcase", "frisbee",
    "skis", "snowboard", "sports ball", "kite", "baseball bat", "baseball glove", "skateboard", "surfboard",
    "tennis racket", "bottle", "wine glass", "cup", "fork", "knife", "spoon", "bowl", "banana", "apple",
    "sandwich", "orange", "broccoli", "carrot", "hot dog", "pizza", "donut", "cake", "chair", "couch",
    "potted plant", "bed", "dining table", "toilet", "tv", "laptop", "mouse", "remote", "keyboard", "cell phone",
    "microwave", "oven", "toaster", "sink", "refrigerator", "book", "clock", "vase", "scissors", "teddy bear",
    "hair drier", "toothbrush",
];

/// Classes that can be the subject of a photo (people and animals, plus a few vehicles).
fn is_subject_class(c: usize) -> bool {
    matches!(c, 0 | 1 | 2 | 3 | 4 | 6 | 8 | 14..=23)
}

/// Resizes `img` to fit `size`×`size` keeping aspect, top-left aligned, black padding.
/// Returns the padded image and the scale (model px per image px).
fn fit_square(img: &RgbImage, size: u32) -> (RgbImage, f32) {
    let s = size as f32 / img.width().max(img.height()) as f32;
    let w = ((img.width() as f32 * s).round() as u32).clamp(1, size);
    let h = ((img.height() as f32 * s).round() as u32).clamp(1, size);
    let small = image::imageops::resize(img, w, h, image::imageops::FilterType::Triangle);
    let mut out = RgbImage::new(size, size);
    image::imageops::replace(&mut out, &small, 0, 0);
    (out, s)
}

/// NCHW f32 tensor, BGR channel order, `(v - mean[c]) / std[c]` (mean/std given in BGR order).
fn bgr_tensor(img: &RgbImage, mean: [f32; 3], std: [f32; 3]) -> Tensor {
    let (w, h) = (img.width() as usize, img.height() as usize);
    // Every channel value maps to one of 256 results: work them out once (same arithmetic).
    let lut: [[f32; 256]; 3] = std::array::from_fn(|c| std::array::from_fn(|v| (v as f32 - mean[c]) / std[c]));
    let mut data = vec![0f32; 3 * w * h];
    let (b_plane, rest) = data.split_at_mut(w * h);
    let (g_plane, r_plane) = rest.split_at_mut(w * h);
    for (i, p) in img.pixels().enumerate() {
        b_plane[i] = lut[0][p[2] as usize];
        g_plane[i] = lut[1][p[1] as usize];
        r_plane[i] = lut[2][p[0] as usize];
    }
    tract_ndarray::Array4::from_shape_vec((1, 3, h, w), data).expect("shape").into()
}

fn nms<T>(mut items: Vec<(BBox, f32, T)>, iou: f32) -> Vec<(BBox, f32, T)> {
    items.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut keep: Vec<(BBox, f32, T)> = Vec::new();
    for it in items {
        if keep.iter().all(|k| k.0.iou(&it.0) <= iou) {
            keep.push(it);
        }
    }
    keep
}

/// Copies a model output into a flat Vec.
fn f32s(t: &TValue) -> TractResult<Vec<f32>> {
    Ok(t.to_plain_array_view::<f32>()?.iter().cloned().collect())
}

fn softmax(v: &[f32]) -> Vec<f32> {
    let m = v.iter().cloned().fold(f32::MIN, f32::max);
    let e: Vec<f32> = v.iter().map(|x| (x - m).exp()).collect();
    let s: f32 = e.iter().sum();
    e.into_iter().map(|x| x / s).collect()
}

/// Bilinear sample of an RGB image (clamped at edges).
fn sample(img: &RgbImage, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let x = x.clamp(0.0, (w - 1) as f32);
    let y = y.clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let p = |xx: i32, yy: i32| img.get_pixel(xx as u32, yy as u32).0;
    let (a, b, c, d) = (p(x0, y0), p(x1, y0), p(x0, y1), p(x1, y1));
    let mut out = [0f32; 3];
    for k in 0..3 {
        let top = a[k] as f32 * (1.0 - fx) + b[k] as f32 * fx;
        let bot = c[k] as f32 * (1.0 - fx) + d[k] as f32 * fx;
        out[k] = top * (1.0 - fy) + bot * fy;
    }
    out
}

/// Least-squares similarity transform (scale+rotation+shift) mapping `src` points to `dst`.
/// Returns (a, b, tx, ty) with x' = a·x − b·y + tx, y' = b·x + a·y + ty.
fn similarity(src: &[[f32; 2]], dst: &[[f32; 2]]) -> (f32, f32, f32, f32) {
    let n = src.len() as f32;
    let (mut sx, mut sy, mut dx, mut dy) = (0.0, 0.0, 0.0, 0.0);
    for (s, d) in src.iter().zip(dst) {
        sx += s[0];
        sy += s[1];
        dx += d[0];
        dy += d[1];
    }
    let (sx, sy, dx, dy) = (sx / n, sy / n, dx / n, dy / n);
    let (mut num_a, mut num_b, mut den) = (0.0, 0.0, 0.0);
    for (s, d) in src.iter().zip(dst) {
        let (x, y) = (s[0] - sx, s[1] - sy);
        let (u, v) = (d[0] - dx, d[1] - dy);
        num_a += x * u + y * v;
        num_b += x * v - y * u;
        den += x * x + y * y;
    }
    let (a, b) = if den > 0.0 { (num_a / den, num_b / den) } else { (1.0, 0.0) };
    (a, b, dx - (a * sx - b * sy), dy - (b * sx + a * sy))
}

/// YuNet face boxes and 5 points (after NMS), scores at least `min_score`.
pub(crate) fn yunet_detect(yunet: &Plan, img: &RgbImage, min_score: f32) -> Result<Vec<(BBox, f32, [[f32; 2]; 5])>> {
    const SIZE: u32 = 640;
    let (input, s) = timing::time("yunet prep", || fit_square(img, SIZE));
    let tensor = timing::time("yunet prep", || bgr_tensor(&input, [0.0; 3], [1.0; 3]));
    let out = timing::time("yunet run", || yunet.run(tvec!(tensor.into())))?;
    // Outputs: cls ×3, obj ×3, bbox ×3, kps ×3 for strides 8, 16, 32.
    let mut found = Vec::new();
    for (i, stride) in [8usize, 16, 32].into_iter().enumerate() {
        let cls = f32s(&out[i])?;
        let obj = f32s(&out[i + 3])?;
        let bbox = f32s(&out[i + 6])?;
        let kps = f32s(&out[i + 9])?;
        let cols = SIZE as usize / stride;
        let st = stride as f32;
        for idx in 0..cls.len() {
            let score = (cls[idx].clamp(0.0, 1.0) * obj[idx].clamp(0.0, 1.0)).sqrt();
            if score < min_score {
                continue;
            }
            let (r, c) = ((idx / cols) as f32, (idx % cols) as f32);
            let cx = (c + bbox[idx * 4]) * st;
            let cy = (r + bbox[idx * 4 + 1]) * st;
            let w = bbox[idx * 4 + 2].exp() * st;
            let h = bbox[idx * 4 + 3].exp() * st;
            let mut pts = [[0f32; 2]; 5];
            for (n, p) in pts.iter_mut().enumerate() {
                *p = [(kps[idx * 10 + 2 * n] + c) * st / s, (kps[idx * 10 + 2 * n + 1] + r) * st / s];
            }
            let b = BBox { x: cx - w / 2.0, y: cy - h / 2.0, w, h }.scaled(1.0 / s, 0.0, 0.0);
            found.push((b, score, pts));
        }
    }
    Ok(nms(found, 0.3))
}

impl Models {
    pub fn load(dir: &Path) -> Result<Self> {
        // Reading and optimising a model takes tens to hundreds of milliseconds, and the
        // models are independent: load them side by side.
        std::thread::scope(|s| {
            let yunet = s.spawn(|| load(dir, YUNET_FILE));
            let eye = s.spawn(|| load(dir, EYE_FILE));
            let fer = s.spawn(|| load(dir, FER_FILE));
            let mesh = s.spawn(|| load(dir, MESH_FILE));
            let blend = s.spawn(|| load(dir, BLEND_FILE));
            let nanodet = load(dir, NANODET_FILE);
            let done = |h: std::thread::ScopedJoinHandle<'_, Result<Plan>>| {
                h.join().unwrap_or_else(|_| Err(AiError("model loading panicked".into())))
            };
            Ok(Self {
                yunet: done(yunet)?,
                eye: done(eye)?,
                fer: done(fer)?,
                nanodet: nanodet?,
                mesh: match (done(mesh), done(blend)) {
                    (Ok(m), Ok(b)) => Some((m, b)),
                    _ => None,
                },
            })
        })
    }

    /// Finds faces and judges eyes and smile for each. Works best with faces at least
    /// ~1/60 of the image's long edge.
    pub fn faces(&self, img: &RgbImage) -> Result<Vec<Face>> {
        let mut faces = self.detect_faces(img)?;
        self.judge_faces(img, &mut faces)?;
        Ok(faces)
    }

    /// Only the cheap first step of [Models::faces]: finds the faces (box, score, 5 points).
    /// Eyes and smile are not judged yet (eyes read as open, no smile); call
    /// [Models::judge_faces] on the faces you keep. Lets callers drop faces they don't
    /// care about before paying for the expression and eye models.
    pub fn detect_faces(&self, img: &RgbImage) -> Result<Vec<Face>> {
        let found = yunet_detect(&self.yunet, img, 0.6)?;
        Ok(found
            .into_iter()
            .map(|(bbox, score, points)| Face { bbox, score, points, eyes_open: [1.0; 2], smile: 0.0 })
            .collect())
    }

    /// Fills in `eyes_open` and `smile` of faces from [Models::detect_faces]. Same numbers
    /// as [Models::faces] gives.
    pub fn judge_faces(&self, img: &RgbImage, faces: &mut [Face]) -> Result<()> {
        self.judge(img, faces, false)
    }

    /// Like [Models::judge_faces], but skips the expression model for faces whose mouth the
    /// face mesh finds clearly shut: `smile` is then only an upper bound, always below the
    /// [Face::smiling] threshold, so `smiling()` and `eyes_closed()` give the same answers.
    /// For callers that only count smiles and closed eyes (culling).
    pub fn judge_faces_quick(&self, img: &RgbImage, faces: &mut [Face]) -> Result<()> {
        self.judge(img, faces, true)
    }

    fn judge(&self, img: &RgbImage, faces: &mut [Face], quick: bool) -> Result<()> {
        for face in faces {
            let (bbox, points) = (face.bbox, face.points);
            let mesh = timing::time("mesh total", || self.mesh_scores(img, &bbox, &points))?;
            // The expression model's answer is at most 1, and `smile` averages it with the
            // mouth score, so a mouth score under 0.1 can never reach the 0.55 of [Face::smiling].
            let mouth_shut = |mouth: f32| quick && (mouth / 0.4).min(1.0) < 0.09;
            let fer = match &mesh {
                MeshResult::Face(_, mouth) if mouth_shut(*mouth) => 0.0,
                _ => timing::time("fer total", || self.smile(img, &points))?,
            };
            (face.eyes_open, face.smile) = match mesh {
                // The expression model also calls a closed-mouth smirk "happy"; MediaPipe's
                // smile score is cautious even on big smiles (0.3-0.4). Averaging both works.
                MeshResult::Face(open, mouth) => (open, (fer + (mouth / 0.4).min(1.0)) / 2.0),
                _ => (timing::time("eye total", || -> Result<_> { Ok([self.eye_open(img, &points, 0)?, self.eye_open(img, &points, 1)?]) })?, fer),
            };
        }
        Ok(())
    }

    /// Probability that eye `which` (0/1) is open.
    fn eye_open(&self, img: &RgbImage, pts: &[[f32; 2]; 5], which: usize) -> Result<f32> {
        let pts = &Self::refine_eye(img, pts, which);
        let mut sum = 0.0;
        for c in EYE_CROPS {
            sum += self.eye_probe(img, pts, which, c, false, false)?;
        }
        Ok(sum / EYE_CROPS.len() as f32)
    }

    /// Runs MediaPipe's face mesh on a square crop (1.5× the face, eyes levelled), refines the
    /// crop once from the mesh itself, then reads blink and smile from the blendshape model.
    /// Returns (eyes open [image-left, image-right], smile), or None without the models.
    fn mesh_scores(&self, img: &RgbImage, bbox: &BBox, pts: &[[f32; 2]; 5]) -> Result<MeshResult> {
        let Some((mesh, blend)) = &self.mesh else { return Ok(MeshResult::NoModel) };
        let angle = (pts[1][1] - pts[0][1]).atan2(pts[1][0] - pts[0][0]);
        let mut centre = [bbox.x + bbox.w / 2.0, bbox.y + bbox.h / 2.0];
        let mut side = bbox.w.max(bbox.h) * 1.5;
        let mut angle = angle;
        let mut marks = Vec::new();
        for pass in 0..2 {
            marks = self.mesh_landmarks(mesh, img, centre, side, angle)?;
            if pass == 0 {
                // MediaPipe's tracking crop: eye corners 33→263 set the angle, 1.5× the mesh box.
                angle = (marks[263][1] - marks[33][1]).atan2(marks[263][0] - marks[33][0]);
                let (ca, sa) = (angle.cos(), angle.sin());
                let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
                for p in &marks {
                    // Extent measured along the levelled axes.
                    let u = p[0] * ca + p[1] * sa;
                    let v = -p[0] * sa + p[1] * ca;
                    lo = [lo[0].min(u), lo[1].min(v)];
                    hi = [hi[0].max(u), hi[1].max(v)];
                }
                let (cu, cv) = ((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
                centre = [cu * ca - cv * sa, cu * sa + cv * ca];
                side = (hi[0] - lo[0]).max(hi[1] - lo[1]) * 1.5;
            }
        }
        let mut data = Vec::with_capacity(146 * 2);
        for &i in &BLEND_POINTS {
            data.push(marks[i][0]);
            data.push(marks[i][1]);
        }
        let t: Tensor = tract_ndarray::Array3::from_shape_vec((1, 146, 2), data).expect("shape").into();
        let out = timing::time("blend run", || blend.run(tvec!(t.into())))?;
        let b = f32s(&out[0])?;
        // MediaPipe's left/right are the person's; the person's right eye is on the image left.
        let open = [1.0 - b[BLINK_R], 1.0 - b[BLINK_L]];
        let smile = (b[SMILE_L] + b[SMILE_R]) / 2.0;
        Ok(MeshResult::Face(open, smile))
    }

    /// 478 face-mesh points in image pixels. (The model's two scalar outputs were tested as a
    /// "is this a face" check on real photos and didn't separate faces from non-faces, so
    /// they're ignored; the face detector's own score does that job.)
    fn mesh_landmarks(&self, mesh: &Plan, img: &RgbImage, centre: [f32; 2], side: f32, angle: f32) -> Result<Vec<[f32; 2]>> {
        const N: usize = 256;
        let (ca, sa) = (angle.cos(), angle.sin());
        let to_img = |x: f32, y: f32| {
            let (u, v) = ((x / N as f32 - 0.5) * side, (y / N as f32 - 0.5) * side);
            [centre[0] + u * ca - v * sa, centre[1] + u * sa + v * ca]
        };
        let mut data = vec![0f32; 3 * N * N];
        for y in 0..N {
            for x in 0..N {
                let [sx, sy] = to_img(x as f32 + 0.5, y as f32 + 0.5);
                let p = sample(img, sx, sy);
                for c in 0..3 {
                    data[c * N * N + y * N + x] = p[c] / 255.0;
                }
            }
        }
        let t: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, N, N), data).expect("shape").into();
        let out = timing::time("mesh run", || mesh.run(tvec!(t.into())))?;
        let mut pts = None;
        for o in out.iter() {
            let v = f32s(o)?;
            if v.len() == 478 * 3 {
                pts = Some(v);
            }
        }
        let v = pts.ok_or_else(|| AiError("face mesh: no landmark output".into()))?;
        Ok((0..478).map(|i| to_img(v[i * 3], v[i * 3 + 1])).collect())
    }

    /// Mesh points for debugging/visualisation.
    pub fn face_mesh(&self, img: &RgbImage, face: &Face) -> Result<Option<Vec<[f32; 2]>>> {
        let Some((mesh, _)) = &self.mesh else { return Ok(None) };
        let pts = &face.points;
        let angle = (pts[1][1] - pts[0][1]).atan2(pts[1][0] - pts[0][0]);
        let b = face.bbox;
        Ok(Some(self.mesh_landmarks(mesh, img, [b.x + b.w / 2.0, b.y + b.h / 2.0], b.w.max(b.h) * 1.5, angle)?))
    }

    /// YuNet's eye points are rough (often on the brow, or beside the eye when the head is
    /// turned). Moves eye `which` to the darkest spot nearby: the iris when open, the lash
    /// line when closed, so the correction doesn't favour either answer.
    pub fn refine_eye(img: &RgbImage, pts: &[[f32; 2]; 5], which: usize) -> [[f32; 2]; 5] {
        const N: u32 = 48;
        const SPAN: f32 = 0.8; // patch side, × eye distance
        let patch = Self::eye_patch(img, pts, which, SPAN, N);
        let lum: Vec<f32> = patch.pixels().map(|p| 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32).collect();
        // Smooth with a 7×7 box so single dark pixels (pores, lashes) don't win.
        let n = N as i32;
        let at = |x: i32, y: i32| lum[(y.clamp(0, n - 1) * n + x.clamp(0, n - 1)) as usize];
        let (mut best, mut bx, mut by) = (f32::MAX, 0.0f32, 0.0f32);
        for y in 0..n {
            for x in 0..n {
                // Search window in eye-distance units: ±0.25 sideways, 0.1 up to 0.25 down
                // (the brow above is dark too, and the points err upwards).
                let u = (x as f32 + 0.5) / n as f32 - 0.5;
                let v = (y as f32 + 0.5) / n as f32 - 0.5;
                let (du, dv) = (u * SPAN, v * SPAN);
                if du.abs() > 0.25 || dv < -0.1 || dv > 0.25 {
                    continue;
                }
                let mut s = 0.0;
                for k in -3..=3 {
                    for j in -3..=3 {
                        s += at(x + j, y + k);
                    }
                }
                // Mild pull towards the original point breaks ties between similar dark spots.
                let score = s / 49.0 + 40.0 * (du * du + dv * dv).sqrt();
                if score < best {
                    (best, bx, by) = (score, du, dv);
                }
            }
        }
        let d = ((pts[0][0] - pts[1][0]).powi(2) + (pts[0][1] - pts[1][1]).powi(2)).sqrt();
        let angle = (pts[1][1] - pts[0][1]).atan2(pts[1][0] - pts[0][0]);
        let (ca, sa) = (angle.cos(), angle.sin());
        let mut out = *pts;
        out[which][0] += (bx * ca - by * sa) * d;
        out[which][1] += (bx * sa + by * ca) * d;
        out
    }

    /// The square patch around eye `which` that the eye model sees, levelled so the eyes
    /// are horizontal. `crop` is the side as a fraction of the distance between the eyes.
    pub fn eye_patch(img: &RgbImage, pts: &[[f32; 2]; 5], which: usize, crop: f32, n: u32) -> RgbImage {
        let [ex, ey] = pts[which];
        let d = ((pts[0][0] - pts[1][0]).powi(2) + (pts[0][1] - pts[1][1]).powi(2)).sqrt();
        let side = (d * crop).max(4.0);
        let angle = (pts[1][1] - pts[0][1]).atan2(pts[1][0] - pts[0][0]);
        let (ca, sa) = (angle.cos(), angle.sin());
        RgbImage::from_fn(n, n, |x, y| {
            let u = (x as f32 + 0.5) / n as f32 - 0.5;
            let v = (y as f32 + 0.5) / n as f32 - 0.5;
            let p = sample(img, ex + (u * ca - v * sa) * side, ey + (u * sa + v * ca) * side);
            image::Rgb([p[0] as u8, p[1] as u8, p[2] as u8])
        })
    }

    /// Eye-open probability for one crop size (`gray`/`mirror` are for experiments).
    pub fn eye_probe(&self, img: &RgbImage, pts: &[[f32; 2]; 5], which: usize, crop: f32, gray: bool, mirror: bool) -> Result<f32> {
        const N: usize = 32;
        let patch = Self::eye_patch(img, pts, which, crop, N as u32);
        let mut data = vec![0f32; 3 * N * N];
        for (x, y, p) in patch.enumerate_pixels() {
            let (x, y) = (x as usize, y as usize);
            let mut p = [p[0] as f32, p[1] as f32, p[2] as f32];
            if gray {
                p = [0.299 * p[0] + 0.587 * p[1] + 0.114 * p[2]; 3];
            }
            let bgr = [p[2], p[1], p[0]];
            let xx = if mirror { N - 1 - x } else { x };
            for c in 0..3 {
                data[c * N * N + y * N + xx] = (bgr[c] - 127.0) / 255.0;
            }
        }
        let t: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, N, N), data).expect("shape").into();
        let out = timing::time("eye run", || self.eye.run(tvec!(t.into())))?;
        let v = f32s(&out[0])?;
        // Softmax over two classes. Intel's reference demo treats index 1 as open
        // (its README lists them the other way round, but the demo is what was validated).
        Ok(v[1])
    }
    /// Probability of a "happy" expression after aligning the face to the model's template.
    fn smile(&self, img: &RgbImage, pts: &[[f32; 2]; 5]) -> Result<f32> {
        const STD: [[f32; 2]; 5] =
            [[38.2946, 51.6963], [73.5318, 51.5014], [56.0252, 71.7366], [41.5493, 92.3655], [70.7299, 92.2041]];
        // Map template → image so each output pixel samples the source directly.
        let (a, b, tx, ty) = similarity(&STD, pts);
        const N: usize = 112;
        let mut data = vec![0f32; 3 * N * N];
        for y in 0..N {
            for x in 0..N {
                let (xf, yf) = (x as f32, y as f32);
                let p = sample(img, a * xf - b * yf + tx, b * xf + a * yf + ty);
                for c in 0..3 {
                    data[c * N * N + y * N + x] = (p[c] / 255.0 - 0.5) / 0.5; // RGB order
                }
            }
        }
        let t: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, N, N), data).expect("shape").into();
        let out = timing::time("fer run", || self.fer.run(tvec!(t.into())))?;
        let p = softmax(&f32s(&out[0])?);
        Ok(p[3])
    }

    /// Finds people, birds, animals and vehicles. The whole frame is checked, then a 2×2
    /// grid of tiles so smaller subjects are found too.
    pub fn subjects(&self, img: &RgbImage) -> Result<Vec<Subject>> {
        detect_all(&self.nanodet, img)
    }
}

/// NanoDet on the whole frame plus a 2×2 grid of tiles, merged.
pub(crate) fn detect_all(nanodet: &Plan, img: &RgbImage) -> Result<Vec<Subject>> {
    {
        let mut all = detect_in(nanodet, img, 0, 0)?;
        let (w, h) = (img.width(), img.height());
        let (tw, th) = (w * 3 / 5, h * 3 / 5);
        for (tx, ty) in [(0, 0), (w - tw, 0), (0, h - th), (w - tw, h - th)] {
            let tile = image::imageops::crop_imm(img, tx, ty, tw, th).to_image();
            all.extend(detect_in(nanodet, &tile, tx, ty)?);
        }
        // Tiles often see only part of a subject; drop boxes mostly inside a stronger one.
        all.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut keep: Vec<Subject> = Vec::new();
        for s in all {
            let dup = keep.iter().any(|k| k.bbox.iou(&s.bbox) > 0.5 || k.bbox.overlap_of(&s.bbox) > 0.7);
            if !dup {
                keep.push(s);
            }
        }
        Ok(keep)
    }

}

fn detect_in(nanodet: &Plan, img: &RgbImage, ox: u32, oy: u32) -> Result<Vec<Subject>> {
    {
        const SIZE: u32 = 416;
        let (input, s) = timing::time("nanodet prep", || fit_square(img, SIZE));
        let tensor = timing::time("nanodet prep", || bgr_tensor(&input, [103.53, 116.28, 123.675], [57.375, 57.12, 58.395]));
        let out = timing::time("nanodet run", || nanodet.run(tvec!(tensor.into())))?;
        // Pair score maps (…×80) with box maps (…×32) by their number of cells.
        let mut cls_maps = Vec::new();
        let mut box_maps = Vec::new();
        for t in out.iter() {
            let shape = t.shape();
            let last = *shape.last().unwrap_or(&0);
            let cells = t.len() / last.max(1);
            match last {
                80 => cls_maps.push((cells, f32s(&t)?)),
                32 => box_maps.push((cells, f32s(&t)?)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        for (cells, cls) in &cls_maps {
            let Some((_, reg)) = box_maps.iter().find(|(c, _)| c == cells) else { continue };
            let side = (*cells as f32).sqrt().round() as usize;
            let stride = SIZE as f32 / side as f32;
            for idx in 0..*cells {
                let row = &cls[idx * 80..idx * 80 + 80];
                let (c, &score) = row.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                if score < 0.35 || !is_subject_class(c) {
                    continue;
                }
                let (gx, gy) = ((idx % side) as f32, (idx / side) as f32);
                let (cx, cy) = (gx * stride + 0.5 * (stride - 1.0), gy * stride + 0.5 * (stride - 1.0));
                let mut d = [0f32; 4];
                for (k, dk) in d.iter_mut().enumerate() {
                    let bins = softmax(&reg[idx * 32 + k * 8..idx * 32 + k * 8 + 8]);
                    *dk = bins.iter().enumerate().map(|(j, p)| j as f32 * p).sum::<f32>() * stride;
                }
                let x1 = (cx - d[0]).max(0.0);
                let y1 = (cy - d[1]).max(0.0);
                let x2 = (cx + d[2]).min(SIZE as f32);
                let y2 = (cy + d[3]).min(SIZE as f32);
                let b = BBox { x: x1 / s + ox as f32, y: y1 / s + oy as f32, w: (x2 - x1) / s, h: (y2 - y1) / s };
                found.push((b, score, COCO[c]));
            }
        }
        Ok(nms(found, 0.6).into_iter().map(|(bbox, score, class)| Subject { bbox, score, class }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_recovers_transform() {
        let src = [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [7.0, 3.0]];
        // scale 2, rotate 90°, shift (5, 1): x' = -2y + 5, y' = 2x + 1
        let dst: Vec<[f32; 2]> = src.iter().map(|p| [-2.0 * p[1] + 5.0, 2.0 * p[0] + 1.0]).collect();
        let (a, b, tx, ty) = similarity(&src, &dst);
        assert!((a - 0.0).abs() < 1e-4 && (b - 2.0).abs() < 1e-4);
        assert!((tx - 5.0).abs() < 1e-3 && (ty - 1.0).abs() < 1e-3);
    }

    #[test]
    fn nms_keeps_best_of_overlaps() {
        let b = |x: f32| BBox { x, y: 0.0, w: 10.0, h: 10.0 };
        let kept = nms(vec![(b(0.0), 0.5, ()), (b(1.0), 0.9, ()), (b(50.0), 0.4, ())], 0.5);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].1, 0.9);
    }

    /// Runs on the sample photos when models and $TSEVA_SAMPLES are present.
    #[test]
    fn models_run_on_blank_image() {
        let Some(dir) = find_models(None) else { return };
        let m = Models::load(&dir).unwrap();
        let img = RgbImage::from_pixel(900, 600, image::Rgb([128, 128, 128]));
        assert!(m.faces(&img).unwrap().is_empty());
        assert!(m.subjects(&img).unwrap().is_empty());
    }
}

/// The CPU plan for a model at fixed input shapes (for comparing with the card).
pub fn load_fixed_pub(path: &Path, inputs: &[(DatumType, &[usize])]) -> Result<std::sync::Arc<TypedSimplePlan>> {
    depth::load_fixed(path, inputs)
}
