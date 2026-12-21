//! Audio device enumeration and hot-swap detection.
//!
//! Provides a [`DeviceWatcher`] that polls for device additions/removals
//! and notifies via a callback. Also includes platform-specific edge-case
//! handling for device enumeration.

use cpal::traits::{DeviceTrait, HostTrait};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

/// A detected change in the audio device set.
#[derive(Debug, Clone)]
pub enum DeviceChange {
    /// A new input device appeared.
    InputAdded(String),
    /// An input device was removed.
    InputRemoved(String),
    /// A new output device appeared.
    OutputAdded(String),
    /// An output device was removed.
    OutputRemoved(String),
}

/// Polls the system audio device list for changes and reports additions/removals.
///
/// cpal does not provide native device-change callbacks on all platforms,
/// so we poll at a configurable interval (default 2 seconds).
pub struct DeviceWatcher {
    running: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DeviceWatcher {
    /// Start watching for device changes. `on_change` is called on a
    /// background thread whenever devices are added or removed.
    pub fn start<F>(on_change: F) -> Self
    where
        F: Fn(DeviceChange) + Send + 'static,
    {
        Self::start_with_interval(Duration::from_secs(2), on_change)
    }

    pub fn start_with_interval<F>(interval: Duration, on_change: F) -> Self
    where
        F: Fn(DeviceChange) + Send + 'static,
    {
        let running = Arc::new(AtomicBool::new(true));
        let r = running.clone();

        let handle = std::thread::Builder::new()
            .name("device-watcher".into())
            .spawn(move || {
                let mut known_inputs = list_input_names();
                let mut known_outputs = list_output_names();
                debug!(
                    inputs = known_inputs.len(),
                    outputs = known_outputs.len(),
                    "Device watcher started"
                );

                while r.load(Ordering::Relaxed) {
                    std::thread::sleep(interval);
                    if !r.load(Ordering::Relaxed) {
                        break;
                    }

                    let current_inputs = list_input_names();
                    let current_outputs = list_output_names();

                    // Detect added inputs.
                    for name in current_inputs.difference(&known_inputs) {
                        info!(device = %name, "Input device added");
                        on_change(DeviceChange::InputAdded(name.clone()));
                    }
                    // Detect removed inputs.
                    for name in known_inputs.difference(&current_inputs) {
                        info!(device = %name, "Input device removed");
                        on_change(DeviceChange::InputRemoved(name.clone()));
                    }
                    // Detect added outputs.
                    for name in current_outputs.difference(&known_outputs) {
                        info!(device = %name, "Output device added");
                        on_change(DeviceChange::OutputAdded(name.clone()));
                    }
                    // Detect removed outputs.
                    for name in known_outputs.difference(&current_outputs) {
                        info!(device = %name, "Output device removed");
                        on_change(DeviceChange::OutputRemoved(name.clone()));
                    }

                    known_inputs = current_inputs;
                    known_outputs = current_outputs;
                }

                debug!("Device watcher stopped");
            })
            .expect("failed to spawn device-watcher thread");

        Self {
            running,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

// ─── Device enumeration helpers ─────────────────────────────────────────────

pub(crate) fn list_input_names() -> HashSet<String> {
    let host = cpal::default_host();
    host.input_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

pub(crate) fn list_output_names() -> HashSet<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

/// Check whether a named input device is currently available.
pub fn is_input_available(name: &str) -> bool {
    list_input_names().contains(name)
}

/// Check whether a named output device is currently available.
pub fn is_output_available(name: &str) -> bool {
    list_output_names().contains(name)
}

/// Get the default input device name, handling platform edge cases.
pub fn default_input_name() -> Option<String> {
    let host = cpal::default_host();
    let dev = host.default_input_device()?;
    match dev.name() {
        Ok(n) => Some(n),
        Err(e) => {
            warn!(%e, "Failed to get default input device name");
            None
        }
    }
}

/// Get the default output device name, handling platform edge cases.
pub fn default_output_name() -> Option<String> {
    let host = cpal::default_host();
    let dev = host.default_output_device()?;
    match dev.name() {
        Ok(n) => Some(n),
        Err(e) => {
            warn!(%e, "Failed to get default output device name");
            None
        }
    }
}
