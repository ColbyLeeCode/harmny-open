//! Persistent user settings with push-to-talk binding support.

use iced::keyboard;
use iced::mouse;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

// ─── Voice activation mode ──────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceMode {
    VoiceActivity,
    PushToTalk,
}

// ─── Serializable wrappers for iced types ───────────────────────────────────

/// A keyboard key that can be serialized to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerKey {
    Named(String),
    Character(String),
    Unidentified,
}

impl SerKey {
    pub fn from_iced(key: &keyboard::Key) -> Self {
        match key {
            keyboard::Key::Named(n) => SerKey::Named(format!("{n:?}")),
            keyboard::Key::Character(c) => SerKey::Character(c.to_string()),
            keyboard::Key::Unidentified => SerKey::Unidentified,
        }
    }

    /// Check whether an incoming iced key matches this stored binding.
    pub fn matches(&self, key: &keyboard::Key) -> bool {
        match (self, key) {
            (SerKey::Named(a), keyboard::Key::Named(b)) => *a == format!("{b:?}"),
            (SerKey::Character(a), keyboard::Key::Character(b)) => a.as_str() == b.as_str(),
            (SerKey::Unidentified, keyboard::Key::Unidentified) => true,
            _ => false,
        }
    }

    pub fn display_name(&self) -> String {
        match self {
            SerKey::Named(n) => n.clone(),
            SerKey::Character(c) => c.to_uppercase(),
            SerKey::Unidentified => "Unknown".into(),
        }
    }
}

/// A mouse button that can be serialized to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SerMouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

impl SerMouseButton {
    pub fn from_iced(btn: mouse::Button) -> Self {
        match btn {
            mouse::Button::Left => SerMouseButton::Left,
            mouse::Button::Right => SerMouseButton::Right,
            mouse::Button::Middle => SerMouseButton::Middle,
            mouse::Button::Back => SerMouseButton::Back,
            mouse::Button::Forward => SerMouseButton::Forward,
            mouse::Button::Other(n) => SerMouseButton::Other(n),
        }
    }

    pub fn matches(&self, btn: mouse::Button) -> bool {
        *self == Self::from_iced(btn)
    }

    pub fn display_name(&self) -> String {
        match self {
            SerMouseButton::Left => "Mouse Left".into(),
            SerMouseButton::Right => "Mouse Right".into(),
            SerMouseButton::Middle => "Mouse Middle".into(),
            SerMouseButton::Back => "Mouse Back (X1)".into(),
            SerMouseButton::Forward => "Mouse Forward (X2)".into(),
            SerMouseButton::Other(n) => format!("Mouse Button {n}"),
        }
    }
}

// ─── PTT binding ────────────────────────────────────────────────────────────

/// A key or mouse button the user has bound for push-to-talk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PttBinding {
    Keyboard(SerKey),
    Mouse(SerMouseButton),
}

impl PttBinding {
    pub fn display_name(&self) -> String {
        match self {
            PttBinding::Keyboard(k) => k.display_name(),
            PttBinding::Mouse(b) => b.display_name(),
        }
    }

    /// Does the given keyboard key match this binding?
    pub fn matches_key(&self, key: &keyboard::Key) -> bool {
        match self {
            PttBinding::Keyboard(k) => k.matches(key),
            _ => false,
        }
    }

    /// Does the given mouse button match this binding?
    pub fn matches_mouse(&self, btn: mouse::Button) -> bool {
        match self {
            PttBinding::Mouse(b) => b.matches(btn),
            _ => false,
        }
    }
}

