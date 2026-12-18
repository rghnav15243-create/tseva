use lumen_ai::tract::*;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = &args[1];
    let u8s = std::env::var("U8").is_ok();
    let dims: Vec<Vec<usize>> = args[2..].iter().map(|s| s.split('x').map(|v| v.parse().unwrap()).collect()).collect();
    let mut m = onnx().with_ignore_output_shapes(true).with_ignore_value_info(true).model_for_path(path).unwrap();
    for i in 0..m.input_outlets().unwrap().len() { println!("in {i}: {:?}", m.input_fact(i).unwrap()); }
    for (i, d) in dims.iter().enumerate() { m = m.with_input_fact(i, InferenceFact::dt_shape(if u8s { u8::datum_type() } else { f32::datum_type() }, d)).unwrap(); }
    let t = std::time::Instant::now();
    let p = m.into_optimized().unwrap().into_runnable().unwrap();
    println!("optimized in {:?}", t.elapsed());
    let mk = || -> TVec<TValue> { dims.iter().map(|d| if u8s { Tensor::zero::<u8>(d).unwrap().into() } else { Tensor::zero::<f32>(d).unwrap().into() }).collect() };
    let t = std::time::Instant::now();
    let out = p.run(mk()).unwrap();
    println!("first {:?}", t.elapsed());
    let t = std::time::Instant::now();
    let out = p.run(mk()).unwrap();
    println!("ran in {:?}", t.elapsed());
    for o in out.iter() { println!("out {:?}", o.shape()); }
}
