use tract_onnx::prelude::*;
fn main() -> TractResult<()> {
    for f in std::env::args().skip(1) {
        let m = tract_onnx::onnx().model_for_path(&f)?;
        println!("== {f}");
        for (i, o) in m.input_outlets()?.iter().enumerate() { println!("  in  {i} {} {:?}", m.node(o.node).name, m.outlet_fact(*o)?); }
        for (i, o) in m.output_outlets()?.iter().enumerate() { println!("  out {i} {} {:?}", m.node(o.node).name, m.outlet_fact(*o)?); }
        let t = std::time::Instant::now();
        let r = m.into_optimized().map(|_| ());
        println!("  optimize: {:?} in {:?}", r.err().map(|e| e.to_string()), t.elapsed());
    }
    Ok(())
}