// ─── Settings ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub voice_mode: VoiceMode,
    pub ptt_binding: Option<PttBinding>,
    /// Notification sound volume: 0.0 (silent) to 1.0 (full).
    #[serde(default = "default_notification_volume")]
    pub notification_volume: f32,

    // ── Audio device settings ────────────────────────────────────────
    /// Selected input (microphone) device name, or `None` for system default.
    #[serde(default)]
    pub input_device: Option<String>,
    /// Selected output (speaker) device name, or `None` for system default.
    #[serde(default)]
    pub output_device: Option<String>,
    /// Microphone input volume: 0.0 (silent) to 1.0 (full).
    #[serde(default = "default_input_volume")]
    pub input_volume: f32,
    /// Speaker output volume: 0.0 (silent) to 1.0 (full).
    #[serde(default = "default_device_volume")]
    pub output_volume: f32,

    // ── Voice activity detection ─────────────────────────────────────
    /// VAD sensitivity: 0.0 (least sensitive, only loud sounds) to
    /// 1.0 (most sensitive, picks up quieter speech). Default 0.75.
    #[serde(default = "default_vad_sensitivity")]
    pub vad_sensitivity: f32,
    /// Enable client-side echo cancellation to reduce speaker feedback.
    #[serde(default = "default_echo_cancellation")]
    pub echo_cancellation: bool,
    /// Explicit laptop-speaker mode that favors reliability over full duplex.
    #[serde(default = "default_speaker_safe_mode")]
    pub speaker_safe_mode: bool,
    /// Noise suppression strength: 0.0 (off) to 1.0 (strong).
    #[serde(default = "default_noise_suppression_amount")]
    pub noise_suppression_amount: f32,

    // ── Appearance ───────────────────────────────────────────────────
    /// Font scale: 0.75 (small) to 1.5 (large). Default 1.0.
    #[serde(default = "default_font_scale")]
    pub font_scale: f32,

    // ── Network settings ─────────────────────────────────────────────
    /// STUN server address for NAT traversal (e.g. "stun.l.google.com:19302").
    /// Set to `None` to disable STUN (LAN-only mode).
    #[serde(default = "default_stun_server")]
    pub stun_server: Option<String>,

    // ── Chat persistence ─────────────────────────────────────────────
    /// Max chat storage per profile (MB). Oldest messages evicted when over limit. None = unlimited.
    #[serde(default)]
    pub chat_storage_limit_mb: Option<u64>,

    // ── Voice wizard ─────────────────────────────────────────────────
    /// Show the debug log panel in the voice wizard. Off by default to
    /// avoid UI lag from rapid metric formatting.
    #[serde(default)]
    pub wizard_debug_log: bool,

    // ── Beta access ───────────────────────────────────────────────────
    /// Beta key required by the signaling server. Without a valid key,
    /// all server API calls will be rejected with 401.
    #[serde(default)]
    pub beta_key: Option<String>,

    // ── Auto-update ──────────────────────────────────────────────────
    /// Automatically check for updates on startup (every 24 h).
    #[serde(default)]
    pub auto_update: bool,
    /// Unix timestamp of the last successful update check (throttle).
    #[serde(default)]
    pub last_update_check: Option<u64>,
}

/// Legacy settings format (pre-profile). Used for migration only.
#[derive(Debug, Deserialize)]
struct LegacySettings {
    #[serde(default)]
    user_name: Option<String>,
    #[serde(default)]
    _default_server_url: Option<String>,
}

fn default_vad_sensitivity() -> f32 {
    0.75
}

fn default_font_scale() -> f32 {
    1.0
}

pub fn clamp_voice_sensitivity(sensitivity: f32) -> f32 {
    sensitivity.clamp(0.0, 1.0)
}

fn default_notification_volume() -> f32 {
    0.5
}

fn default_input_volume() -> f32 {
    0.90
}

fn default_device_volume() -> f32 {
    1.0
}

fn default_echo_cancellation() -> bool {
    false
}

fn default_speaker_safe_mode() -> bool {
    false
}

fn default_noise_suppression_amount() -> f32 {
    1.0
}

fn default_stun_server() -> Option<String> {
    Some("stun.l.google.com:19302".into())
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            voice_mode: VoiceMode::VoiceActivity,
            ptt_binding: None,
            notification_volume: default_notification_volume(),
            input_device: None,
            output_device: None,
            input_volume: default_input_volume(),
            output_volume: default_device_volume(),
            vad_sensitivity: default_vad_sensitivity(),
            echo_cancellation: default_echo_cancellation(),
            speaker_safe_mode: default_speaker_safe_mode(),
            noise_suppression_amount: default_noise_suppression_amount(),
            font_scale: default_font_scale(),
            stun_server: default_stun_server(),
            chat_storage_limit_mb: None,
            wizard_debug_log: false,
            beta_key: None,
            auto_update: false,
            last_update_check: None,
        }
    }
}

