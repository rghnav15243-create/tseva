//! Reads the AI Denoise network (NAFNet, trained on real camera noise) from its ONNX file
//! into named weight arrays. The network itself runs on the graphics card in lumen-develop.

use std::collections::HashMap;
use std::path::Path;

use tract_onnx::prelude::Framework;

use crate::{AiError, Result};

/// The model file (NAFNet-SIDD width 32, MIT licence, half-precision weights).
pub const DENOISE_FILE: &str = "nafnet-sidd-w32-fp16.onnx";

/// Every weight, by its PyTorch name ("encoders.0.0.conv1.weight", …). The layer norms'
/// scale and shift, which the export left unnamed, get the names "<block>.norm1.weight"
/// and "<block>.norm1.bias" (same for norm2).
pub fn load_denoise_weights(path: &Path) -> Result<HashMap<String, Vec<f32>>> {
    let model = tract_onnx::onnx().proto_model_for_path(path).map_err(|e| AiError(format!("{}: {e}", path.display())))?;
    let g = model.graph.as_ref().ok_or_else(|| AiError("model has no graph".into()))?;
    let mut w: HashMap<String, Vec<f32>> = HashMap::new();
    for t in &g.initializer {
        w.insert(t.name.clone(), values(t)?);
    }
    // Map "onnx::Mul_123" / "onnx::Add_124" to the norm they belong to, from the node using it.
    for n in &g.node {
        let kind = match n.op_type.as_str() {
            "Mul" => "weight",
            "Add" => "bias",
            _ => continue,
        };
        let Some(input) = n.input.iter().find(|i| i.starts_with("onnx::")) else { continue };
        let Some(out) = n.output.first() else { continue };
        // "/encoders.0/encoders.0.0/norm1/Mul_output_0"
        let parts: Vec<&str> = out.split('/').collect();
        if parts.len() >= 5 && parts[3].starts_with("norm") {
            if let Some(v) = w.remove(input) {
                w.insert(format!("{}.{}.{kind}", parts[2], parts[3]), v);
            }
        }
    }
    if !w.contains_key("intro.weight") || !w.contains_key("middle_blks.0.norm1.weight") {
        return Err(AiError("not the expected denoise model".into()));
    }
    Ok(w)
}

fn values(t: &tract_onnx::pb::TensorProto) -> Result<Vec<f32>> {
    match t.data_type {
        // FLOAT
        1 if !t.float_data.is_empty() => Ok(t.float_data.clone()),
        1 => Ok(t.raw_data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()),
        // FLOAT16
        10 if !t.raw_data.is_empty() => Ok(t.raw_data.chunks_exact(2).map(|b| f16(u16::from_le_bytes([b[0], b[1]]))).collect()),
        10 => Ok(t.int32_data.iter().map(|&v| f16(v as u16)).collect()),
        d => Err(AiError(format!("weight {} has unsupported type {d}", t.name))),
    }
}

/// IEEE half → f32.
fn f16(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let man = (h & 0x3ff) as f32;
    sign * match exp {
        0 => man * 2f32.powi(-24),
        31 => if man == 0.0 { f32::INFINITY } else { f32::NAN },
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn half_floats() {
        assert_eq!(super::f16(0x3c00), 1.0);
        assert_eq!(super::f16(0xc000), -2.0);
        assert_eq!(super::f16(0x3555), 0.33325195);
    }
}
