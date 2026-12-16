//! Lists an ONNX graph's operations and weights: `onnxgraph <file> [nodes]`.
use tract_onnx::prelude::*;
fn main() -> TractResult<()> {
    let a: Vec<String> = std::env::args().collect();
    let m = tract_onnx::onnx().proto_model_for_path(&a[1])?;
    let g = m.graph.as_ref().unwrap();
    let mut counts = std::collections::BTreeMap::new();
    for n in &g.node {
        *counts.entry(n.op_type.clone()).or_insert(0) += 1;
    }
    println!("ops: {counts:?}");
    println!("inputs: {:?}", g.input.iter().map(|i| &i.name).collect::<Vec<_>>());
    println!("outputs: {:?}", g.output.iter().map(|i| &i.name).collect::<Vec<_>>());
    println!("initializers: {}", g.initializer.len());
    if a.get(2).map(String::as_str) == Some("nodes") {
        for n in &g.node {
            let attrs: Vec<String> = n.attribute.iter().map(|at| format!("{}={:?}{:?}{}", at.name, at.ints, at.floats, if at.i != 0 { format!(" i{}", at.i) } else { String::new() })).collect();
            println!("{} {:?} -> {:?} {}", n.op_type, n.input, n.output, attrs.join(" "));
        }
        for t in g.initializer.iter() {
            println!("W {} {:?} dt{}", t.name, t.dims, t.data_type);
        }
    }
    Ok(())
}
