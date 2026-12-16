//! Prints the inputs and outputs of ONNX models: `samprobe <files…>`.
use tract_onnx::prelude::*;
fn main() -> TractResult<()> {
    for f in std::env::args().skip(1) {
        let m = tract_onnx::onnx().model_for_path(&f)?;
        println!("{f}");
        for (i, o) in m.inputs.iter().enumerate() {
            println!("  in {i} {}: {:?}", m.node(o.node).name, m.outlet_fact(*o)?);
        }
        for (i, o) in m.outputs.iter().enumerate() {
            println!("  out {i} {}: {:?}", m.node(o.node).name, m.outlet_fact(*o)?);
        }
    }
    Ok(())
}
