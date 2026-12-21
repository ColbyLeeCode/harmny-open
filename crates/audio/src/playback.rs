//! Speaker playback using cpal.
//!
//! Provides [`AudioPlayback`] which opens an output device and requests
//! f32 PCM samples through a user-supplied callback.
//!
//! The callback always works with **mono 48 kHz** samples. If the output
//! device requires a different channel count or sample rate the driver
//! transparently handles the conversion:
//!   - **Channels**: mono samples are duplicated across all output channels.
//!   - **Sample rate**: sinc-interpolation resampling from 48 kHz to the
//!     device's native rate via [`crate::resampler::StreamResampler`].

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleRate, StreamConfig};
use tracing::{error, info};

use crate::resampler::StreamResampler;

/// Plays audio to a system output device.
///
/// The stream runs on a dedicated audio thread managed by cpal.
/// Drop the struct to stop playback.
pub struct AudioPlayback {
    _stream: cpal::Stream,
}

impl AudioPlayback {
    /// Start playing audio.
    ///
    /// If `device_name` is `Some`, try to open that device; fall back to the
    /// default output device if the named device is not found.  Pass `None`
    /// to use the system default directly.
    ///
    /// `fill_samples` is called to fill a **mono 48 kHz** buffer with f32 PCM
    /// samples. If insufficient data is available the callback should fill
    /// remaining slots with `0.0` (silence).
    ///
    /// Channel duplication and sample-rate conversion are handled internally.
    pub fn start<F>(device_name: Option<&str>, fill_samples: F) -> Result<Self>
    where
        F: FnMut(&mut [f32]) + Send + 'static,
    {
        let host = cpal::default_host();
        let device = match device_name {
            Some(name) => find_output_device(&host, name).unwrap_or_else(|| {
                info!(requested = name, "Output device not found, using default");
                host.default_output_device()
                    .expect("No output audio device available")
            }),
            None => host
                .default_output_device()
                .context("No output audio device available")?,
        };

        info!(
            device = %device.name().unwrap_or_else(|_| "<unknown>".into()),
            "Using output device"
        );

        // ---- Negotiate a config the device accepts ----
        // Priority: (48 kHz, mono) → (48 kHz, default ch) → (default rate, default ch)
        let default_cfg = device
            .default_output_config()
            .context("Cannot query default output config")?;
        let default_ch = default_cfg.channels();
        let default_rate = default_cfg.sample_rate().0;

        let (use_rate, use_ch) = {
            let probe = |rate: u32, ch: u16| -> bool {
                let cfg = StreamConfig {
                    channels: ch,
                    sample_rate: SampleRate(rate),
                    buffer_size: BufferSize::Default,
                };
                device
                    .build_output_stream(
                        &cfg,
                        |_: &mut [f32], _: &cpal::OutputCallbackInfo| {},
                        |_| {},
                        None,
                    )
                    .is_ok()
            };

            if probe(crate::SAMPLE_RATE, crate::CHANNELS) {
                (crate::SAMPLE_RATE, crate::CHANNELS)
            } else if probe(crate::SAMPLE_RATE, default_ch) {
                info!(
                    channels = default_ch,
                    "Using device default channel count (48 kHz)"
                );
                (crate::SAMPLE_RATE, default_ch)
            } else {
                info!(
                    sample_rate = default_rate,
                    channels = default_ch,
                    "Using full device default config"
                );
                (default_rate, default_ch)
            }
        };

        let config = StreamConfig {
            channels: use_ch,
            sample_rate: SampleRate(use_rate),
            buffer_size: BufferSize::Default,
        };

        let channels = use_ch as usize;
        let device_rate = use_rate;
        let need_resample = device_rate != crate::SAMPLE_RATE;
        let need_upmix = channels > 1;

        let mut callback = fill_samples;

        // Scratch buffer for mono 48 kHz samples pulled from the callback.
        let mut mono48_buf: Vec<f32> = Vec::new();
        // Temporary mono buffer for writing to the device output (same-rate path).
        let mut mono_device_buf: Vec<f32> = Vec::new();

        // Only construct the resampler when the device isn't already at 48 kHz.
        let mut resampler: Option<StreamResampler> = if need_resample {
            match StreamResampler::new(crate::SAMPLE_RATE, device_rate) {
                Ok(r) => Some(r),
                Err(e) => {
                    error!(%e, "Failed to create playback resampler, falling back to passthrough");
                    None
                }
            }
        } else {
            None
        };

        let stream = device
            .build_output_stream(
                &config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let total_device_frames = data.len() / channels;

                    // Fast path: mono 48 kHz — pass through directly.
                    if !need_resample && !need_upmix {
                        callback(data);
                        return;
                    }

                    // Same rate, just upmix mono → multi-channel.
                    if !need_resample {
                        mono_device_buf.resize(total_device_frames, 0.0);
                        callback(&mut mono_device_buf[..total_device_frames]);
                        upmix_mono_to_interleaved(
                            &mono_device_buf[..total_device_frames],
                            data,
                            channels,
                        );
                        return;
                    }

                    // Resampling path: pull source chunks until the resampler's
                    // output queue has enough frames to fill the device buffer.
                    let rs = match resampler.as_mut() {
                        Some(r) => r,
                        None => {
                            // Resampler unavailable — pull direct 48kHz into device as fallback.
                            mono48_buf.resize(total_device_frames, 0.0);
                            callback(&mut mono48_buf[..total_device_frames]);
                            if need_upmix {
                                upmix_mono_to_interleaved(
                                    &mono48_buf[..total_device_frames],
                                    data,
                                    channels,
                                );
                            } else {
                                data.copy_from_slice(&mono48_buf[..total_device_frames]);
                            }
                            return;
                        }
                    };

                    while rs.pending() < total_device_frames {
                        mono48_buf.resize(rs.chunk_in, 0.0);
                        callback(&mut mono48_buf[..rs.chunk_in]);
                        rs.push(&mono48_buf[..rs.chunk_in]);
                    }

                    // Drain resampled output into the device buffer (interleaved if needed).
                    mono_device_buf.resize(total_device_frames, 0.0);
                    let written = rs.drain_into(&mut mono_device_buf[..total_device_frames]);
                    // Zero-fill any shortfall (shouldn't happen, but guard for safety).
                    mono_device_buf[written..total_device_frames].fill(0.0);

                    if need_upmix {
                        upmix_mono_to_interleaved(
                            &mono_device_buf[..total_device_frames],
                            data,
                            channels,
                        );
                    } else {
                        data.copy_from_slice(&mono_device_buf[..total_device_frames]);
                    }
                },
                move |err| {
                    error!(%err, "Playback stream error");
                },
                None,
            )
            .context("Failed to build output stream")?;

        stream.play().context("Failed to start playback stream")?;
        info!(
            device_sample_rate = device_rate,
            device_channels = channels,
            resampling = need_resample,
            upmixing = need_upmix,
            "Audio playback started"
        );

        Ok(Self { _stream: stream })
    }
}

/// Duplicate each mono sample across all interleaved output channels.
fn upmix_mono_to_interleaved(mono: &[f32], interleaved: &mut [f32], channels: usize) {
    for (frame, &sample) in mono.iter().enumerate() {
        for c in 0..channels {
            interleaved[frame * channels + c] = sample;
        }
    }
}

fn find_output_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    host.output_devices()
        .ok()?
        .find(|d| d.name().ok().as_deref() == Some(name))
}
