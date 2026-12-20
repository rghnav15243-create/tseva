//! Runs a model on the card and on the CPU and compares: gpurun model.onnx f32:1,3,518,518 [more inputs]
//! (TSEVA_AI_GPU_CHECK=1 TSEVA_TIMING=1 for per-node checks). Inputs are filled with a smooth pattern.
use std::time::Instant;
use tseva_ai::tract::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut facts = vec![];
    let mut vals: TVec<TValue> = tvec!();
    for spec in &a[2..] {
        let (dt, sh) = spec.split_once(':').unwrap();
        let shape: Vec<usize> = sh.split(',').map(|s| s.parse().unwrap()).collect();
        let n: usize = shape.iter().product();
        let t = if dt == "i64" {
            Tensor::from_shape(&shape, &vec![1i64; n]).unwrap()
        } else {
            Tensor::from_shape(&shape, &(0..n).map(|i| ((i as f32 * 0.013).sin() * 0.5 + 0.5) * if dt == "mask" { 0.0 } else { 1.0 }).collect::<Vec<f32>>()).unwrap()
        };
        facts.push((t.datum_type(), shape));
        vals.push(t.into_tvalue());
    }
    let ins: Vec<(DatumType, &[usize])> = facts.iter().map(|(d, s)| (*d, &s[..])).collect();
    let path = std::path::Path::new(&a[1]);
    let t = Instant::now();
    let g = tseva_ai::gpuexec::GpuModel::load(path, &ins).expect("no gpu model");
    println!("gpu load {:?}; uncovered {:?}", t.elapsed(), g.uncovered());
    let mut outs = vec![];
    for i in 0..3 {
        let t = Instant::now();
        let o = g.run(vals.clone());
        println!("gpu run {i}: {:?} ok={}", t.elapsed(), o.is_some());
        if let Some(o) = o { outs = o.into_iter().collect(); }
    }
    if std::env::var_os("NOCPU").is_some() { return; }
    let t = Instant::now();
    let plan = tseva_ai::load_fixed_pub(path, &ins).unwrap();
    println!("cpu load {:?}", t.elapsed());
    for i in 0..2 {
        let t = Instant::now();
        let c = plan.run(vals.clone()).unwrap();
        println!("cpu run {i}: {:?}", t.elapsed());
        if i == 1 {
            for (k, (x, y)) in outs.iter().zip(c.iter()).enumerate() {
                let (x, y) = (x.to_plain_array_view::<f32>().unwrap(), y.to_plain_array_view::<f32>().unwrap());
                let mut md = 0f32; let mut sum = 0f64; let mut mag = 0f32;
                for (p, q) in x.iter().zip(y.iter()) { let d = (p - q).abs(); md = md.max(d); sum += d as f64; mag = mag.max(q.abs()); }
                println!("output {k}: max diff {md:.3e}, mean diff {:.3e}, max value {mag:.3e}", sum / x.len() as f64);
            }
        }
    }
}
