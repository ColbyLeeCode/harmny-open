//! Microphone capture using cpal.
//!
//! Provides [`AudioCapture`] which opens an input device and delivers
//! f32 PCM sample chunks through a user-supplied callback.
//!
//! The callback always receives **mono 48 kHz** samples.  If the device
//! requires a different channel count or sample rate the driver
//! transparently handles the conversion:
//!   - **Channels**: multi-channel input is averaged down to mono.
//!   - **Sample rate**: sinc-interpolation resampling from the device's
//!     native rate to 48 kHz via [`crate::resampler::StreamResampler`].

use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleRate, StreamConfig};
use tracing::{error, info};

use crate::resampler::StreamResampler;

/// Captures audio from a system input device.
///
/// The stream runs on a dedicated audio thread managed by cpal.
/// Drop the struct to stop capturing.
pub struct AudioCapture {
    _stream: cpal::Stream,
}

impl AudioCapture {
    /// Start capturing audio.
    ///
    /// If `device_name` is `Some`, try to open that device; fall back to the
    /// default input device if the named device is not found.  Pass `None` to
    /// use the system default directly.
    ///
    /// `on_samples` is called on the audio thread with chunks of f32 PCM
    /// samples at 48 kHz mono.  Channel down-mixing and sample-rate
    /// conversion are handled internally.
    pub fn start<F>(device_name: Option<&str>, on_samples: F) -> Result<Self>
    where
        F: FnMut(&[f32]) + Send + 'static,
    {
        let host = cpal::default_host();
        let device = match device_name {
            Some(name) => find_input_device(&host, name).unwrap_or_else(|| {
                info!(requested = name, "Input device not found, using default");
                host.default_input_device()
                    .expect("No input audio device available")
            }),
            None => host
                .default_input_device()
                .context("No input audio device available")?,
        };

        info!(
            device = %device.name().unwrap_or_else(|_| "<unknown>".into()),
            "Using input device"
        );

        // ---- Negotiate a config the device accepts ----
        // Priority: (48 kHz, mono) → (48 kHz, default ch) → (default rate, default ch)
        let default_cfg = device
            .default_input_config()
            .context("Cannot query default input config")?;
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
                    .build_input_stream(
                        &cfg,
                        |_: &[f32], _: &cpal::InputCallbackInfo| {},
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
        let need_downmix = channels > 1;

        let mut callback = on_samples;
        let mut mono_buf: Vec<f32> = Vec::new();
        let mut rs_out: Vec<f32> = Vec::new();

        // Only construct the resampler when the device isn't already at 48 kHz.
        let mut resampler: Option<StreamResampler> = if need_resample {
            match StreamResampler::new(device_rate, crate::SAMPLE_RATE) {
                Ok(r) => Some(r),
                Err(e) => {
                    error!(%e, "Failed to create capture resampler, falling back to passthrough");
                    None
                }
            }
        } else {
            None
        };

        let stream = device
            .build_input_stream(
                &config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let device_frames = data.len() / channels;
                    if device_frames == 0 {
                        return;
                    }

                    // Fast path: already mono 48 kHz.
                    if !need_resample && !need_downmix {
                        callback(data);
                        return;
                    }

                    // Step 1: Down-mix to mono if multi-channel.
                    let mono: &[f32] = if need_downmix {
                        if mono_buf.len() < device_frames {
                            mono_buf.resize(device_frames, 0.0);
                        }
                        let inv = 1.0 / channels as f32;
                        for (frame, sample) in mono_buf[..device_frames].iter_mut().enumerate() {
                            let base = frame * channels;
                            let mut sum = 0.0f32;
                            for c in 0..channels {
                                sum += data[base + c];
                            }
                            *sample = sum * inv;
                        }
                        &mono_buf[..device_frames]
                    } else {
                        data
                    };

                    // Step 2: Sinc-resample device_rate → 48 kHz when needed.
                    match resampler.as_mut() {
                        Some(rs) => {
                            rs.push(mono);
                            let n = rs.pending();
                            if n > 0 {
                                rs_out.resize(n, 0.0);
                                rs.drain_into(&mut rs_out);
                                callback(&rs_out[..n]);
                            }
                        }
                        None => callback(mono),
                    }
                },
                move |err| {
                    error!(%err, "Capture stream error");
                },
                None,
            )
            .context("Failed to build input stream")?;

        stream.play().context("Failed to start capture stream")?;
        info!(
            device_sample_rate = device_rate,
            device_channels = channels,
            resampling = need_resample,
            downmixing = need_downmix,
            "Audio capture started"
        );

        Ok(Self { _stream: stream })
    }
}

fn find_input_device(host: &cpal::Host, name: &str) -> Option<cpal::Device> {
    host.input_devices()
        .ok()?
        .find(|d| d.name().ok().as_deref() == Some(name))
}