impl Settings {
    /// Path for the global (legacy) settings file.
    fn legacy_config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("harmny-community")
            .join("settings.json")
    }

    /// Path for a profile-scoped settings file.
    fn profile_config_path(profile_dir: &std::path::Path) -> PathBuf {
        profile_dir.join("settings.json")
    }

    /// Locked audio settings (not user-configurable). These are forced on load.
    pub fn apply_locked_audio_defaults(&mut self) {
        self.echo_cancellation = default_echo_cancellation();
        self.speaker_safe_mode = default_speaker_safe_mode();
        self.noise_suppression_amount = default_noise_suppression_amount();
    }

    /// Load settings from a profile directory. Falls back to defaults if
    /// the file doesn't exist or is unparseable.
    pub fn load_from_profile(profile_dir: &std::path::Path) -> Self {
        let mut s = match std::fs::read_to_string(Self::profile_config_path(profile_dir)) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_else(|e| {
                tracing::warn!("failed to parse settings: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        s.apply_locked_audio_defaults();
        s
    }

    /// Load from legacy global path (for migration).
    pub fn load() -> Self {
        let mut s = match std::fs::read_to_string(Self::legacy_config_path()) {
            Ok(data) => serde_json::from_str(&data).unwrap_or_else(|e| {
                tracing::warn!("failed to parse settings: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        s.apply_locked_audio_defaults();
        s
    }

    /// Check that the saved device names still exist on this system.
    /// Revert to `None` (system default) if a device has disappeared.
    pub fn validate_devices(&mut self) {
        if let Some(ref name) = self.input_device {
            let devices = rip_audio::list_input_devices();
            if !devices.iter().any(|d| d == name) {
                tracing::info!(device = %name, "Saved input device not found, reverting to default");
                self.input_device = None;
            }
        }
        if let Some(ref name) = self.output_device {
            let devices = rip_audio::list_output_devices();
            if !devices.iter().any(|d| d == name) {
                tracing::info!(device = %name, "Saved output device not found, reverting to default");
                self.output_device = None;
            }
        }
    }

    /// Save settings to a profile directory.
    pub fn save_to_profile(&self, profile_dir: &std::path::Path) {
        let path = Self::profile_config_path(profile_dir);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string_pretty(self) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    tracing::warn!("failed to save settings: {e}");
                }
            }
            Err(e) => tracing::warn!("failed to serialize settings: {e}"),
        }
    }

    /// Legacy save (global path). Used during migration.
    pub fn save(&self) {
        let path = Self::legacy_config_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string_pretty(self) {
            Ok(json) => {
                if let Err(e) = std::fs::write(&path, json) {
                    tracing::warn!("failed to save settings: {e}");
                }
            }
            Err(e) => tracing::warn!("failed to serialize settings: {e}"),
        }
    }

    /// Migrate legacy global settings into a new profile. Returns the
    /// display name from the old settings, if present.
    pub fn migrate_legacy() -> Option<String> {
        let legacy_path = Self::legacy_config_path();
        if !legacy_path.exists() {
            return None;
        }
        let data = match std::fs::read_to_string(&legacy_path) {
            Ok(d) => d,
            Err(_) => return None,
        };
        let legacy: LegacySettings = serde_json::from_str(&data).unwrap_or(LegacySettings {
            user_name: None,
            _default_server_url: None,
        });

        let name = legacy.user_name.unwrap_or_else(|| "User".into());
        let profile_name = name
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect::<String>();

        if profile_name.is_empty() {
            return None;
        }

        if let Ok(profile) = rip_identity::profile::create_profile(&profile_name) {
            let settings = Self::load();
            settings.save_to_profile(&profile.data_dir);
            let _ = std::fs::remove_file(&legacy_path);
            tracing::info!(profile = %profile_name, "Migrated legacy settings to profile");
            Some(profile_name)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_safe_mode_round_trips_through_json() {
        let json = r#"{
            "voice_mode": "VoiceActivity",
            "ptt_binding": null,
            "notification_volume": 0.5,
            "input_device": null,
            "output_device": null,
            "input_volume": 1.0,
            "output_volume": 1.0,
            "vad_sensitivity": 0.5,
            "echo_cancellation": true,
            "speaker_safe_mode": true,
            "noise_suppression_amount": 0.55,
            "font_scale": 1.0,
            "stun_server": "stun.l.google.com:19302"
        }"#;

        let settings: Settings = serde_json::from_str(json).expect("settings should deserialize");
        assert!(settings.speaker_safe_mode);

        let serialized = serde_json::to_string(&settings).expect("settings should serialize");
        assert!(
            serialized.contains("\"speaker_safe_mode\":true"),
            "serialized settings should preserve speaker_safe_mode: {serialized}"
        );
    }
}
