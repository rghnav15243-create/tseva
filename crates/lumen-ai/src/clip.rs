//! Visual Search: OpenAI CLIP ViT-B/32 (MIT; ONNX export by Xenova/transformers.js, 32-bit
//! floats: the 8-bit export ran ~25x slower in tract). A photo and a text become 512
//! numbers each; the closer they point the same way, the better the text describes the
//! photo. Runs on this computer only (~0.15 s per photo, ~0.12 s per search text).

use std::collections::HashMap;

use super::*;
use recognize::{find_model_file, normalize};

pub const CLIP_VISION_FILE: &str = "clip_vit_b32_vision.onnx";
pub const CLIP_TEXT_FILE: &str = "clip_vit_b32_text.onnx";
/// CLIP's byte-pair merges (merges.txt of openai/clip-vit-base-patch32).
pub const CLIP_MERGES_FILE: &str = "clip_merges.txt";
pub const CLIP_DIM: usize = 512;
const CONTEXT: usize = 77;
const SOT: i64 = 49406;
const EOT: i64 = 49407;

/// Whether the Visual Search models are installed.
pub fn clip_available(data_dir: Option<&Path>) -> bool {
    [CLIP_VISION_FILE, CLIP_TEXT_FILE, CLIP_MERGES_FILE].iter().all(|f| find_model_file(data_dir, f).is_some())
}

/// The image half of CLIP.
pub struct ClipImage {
    plan: Plan,
}

impl ClipImage {
    pub fn load(data_dir: Option<&Path>) -> Result<Self> {
        let p = find_model_file(data_dir, CLIP_VISION_FILE).ok_or_else(|| AiError(format!("{CLIP_VISION_FILE} missing")))?;
        // The export's own shape notes name a "batch_size"; ignoring them lets tract work
        // the shapes out from the fixed input.
        let plan = tract_onnx::onnx()
            .with_ignore_value_info(true)
            .model_for_path(&p)?
            .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), [1usize, 3, 224, 224]))?
            .into_optimized()?
            .into_runnable()?;
        Ok(Self { plan })
    }

    /// Unit-length description of a photo (any size; a 256 px thumbnail is plenty).
    pub fn embed(&self, img: &RgbImage) -> Result<Vec<f32>> {
        // CLIP's preprocessing: short edge to 224 (bicubic), centre crop, normalise.
        let (w, h) = (img.width().max(1), img.height().max(1));
        let s = 224.0 / w.min(h) as f32;
        let (rw, rh) = (((w as f32 * s).round() as u32).max(224), ((h as f32 * s).round() as u32).max(224));
        let small = image::imageops::resize(img, rw, rh, image::imageops::FilterType::CatmullRom);
        let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
        const MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
        const STD: [f32; 3] = [0.268_629_54, 0.261_302_58, 0.275_777_11];
        let mut data = vec![0f32; 3 * 224 * 224];
        for y in 0..224 {
            for x in 0..224 {
                let p = small.get_pixel(ox + x, oy + y);
                for c in 0..3 {
                    data[c * 224 * 224 + (y * 224 + x) as usize] = (p[c] as f32 / 255.0 - MEAN[c]) / STD[c];
                }
            }
        }
        let t: Tensor = tract_ndarray::Array4::from_shape_vec((1, 3, 224, 224), data).expect("shape").into();
        let out = self.plan.run(tvec!(t.into()))?;
        pick_embedding(&out)
    }
}

/// The output with CLIP_DIM numbers (image_embeds / text_embeds), made unit length.
fn pick_embedding(out: &TVec<TValue>) -> Result<Vec<f32>> {
    for o in out.iter() {
        if o.len() == CLIP_DIM {
            let mut v = f32s(o)?;
            normalize(&mut v);
            return Ok(v);
        }
    }
    Err(AiError("CLIP: no embedding output".into()))
}

/// The text half of CLIP, with its tokenizer.
pub struct ClipText {
    plan: Plan,
    tok: Tokenizer,
    /// The model takes an attention mask as a second input.
    mask_input: bool,
}

impl ClipText {
    pub fn load(data_dir: Option<&Path>) -> Result<Self> {
        let p = find_model_file(data_dir, CLIP_TEXT_FILE).ok_or_else(|| AiError(format!("{CLIP_TEXT_FILE} missing")))?;
        let m = find_model_file(data_dir, CLIP_MERGES_FILE).ok_or_else(|| AiError(format!("{CLIP_MERGES_FILE} missing")))?;
        let tok = Tokenizer::new(&std::fs::read_to_string(&m).map_err(|e| AiError(e.to_string()))?);
        let mut model = tract_onnx::onnx().with_ignore_value_info(true).model_for_path(&p)?;
        let mask_input = model.input_outlets()?.len() > 1;
        let fact = InferenceFact::dt_shape(i64::datum_type(), [1usize, CONTEXT]);
        model = model.with_input_fact(0, fact.clone())?;
        if mask_input {
            model = model.with_input_fact(1, fact)?;
        }
        Ok(Self { plan: model.into_optimized()?.into_runnable()?, tok, mask_input })
    }

    /// Unit-length description of a text, said as "a photo of …".
    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut ids = vec![SOT];
        ids.extend(self.tok.encode(&format!("a photo of {}", text.trim())));
        ids.truncate(CONTEXT - 1);
        ids.push(EOT);
        let len = ids.len();
        // Padded with the end token, as the transformers tokenizer does (the model reads
        // the first end token; the causal mask keeps padding out of it).
        ids.resize(CONTEXT, EOT);
        let t: Tensor = tract_ndarray::Array2::from_shape_vec((1, CONTEXT), ids).expect("shape").into();
        let out = if self.mask_input {
            let mask: Vec<i64> = (0..CONTEXT).map(|i| i64::from(i < len)).collect();
            let m: Tensor = tract_ndarray::Array2::from_shape_vec((1, CONTEXT), mask).expect("shape").into();
            self.plan.run(tvec!(t.into(), m.into()))?
        } else {
            self.plan.run(tvec!(t.into()))?
        };
        pick_embedding(&out)
    }
}

