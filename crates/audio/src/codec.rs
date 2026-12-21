//! Opus codec wrapper for encoding and decoding audio frames.
//!
//! Wraps the `opus` crate to provide a simple interface for 48 kHz mono VoIP audio.
//! Uses 20 ms frames (960 samples at 48 kHz).
//!
//! Encoder enables inband FEC so the decoder can recover lost frames from
//! the next arriving packet. The decoder exposes separate methods for normal
//! decode, FEC recovery, and PLC (packet loss concealment).

use anyhow::{Context, Result};
use tracing::debug;

/// Opus frame duration: 20 ms at 48 kHz = 960 samples.
pub const FRAME_SIZE: usize = 960;

/// Maximum size of an encoded Opus packet in bytes.
pub const MAX_PACKET_SIZE: usize = 4000;

/// Expected packet loss percentage hint for the encoder's FEC rate.
const EXPECTED_LOSS_PERCENT: i32 = 3;

/// Opus encoder producing compressed audio packets from PCM input.
pub struct OpusEncoder {
    inner: opus::Encoder,
}

impl OpusEncoder {
    /// Create a new Opus encoder for 48 kHz mono voice audio.
    ///
    /// Configuration:
    ///   - `Application::Voip` — retains Opus's built-in DTX and comfort noise.
    ///   - `Signal::Voice` — biases toward SILK mode for cleaner speech encoding.
    ///   - 48 kbps — preserves fricative bandwidth (library default can be 12 kbps).
    ///   - Inband FEC — embeds recovery data for the previous frame (~20% overhead).
    ///   - Complexity 10 — best noise shaping at negligible CPU cost for mono.
    pub fn new() -> Result<Self> {
        let mut encoder = opus::Encoder::new(
            crate::SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .context("Failed to create Opus encoder")?;

        encoder
            .set_bitrate(opus::Bitrate::Bits(48_000))
            .context("Failed to set Opus bitrate")?;

        encoder.set_dtx(true).context("Failed to enable Opus DTX")?;

        encoder
            .set_complexity(10)
            .context("Failed to set Opus complexity")?;

        encoder
            .set_signal(opus::Signal::Voice)
            .context("Failed to set Opus signal type")?;

        encoder
            .set_inband_fec(true)
            .context("Failed to enable Opus inband FEC")?;

        encoder
            .set_packet_loss_perc(EXPECTED_LOSS_PERCENT)
            .context("Failed to set Opus packet loss percentage")?;

        debug!(
            sample_rate = crate::SAMPLE_RATE,
            frame_size = FRAME_SIZE,
            bitrate_bps = 48_000,
            dtx = true,
            complexity = 10,
            signal = "voice",
            inband_fec = true,
            expected_loss_pct = EXPECTED_LOSS_PERCENT,
            "Opus encoder created"
        );

        Ok(Self { inner: encoder })
    }

    /// Encode a frame of f32 PCM samples (960 samples = 20 ms) into Opus.
    ///
    /// Returns the number of bytes written to `output`.
    pub fn encode(&mut self, pcm: &[f32], output: &mut [u8]) -> Result<usize> {
        let len = self
            .inner
            .encode_float(pcm, output)
            .context("Opus encode failed")?;
        Ok(len)
    }
}

/// Opus decoder producing PCM audio from compressed packets.
pub struct OpusDecoder {
    inner: opus::Decoder,
}

impl OpusDecoder {
    /// Create a new Opus decoder for 48 kHz mono audio.
    pub fn new() -> Result<Self> {
        let decoder = opus::Decoder::new(crate::SAMPLE_RATE, opus::Channels::Mono)
            .context("Failed to create Opus decoder")?;

        debug!(
            sample_rate = crate::SAMPLE_RATE,
            frame_size = FRAME_SIZE,
            "Opus decoder created"
        );

        Ok(Self { inner: decoder })
    }

    /// Decode an Opus packet into f32 PCM samples (normal path).
    ///
    /// `output` must be large enough for one frame (960 samples).
    /// Returns the number of samples decoded.
    pub fn decode(&mut self, data: &[u8], output: &mut [f32]) -> Result<usize> {
        let samples = self
            .inner
            .decode_float(data, output, false)
            .context("Opus decode failed")?;
        Ok(samples)
    }

    /// Recover a lost frame using FEC data embedded in `next_packet`.
    ///
    /// Call this *before* the normal [`decode`](Self::decode) of `next_packet`
    /// when the previous packet was lost. The recovered audio is an
    /// approximation — lower bandwidth than the original, but far better
    /// than silence or PLC.
    pub fn decode_fec(&mut self, next_packet: &[u8], output: &mut [f32]) -> Result<usize> {
        let samples = self
            .inner
            .decode_float(next_packet, output, true)
            .context("Opus FEC decode failed")?;
        Ok(samples)
    }

    /// Synthesize a continuation frame when no packet is available (PLC).
    ///
    /// Opus extrapolates from its internal state to produce a smooth
    /// transition rather than hard silence. Use as a last resort when
    /// neither the original packet nor FEC recovery is possible.
    pub fn decode_plc(&mut self, output: &mut [f32]) -> Result<usize> {
        let samples = self
            .inner
            .decode_float(&[], output, false)
            .context("Opus PLC decode failed")?;
        Ok(samples)
    }
}
