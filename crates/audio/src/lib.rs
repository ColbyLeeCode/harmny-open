pub mod capture;
pub mod codec;
pub mod devices;
pub mod dsp;
pub mod metrics;
pub mod playback;
pub mod resampler;
pub mod utils;
pub mod voice_pipeline;

#[cfg(test)]
mod tests;

/// Audio sample rate used throughout the application (48kHz).
pub const SAMPLE_RATE: u32 = 48_000;

/// Single channel (mono) audio.
pub const CHANNELS: u16 = 1;

// ─── Device enumeration ──────────────────────────────────────────────────────

use cpal::traits::{DeviceTrait, HostTrait};

/// Return the names of all available audio input (microphone) devices.
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices()
        .map(|devices| devices.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// Return the names of all available audio output (speaker) devices.
pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|devices| devices.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}