/// CLIP's byte-level BPE tokenizer (lower case, no ftfy).
pub struct Tokenizer {
    ranks: HashMap<(String, String), usize>,
    vocab: HashMap<String, i64>,
    byte_char: [char; 256],
}

/// GPT-2's map from bytes to printable characters.
fn bytes_to_unicode() -> Vec<(u8, char)> {
    let mut bs: Vec<u32> = (b'!' as u32..=b'~' as u32).chain(0xA1..=0xAC).chain(0xAE..=0xFF).collect();
    let mut cs = bs.clone();
    let mut n = 0;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    bs.into_iter().zip(cs).map(|(b, c)| (b as u8, char::from_u32(c).unwrap())).collect()
}

impl Tokenizer {
    pub fn new(merges_txt: &str) -> Self {
        let order = bytes_to_unicode();
        let mut byte_char = [' '; 256];
        for &(b, c) in &order {
            byte_char[b as usize] = c;
        }
        // The vocabulary as CLIP builds it: bytes, bytes + </w>, every merge, two specials.
        let mut list: Vec<String> = order.iter().map(|&(_, c)| c.to_string()).collect();
        list.extend(order.iter().map(|&(_, c)| format!("{c}</w>")));
        let mut ranks = HashMap::new();
        for (i, line) in merges_txt.lines().filter(|l| !l.starts_with("#version")).enumerate() {
            let Some((a, b)) = line.split_once(' ') else { continue };
            ranks.insert((a.to_string(), b.to_string()), i);
            list.push(format!("{a}{b}"));
        }
        list.push("<|startoftext|>".into());
        list.push("<|endoftext|>".into());
        let vocab = list.into_iter().enumerate().map(|(i, s)| (s, i as i64)).collect();
        Self { ranks, vocab, byte_char }
    }

    /// Word pieces as CLIP's regex splits them: letters, single digits, contractions,
    /// runs of other symbols.
    fn words(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c.is_whitespace() {
                i += 1;
                continue;
            }
            if c == '\'' {
                let rest: String = chars[i + 1..chars.len().min(i + 3)].iter().collect();
                if let Some(s) = ["re", "ve", "ll", "s", "t", "m", "d"].iter().find(|s| rest.starts_with(**s)) {
                    out.push(format!("'{s}"));
                    i += 1 + s.len();
                    continue;
                }
            }
            let start = i;
            if c.is_alphabetic() {
                while i < chars.len() && chars[i].is_alphabetic() {
                    i += 1;
                }
            } else if c.is_numeric() {
                i += 1;
            } else {
                while i < chars.len() && !chars[i].is_whitespace() && !chars[i].is_alphabetic() && !chars[i].is_numeric() {
                    i += 1;
                }
            }
            out.push(chars[start..i].iter().collect());
        }
        out
    }

    fn bpe(&self, word: &str) -> Vec<String> {
        let mut parts: Vec<String> = word.bytes().map(|b| self.byte_char[b as usize].to_string()).collect();
        if let Some(last) = parts.last_mut() {
            last.push_str("</w>");
        }
        loop {
            let best = (0..parts.len().saturating_sub(1))
                .filter_map(|i| self.ranks.get(&(parts[i].clone(), parts[i + 1].clone())).map(|r| (*r, i)))
                .min();
            let Some((_, at)) = best else { break };
            // Merge every occurrence of this pair, left to right.
            let pair = (parts[at].clone(), parts[at + 1].clone());
            let mut merged = Vec::with_capacity(parts.len());
            let mut i = 0;
            while i < parts.len() {
                if i + 1 < parts.len() && parts[i] == pair.0 && parts[i + 1] == pair.1 {
                    merged.push(format!("{}{}", parts[i], parts[i + 1]));
                    i += 2;
                } else {
                    merged.push(parts[i].clone());
                    i += 1;
                }
            }
            parts = merged;
        }
        parts
    }

    /// Token ids (without the start and end tokens).
    pub fn encode(&self, text: &str) -> Vec<i64> {
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        Self::words(&clean).iter().flat_map(|w| self.bpe(w)).filter_map(|p| self.vocab.get(&p).copied()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs the models (scripts/fetch-models.ps1); skipped without them.
    #[test]
    fn tokenizer_matches_clip() {
        let Some(m) = find_model_file(None, CLIP_MERGES_FILE) else { return };
        let t = Tokenizer::new(&std::fs::read_to_string(m).unwrap());
        assert_eq!(t.encode("a photo of a dog"), vec![320, 1125, 539, 320, 1929]);
        assert_eq!(t.vocab.len(), 49408);
    }

    #[test]
    fn text_finds_matching_photo() {
        if !clip_available(None) {
            return;
        }
        let (img, txt) = (ClipImage::load(None).unwrap(), ClipText::load(None).unwrap());
        // A plain red square should match "red" better than "green".
        let red = img.embed(&RgbImage::from_pixel(300, 200, image::Rgb([220, 20, 20]))).unwrap();
        let t0 = std::time::Instant::now();
        let (r, g) = (txt.embed("something red").unwrap(), txt.embed("something green").unwrap());
        eprintln!("two texts in {:?}", t0.elapsed());
        assert!(recognize::cosine(&red, &r) > recognize::cosine(&red, &g));
    }
}
