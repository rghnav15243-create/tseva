//! Cheap log2 / exp2 for the per-pixel path.
//!
//! Plain arithmetic and bit tricks with no branches and no library calls, so the compiler can
//! turn loops that use them into SSE / AVX2 code. Accurate to a couple of f32 steps, far below one
//! 8-bit level. They only do additions and multiplications (no fused multiply-add is ever
//! introduced), so every CPU path gives the same bits.

/// log2(x) for normal, positive x (callers clamp to 1e-5 or more first).
#[inline(always)]
pub(crate) fn log2(x: f32) -> f32 {
    let b = x.to_bits();
    let e = ((b >> 23) as i32 - 127) as f32;
    // Mantissa in [1, 2); fold it to [0.707, 1.414) so the series below converges fast.
    let m = f32::from_bits((b & 0x007f_ffff) | 0x3f80_0000);
    let big = m > 1.414_213_5;
    let m = if big { m * 0.5 } else { m };
    let e = if big { e + 1.0 } else { e };
    // log2(m) = 2/ln2 * atanh(t), t = (m-1)/(m+1): an odd series in t.
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let p = 2.885_39 + t2 * (0.961_796_7 + t2 * (0.577_078_0 + t2 * (0.412_198_6 + t2 * 0.320_598_9)));
    e + t * p
}

/// 2^x, for x within about ±126 (clamped).
#[inline(always)]
pub(crate) fn exp2(x: f32) -> f32 {
    let x = x.clamp(-126.0, 126.0);
    // Nearest integer by the add-and-subtract trick (no rounding instruction needed).
    let r = (x + 12_582_912.0) - 12_582_912.0;
    let f = x - r;
    // 2^f for |f| <= 0.5: Taylor series of e^(f ln2).
    let p = 1.0 + f * (0.693_147_2 + f * (0.240_226_5 + f * (0.055_504_11 + f * (0.009_618_129 + f * (0.001_333_355_8 + f * (0.000_154_035_3 + f * 0.000_015_252_7))))));
    p * f32::from_bits(((r as i32 + 127) as u32) << 23)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_library() {
        let mut worst = 0f32;
        let mut x = 1e-5f32;
        while x < 2000.0 {
            // Within a couple of f32 steps of the answer.
            worst = worst.max((log2(x) - x.log2()).abs() / (1e-6 + 1.5e-7 * x.log2().abs()));
            x *= 1.0007;
        }
        assert!(worst < 1.0, "log2 error {worst} (in allowed units)");
        let mut worst = 0f32;
        let mut x = -30.0f32;
        while x < 30.0 {
            let (a, b) = (exp2(x), x.exp2());
            worst = worst.max(((a - b) / b).abs());
            x += 0.00037;
        }
        assert!(worst < 3e-7, "exp2 relative error {worst}");
    }
}
