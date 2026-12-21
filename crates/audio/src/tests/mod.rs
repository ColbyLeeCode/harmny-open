//! Consolidated unit tests for the audio crate.
//!
//! Integration tests (public API) remain in `tests/` at the crate root.

#[cfg(test)]
mod codec;
#[cfg(test)]
mod devices;
#[cfg(test)]
mod dsp;
#[cfg(test)]
mod dsp_agc;
#[cfg(test)]
mod dsp_noise_suppressor;
#[cfg(test)]
mod utils;
