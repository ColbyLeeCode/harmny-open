//! Platform-specific handling: firewall guidance, permission requests,
//! sleep/wake detection, and network change detection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{debug, info};

// ─── Platform events ────────────────────────────────────────────────────────

/// Events detected by platform-specific monitors.
#[derive(Debug, Clone)]
pub enum PlatformEvent {
    /// System resumed from sleep/suspend. The duration is approximate time asleep.
    ResumedFromSleep { asleep_for: Duration },
    /// Network interfaces changed (e.g., WiFi reconnect, Ethernet unplug).
    NetworkChanged,
}

// ─── Sleep/wake detection ───────────────────────────────────────────────────

/// Detects system sleep/wake by monitoring for time jumps.
///
/// A background task ticks every second. If the elapsed wall-clock time
/// between ticks exceeds a threshold, we infer the system was asleep.
pub async fn sleep_wake_monitor(
    tx: mpsc::UnboundedSender<PlatformEvent>,
    running: Arc<AtomicBool>,
) {
    const TICK_INTERVAL: Duration = Duration::from_secs(1);
    const SLEEP_THRESHOLD: Duration = Duration::from_secs(5);

    let mut last_tick = Instant::now();
    let mut interval = tokio::time::interval(TICK_INTERVAL);

    while running.load(Ordering::Relaxed) {
        interval.tick().await;
        let now = Instant::now();
        let elapsed = now.duration_since(last_tick);

        if elapsed > SLEEP_THRESHOLD {
            let asleep_for = elapsed.saturating_sub(TICK_INTERVAL);
            info!(?asleep_for, "System wake detected (time jump)");
            if tx
                .send(PlatformEvent::ResumedFromSleep { asleep_for })
                .is_err()
            {
                break;
            }
        }
        last_tick = now;
    }
    debug!("Sleep/wake monitor stopped");
}

// ─── Network change detection ───────────────────────────────────────────────

/// Detects network interface changes by periodically checking the local IP.
///
/// When the default local IP changes, it likely means the user switched
/// networks (WiFi ↔ Ethernet, reconnected after sleep, etc.) and an ICE
/// restart should be triggered.
pub async fn network_change_monitor(
    tx: mpsc::UnboundedSender<PlatformEvent>,
    running: Arc<AtomicBool>,
) {
    const POLL_INTERVAL: Duration = Duration::from_secs(3);

    let mut last_ip = detect_local_ip_string();
    let mut interval = tokio::time::interval(POLL_INTERVAL);

    while running.load(Ordering::Relaxed) {
        interval.tick().await;
        let current_ip = detect_local_ip_string();

        if current_ip != last_ip {
            info!(old = ?last_ip, new = ?current_ip, "Network change detected");
            last_ip = current_ip;
            if tx.send(PlatformEvent::NetworkChanged).is_err() {
                break;
            }
        }
    }
    debug!("Network change monitor stopped");
}

fn detect_local_ip_string() -> Option<String> {
    rip_transport::webrtc::detect_local_ip()
        .ok()
        .map(|ip| ip.to_string())
}

// ─── Windows: Firewall guidance ─────────────────────────────────────────────

/// Returns a user-facing message explaining the Windows Firewall prompt.
///
/// On first launch, Windows will show a firewall dialog when the app
/// tries to listen on a network port (for the SFU). This provides
/// clear guidance to the user.
#[cfg(target_os = "windows")]
pub fn firewall_guidance() -> &'static str {
    "Windows Firewall will ask to allow rip-disc network access.\n\
     Please click \"Allow access\" — this is needed for voice chat to work.\n\
     You only need to do this once. If you accidentally blocked it,\n\
     go to Windows Settings → Privacy & Security → Windows Firewall → \
     Allow an app through firewall, and enable rip-disc."
}

#[cfg(not(target_os = "windows"))]
pub fn firewall_guidance() -> &'static str {
    ""
}

/// Check if this is likely the first run on Windows (no firewall rule exists yet).
/// Returns true if we should show the firewall guidance.
#[cfg(target_os = "windows")]
pub fn should_show_firewall_guidance() -> bool {
    let marker = first_run_marker_path();
    if marker.exists() {
        return false;
    }
    // Create the marker so we only show this once.
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&marker, "1");
    true
}

#[cfg(not(target_os = "windows"))]
pub fn should_show_firewall_guidance() -> bool {
    false
}

// ─── macOS: Microphone permissions ──────────────────────────────────────────

/// Returns guidance text for macOS microphone permission denial.
#[cfg(target_os = "macos")]
pub fn mic_permission_denied_guidance() -> &'static str {
    "Microphone access was denied.\n\
     To fix this, go to System Settings → Privacy & Security → Microphone,\n\
     then enable the toggle for rip-disc.\n\
     You may need to restart the app after granting permission."
}

#[cfg(not(target_os = "macos"))]
pub fn mic_permission_denied_guidance() -> &'static str {
    "Microphone access is required for voice chat."
}

/// Check if we should show mic permission guidance (macOS only).
/// On macOS, if audio capture fails, it's likely a permission issue.
pub fn should_show_mic_guidance(audio_error: &str) -> bool {
    #[cfg(target_os = "macos")]
    {
        let lower = audio_error.to_lowercase();
        lower.contains("permission")
            || lower.contains("not allowed")
            || lower.contains("no input")
            || lower.contains("input audio device")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = audio_error;
        false
    }
}

// ─── Helpers ────────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
fn first_run_marker_path() -> std::path::PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("harmny-community")
        .join(".first_run_done")
}
