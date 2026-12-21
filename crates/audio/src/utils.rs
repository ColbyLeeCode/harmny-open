//! Shared audio utilities: RMS, coherence, and related helpers.
//!
//! Used by DSP and voice pipeline for frame-level analysis.

/// Root-mean-square of a block of samples.
#[inline]
pub fn block_rms(block: &[f32]) -> f32 {
    if block.is_empty() {
        return 0.0;
    }
    let sum_sq: f32 = block.iter().map(|s| s * s).sum();
    (sum_sq / block.len() as f32).sqrt()
}

/// Zero-crossing rate: crossings / (len - 1). Tonal signals have lower ZCR
/// than broadband noise for a given RMS.
#[inline]
pub fn block_zcr(block: &[f32]) -> f32 {
    if block.len() < 2 {
        return 0.0;
    }
    let crosses = block.windows(2).filter(|w| w[0] * w[1] < 0.0).count();
    crosses as f32 / (block.len() - 1) as f32
}

/// Coherence between two blocks: |dot(a,b)| / sqrt(power_a * power_b).
/// Returns 0.0 if either block has negligible power.
#[inline]
pub fn block_coherence(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let power_a: f32 = a.iter().map(|x| x * x).sum();
    let power_b: f32 = b.iter().map(|x| x * x).sum();
    if power_a <= 1e-8 || power_b <= 1e-8 {
        return 0.0;
    }
    dot.abs() / (power_a * power_b).sqrt()
}
