//! Streaming sinc resampler for mono f32 audio.
//!
//! Wraps [`rubato::SincFixedIn`] to handle arbitrary-sized input chunks by
//! accumulating samples internally and flushing in fixed-size blocks.
//! Suitable for real-time audio callbacks where buffer sizes vary per call.
//!
//! # Usage (capture — push model)
//! ```ignore
//! let mut rs = StreamResampler::new(44_100, 48_000)?;
//! rs.push(device_samples);                   // accumulate + resample
//! let mut out = vec![0.0; rs.pending()];
//! rs.drain_into(&mut out);                   // consume output
//! ```
//!
//! # Usage (playback — pull model)
//! ```ignore
//! let mut rs = StreamResampler::new(48_000, 44_100)?;
//! while rs.pending() < needed_device_frames {
//!     rs.push(&source_48k_chunk);
//! }
//! rs.drain_into(&mut device_output);
//! ```

use anyhow::{anyhow, Result};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use tracing::warn;

/// Input chunk duration (milliseconds). Controls resampler latency vs. overhead.
const CHUNK_MS: f64 = 10.0;
/// Sinc filter half-length. Higher = sharper roll-off, more CPU.
const SINC_LEN: usize = 128;
/// Fractional cutoff (relative to Nyquist). 0.95 = 95% passband.
const F_CUTOFF: f32 = 0.95;
/// Oversampling factor for the sinc look-up table.
const OVERSAMPLING: usize = 256;
/// Compact the output buffer when this many dead-zone samples accumulate.
const COMPACT_THRESHOLD: usize = 4096;

/// Streaming mono resampler converting between two fixed sample rates.
///
/// Input and output are both mono f32 PCM. The caller is responsible for
/// downmixing multichannel audio before pushing and for upmixing afterward.
pub struct StreamResampler {
    inner: SincFixedIn<f32>,
    /// Device-rate samples accumulated but not yet processed.
    in_accum: Vec<f32>,
    /// Resampled output samples waiting to be drained.
    out_buf: Vec<f32>,
    /// Read cursor into `out_buf`. Avoids O(n) front-drain on every pop.
    out_start: usize,
    /// Rubato channel-major input buffer (mono = one inner Vec).
    ch_in: Vec<Vec<f32>>,
    /// Number of input frames per rubato call (10 ms of input).
    pub chunk_in: usize,
}

impl StreamResampler {
    /// Create a resampler from `input_hz` to `output_hz`.
    ///
    /// Uses cubic sinc interpolation with a 128-tap filter. This is
    /// dramatically better than linear interpolation for speech quality,
    /// with negligible CPU overhead for voice-rate mono audio.
    pub fn new(input_hz: u32, output_hz: u32) -> Result<Self> {
        let ratio = output_hz as f64 / input_hz as f64;
        let chunk_in = ((input_hz as f64 * CHUNK_MS / 1000.0).round() as usize).max(64);

        let params = SincInterpolationParameters {
            sinc_len: SINC_LEN,
            f_cutoff: F_CUTOFF,
            interpolation: SincInterpolationType::Cubic,
            oversampling_factor: OVERSAMPLING,
            window: WindowFunction::BlackmanHarris2,
        };

        let inner = SincFixedIn::<f32>::new(ratio, 2.0, params, chunk_in, 1).map_err(|e| {
            anyhow!("Failed to create sinc resampler ({input_hz}→{output_hz} Hz): {e}")
        })?;

        let chunk_out_max = inner.output_frames_max();

        Ok(Self {
            ch_in: vec![vec![0.0f32; chunk_in]],
            inner,
            in_accum: Vec::with_capacity(chunk_in * 2),
            out_buf: Vec::with_capacity(chunk_out_max * 4),
            out_start: 0,
            chunk_in,
        })
    }

    /// Push `input` mono samples. Complete `chunk_in`-sized blocks are
    /// resampled immediately; the rest are held until the next [`push`].
    pub fn push(&mut self, input: &[f32]) {
        self.in_accum.extend_from_slice(input);
        self.process_available_chunks();
    }

    /// Number of resampled output samples ready to drain.
    pub fn pending(&self) -> usize {
        self.out_buf.len() - self.out_start
    }

    /// Copy up to `output.len()` pending samples into `output`.
    ///
    /// Returns the number of samples written. If fewer samples are available
    /// than requested, only the available portion is written; the caller
    /// should zero-fill any remainder.
    pub fn drain_into(&mut self, output: &mut [f32]) -> usize {
        let available = self.pending();
        let take = output.len().min(available);
        output[..take].copy_from_slice(&self.out_buf[self.out_start..self.out_start + take]);
        self.out_start += take;
        if self.out_start >= COMPACT_THRESHOLD {
            self.out_buf.drain(..self.out_start);
            self.out_start = 0;
        }
        take
    }

    /// Process all complete `chunk_in`-sized blocks from `in_accum`.
    fn process_available_chunks(&mut self) {
        let mut pos = 0;
        while pos + self.chunk_in <= self.in_accum.len() {
            self.ch_in[0].copy_from_slice(&self.in_accum[pos..pos + self.chunk_in]);
            pos += self.chunk_in;
            match self.inner.process(&self.ch_in, None) {
                Ok(out) => self.out_buf.extend_from_slice(&out[0]),
                Err(e) => warn!("Sinc resampler processing error: {e}"),
            }
        }
        if pos > 0 {
            self.in_accum.drain(..pos);
        }
    }
}
