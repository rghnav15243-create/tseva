//! Prints the op counts of a model's typed graph at fixed input shapes (V=1 lists every node):
//! cargo run --release -p tseva-ai --example gpuprobe -- model.onnx f32:1,3,518,518 [i64:1,64,64 ...]
use std::collections::BTreeMap;
use tseva_ai::tract::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let mut m = onnx().with_ignore_output_shapes(true).with_ignore_value_info(true).model_for_path(&a[1]).unwrap();
    for (i, spec) in a[2..].iter().enumerate() {
        let (dt, sh) = spec.split_once(':').unwrap();
        let shape: Vec<usize> = sh.split(',').map(|s| s.parse().unwrap()).collect();
        let dt = match dt {
            "f32" => f32::datum_type(),
            "i64" => i64::datum_type(),
            _ => u8::datum_type(),
        };
        m = m.with_input_fact(i, InferenceFact::dt_shape(dt, &shape[..])).unwrap();
    }
    let t = m.into_typed().unwrap().into_decluttered().unwrap();
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for n in t.nodes() {
        *count.entry(n.op().name().to_string()).or_default() += 1;
    }
    println!("{count:?}");
    if std::env::var_os("V").is_some() {
        for n in t.nodes() {
            println!("{} {} {:?} {:?} <- {:?}", n.id, n.op().name(), if n.op().name() == "Const" { String::new() } else { format!("{:?}", n.op()) }, n.outputs.iter().map(|o| format!("{:?}{:?}", o.fact.datum_type, o.fact.shape)).collect::<Vec<_>>(), n.inputs);
        }
    }
}
