//! rip-disc — desktop voice chat GUI.

mod api_client;
mod chat_store;
mod global_input;
pub mod platform;
pub mod recovery;
pub mod settings;
mod sounds;
mod theme;
pub mod updater;
mod views;
mod voice_engine;
mod voice_wizard;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iced::widget::{column, container, responsive, row, text, Space};
use iced::{keyboard, mouse, Element, Font, Length, Subscription, Task, Theme};

use rip_identity::credential::MemberCredential;
use rip_identity::delegation::AdminDelegation;
use rip_identity::storage::LocalGroupData;
use rip_signaling::protocol::GroupInfo;

struct PendingCredential {
    credential: MemberCredential,
    sender_id: Option<u32>,
    delegation: Option<AdminDelegation>,
}
use settings::{clamp_voice_sensitivity, PttBinding, SerKey, SerMouseButton, VoiceMode};
use views::diagnostics::VoiceStats;
use views::in_call::ParticipantState;
use voice_engine::{VoiceCommand, VoiceEvent};

use base64::Engine;
use clap::Parser;
use sysinfo::{Pid, ProcessesToUpdate, System};

/// On Windows, returns process private bytes (PagefileUsage) to match Task Manager.
/// Falls back to sysinfo working set on other platforms.
#[cfg(windows)]
fn process_private_memory_bytes() -> Option<u64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

    let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, std::process::id()) };
    let handle = handle.ok()?;
    let mut pmc = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetProcessMemoryInfo(handle, &mut pmc, pmc.cb).is_ok() };
    let _ = unsafe { CloseHandle(handle) };
    if ok {
        Some(pmc.PagefileUsage as u64)
    } else {
        None
    }
}

#[cfg(not(windows))]
fn process_private_memory_bytes() -> Option<u64> {
    None
}

const DEFAULT_SIGNAL_URL: &str = "http://127.0.0.1:8080";

fn should_auto_check_update(settings: &settings::Settings) -> bool {
    if !updater::configured() || !settings.auto_update || cfg!(debug_assertions) {
        return false;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    match settings.last_update_check {
        Some(last) => now.saturating_sub(last) >= updater::CHECK_INTERVAL_SECS,
        None => true,
    }
}

/// Returns whether the VAD gate should be enabled (apply voice sensitivity).
/// When true: only transmit when level exceeds sensitivity threshold.
/// Voice Activity: always on. PTT: on when unmuted (PTT held), off when muted.
fn effective_vad_gate(voice_mode: &VoiceMode, muted: bool) -> bool {
    match voice_mode {
        VoiceMode::VoiceActivity => true,
        VoiceMode::PushToTalk => !muted,
    }
}

// ─── CLI ─────────────────────────────────────────────────────────────────────

#[derive(Parser, Debug)]
#[command(name = "rip-disc", about = "Decentralized voice chat")]
struct Cli {
    /// Profile name (skips profile selection screen).
    #[arg(long)]
    profile: Option<String>,
    /// Media port for SFU (avoids conflicts when running multiple instances).
    #[arg(long, default_value = "0")]
    media_port: u16,
    /// Signal port for local SFU bridge (0 = OS-assigned, avoids conflicts).
    #[arg(long, default_value = "0")]
    signal_port: u16,
}

// ─── Application ─────────────────────────────────────────────────────────────

/// H-wave logo icon for window/taskbar (256×256 PNG).
const APP_ICON: &[u8] = include_bytes!("../../../assets/icons/app-icon.png");

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,rip_gui=info".into()),
        )
        .init();

    let icon =
        iced::window::icon::from_file_data(APP_ICON, None).expect("app-icon.png must be valid PNG");

    let window_settings = iced::window::Settings {
        icon: Some(icon),
        size: (960.0, 640.0).into(),
        ..Default::default()
    };

    iced::application(App::new, App::update, App::view)
        .title("harmny")
        .theme(|_: &App| Theme::Dark)
        .subscription(App::subscription)
        .window(window_settings)
        .default_font(Font::DEFAULT)
        .run()
}

// ─── State ───────────────────────────────────────────────────────────────────

/// Estimated row height (px) for chat virtualization.
const CHAT_ROW_HEIGHT: f32 = 60.0;
/// Header + padding for image rows (before image height).
const CHAT_IMAGE_ROW_HEADER: f32 = 44.0;
/// Default viewport height when not yet known (before first scroll).
const CHAT_VIEWPORT_DEFAULT: f32 = 300.0;

fn chat_row_height(entry: &chat_store::IndexEntry, viewport_h: f32) -> f32 {
    let vh = if viewport_h > 0.0 {
        viewport_h
    } else {
        CHAT_VIEWPORT_DEFAULT
    };
    if entry.has_image {
        CHAT_IMAGE_ROW_HEADER + (0.3 * vh)
    } else {
        CHAT_ROW_HEIGHT
    }
}

fn chat_cumulative_height(index: &chat_store::ChannelIndex, n: usize, viewport_h: f32) -> f32 {
    index.entries[..n.min(index.entries.len())]
        .iter()
        .map(|e| chat_row_height(e, viewport_h))
        .sum()
}

/// Compute visible range [start, end) for viewport [offset_y, offset_y + height].
fn chat_visible_range(
    index: &chat_store::ChannelIndex,
    offset_y: f32,
    viewport_h: f32,
) -> (usize, usize) {
    let total = index.entries.len();
    if total == 0 {
        return (0, 0);
    }
    let mut cum = 0.0_f32;
    let mut start = 0;
    for (i, e) in index.entries.iter().enumerate() {
        let h = chat_row_height(e, viewport_h);
        if cum <= offset_y && offset_y < cum + h {
            start = i;
            break;
        }
        cum += h;
    }
    let mut end = start;
    for (i, e) in index.entries.iter().enumerate().skip(start) {
        let h = chat_row_height(e, viewport_h);
        if cum < offset_y + viewport_h {
            end = i + 1;
        }
        cum += h;
    }
    (start, end.min(total))
}

/// In-memory chat state: index for virtualization, loaded messages for display.
struct ChatModel {
    index: chat_store::ChannelIndex,
    loaded: Vec<views::in_call::ChatEntry>,
    /// Start index of loaded slice (for virtualization).
    visible_start: usize,
}

impl ChatModel {
    fn new() -> Self {
        Self {
            index: chat_store::ChannelIndex::default(),
            loaded: Vec::new(),
            visible_start: 0,
        }
    }
    fn clear(&mut self) {
        self.index = chat_store::ChannelIndex::default();
        self.loaded.clear();
        self.visible_start = 0;
    }
    fn push(&mut self, entry: views::in_call::ChatEntry) {
        self.index.entries.push(chat_store::IndexEntry {
            id: entry.id,
            name: entry.name.clone(),
            timestamp: entry.timestamp,
            text_len: entry.text.len(),
            has_image: entry.image_data.is_some(),
            image_ref: None,
        });
        self.loaded.push(entry);
    }
    fn total_count(&self) -> usize {
        self.index.entries.len()
    }
    fn messages(&self) -> &[views::in_call::ChatEntry] {
        &self.loaded
    }
    fn visible_start(&self) -> usize {
        self.visible_start
    }
    fn index(&self) -> &chat_store::ChannelIndex {
        &self.index
    }
    /// Load messages for [start, end) from store. Replaces loaded.
    fn load_visible_range(&mut self, root: &std::path::Path, start: usize, end: usize) {
        let end = end.min(self.index.entries.len());
        if start >= end {
            self.loaded.clear();
            self.visible_start = start;
            return;
        }
        if let Ok(loaded) = chat_store::load_messages_range(root, &self.index, start, end) {
            self.loaded = loaded.into_iter().flatten().collect();
            self.visible_start = start;
        }
    }
    /// Get message by global index if in loaded range.
    fn get(&self, i: usize) -> Option<&views::in_call::ChatEntry> {
        if i >= self.visible_start && i < self.visible_start + self.loaded.len() {
            self.loaded.get(i - self.visible_start)
        } else {
            None
        }
    }
}

struct App {
    screen: Screen,
    signal_url: String,
    groups: Vec<GroupInfo>,
    selected_group: Option<String>,
    selected_channel: Option<String>,
    channel_name: String,

    // Profile & identity
    profile: Option<ProfileState>,
    local_groups: Vec<LocalGroupData>,
    profile_name_input: String,
    profile_names: Vec<String>,
    selected_profile_name: Option<String>,

    // Voice state
    voice_cmd_tx: Option<tokio::sync::mpsc::UnboundedSender<VoiceCommand>>,
    in_call: bool,
    /// When `true` and `in_call`, the main panel shows the group info view
    /// (channels, invite link, etc.) instead of the in-call participants view,
    /// without disconnecting from the active channel.
    in_call_group_panel: bool,
    my_id: Option<u32>,
    is_host: bool,
    muted: bool,
    deafened: bool,
    participants: Vec<ParticipantState>,
    active_speakers: Vec<u32>,
    stats: VoiceStats,
    show_diagnostics: bool,

    // Voice wizard (loopback test)
    show_voice_wizard: bool,
    voice_wizard_return_screen: Option<Screen>,
    loopback_running: bool,
    loopback_delay_ms: u32,
    loopback_stop: Option<Arc<AtomicBool>>,
    wizard_vad_sensitivity: f32,
    wizard_noise_suppression_amount: f32,
    wizard_echo_cancellation: bool,
    wizard_speaker_safe_mode: bool,
    wizard_live_params: Option<voice_wizard::LoopbackLiveParams>,
    wizard_log: Option<Arc<Mutex<voice_wizard::WizardLogState>>>,
    wizard_log_display: String,

    // UI state
    user_name: String,
    server_url_input: String,
    group_name_input: String,
    channel_name_input: String,
    invite_link_input: String,
    beta_key_input: String,
    generated_invite_link: Option<String>,
    show_add_server: bool,
    status_message: String,
    /// True while host migration is in progress (reconnecting).
    is_migrating: bool,
    /// True while intentionally switching channels (reconnecting to a new room).
    is_switching_channels: bool,
    /// Suppress join notification sounds until this instant (post-migration cooldown).
    migration_silence_until: Option<std::time::Instant>,
    loading: bool,

    // Settings & PTT
    settings: settings::Settings,
    capturing_ptt: bool,
    ptt_held: bool,
    /// Screen to return to when leaving settings.
    return_screen: Screen,

    // Audio device lists (populated when settings screen opens).
    input_devices: Vec<String>,
    output_devices: Vec<String>,

    // SFU port overrides from CLI (for multi-instance testing).
    sfu_media_port: u16,
    sfu_signal_port: u16,

    // Peer credential exchange: credentials received before the participant
    // is in the participants list. Keyed by sender's participant ID.
    pending_credentials: HashMap<u32, PendingCredential>,

    // Chat (persisted per channel, virtualized)
    chat_model: ChatModel,
    chat_input: String,
    chat_input_id: iced::widget::Id,
    chat_scroll_id: iced::widget::Id,
    chat_expanded_image: Option<usize>,
    /// Viewport height of chat scroll area (from on_scroll); used for image sizing.
    chat_viewport_height: Option<f32>,

    // Crash recovery.
    recovery_state: Option<recovery::SessionState>,
    /// Whether the first-run firewall guidance has been shown.
    _showed_firewall_guidance: bool,

    /// RAM (bytes) and CPU (%) for status bar. Updated every second.
    resource_stats: Option<(u64, f32)>,
    /// Persistent sysinfo instance for accurate CPU diff computation.
    sysinfo_system: Option<System>,

    // Auto-update state
    update_state: updater::UpdateState,
}

/// Loaded profile state (non-Clone because Keypair is not Clone).
struct ProfileState {
    name: String,
    public_key: [u8; 32],
    /// Ed25519 seed of the user's identity keypair — held in memory only,
    /// never serialized. Used to seal/unseal the group owner key at rest.
    keypair_seed: [u8; 32],
    data_dir: std::path::PathBuf,
}

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    CreateProfile,
    SelectProfile,
    /// Shown only when a server rejects the current key.
    BetaKeyRequired,
    Home,
    InCall,
    Settings,
}

// ─── Messages ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum Message {
    // Profile
    ProfileNameChanged(String),
    CreateProfile(String),
    SelectProfile(String),
    ProfileSelected(String),
    ShowCreateProfile,
    BackToSelectProfile,

    // Navigation
    SelectGroup(String),
    JoinChannel(String, String),
    ShowAddServer,
    HideAddServer,

    // Forms
    ServerUrlChanged(String),
    GroupNameChanged(String),
    ChannelNameChanged(String),
    UserNameChanged(String),
    ConnectToServer,
    CreateGroup,
    CreateChannel,

    // Local group/channel management
    CreateGroupLocal(String),
    CreateChannelLocal(String),
    JoinLocalChannel(usize, usize),

    // Invite flows
    InviteLinkInput(String),
    CreateInviteLink(usize),
    CopyInviteLink,
    RedeemInvite,
    /// Async result of invite redemption: (group_idx, channel_idx, session_token_or_err).
    InviteSessionTokenReceived(usize, usize, Result<String, String>),

    // Role management
    PromoteMember(u32, rip_identity::permissions::Permissions),
    KickMember(u32),
    RekeyGroup(usize),

    // Voice controls
    ToggleMute,
    ToggleDeafen,
    Disconnect,
    ToggleDiagnostics,

    // Chat
    ChatInputChanged(String),
    ChatSubmit,
    ChatAttachImage,
    ChatImageSelected(Result<Vec<u8>, String>),
    ChatImageExpand(Option<usize>),
    /// Viewport changed for chat virtualization (offset_y, height).
    ChatViewportChanged(f32, f32),
    /// Adjust a remote participant's local playback volume (id, 0.0..=2.0).
    SetUserVolume(u32, f32),

    // API results
    GroupsLoaded(Vec<GroupInfo>),
    GroupCreated(GroupInfo),
    ChannelCreated(String, rip_signaling::protocol::ChannelInfo),
    ApiError(String),
    /// Server rejected the beta key (401). Transitions to the beta key prompt.
    BetaKeyRejected,
    CancelBetaKey,

    // Settings
    OpenSettings,
    CloseSettings,
    SetVoiceMode(VoiceMode),
    SetNotificationVolume(f32),
    SetInputDevice(String),
    SetOutputDevice(String),
    SetInputVolume(f32),
    SetOutputVolume(f32),
    SetVadSensitivity(f32),
    SetEchoCancellation(bool),
    SetSpeakerSafeMode(bool),
    SetNoiseSuppressionAmount(f32),
    SetFontScale(f32),
    SetChatStorageLimitMb(Option<u64>),
    StartCapturePtt,
    CancelCapturePtt,
    ClearPttBinding,
    ResetSettingsToDefaults,
    /// Beta key text changed in the input field.
    BetaKeyChanged(String),
    /// User submitted the beta key (save + retry).
    SubmitBetaKey,

    // Auto-update
    CheckForUpdate,
    UpdateCheckResult(Result<Option<updater::UpdateInfo>, String>),
    UpdateDownloadProgress(f32),
    UpdateApply,
    UpdateVerified(Result<std::path::PathBuf, String>),
    ToggleAutoUpdate(bool),

    // Voice wizard
    OpenVoiceWizard,
    CloseVoiceWizard,
    SetLoopbackDelay(f32),
    SetWizardVadSensitivity(f32),
    SetWizardNoiseSuppression(f32),
    SetWizardEchoCancellation(bool),
    SetWizardSpeakerSafeMode(bool),
    StartVoiceWizard,
    StopVoiceWizard,
    VoiceWizardSpawned(Arc<AtomicBool>),
    WizardLogTick,
    CopyWizardLog,
    ToggleWizardDebugLog(bool),

    // Runtime events (keyboard/mouse for PTT binding capture)
    RuntimeEvent(iced::Event),

    // Global input events (PTT works even when window is unfocused)
    GlobalInput(global_input::GlobalInputEvent),

    // Voice engine events
    VoiceEngineEvent(VoiceEvent),

    // Crash recovery
    RejoinSession,
    DismissRecovery,

    /// Periodic tick to refresh RAM/CPU stats for status bar.
    ResourceStatsTick,
}

fn map_api_error(e: api_client::ApiError) -> Message {
    match e {
        api_client::ApiError::BetaKeyRequired => Message::BetaKeyRejected,
        other => Message::ApiError(other.to_string()),
    }
}

// ─── App implementation ──────────────────────────────────────────────────────

impl App {
    fn new() -> (Self, Task<Message>) {
        let cli = Cli::parse();

        // Determine initial screen based on profile state.
        let (screen, profile, settings, profile_names) = Self::resolve_profile(&cli);

        let user_name = profile
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "User".into());

        let local_groups = profile
            .as_ref()
            .map(|p| {
                rip_identity::storage::load_all_groups(&p.data_dir.join("credentials"))
                    .unwrap_or_default()
            })
            .unwrap_or_default();

        // Check for crash recovery.
        let recovery_state = recovery::check_recovery();
        if recovery_state.is_some() {
            tracing::info!("Recoverable session found — will offer rejoin");
        }

        // Windows firewall guidance on first run.
        let showed_firewall_guidance = platform::should_show_firewall_guidance();
        let status = if showed_firewall_guidance {
            platform::firewall_guidance().to_string()
        } else {
            String::new()
        };

        let startup_task = if should_auto_check_update(&settings) {
            Task::done(Message::CheckForUpdate)
        } else {
            Task::none()
        };

        (
            Self {
                screen,
                signal_url: String::new(),
                groups: Vec::new(),
                selected_group: None,
                selected_channel: None,
                channel_name: String::new(),

                profile,
                local_groups,
                profile_name_input: String::new(),
                profile_names,
                selected_profile_name: None,

                voice_cmd_tx: None,
                in_call: false,
                in_call_group_panel: false,
                my_id: None,
                is_host: false,
                muted: false,
                deafened: false,
                participants: Vec::new(),
                active_speakers: Vec::new(),
                stats: VoiceStats::default(),
                show_diagnostics: false,

                show_voice_wizard: false,
                voice_wizard_return_screen: None,
                loopback_running: false,
                loopback_delay_ms: 150,
                loopback_stop: None,
                wizard_vad_sensitivity: clamp_voice_sensitivity(settings.vad_sensitivity),
                wizard_noise_suppression_amount: settings.noise_suppression_amount,
                wizard_echo_cancellation: settings.echo_cancellation,
                wizard_speaker_safe_mode: settings.speaker_safe_mode,
                wizard_live_params: None,
                wizard_log: None,
                wizard_log_display: String::new(),

                user_name,
                server_url_input: DEFAULT_SIGNAL_URL.to_owned(),
                group_name_input: String::new(),
                channel_name_input: String::new(),
                invite_link_input: String::new(),
                beta_key_input: String::new(),
                generated_invite_link: None,
                show_add_server: false,
                status_message: status,
                is_migrating: false,
                is_switching_channels: false,
                migration_silence_until: None,
                loading: false,

                settings,
                capturing_ptt: false,
                ptt_held: false,
                return_screen: Screen::Home,

                input_devices: Vec::new(),
                output_devices: Vec::new(),

                sfu_media_port: cli.media_port,
                sfu_signal_port: cli.signal_port,

                pending_credentials: HashMap::new(),

                chat_model: ChatModel::new(),
                chat_input: String::new(),
                chat_input_id: iced::widget::Id::unique(),
                chat_scroll_id: iced::widget::Id::unique(),
                chat_expanded_image: None,
                chat_viewport_height: None,

                recovery_state,
                _showed_firewall_guidance: showed_firewall_guidance,

                resource_stats: None,
                sysinfo_system: None,

                update_state: updater::UpdateState::default(),
            },
            startup_task,
        )
    }

    fn save_settings(&self) {
        if let Some(ref p) = self.profile {
            self.settings.save_to_profile(&p.data_dir);
        } else {
            self.settings.save();
        }
    }

    /// Determine the initial screen and load profile based on CLI flags
    /// and on-disk profile state.
    fn resolve_profile(
        cli: &Cli,
    ) -> (
        Screen,
        Option<ProfileState>,
        settings::Settings,
        Vec<String>,
    ) {
        // Attempt legacy migration first.
        if let Some(migrated_name) = settings::Settings::migrate_legacy() {
            tracing::info!(profile = %migrated_name, "Migrated legacy settings");
        }

        // If --profile was passed, load or create that profile directly.
        if let Some(ref name) = cli.profile {
            match rip_identity::profile::load_profile(name) {
                Ok(p) => {
                    let mut s = settings::Settings::load_from_profile(&p.data_dir);
                    s.validate_devices();
                    let ps = ProfileState {
                        name: p.name.clone(),
                        public_key: p.public_key(),
                        keypair_seed: p.identity.seed(),
                        data_dir: p.data_dir,
                    };
                    return (Screen::Home, Some(ps), s, Vec::new());
                }
                Err(_) => {
                    // Auto-create.
                    if let Ok(p) = rip_identity::profile::create_profile(name) {
                        let s = settings::Settings::default();
                        s.save_to_profile(&p.data_dir);
                        let ps = ProfileState {
                            name: p.name.clone(),
                            public_key: p.public_key(),
                            keypair_seed: p.identity.seed(),
                            data_dir: p.data_dir,
                        };
                        return (Screen::Home, Some(ps), s, Vec::new());
                    }
                }
            }
        }

        // No --profile flag: detect profiles on disk.
        let names = rip_identity::profile::list_profiles().unwrap_or_default();
        match names.len() {
            0 => (
                Screen::CreateProfile,
                None,
                settings::Settings::default(),
                names,
            ),
            1 => {
                if let Ok(p) = rip_identity::profile::load_profile(&names[0]) {
                    let mut s = settings::Settings::load_from_profile(&p.data_dir);
                    s.validate_devices();
                    let ps = ProfileState {
                        name: p.name.clone(),
                        public_key: p.public_key(),
                        keypair_seed: p.identity.seed(),
                        data_dir: p.data_dir,
                    };
                    (Screen::Home, Some(ps), s, names)
                } else {
                    (
                        Screen::CreateProfile,
                        None,
                        settings::Settings::default(),
                        names,
                    )
                }
            }
            _ => (
                Screen::SelectProfile,
                None,
                settings::Settings::default(),
                names,
            ),
        }
    }

    /// Sample current process RAM (bytes) and CPU (%). Persists System for accurate CPU diff.
    fn sample_resource_stats(&mut self) {
        let pid = Pid::from_u32(std::process::id());
        if self.sysinfo_system.is_none() {
            self.sysinfo_system = Some(System::new_all());
        }
        if let Some(ref mut sys) = self.sysinfo_system {
            sys.refresh_processes(ProcessesToUpdate::All, true);
            if let Some(p) = sys.process(pid) {
                let num_cpus = sys.cpus().len().max(1);
                let cpu_pct = (p.cpu_usage() / num_cpus as f32).clamp(0.0, 100.0);
                let ram = process_private_memory_bytes().unwrap_or_else(|| p.memory());
                self.resource_stats = Some((ram, cpu_pct));
            }
        }
    }

    fn current_audio_config(&self) -> voice_engine::AudioConfig {
        voice_engine::AudioConfig {
            input_device: self.settings.input_device.clone(),
            output_device: self.settings.output_device.clone(),
            input_volume: self.settings.input_volume,
            output_volume: self.settings.output_volume,
            stun_server: self.settings.stun_server.clone(),
            vad_gate_enabled: effective_vad_gate(&self.settings.voice_mode, self.muted),
            vad_sensitivity: clamp_voice_sensitivity(self.settings.vad_sensitivity),
            echo_cancellation: self.settings.echo_cancellation,
            speaker_safe_mode: self.settings.speaker_safe_mode,
            noise_suppression_amount: self.settings.noise_suppression_amount,
        }
    }

    #[cfg(test)]
    fn new_for_tests() -> Self {
        Self {
            screen: Screen::Home,
            signal_url: String::new(),
            groups: Vec::new(),
            selected_group: None,
            selected_channel: None,
            channel_name: String::new(),
            profile: None,
            local_groups: Vec::new(),
            profile_name_input: String::new(),
            profile_names: Vec::new(),
            selected_profile_name: None,
            voice_cmd_tx: None,
            in_call: false,
            in_call_group_panel: false,
            my_id: None,
            is_host: false,
            muted: false,
            deafened: false,
            participants: Vec::new(),
            active_speakers: Vec::new(),
            stats: VoiceStats::default(),
            show_diagnostics: false,

            show_voice_wizard: false,
            voice_wizard_return_screen: None,
            loopback_running: false,
            loopback_delay_ms: 150,
            loopback_stop: None,
            wizard_vad_sensitivity: clamp_voice_sensitivity(0.5),
            wizard_noise_suppression_amount: 0.55,
            wizard_echo_cancellation: true,
            wizard_speaker_safe_mode: false,
            wizard_live_params: None,
            wizard_log: None,
            wizard_log_display: String::new(),

            user_name: "User".into(),
            server_url_input: DEFAULT_SIGNAL_URL.to_owned(),
            group_name_input: String::new(),
            channel_name_input: String::new(),
            invite_link_input: String::new(),
            beta_key_input: String::new(),
            generated_invite_link: None,
            show_add_server: false,
            status_message: String::new(),
            is_migrating: false,
            is_switching_channels: false,
            migration_silence_until: None,
            loading: false,
            settings: settings::Settings::default(),
            capturing_ptt: false,
            ptt_held: false,
            return_screen: Screen::Home,
            input_devices: Vec::new(),
            output_devices: Vec::new(),
            sfu_media_port: 0,
            sfu_signal_port: 0,
            pending_credentials: HashMap::new(),
            chat_model: ChatModel::new(),
            chat_input: String::new(),
            chat_input_id: iced::widget::Id::unique(),
            chat_scroll_id: iced::widget::Id::unique(),
            chat_expanded_image: None,
            chat_viewport_height: None,
            recovery_state: None,
            _showed_firewall_guidance: false,
            resource_stats: None,
            sysinfo_system: None,
            update_state: updater::UpdateState::default(),
        }
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            // ── Profile ──────────────────────────────────────────────
            Message::ProfileNameChanged(v) => {
                self.profile_name_input = v;
                Task::none()
            }
            Message::CreateProfile(name) => {
                if name.is_empty() {
                    self.status_message = "Profile name cannot be empty".into();
                    return Task::none();
                }
                match rip_identity::profile::create_profile(&name) {
                    Ok(p) => {
                        let s = settings::Settings::default();
                        s.save_to_profile(&p.data_dir);
                        self.user_name = p.name.clone();
                        self.local_groups = Vec::new();
                        self.settings = s;
                        self.profile = Some(ProfileState {
                            name: p.name.clone(),
                            public_key: p.public_key(),
                            keypair_seed: p.identity.seed(),
                            data_dir: p.data_dir,
                        });
                        self.screen = Screen::Home;
                        self.status_message.clear();
                    }
                    Err(e) => {
                        self.status_message = format!("Failed: {}", e);
                    }
                }
                Task::none()
            }
            Message::SelectProfile(name) => {
                self.selected_profile_name = Some(name);
                Task::none()
            }
            Message::ProfileSelected(name) => {
                match rip_identity::profile::load_profile(&name) {
                    Ok(p) => {
                        let mut s = settings::Settings::load_from_profile(&p.data_dir);
                        s.validate_devices();
                        self.user_name = p.name.clone();
                        self.local_groups =
                            rip_identity::storage::load_all_groups(&p.data_dir.join("credentials"))
                                .unwrap_or_default();
                        self.settings = s;
                        self.profile = Some(ProfileState {
                            name: p.name.clone(),
                            public_key: p.public_key(),
                            keypair_seed: p.identity.seed(),
                            data_dir: p.data_dir,
                        });
                        self.screen = Screen::Home;
                        self.status_message.clear();
                    }
                    Err(e) => {
                        self.status_message = format!("Failed to load profile: {}", e);
                    }
                }
                Task::none()
            }
            Message::ShowCreateProfile => {
                self.screen = Screen::CreateProfile;
                self.profile_name_input.clear();
                self.status_message.clear();
                Task::none()
            }
            Message::BackToSelectProfile => {
                self.screen = Screen::SelectProfile;
                self.profile_name_input.clear();
                self.status_message.clear();
                Task::none()
            }

            // ── Navigation ───────────────────────────────────────────
            Message::SelectGroup(id) => {
                // Only clear the active channel highlight when switching to a different group.
                // Clicking the group you are already in should just re-display the group view
                // without disrupting the in-call channel selection.
                if self.selected_group.as_deref() != Some(id.as_str()) {
                    self.selected_channel = None;
                }
                self.selected_group = Some(id.clone());

                // While in a call, clicking the group header shows the group panel
                // (invite links, channel list, etc.) overlaid on the in-call screen
                // without disconnecting.
                if self.in_call {
                    self.in_call_group_panel = true;
                    return Task::none();
                }

                // Local groups use numeric index IDs — no API call needed.
                if id.parse::<usize>().is_ok() {
                    return Task::none();
                }

                // Legacy server group: refresh from API.
                let url = self.signal_url.clone();
                if url.is_empty() {
                    return Task::none();
                }
                let gid = id;
                let bk = self.settings.beta_key.clone();
                Task::perform(
                    async move { api_client::get_group(&url, &gid, bk.as_deref()).await },
                    |result| match result {
                        Ok(group) => Message::GroupsLoaded(vec![group]),
                        Err(e) => map_api_error(e),
                    },
                )
            }

            Message::JoinChannel(group_id, channel_id) => {
                // If already connected to this exact channel, dismiss the group panel overlay
                // and return to the in-call view without triggering a reconnect.
                if self.in_call
                    && self.selected_group.as_deref() == Some(group_id.as_str())
                    && self.selected_channel.as_deref() == Some(channel_id.as_str())
                {
                    self.in_call_group_panel = false;
                    self.screen = Screen::InCall;
                    return Task::none();
                }

                self.selected_group = Some(group_id.clone());
                self.selected_channel = Some(channel_id.clone());

                // Find channel name.
                if let Some(group) = self.groups.iter().find(|g| g.id == group_id) {
                    if let Some(ch) = group.channels.iter().find(|c| c.id == channel_id) {
                        self.channel_name = ch.name.clone();
                    }
                }

                // Send join command to voice engine.
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::LeaveSession);
                    let ws_url = self
                        .signal_url
                        .replace("http://", "ws://")
                        .replace("https://", "wss://");
                    let _ = tx.send(VoiceCommand::JoinSession {
                        signal_url: ws_url,
                        group_id,
                        channel_id,
                        name: self.user_name.clone(),
                        can_host: true,
                        no_e2ee: false,
                        audio_config: self.current_audio_config(),
                        room_hash: None,
                        server_token: None,
                        media_port: self.sfu_media_port,
                        signal_port: self.sfu_signal_port,
                        identity_pk: self.profile.as_ref().map(|p| p.public_key),
                        host_nonce_context: None,
                        beta_key: self.settings.beta_key.clone(),
                    });

                    self.in_call = true;
                    self.in_call_group_panel = false;
                    self.screen = Screen::InCall;
                    self.is_switching_channels = true;
                    self.participants.clear();
                    self.status_message = "Connecting...".into();

                    // All users start muted when joining a channel.
                    // In PTT mode the key/button will momentarily unmute;
                    // in VA mode the user clicks the unmute button.
                    self.muted = true;
                    self.ptt_held = false;

                    let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                        &self.settings.voice_mode,
                        self.muted,
                    )));

                    // Save session state for crash recovery.
                    let ws_url = self
                        .signal_url
                        .replace("http://", "ws://")
                        .replace("https://", "wss://");
                    recovery::save_session(&recovery::SessionState {
                        signal_url: ws_url,
                        group_id: self.selected_group.clone().unwrap_or_default(),
                        channel_id: self.selected_channel.clone().unwrap_or_default(),
                        user_name: self.user_name.clone(),
                        channel_name: self.channel_name.clone(),
                        joined_at: recovery::unix_now(),
                    });
                }

                self.load_chat_for_channel();
                Task::none()
            }

            Message::ShowAddServer => {
                self.show_add_server = true;
                Task::none()
            }
            Message::HideAddServer => {
                self.show_add_server = false;
                Task::none()
            }

            // ── Forms ────────────────────────────────────────────────
            Message::ServerUrlChanged(v) => {
                self.server_url_input = v;
                Task::none()
            }
            Message::GroupNameChanged(v) => {
                self.group_name_input = v;
                Task::none()
            }
            Message::ChannelNameChanged(v) => {
                self.channel_name_input = v;
                Task::none()
            }
            Message::UserNameChanged(v) => {
                self.user_name = v;
                Task::none()
            }

            Message::ConnectToServer => {
                self.signal_url = self
                    .server_url_input
                    .trim()
                    .trim_end_matches('/')
                    .to_owned();
                if self.signal_url.is_empty() {
                    self.signal_url = DEFAULT_SIGNAL_URL.to_owned();
                }
                self.loading = true;
                let url = self.signal_url.clone();
                let bk = self.settings.beta_key.clone();
                Task::perform(
                    async move { api_client::list_groups(&url, bk.as_deref()).await },
                    |result| match result {
                        Ok(groups) => Message::GroupsLoaded(groups),
                        Err(e) => map_api_error(e),
                    },
                )
            }

            Message::CreateGroup => {
                let url = self.signal_url.clone();
                let name = self.group_name_input.clone();
                if name.is_empty() {
                    return Task::none();
                }
                self.group_name_input.clear();
                let bk = self.settings.beta_key.clone();
                Task::perform(
                    async move { api_client::create_group(&url, &name, bk.as_deref()).await },
                    |result| match result {
                        Ok(group) => Message::GroupCreated(group),
                        Err(e) => map_api_error(e),
                    },
                )
            }

            Message::CreateChannel => {
                let url = self.signal_url.clone();
                let gid = self.selected_group.clone().unwrap_or_default();
                let name = self.channel_name_input.clone();
                if name.is_empty() || gid.is_empty() {
                    return Task::none();
                }
                self.channel_name_input.clear();
                let gid_for_closure = gid.clone();
                let bk = self.settings.beta_key.clone();
                Task::perform(
                    async move { api_client::create_channel(&url, &gid, &name, bk.as_deref()).await },
                    move |result| match result {
                        Ok(ch) => Message::ChannelCreated(gid_for_closure.clone(), ch),
                        Err(e) => map_api_error(e),
                    },
                )
            }

            // ── Local group/channel management ─────────────────────
            Message::CreateGroupLocal(name) => {
                if name.is_empty() {
                    return Task::none();
                }
                if let Some(ref p) = self.profile {
                    let group_kp = rip_identity::keypair::Keypair::generate();
                    let group_pk = group_kp.public_key();

                    let default_ch_id =
                        rip_identity::channel::derive_channel_id(&group_pk, "general");
                    let default_ch = rip_identity::channel::ChannelEntry {
                        name: "general".into(),
                        id: default_ch_id,
                    };

                    // Self-issue owner credential.
                    let cred = rip_identity::credential::issue_credential(
                        &group_kp,
                        group_pk,
                        p.public_key,
                        &p.name,
                        rip_identity::permissions::Permissions::ROLE_OWNER,
                    );

                    let stored_cred = cred.ok().map(|c| rip_identity::storage::StoredCredential {
                        group_pk: c.group_pk,
                        member_pk: c.member_pk,
                        display_name: c.display_name,
                        permissions: c.permissions,
                        issued_at: c.issued_at,
                        issuer_pk: c.issuer_pk,
                        signature: c.signature,
                    });

                    let signal_ws = if self.signal_url.is_empty() {
                        DEFAULT_SIGNAL_URL
                            .replace("http://", "ws://")
                            .replace("https://", "wss://")
                    } else {
                        self.signal_url
                            .replace("http://", "ws://")
                            .replace("https://", "wss://")
                    };
                    let owner_key_enc = rip_identity::storage::seal_owner_key(
                        &group_kp.seed(),
                        &p.keypair_seed,
                        &group_pk,
                    )
                    .ok();
                    let data = rip_identity::storage::LocalGroupData {
                        group_pk,
                        group_name: name.clone(),
                        channels: vec![default_ch],
                        rendezvous: rip_identity::storage::RendezvousHint {
                            server_url: signal_ws,
                            server_token: String::new(),
                        },
                        credential: stored_cred,
                        delegation: None,
                        issuer_delegation: None,
                        owner_key_enc,
                        revocations: vec![],
                        pending_invite: None,
                        spent_invite_nonces: vec![],
                    };

                    let cred_dir = p.data_dir.join("credentials");
                    let _ = rip_identity::storage::save_group_data(&cred_dir, &data);
                    self.local_groups.push(data);
                    self.group_name_input.clear();
                    self.status_message = format!("Group '{}' created", name);
                }
                Task::none()
            }

            Message::CreateChannelLocal(name) => {
                if name.is_empty() {
                    return Task::none();
                }
                if let Some(ref p) = self.profile {
                    if let Some(ref gid) = self.selected_group {
                        if let Ok(idx) = gid.parse::<usize>() {
                            if let Some(group) = self.local_groups.get_mut(idx) {
                                let ch_id = rip_identity::channel::derive_channel_id(
                                    &group.group_pk,
                                    &name,
                                );
                                if !group.channels.iter().any(|c| c.id == ch_id) {
                                    group.channels.push(rip_identity::channel::ChannelEntry {
                                        name: name.clone(),
                                        id: ch_id,
                                    });
                                    let cred_dir = p.data_dir.join("credentials");
                                    let _ =
                                        rip_identity::storage::save_group_data(&cred_dir, group);
                                }
                                self.channel_name_input.clear();
                            }
                        }
                    }
                }
                Task::none()
            }

            Message::JoinLocalChannel(group_idx, channel_idx) => {
                // If already connected to this exact local channel, dismiss the group panel
                // overlay and return to the in-call view without triggering a reconnect.
                let current_group_id = format!("{}", group_idx);
                let current_ch_id = format!("{}", channel_idx);
                if self.in_call
                    && self.selected_group.as_deref() == Some(current_group_id.as_str())
                    && self.selected_channel.as_deref() == Some(current_ch_id.as_str())
                {
                    self.in_call_group_panel = false;
                    self.screen = Screen::InCall;
                    return Task::none();
                }

                let (
                    group_pk,
                    group_rendezvous,
                    ch_name,
                    ch_id,
                    has_pending_invite,
                    pending_token,
                    group_spent_nonces,
                ) = {
                    let Some(group) = self.local_groups.get(group_idx) else {
                        return Task::none();
                    };
                    let Some(ch) = group.channels.get(channel_idx) else {
                        return Task::none();
                    };
                    (
                        group.group_pk,
                        group.rendezvous.clone(),
                        ch.name.clone(),
                        ch.id,
                        group.pending_invite.is_some(),
                        group.pending_invite.as_ref().map(|inv| {
                            rip_identity::invite::InviteToken {
                                group_pk: inv.group_pk,
                                group_name: inv.group_name.clone(),
                                channels: inv.channels.clone(),
                                permissions: inv.permissions,
                                expires_at: inv.expires_at,
                                nonce: inv.nonce,
                                rendezvous: inv.rendezvous.clone(),
                                issuer_pk: inv.issuer_pk,
                                signature: inv.signature,
                            }
                        }),
                        group.spent_invite_nonces.clone(),
                    )
                };

                self.selected_group = Some(format!("{}", group_idx));
                self.selected_channel = Some(format!("{}", channel_idx));
                self.channel_name = ch_name.clone();

                self.load_chat_for_channel();

                let room_hash = rip_identity::channel::derive_room_hash(&group_pk, &ch_id);
                let server_url = if !group_rendezvous.server_url.is_empty() {
                    group_rendezvous.server_url.clone()
                } else if !self.signal_url.is_empty() {
                    self.signal_url
                        .replace("http://", "ws://")
                        .replace("https://", "wss://")
                } else {
                    DEFAULT_SIGNAL_URL
                        .replace("http://", "ws://")
                        .replace("https://", "wss://")
                };

                // New member joining via invite: redeem for a single-use session token first.
                if has_pending_invite {
                    if let Some(token) = pending_token {
                        self.status_message = "Redeeming invite…".into();
                        let http_url = server_url
                            .replace("ws://", "http://")
                            .replace("wss://", "https://");
                        let bk = self.settings.beta_key.clone();
                        return Task::perform(
                            async move {
                                api_client::redeem_invite(&http_url, &token, bk.as_deref())
                                    .await
                                    .map_err(|e| e.to_string())
                            },
                            move |r| Message::InviteSessionTokenReceived(group_idx, channel_idx, r),
                        );
                    }
                }

                // Credentialed member: use stored server token directly.
                let server_token = if group_rendezvous.server_token.is_empty() {
                    None
                } else {
                    Some(group_rendezvous.server_token.clone())
                };
                let host_nonce_context = self.profile.as_ref().map(|p| {
                    voice_engine::HostNonceContext::new(
                        p.data_dir.join("credentials"),
                        group_pk,
                        group_spent_nonces,
                    )
                });

                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::LeaveSession);
                    let _ = tx.send(VoiceCommand::JoinSession {
                        signal_url: server_url,
                        group_id: String::new(),
                        channel_id: String::new(),
                        name: self.user_name.clone(),
                        can_host: true,
                        no_e2ee: false,
                        audio_config: self.current_audio_config(),
                        room_hash: Some(room_hash),
                        server_token,
                        media_port: self.sfu_media_port,
                        signal_port: self.sfu_signal_port,
                        identity_pk: self.profile.as_ref().map(|p| p.public_key),
                        host_nonce_context,
                        beta_key: self.settings.beta_key.clone(),
                    });
                    self.in_call = true;
                    self.in_call_group_panel = false;
                    self.screen = Screen::InCall;
                    self.is_switching_channels = true;
                    self.participants.clear();
                    self.status_message = "Connecting...".into();
                    self.muted = true;
                    self.ptt_held = false;

                    let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                        &self.settings.voice_mode,
                        self.muted,
                    )));
                }
                Task::none()
            }

            Message::InviteSessionTokenReceived(group_idx, channel_idx, result) => {
                match result {
                    Err(e) => {
                        self.status_message = format!("Invite failed: {e}");
                    }
                    Ok(session_token) => {
                        let (group_pk, group_rendezvous, ch_id, group_spent_nonces) = {
                            let Some(group) = self.local_groups.get(group_idx) else {
                                self.status_message =
                                    "Group not found after invite redemption".into();
                                return Task::none();
                            };
                            let Some(ch) = group.channels.get(channel_idx) else {
                                self.status_message =
                                    "Channel not found after invite redemption".into();
                                return Task::none();
                            };
                            (
                                group.group_pk,
                                group.rendezvous.clone(),
                                ch.id,
                                group.spent_invite_nonces.clone(),
                            )
                        };

                        let room_hash = rip_identity::channel::derive_room_hash(&group_pk, &ch_id);
                        let server_url = if !group_rendezvous.server_url.is_empty() {
                            group_rendezvous.server_url.clone()
                        } else if !self.signal_url.is_empty() {
                            self.signal_url
                                .replace("http://", "ws://")
                                .replace("https://", "wss://")
                        } else {
                            DEFAULT_SIGNAL_URL
                                .replace("http://", "ws://")
                                .replace("https://", "wss://")
                        };

                        let host_nonce_context = self.profile.as_ref().map(|p| {
                            voice_engine::HostNonceContext::new(
                                p.data_dir.join("credentials"),
                                group_pk,
                                group_spent_nonces,
                            )
                        });

                        if let Some(ref tx) = self.voice_cmd_tx {
                            let _ = tx.send(VoiceCommand::LeaveSession);
                            let _ = tx.send(VoiceCommand::JoinSession {
                                signal_url: server_url,
                                group_id: String::new(),
                                channel_id: String::new(),
                                name: self.user_name.clone(),
                                can_host: true,
                                no_e2ee: false,
                                audio_config: self.current_audio_config(),
                                room_hash: Some(room_hash),
                                server_token: Some(session_token),
                                media_port: self.sfu_media_port,
                                signal_port: self.sfu_signal_port,
                                identity_pk: self.profile.as_ref().map(|p| p.public_key),
                                host_nonce_context,
                                beta_key: self.settings.beta_key.clone(),
                            });
                            self.in_call = true;
                            self.screen = Screen::InCall;
                            self.is_switching_channels = true;
                            self.participants.clear();
                            self.status_message = "Connecting...".into();
                            self.muted = true;
                            self.ptt_held = false;

                            let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                                &self.settings.voice_mode,
                                self.muted,
                            )));
                        }
                    }
                }
                Task::none()
            }

            // ── Invite flows ─────────────────────────────────────────
            Message::InviteLinkInput(val) => {
                self.invite_link_input = val;
                Task::none()
            }
            Message::CreateInviteLink(group_idx) => {
                self.generated_invite_link = None;
                if let (Some(ref p), Some(group)) =
                    (&self.profile, self.local_groups.get(group_idx))
                {
                    let has_invite_perm = group
                        .credential
                        .as_ref()
                        .map(|c| {
                            c.permissions
                                .contains(rip_identity::permissions::Permissions::CREATE_INVITE)
                        })
                        .unwrap_or(false);

                    let owner_seed = group.owner_key_enc.as_ref().and_then(|enc| {
                        rip_identity::storage::unseal_owner_key(
                            enc,
                            &p.keypair_seed,
                            &group.group_pk,
                        )
                        .ok()
                    });
                    if let Some(seed) = owner_seed {
                        // Owner path: sign with the group owner keypair.
                        let owner_kp = rip_identity::keypair::Keypair::from_seed(&seed);
                        let link = rip_identity::invite::create_invite(
                            &owner_kp,
                            group.group_pk,
                            &group.group_name,
                            &group.channels,
                            rip_identity::permissions::Permissions::ROLE_MEMBER,
                            &group.rendezvous,
                            600,
                        );
                        match link {
                            Ok(uri) => {
                                self.generated_invite_link = Some(uri);
                                self.status_message = "Invite link created".into();
                            }
                            Err(e) => {
                                self.status_message = format!("Failed to create invite: {e}");
                            }
                        }
                    } else if group.delegation.is_some() || has_invite_perm {
                        // Admin path: sign with the user's own identity key.
                        // delegation.is_some() — delegation cert is present (online grant)
                        // has_invite_perm      — credential carries CREATE_INVITE flag
                        let key_path = p.data_dir.join("identity.key");
                        match rip_identity::keypair::Keypair::load_from_file(&key_path) {
                            Ok(kp) => {
                                let label = if group.delegation.is_some() {
                                    "Invite link created (delegated)"
                                } else {
                                    "Invite link created"
                                };
                                let link = rip_identity::invite::create_invite(
                                    &kp,
                                    group.group_pk,
                                    &group.group_name,
                                    &group.channels,
                                    rip_identity::permissions::Permissions::ROLE_MEMBER,
                                    &group.rendezvous,
                                    600,
                                );
                                match link {
                                    Ok(uri) => {
                                        self.generated_invite_link = Some(uri);
                                        self.status_message = label.into();
                                    }
                                    Err(e) => {
                                        self.status_message =
                                            format!("Failed to create invite: {e}");
                                    }
                                }
                            }
                            Err(e) => {
                                self.status_message = format!("Could not load identity key: {e}");
                            }
                        }
                    } else {
                        self.status_message = "Only an admin or owner can create invites".into();
                    }
                }
                Task::none()
            }
            Message::CopyInviteLink => {
                if let Some(ref link) = self.generated_invite_link {
                    return iced::clipboard::write::<Message>(link.clone());
                }
                self.status_message = "Copied to clipboard".into();
                Task::none()
            }
            Message::RedeemInvite => {
                let input = self.invite_link_input.trim().to_string();
                if input.is_empty() {
                    self.status_message = "Paste an invite link first".into();
                    return Task::none();
                }
                match rip_identity::invite::parse_invite(&input) {
                    Ok(token) => {
                        // Owner-signed invites are fully verified here.
                        // Delegated invites can only be structurally checked at parse time
                        // (expiry + signature under issuer_pk); the full delegation chain is
                        // verified when the credential arrives from the group owner.
                        let verify_result =
                            rip_identity::invite::verify_invite(&token).or_else(|_| {
                                rip_identity::invite::verify_invite_signature_only(&token)
                            });
                        if let Err(e) = verify_result {
                            self.status_message = format!("Invalid invite: {e}");
                            return Task::none();
                        }

                        if self
                            .local_groups
                            .iter()
                            .any(|g| g.group_pk == token.group_pk)
                        {
                            self.status_message = "Already a member of this group".into();
                            return Task::none();
                        }

                        let stored_invite = rip_identity::storage::StoredInvite {
                            group_pk: token.group_pk,
                            group_name: token.group_name.clone(),
                            channels: token.channels.clone(),
                            permissions: token.permissions,
                            expires_at: token.expires_at,
                            nonce: token.nonce,
                            rendezvous: token.rendezvous.clone(),
                            issuer_pk: token.issuer_pk,
                            signature: token.signature,
                        };

                        let data = rip_identity::storage::LocalGroupData {
                            group_pk: token.group_pk,
                            group_name: token.group_name.clone(),
                            channels: token.channels,
                            rendezvous: token.rendezvous,
                            credential: None,
                            delegation: None,
                            issuer_delegation: None,
                            owner_key_enc: None,
                            revocations: vec![],
                            pending_invite: Some(stored_invite),
                            spent_invite_nonces: vec![],
                        };

                        if let Some(ref p) = self.profile {
                            let cred_dir = p.data_dir.join("credentials");
                            let _ = rip_identity::storage::save_group_data(&cred_dir, &data);
                        }
                        self.local_groups.push(data);
                        self.invite_link_input.clear();
                        self.status_message =
                            format!("Joined '{}'  —  awaiting credential", token.group_name);
                    }
                    Err(e) => {
                        self.status_message = format!("Invalid invite link: {e}");
                    }
                }
                Task::none()
            }

            // ── Role management ─────────────────────────────────────
            Message::PromoteMember(target_id, new_perms) => {
                if let Some(ref gid) = self.selected_group {
                    if let Ok(idx) = gid.parse::<usize>() {
                        if let Some(group) = self.local_groups.get(idx) {
                            let signer = self.load_signer_for_group(group);
                            if let Some(kp) = signer {
                                let target = self.participants.iter().find(|p| p.id == target_id);
                                // Prefer the persistent identity key (from KeyAnnounce),
                                // then the credential member key, then the session signing key.
                                // Using the persistent key ensures that delegations and
                                // credentials survive session restarts.
                                let target_pk = target
                                    .and_then(|t| t.identity_pk)
                                    .or_else(|| target.and_then(|t| t.member_pk))
                                    .or_else(|| target.and_then(|t| t.signing_pk));

                                if let Some(pk) = target_pk {
                                    let target_name =
                                        target.map(|t| t.name.as_str()).unwrap_or("Member");
                                    let signer_pk = kp.public_key();
                                    let is_owner_issuer = signer_pk == group.group_pk;
                                    let signer_delegation = if is_owner_issuer {
                                        None
                                    } else {
                                        group.delegation.as_ref().and_then(|sd| {
                                            let deleg = AdminDelegation::from(sd.clone());
                                            if deleg.delegate_pk != signer_pk {
                                                return None;
                                            }
                                            let revocations: Vec<_> = group
                                                .revocations
                                                .iter()
                                                .map(|r| {
                                                    rip_identity::revocation::RevocationNotice {
                                                        group_pk: r.group_pk,
                                                        revoked_pk: r.revoked_pk,
                                                        reason: r.reason.clone(),
                                                        timestamp: r.timestamp,
                                                        issuer_pk: r.issuer_pk,
                                                        signature: r.signature,
                                                    }
                                                })
                                                .collect();
                                            if rip_identity::delegation::verify_delegation(
                                                &deleg,
                                                &group.group_pk,
                                                &revocations,
                                            )
                                            .is_err()
                                            {
                                                return None;
                                            }
                                            Some(deleg)
                                        })
                                    };

                                    if !is_owner_issuer && signer_delegation.is_none() {
                                        self.status_message =
                                            "Missing or invalid delegation for your identity key — rejoin to refresh admin delegation".into();
                                        return Task::none();
                                    }

                                    let cred_result = if is_owner_issuer {
                                        rip_identity::credential::issue_credential(
                                            &kp,
                                            group.group_pk,
                                            pk,
                                            target_name,
                                            new_perms,
                                        )
                                    } else {
                                        rip_identity::credential::issue_credential_delegated(
                                            &kp,
                                            group.group_pk,
                                            pk,
                                            target_name,
                                            new_perms,
                                        )
                                    };

                                    if let Ok(cred) = cred_result {
                                        let cred_payload = rip_signaling::protocol::SignalPayload::CredentialIssued {
                                            credential: cred,
                                            delegation: signer_delegation.clone(),
                                        };
                                        if let Ok(json) = serde_json::to_string(&cred_payload) {
                                            if let Some(ref tx) = self.voice_cmd_tx {
                                                let _ =
                                                    tx.send(VoiceCommand::SendSignalPayload(json));
                                            }
                                        }
                                    }

                                    if new_perms
                                        .contains(rip_identity::permissions::Permissions::ADMIN)
                                        && group.owner_key_enc.is_some()
                                    {
                                        self.send_delegation_to_peer(&kp, group.group_pk, pk);
                                    }

                                    // Also send role assignment for live UI update.
                                    if let Ok(assignment) =
                                        rip_identity::role::create_role_assignment(
                                            &kp,
                                            group.group_pk,
                                            pk,
                                            new_perms,
                                        )
                                    {
                                        let role_payload =
                                            rip_signaling::protocol::SignalPayload::RoleChanged {
                                                assignment,
                                            };
                                        if let Ok(json) = serde_json::to_string(&role_payload) {
                                            if let Some(ref tx) = self.voice_cmd_tx {
                                                let _ =
                                                    tx.send(VoiceCommand::SendSignalPayload(json));
                                            }
                                        }
                                    }
                                }

                                if let Some(p) =
                                    self.participants.iter_mut().find(|p| p.id == target_id)
                                {
                                    p.permissions = Some(new_perms);
                                }
                                self.status_message =
                                    format!("Role changed to {}", new_perms.role_name());
                            } else {
                                self.status_message = "No authority to change roles".into();
                            }
                        }
                    }
                }
                Task::none()
            }

            Message::KickMember(target_id) => {
                if let Some(ref gid) = self.selected_group {
                    if let Ok(idx) = gid.parse::<usize>() {
                        if let Some(group) = self.local_groups.get_mut(idx) {
                            let owner_seed = self.profile.as_ref().and_then(|p| {
                                group.owner_key_enc.as_ref().and_then(|enc| {
                                    rip_identity::storage::unseal_owner_key(
                                        enc,
                                        &p.keypair_seed,
                                        &group.group_pk,
                                    )
                                    .ok()
                                })
                            });
                            let signer = if let Some(seed) = owner_seed {
                                Some(rip_identity::keypair::Keypair::from_seed(&seed))
                            } else if let Some(ref p) = self.profile {
                                if group.delegation.is_some() {
                                    rip_identity::keypair::Keypair::load_from_file(
                                        &p.data_dir.join("identity.key"),
                                    )
                                    .ok()
                                } else {
                                    None
                                }
                            } else {
                                None
                            };

                            if let Some(kp) = signer {
                                let target_pk = [0u8; 32]; // TODO: resolve from session state
                                if let Ok(notice) = rip_identity::revocation::create_revocation(
                                    &kp,
                                    group.group_pk,
                                    target_pk,
                                    "Kicked by admin",
                                ) {
                                    let stored = rip_identity::storage::StoredRevocation {
                                        group_pk: notice.group_pk,
                                        revoked_pk: notice.revoked_pk,
                                        reason: notice.reason.clone(),
                                        timestamp: notice.timestamp,
                                        issuer_pk: notice.issuer_pk,
                                        signature: notice.signature,
                                    };
                                    group.revocations.push(stored);

                                    if let Some(ref p) = self.profile {
                                        let cred_dir = p.data_dir.join("credentials");
                                        let _ = rip_identity::storage::save_group_data(
                                            &cred_dir, group,
                                        );
                                    }

                                    let payload =
                                        rip_signaling::protocol::SignalPayload::Revoked { notice };
                                    if let Ok(json) = serde_json::to_string(&payload) {
                                        if let Some(ref tx) = self.voice_cmd_tx {
                                            let _ = tx.send(VoiceCommand::SendSignalPayload(json));
                                        }
                                    }
                                    self.status_message = format!("Kicked participant {target_id}");
                                }
                            } else {
                                self.status_message = "No authority to kick members".into();
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::RekeyGroup(group_idx) => {
                if let (Some(ref p), Some(group)) =
                    (&self.profile, self.local_groups.get_mut(group_idx))
                {
                    if group.owner_key_enc.is_none() {
                        self.status_message = "Only the group owner can re-key".into();
                        return Task::none();
                    }

                    let new_kp = rip_identity::keypair::Keypair::generate();
                    let new_pk = new_kp.public_key();
                    let old_channels: Vec<_> =
                        group.channels.iter().map(|c| c.name.clone()).collect();

                    group.group_pk = new_pk;
                    group.owner_key_enc = rip_identity::storage::seal_owner_key(
                        &new_kp.seed(),
                        &p.keypair_seed,
                        &new_pk,
                    )
                    .ok();
                    group.channels = old_channels
                        .iter()
                        .map(|name| rip_identity::channel::ChannelEntry {
                            name: name.clone(),
                            id: rip_identity::channel::derive_channel_id(&new_pk, name),
                        })
                        .collect();
                    group.revocations.clear();

                    if let Some(ref p) = self.profile {
                        let owner_cred = rip_identity::credential::issue_credential(
                            &new_kp,
                            new_pk,
                            p.public_key,
                            &p.name,
                            rip_identity::permissions::Permissions::ROLE_OWNER,
                        );
                        group.credential =
                            owner_cred
                                .ok()
                                .map(|c| rip_identity::storage::StoredCredential {
                                    group_pk: c.group_pk,
                                    member_pk: c.member_pk,
                                    display_name: c.display_name,
                                    permissions: c.permissions,
                                    issued_at: c.issued_at,
                                    issuer_pk: c.issuer_pk,
                                    signature: c.signature,
                                });
                        group.issuer_delegation = None;

                        let cred_dir = p.data_dir.join("credentials");
                        let _ = rip_identity::storage::save_group_data(&cred_dir, group);
                    }

                    self.status_message = format!(
                        "Group '{}' re-keyed — distribute new invites to readmit members",
                        group.group_name,
                    );
                }
                Task::none()
            }

            // ── Voice controls ───────────────────────────────────────
            Message::ToggleMute => {
                self.muted = !self.muted;
                if self.muted {
                    sounds::mute(self.settings.notification_volume);
                } else {
                    sounds::unmute(self.settings.notification_volume);
                }
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetMuted(self.muted));
                    let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                        &self.settings.voice_mode,
                        self.muted,
                    )));
                }
                Task::none()
            }
            Message::ToggleDeafen => {
                self.deafened = !self.deafened;
                if self.deafened {
                    sounds::deafen(self.settings.notification_volume);
                } else {
                    sounds::undeafen(self.settings.notification_volume);
                }
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetDeafened(self.deafened));
                }
                Task::none()
            }
            Message::ChatInputChanged(s) => {
                self.chat_input = s;
                Task::none()
            }
            Message::ChatAttachImage => {
                Task::perform(
                    async {
                        let dialog = rfd::AsyncFileDialog::new()
                            .add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp"]);
                        match dialog.pick_file().await {
                            Some(h) => match tokio::fs::read(h.path()).await {
                                Ok(data) => Ok(data),
                                Err(e) => Err(e.to_string()),
                            },
                            None => Err("No file selected".into()),
                        }
                    },
                    |result| {
                        let validated = result.and_then(|data| {
                            const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB
                            if data.len() > MAX_IMAGE_BYTES {
                                return Err(format!(
                                    "Image too large (max {} MiB)",
                                    MAX_IMAGE_BYTES / (1024 * 1024)
                                ));
                            }
                            // Magic bytes: PNG, JPEG, GIF89a/87a, WebP (RIFF....WEBP)
                            let ok = data.len() >= 12
                                && (data.starts_with(b"\x89PNG\r\n\x1a\n")
                                    || (data.starts_with(b"\xff\xd8\xff"))
                                    || (data.starts_with(b"GIF89a")
                                        || data.starts_with(b"GIF87a"))
                                    || (data.len() >= 12
                                        && &data[0..4] == b"RIFF"
                                        && &data[8..12] == b"WEBP"));
                            if ok {
                                Ok(data)
                            } else {
                                Err("Unsupported image format (use PNG/JPEG/GIF/WebP)".into())
                            }
                        });
                        Message::ChatImageSelected(validated)
                    },
                )
            }
            Message::ChatImageSelected(result) => {
                match result {
                    Ok(bytes) => {
                        if let Some(ref tx) = self.voice_cmd_tx {
                            let my_id = self.my_id.unwrap_or(0);
                            let name = self.user_name.clone();
                            let timestamp = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs();
                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let caption = self.chat_input.trim().to_string();
                            let payload = rip_signaling::protocol::SignalPayload::ChatMessage {
                                id: my_id,
                                name: name.clone(),
                                timestamp,
                                text: if caption.is_empty() {
                                    None
                                } else {
                                    Some(caption.clone())
                                },
                                ciphertext: None,
                                image_data: Some(b64),
                                image_ciphertext: None,
                            };
                            let json = serde_json::to_string(&payload).unwrap();
                            let _ = tx.send(VoiceCommand::SendSignalPayload(json));
                            let entry = views::in_call::ChatEntry {
                                id: my_id,
                                name: name.clone(),
                                text: caption,
                                timestamp,
                                image_data: Some(bytes),
                            };
                            self.chat_model.push(entry.clone());
                            if let Some((data_dir, key)) = self.chat_channel_path() {
                                let _ = chat_store::append_message(
                                    &data_dir,
                                    &key,
                                    &entry,
                                    self.settings.chat_storage_limit_mb,
                                );
                            }
                            self.chat_input.clear();
                        }
                    }
                    Err(e) => self.status_message = format!("Image: {}", e),
                }
                Task::none()
            }
            Message::ChatImageExpand(idx) => {
                self.chat_expanded_image = idx;
                Task::none()
            }
            Message::ChatViewportChanged(offset_y, height) => {
                self.chat_viewport_height = Some(height);
                const OVERSCAN: usize = 5;
                let total = self.chat_model.total_count();
                if total == 0 {
                    return Task::none();
                }
                let index = self.chat_model.index();
                let (visible_start, visible_end) = chat_visible_range(index, offset_y, height);
                let start = visible_start.saturating_sub(OVERSCAN).min(total);
                let end = (visible_end + OVERSCAN).min(total);
                if let Some((data_dir, key)) = self.chat_channel_path() {
                    let root = chat_store::channel_chat_root(&data_dir, &key);
                    self.chat_model.load_visible_range(&root, start, end);
                }
                Task::none()
            }
            Message::ChatSubmit => {
                let trimmed = self.chat_input.trim();
                if !trimmed.is_empty() {
                    if let Some(ref tx) = self.voice_cmd_tx {
                        let text = trimmed.chars().take(2000).collect::<String>();
                        let my_id = self.my_id.unwrap_or(0);
                        let name = self.user_name.clone();
                        let timestamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let payload = rip_signaling::protocol::SignalPayload::ChatMessage {
                            id: my_id,
                            name: name.clone(),
                            timestamp,
                            text: Some(text.clone()),
                            ciphertext: None,
                            image_data: None,
                            image_ciphertext: None,
                        };
                        let json = serde_json::to_string(&payload).unwrap();
                        let _ = tx.send(VoiceCommand::SendSignalPayload(json));
                        let entry = views::in_call::ChatEntry {
                            id: my_id,
                            name,
                            text,
                            timestamp,
                            image_data: None,
                        };
                        self.chat_model.push(entry.clone());
                        if let Some((data_dir, key)) = self.chat_channel_path() {
                            let _ = chat_store::append_message(
                                &data_dir,
                                &key,
                                &entry,
                                self.settings.chat_storage_limit_mb,
                            );
                        }
                        self.chat_input.clear();
                    }
                }
                Task::none()
            }
            Message::Disconnect => {
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::LeaveSession);
                }
                self.in_call = false;
                self.in_call_group_panel = false;
                self.screen = Screen::Home;
                self.participants.clear();
                self.chat_model.clear();
                self.chat_expanded_image = None;
                self.chat_viewport_height = None;
                self.my_id = None;
                self.muted = false;
                self.deafened = false;
                self.stats = VoiceStats::default();
                self.status_message.clear();
                recovery::clear_session();

                // Refresh groups.
                let url = self.signal_url.clone();
                let bk = self.settings.beta_key.clone();
                if !url.is_empty() {
                    Task::perform(
                        async move { api_client::list_groups(&url, bk.as_deref()).await },
                        |result| match result {
                            Ok(groups) => Message::GroupsLoaded(groups),
                            Err(e) => map_api_error(e),
                        },
                    )
                } else {
                    Task::none()
                }
            }
            Message::ToggleDiagnostics => {
                self.show_diagnostics = !self.show_diagnostics;
                Task::none()
            }
            Message::SetUserVolume(id, vol) => {
                let vol = vol.clamp(0.0, 2.0);
                if let Some(p) = self.participants.iter_mut().find(|p| p.id == id) {
                    p.volume = vol;
                }
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetUserVolume { id, volume: vol });
                }
                Task::none()
            }

            // ── API results ──────────────────────────────────────────
            Message::GroupsLoaded(groups) => {
                self.loading = false;
                // Merge: update existing, add new.
                for g in groups {
                    if let Some(existing) = self.groups.iter_mut().find(|eg| eg.id == g.id) {
                        *existing = g;
                    } else {
                        self.groups.push(g);
                    }
                }
                self.show_add_server = false;
                Task::none()
            }
            Message::GroupCreated(group) => {
                self.selected_group = Some(group.id.clone());
                self.groups.push(group);
                Task::none()
            }
            Message::ChannelCreated(gid, ch) => {
                if let Some(group) = self.groups.iter_mut().find(|g| g.id == gid) {
                    group.channels.push(ch);
                }
                Task::none()
            }
            Message::ApiError(e) => {
                self.loading = false;
                self.status_message = format!("Error: {}", e);
                Task::none()
            }
            Message::CancelBetaKey => {
                self.beta_key_input.clear();
                self.screen = Screen::Home;
                self.status_message.clear();
                self.show_add_server = false;
                self.signal_url.clear();
                Task::none()
            }
            Message::BetaKeyRejected => {
                self.loading = false;
                self.status_message = "Beta key required or invalid.".into();
                self.beta_key_input.clear();
                self.screen = Screen::BetaKeyRequired;
                Task::none()
            }
            Message::BetaKeyChanged(v) => {
                if self.screen == Screen::BetaKeyRequired {
                    self.beta_key_input = v;
                    return Task::none();
                }
                self.beta_key_input = v.clone();
                let trimmed = v.trim().to_string();
                self.settings.beta_key = if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                };
                Task::none()
            }
            Message::SubmitBetaKey => {
                let trimmed = self.beta_key_input.trim().to_string();
                if self.screen == Screen::BetaKeyRequired && trimmed.is_empty() {
                    self.status_message = "Enter a key or cancel to return home.".into();
                    return Task::none();
                }
                if trimmed.is_empty() {
                    self.settings.beta_key = None;
                } else {
                    self.settings.beta_key = Some(trimmed);
                }
                if let Some(ref p) = self.profile {
                    self.settings.save_to_profile(&p.data_dir);
                } else {
                    self.settings.save();
                }
                self.screen = Screen::Home;
                self.status_message.clear();

                // Retry connecting if we have a signal URL.
                let url = self.signal_url.clone();
                let bk = self.settings.beta_key.clone();
                if !url.is_empty() {
                    self.loading = true;
                    Task::perform(
                        async move { api_client::list_groups(&url, bk.as_deref()).await },
                        |result| match result {
                            Ok(groups) => Message::GroupsLoaded(groups),
                            Err(e) => map_api_error(e),
                        },
                    )
                } else {
                    Task::none()
                }
            }

            // ── Settings ─────────────────────────────────────────────
            Message::OpenSettings => {
                self.return_screen = if self.in_call {
                    Screen::InCall
                } else {
                    Screen::Home
                };
                self.screen = Screen::Settings;
                self.capturing_ptt = false;
                // Refresh available audio device lists.
                self.input_devices = rip_audio::list_input_devices();
                self.output_devices = rip_audio::list_output_devices();
                Task::none()
            }
            Message::CloseSettings => {
                self.capturing_ptt = false;
                if let Some(ref p) = self.profile {
                    self.settings.save_to_profile(&p.data_dir);
                } else {
                    self.settings.save();
                }
                self.screen = self.return_screen.clone();
                Task::none()
            }
            Message::SetVoiceMode(mode) => {
                self.settings.voice_mode = mode.clone();
                if let Some(ref tx) = self.voice_cmd_tx {
                    // When switching to PTT while in a call, auto-mute.
                    if mode == VoiceMode::PushToTalk && self.in_call {
                        self.muted = true;
                        self.ptt_held = false;
                        let _ = tx.send(VoiceCommand::SetMuted(true));
                    }
                    // When switching to VA while in a call, unmute.
                    if mode == VoiceMode::VoiceActivity && self.in_call && self.muted {
                        self.muted = false;
                        let _ = tx.send(VoiceCommand::SetMuted(false));
                    }
                    let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                        &self.settings.voice_mode,
                        self.muted,
                    )));
                }
                self.settings.save();
                Task::none()
            }
            Message::SetNotificationVolume(v) => {
                self.settings.notification_volume = v;
                Task::none()
            }
            Message::SetInputDevice(name) => {
                let device = if name == "Default" { None } else { Some(name) };
                self.settings.input_device = device.clone();
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetInputDevice(device));
                }
                Task::none()
            }
            Message::SetOutputDevice(name) => {
                let device = if name == "Default" { None } else { Some(name) };
                self.settings.output_device = device.clone();
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetOutputDevice(device));
                }
                Task::none()
            }
            Message::SetInputVolume(v) => {
                self.settings.input_volume = v;
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetInputVolume(v));
                }
                Task::none()
            }
            Message::SetOutputVolume(v) => {
                self.settings.output_volume = v;
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetOutputVolume(v));
                }
                Task::none()
            }
            Message::SetVadSensitivity(v) => {
                self.settings.vad_sensitivity = clamp_voice_sensitivity(v);
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetVadSensitivity(
                        self.settings.vad_sensitivity,
                    ));
                }
                Task::none()
            }
            Message::SetEchoCancellation(enabled) => {
                self.settings.echo_cancellation = enabled;
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetEchoCancellation(enabled));
                }
                Task::none()
            }
            Message::SetSpeakerSafeMode(enabled) => {
                self.settings.speaker_safe_mode = enabled;
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetSpeakerSafeMode(enabled));
                }
                Task::none()
            }
            Message::SetNoiseSuppressionAmount(amount) => {
                self.settings.noise_suppression_amount = amount.clamp(0.0, 1.0);
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetNoiseSuppressionAmount(
                        self.settings.noise_suppression_amount,
                    ));
                }
                Task::none()
            }
            Message::SetFontScale(v) => {
                self.settings.font_scale = v.clamp(0.75, 1.5);
                Task::none()
            }
            Message::SetChatStorageLimitMb(v) => {
                self.settings.chat_storage_limit_mb = v;
                Task::none()
            }
            Message::StartCapturePtt => {
                self.capturing_ptt = true;
                Task::none()
            }
            Message::CancelCapturePtt => {
                self.capturing_ptt = false;
                Task::none()
            }
            Message::ClearPttBinding => {
                self.settings.ptt_binding = None;
                self.settings.save();
                Task::none()
            }
            Message::ResetSettingsToDefaults => {
                self.capturing_ptt = false;
                let defaults = settings::Settings::default();
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SetInputDevice(None));
                    let _ = tx.send(VoiceCommand::SetOutputDevice(None));
                    let _ = tx.send(VoiceCommand::SetInputVolume(defaults.input_volume));
                    let _ = tx.send(VoiceCommand::SetOutputVolume(defaults.output_volume));
                    let _ = tx.send(VoiceCommand::SetVadSensitivity(defaults.vad_sensitivity));
                    let _ = tx.send(VoiceCommand::SetEchoCancellation(
                        defaults.echo_cancellation,
                    ));
                    let _ = tx.send(VoiceCommand::SetSpeakerSafeMode(defaults.speaker_safe_mode));
                    let _ = tx.send(VoiceCommand::SetNoiseSuppressionAmount(
                        defaults.noise_suppression_amount,
                    ));
                    if defaults.voice_mode == VoiceMode::PushToTalk && self.in_call {
                        self.muted = true;
                        self.ptt_held = false;
                        let _ = tx.send(VoiceCommand::SetMuted(true));
                    } else if defaults.voice_mode == VoiceMode::VoiceActivity
                        && self.in_call
                        && self.muted
                    {
                        self.muted = false;
                        let _ = tx.send(VoiceCommand::SetMuted(false));
                    }
                    let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                        &defaults.voice_mode,
                        self.muted,
                    )));
                }
                self.settings = defaults;
                if let Some(ref p) = self.profile {
                    self.settings.save_to_profile(&p.data_dir);
                } else {
                    self.settings.save();
                }
                Task::none()
            }

            // ── Auto-update ────────────────────────────────────────
            Message::CheckForUpdate => {
                self.update_state = updater::UpdateState::Checking;
                Task::perform(
                    async { updater::check_for_update().await.map_err(|e| e.to_string()) },
                    Message::UpdateCheckResult,
                )
            }
            Message::UpdateCheckResult(result) => {
                match result {
                    Ok(Some(info)) => {
                        self.update_state = updater::UpdateState::Available(info);
                    }
                    Ok(None) => {
                        self.update_state = updater::UpdateState::UpToDate;
                    }
                    Err(e) => {
                        self.update_state = updater::UpdateState::Failed(e);
                    }
                }
                self.settings.last_update_check = Some(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                );
                self.save_settings();
                Task::none()
            }
            Message::UpdateApply => {
                let info = match &self.update_state {
                    updater::UpdateState::Available(info) => info.clone(),
                    _ => return Task::none(),
                };
                self.update_state = updater::UpdateState::Downloading(0.0);
                let (progress_tx, progress_rx) = tokio::sync::mpsc::unbounded_channel();
                let info_for_verify = info.clone();

                let download_task = Task::perform(
                    async move {
                        let path = updater::download_update(&info, progress_tx)
                            .await
                            .map_err(|e| e.to_string())?;
                        updater::verify_update(&path, &info_for_verify)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(path)
                    },
                    |r: Result<std::path::PathBuf, String>| Message::UpdateVerified(r),
                );

                let progress_task = Task::run(
                    futures::stream::unfold(progress_rx, |mut rx| async {
                        rx.recv().await.map(|v| (v, rx))
                    }),
                    Message::UpdateDownloadProgress,
                );

                Task::batch([download_task, progress_task])
            }
            Message::UpdateDownloadProgress(pct) => {
                self.update_state = updater::UpdateState::Downloading(pct);
                Task::none()
            }
            Message::UpdateVerified(result) => {
                match result {
                    Ok(path) => {
                        self.update_state = updater::UpdateState::ReadyToRestart;
                        if let Err(e) = updater::apply_and_restart(&path) {
                            self.update_state =
                                updater::UpdateState::Failed(format!("restart failed: {e}"));
                        }
                    }
                    Err(e) => {
                        self.update_state = updater::UpdateState::Failed(e);
                    }
                }
                Task::none()
            }
            Message::ToggleAutoUpdate(enabled) => {
                self.settings.auto_update = enabled;
                self.save_settings();
                Task::none()
            }

            // ── Voice wizard ────────────────────────────────────────
            Message::OpenVoiceWizard => {
                if self.screen == Screen::Settings {
                    self.voice_wizard_return_screen = Some(Screen::Settings);
                    self.screen = Screen::Home;
                }
                self.show_voice_wizard = true;
                self.wizard_vad_sensitivity =
                    clamp_voice_sensitivity(self.settings.vad_sensitivity);
                self.wizard_noise_suppression_amount = self.settings.noise_suppression_amount;
                self.wizard_echo_cancellation = self.settings.echo_cancellation;
                self.wizard_speaker_safe_mode = self.settings.speaker_safe_mode;
                Task::none()
            }
            Message::CloseVoiceWizard => {
                self.show_voice_wizard = false;
                if let Some(stop) = self.loopback_stop.take() {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.loopback_running = false;
                self.wizard_live_params = None;
                self.wizard_log = None;
                if let Some(ret) = self.voice_wizard_return_screen.take() {
                    self.screen = ret;
                }
                Task::none()
            }
            Message::SetLoopbackDelay(v) => {
                self.loopback_delay_ms = v.clamp(50.0, 500.0).round() as u32;
                Task::none()
            }
            Message::SetWizardVadSensitivity(v) => {
                let val = clamp_voice_sensitivity(v);
                self.wizard_vad_sensitivity = val;
                if let Some(ref live) = self.wizard_live_params {
                    live.vad_sensitivity
                        .store(val.to_bits(), std::sync::atomic::Ordering::Relaxed);
                }
                Task::none()
            }
            Message::SetWizardNoiseSuppression(v) => {
                let val = v.clamp(0.0, 1.0);
                self.wizard_noise_suppression_amount = val;
                if let Some(ref live) = self.wizard_live_params {
                    live.noise_suppression_amount
                        .store(val.to_bits(), std::sync::atomic::Ordering::Relaxed);
                }
                Task::none()
            }
            Message::SetWizardEchoCancellation(enabled) => {
                self.wizard_echo_cancellation = enabled;
                if let Some(ref live) = self.wizard_live_params {
                    live.echo_cancellation
                        .store(enabled, std::sync::atomic::Ordering::Relaxed);
                }
                Task::none()
            }
            Message::SetWizardSpeakerSafeMode(enabled) => {
                self.wizard_speaker_safe_mode = enabled;
                if let Some(ref live) = self.wizard_live_params {
                    live.speaker_safe_mode
                        .store(enabled, std::sync::atomic::Ordering::Relaxed);
                }
                Task::none()
            }
            Message::StartVoiceWizard => {
                if self.loopback_running {
                    return Task::none();
                }
                self.wizard_log_display.clear();
                let audio_config = self.current_audio_config();
                let delay_ms = self.loopback_delay_ms;
                let config =
                    voice_wizard::LoopbackConfig::from_audio_config(&audio_config, delay_ms);
                let live = voice_wizard::LoopbackLiveParams {
                    vad_sensitivity: Arc::new(AtomicU32::new(
                        self.wizard_vad_sensitivity.to_bits(),
                    )),
                    echo_cancellation: Arc::new(AtomicBool::new(self.wizard_echo_cancellation)),
                    speaker_safe_mode: Arc::new(AtomicBool::new(self.wizard_speaker_safe_mode)),
                    noise_suppression_amount: Arc::new(AtomicU32::new(
                        self.wizard_noise_suppression_amount.to_bits(),
                    )),
                };
                let log = if self.settings.wizard_debug_log {
                    let l = Arc::new(Mutex::new(voice_wizard::WizardLogState::new()));
                    self.wizard_log = Some(l.clone());
                    Some(l)
                } else {
                    self.wizard_log = None;
                    None
                };
                self.wizard_live_params = Some(live.clone());
                Task::perform(
                    async move {
                        let stop = Arc::new(AtomicBool::new(false));
                        let stop_clone = stop.clone();
                        std::thread::spawn(move || {
                            let _ = voice_wizard::run_loopback(config, live, stop_clone, log);
                        });
                        stop
                    },
                    Message::VoiceWizardSpawned,
                )
            }
            Message::StopVoiceWizard => {
                if let Some(stop) = self.loopback_stop.take() {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                self.loopback_running = false;
                self.wizard_live_params = None;
                self.wizard_log = None;
                Task::none()
            }
            Message::VoiceWizardSpawned(stop) => {
                self.loopback_stop = Some(stop);
                self.loopback_running = true;
                Task::none()
            }
            Message::WizardLogTick => {
                if let Some(ref log) = self.wizard_log {
                    if let Ok(state) = log.lock() {
                        let config = voice_wizard::LoopbackConfig::from_audio_config(
                            &self.current_audio_config(),
                            self.loopback_delay_ms,
                        );
                        self.wizard_log_display = state.format_report(&config);
                    }
                }
                Task::none()
            }
            Message::CopyWizardLog => {
                if !self.wizard_log_display.is_empty() {
                    return iced::clipboard::write::<Message>(self.wizard_log_display.clone());
                }
                Task::none()
            }
            Message::ToggleWizardDebugLog(enabled) => {
                self.settings.wizard_debug_log = enabled;
                if !enabled {
                    self.wizard_log = None;
                    self.wizard_log_display.clear();
                }
                if let Some(ref p) = self.profile {
                    self.settings.save_to_profile(&p.data_dir);
                } else {
                    self.settings.save();
                }
                Task::none()
            }

            // ── Runtime events (keyboard/mouse for PTT binding capture)
            Message::RuntimeEvent(event) => {
                self.handle_runtime_event(event);
                Task::none()
            }

            // ── Global input (PTT works even when window is unfocused)
            Message::GlobalInput(event) => {
                self.handle_global_input(event);
                Task::none()
            }

            // ── Crash recovery ─────────────────────────────────────
            Message::RejoinSession => {
                if let Some(state) = self.recovery_state.take() {
                    self.signal_url = state
                        .signal_url
                        .replace("ws://", "http://")
                        .replace("wss://", "https://");
                    self.user_name = state.user_name.clone();
                    self.channel_name = state.channel_name.clone();

                    // Local groups store numeric indices as IDs (e.g. "0", "1").
                    // Detect this case and dispatch JoinLocalChannel instead.
                    if let (Ok(group_idx), Ok(ch_idx)) = (
                        state.group_id.parse::<usize>(),
                        state.channel_id.parse::<usize>(),
                    ) {
                        if group_idx < self.local_groups.len() {
                            return self.update(Message::JoinLocalChannel(group_idx, ch_idx));
                        }
                    }

                    self.selected_group = Some(state.group_id.clone());
                    self.selected_channel = Some(state.channel_id.clone());
                    return self.update(Message::JoinChannel(state.group_id, state.channel_id));
                }
                Task::none()
            }
            Message::DismissRecovery => {
                self.recovery_state = None;
                recovery::clear_session();
                Task::none()
            }

            Message::ResourceStatsTick => {
                self.sample_resource_stats();
                Task::none()
            }

            // ── Voice engine events ──────────────────────────────────
            Message::VoiceEngineEvent(event) => {
                match event {
                    VoiceEvent::Ready(tx) => {
                        self.voice_cmd_tx = Some(tx);
                    }
                    VoiceEvent::Connected { my_id, is_host } => {
                        if self.is_migrating {
                            sounds::migration_success(self.settings.notification_volume);
                            self.migration_silence_until =
                                Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
                        }
                        self.is_migrating = false;
                        self.is_switching_channels = false;
                        self.my_id = Some(my_id);
                        self.is_host = is_host;
                        self.stats.is_host = is_host;
                        self.stats.my_role = if is_host {
                            "Host".into()
                        } else {
                            "Client".into()
                        };
                        self.status_message = "Connected".into();
                        self.participants.push(ParticipantState {
                            id: my_id,
                            name: self.user_name.clone(),
                            speaking_level: 0.0,
                            is_active_speaker: false,
                            volume: 1.0,
                            permissions: self.my_permissions_for_active_group(),
                            signing_pk: self.profile.as_ref().map(|p| p.public_key),
                            member_pk: self.profile.as_ref().map(|p| p.public_key),
                            identity_pk: self.profile.as_ref().map(|p| p.public_key),
                        });
                    }
                    VoiceEvent::Disconnected { reason } => {
                        if self.is_migrating {
                            return Task::none();
                        }
                        if self.is_switching_channels {
                            self.is_switching_channels = false;
                            return Task::none();
                        }
                        self.is_migrating = false;
                        self.migration_silence_until = None;
                        self.in_call = false;
                        self.in_call_group_panel = false;
                        self.screen = Screen::Home;
                        self.participants.clear();
                        self.chat_model.clear();
                        self.pending_credentials.clear();
                        self.status_message = format!("Disconnected: {}", reason);
                        recovery::clear_session();
                    }
                    VoiceEvent::ParticipantJoined { id, name } => {
                        if !self.participants.iter().any(|p| p.id == id) {
                            self.participants.push(ParticipantState {
                                id,
                                name: name.clone(),
                                speaking_level: 0.0,
                                is_active_speaker: false,
                                volume: 1.0,
                                permissions: None,
                                signing_pk: None,
                                member_pk: None,
                                identity_pk: None,
                            });
                            let in_migration_cooldown = self
                                .migration_silence_until
                                .map(|t| std::time::Instant::now() < t)
                                .unwrap_or(false);
                            if !in_migration_cooldown {
                                sounds::join(self.settings.notification_volume);
                            }

                            if let Some(pc) = self.pending_credentials.remove(&id) {
                                self.try_apply_peer_credential(
                                    &pc.credential,
                                    pc.sender_id,
                                    pc.delegation.as_ref(),
                                );
                            }
                        }
                    }
                    VoiceEvent::ParticipantLeft { id } => {
                        self.pending_credentials.remove(&id);
                        self.participants.retain(|p| p.id != id);
                        sounds::leave(self.settings.notification_volume);
                    }
                    VoiceEvent::SpeakingChanged { id, level } => {
                        if let Some(p) = self.participants.iter_mut().find(|p| p.id == id) {
                            p.speaking_level = level;
                            p.is_active_speaker = level > 0.01;
                        }
                    }
                    VoiceEvent::ActiveSpeakersUpdated { speakers } => {
                        // Update remote participants' speaking state from
                        // the SFU's top-K list.  Skip the local user whose
                        // indicator is driven by the more-frequent local VAD.
                        let my = self.my_id.unwrap_or(u32::MAX);
                        for p in self.participants.iter_mut() {
                            if p.id != my {
                                p.is_active_speaker = speakers.contains(&p.id);
                            }
                        }
                        self.active_speakers = speakers;
                    }
                    VoiceEvent::StatsUpdate {
                        frames_sent,
                        frames_recv,
                        e2ee_peers,
                        decrypt_failures,
                    } => {
                        self.stats.frames_sent = frames_sent;
                        self.stats.frames_recv = frames_recv;
                        self.stats.e2ee_peers = e2ee_peers;
                        self.stats.decrypt_failures = decrypt_failures;
                    }
                    VoiceEvent::HostChanged { reason } => {
                        self.status_message = format!("Host changed: {} — reconnecting...", reason);
                        self.is_migrating = true;
                        self.participants.clear();
                        self.pending_credentials.clear();
                        sounds::migration_start(self.settings.notification_volume);
                    }
                    VoiceEvent::SignalPayload(
                        rip_signaling::protocol::SignalPayload::ChatMessage {
                            id,
                            name,
                            timestamp,
                            text,
                            image_data,
                            ..
                        },
                    ) => {
                        let t = text.as_deref().unwrap_or("");
                        let img = image_data.as_ref().and_then(|b64| {
                            base64::engine::general_purpose::STANDARD.decode(b64).ok()
                        });
                        // Dedupe: skip if we already have this (e.g. host gets own message back from broadcast)
                        let is_dup = self.my_id == Some(id)
                            && self
                                .chat_model
                                .messages()
                                .last()
                                .map(|m| {
                                    m.id == id
                                        && m.text == t
                                        && m.timestamp == timestamp
                                        && m.image_data.is_none() == img.is_none()
                                })
                                .unwrap_or(false);
                        if !is_dup {
                            let entry = views::in_call::ChatEntry {
                                id,
                                name: name.clone(),
                                text: t.to_string(),
                                timestamp,
                                image_data: img.clone(),
                            };
                            self.chat_model.push(entry.clone());
                            if let Some((data_dir, key)) = self.chat_channel_path() {
                                let _ = chat_store::append_message(
                                    &data_dir,
                                    &key,
                                    &entry,
                                    self.settings.chat_storage_limit_mb,
                                );
                            }
                        }
                    }
                    VoiceEvent::SignalPayload(_) => {}
                    VoiceEvent::SessionEnded => {
                        self.is_migrating = false;
                        self.migration_silence_until = None;
                        self.in_call = false;
                        self.in_call_group_panel = false;
                        self.chat_model.clear();
                        self.screen = Screen::Home;
                        self.participants.clear();
                        self.pending_credentials.clear();
                        self.status_message = "Session ended".into();
                        recovery::clear_session();
                    }
                    VoiceEvent::Error { message } => {
                        self.is_migrating = false;
                        self.is_switching_channels = false;
                        self.migration_silence_until = None;
                        self.status_message = format!("Error: {}", message);
                        if self.in_call {
                            self.in_call = false;
                            self.screen = Screen::Home;
                            self.participants.clear();
                            self.pending_credentials.clear();
                            recovery::clear_session();
                        }
                    }

                    VoiceEvent::CredentialReceived {
                        credential,
                        delegation,
                    } => {
                        if let Some(ref p) = self.profile {
                            // CredentialIssued is room-broadcast. Route locally using stored
                            // state: accept only (a) first issuance while pending invite, or
                            // (b) updates for our already stored member key.
                            let route_ok = self
                                .local_groups
                                .iter()
                                .find(|g| g.group_pk == credential.group_pk)
                                .map(|g| {
                                    g.pending_invite.is_some()
                                        || g.credential
                                            .as_ref()
                                            .map(|c| c.member_pk == credential.member_pk)
                                            .unwrap_or(false)
                                })
                                .unwrap_or(false);
                            if !route_ok {
                                tracing::debug!(
                                    "CredentialIssued routed to another member — ignored"
                                );
                            } else {
                                // If issuer omitted delegation, fall back to a previously stored
                                // issuer delegation for this group when it matches the issuer key.
                                let mut chain_delegation = delegation;
                                if chain_delegation.is_none() {
                                    if let Some(group) = self
                                        .local_groups
                                        .iter()
                                        .find(|g| g.group_pk == credential.group_pk)
                                    {
                                        if let Some(stored) = group.issuer_delegation.as_ref() {
                                            let cached = AdminDelegation::from(stored.clone());
                                            if cached.delegate_pk == credential.issuer_pk {
                                                chain_delegation = Some(cached);
                                            }
                                        }
                                    }
                                }

                                let chain_revocations: Vec<_> = self
                                    .local_groups
                                    .iter()
                                    .find(|g| g.group_pk == credential.group_pk)
                                    .map(|g| {
                                        g.revocations
                                            .iter()
                                            .map(|r| rip_identity::revocation::RevocationNotice {
                                                group_pk: r.group_pk,
                                                revoked_pk: r.revoked_pk,
                                                reason: r.reason.clone(),
                                                timestamp: r.timestamp,
                                                issuer_pk: r.issuer_pk,
                                                signature: r.signature,
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let chain_ok = rip_identity::credential::verify_credential_chain(
                                    &credential,
                                    &credential.group_pk,
                                    chain_delegation.as_ref(),
                                    &chain_revocations,
                                );
                                if let Err(e) = chain_ok {
                                    tracing::warn!(
                                        "CredentialIssued chain invalid — rejected: {e}"
                                    );
                                } else {
                                    if let Some(group) = self
                                        .local_groups
                                        .iter_mut()
                                        .find(|g| g.group_pk == credential.group_pk)
                                    {
                                        group.credential =
                                            Some(rip_identity::storage::StoredCredential {
                                                group_pk: credential.group_pk,
                                                member_pk: credential.member_pk,
                                                display_name: credential.display_name.clone(),
                                                permissions: credential.permissions,
                                                issued_at: credential.issued_at,
                                                issuer_pk: credential.issuer_pk,
                                                signature: credential.signature,
                                            });
                                        group.issuer_delegation = chain_delegation
                                            .map(rip_identity::storage::StoredDelegation::from);
                                        group.pending_invite = None;
                                        let cred_dir = p.data_dir.join("credentials");
                                        let _ = rip_identity::storage::save_group_data(
                                            &cred_dir, group,
                                        );
                                    }
                                    self.status_message = "Credential received".into();
                                }
                            }
                        } else {
                            tracing::debug!(
                                "CredentialIssued received before profile load — ignored"
                            );
                        }
                    }
                    VoiceEvent::DelegationReceived { delegation } => {
                        let deleg_revocations: Vec<_> = self
                            .local_groups
                            .iter()
                            .find(|g| g.group_pk == delegation.group_pk)
                            .map(|g| {
                                g.revocations
                                    .iter()
                                    .map(|r| rip_identity::revocation::RevocationNotice {
                                        group_pk: r.group_pk,
                                        revoked_pk: r.revoked_pk,
                                        reason: r.reason.clone(),
                                        timestamp: r.timestamp,
                                        issuer_pk: r.issuer_pk,
                                        signature: r.signature,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        if rip_identity::delegation::verify_delegation(
                            &delegation,
                            &delegation.group_pk,
                            &deleg_revocations,
                        )
                        .is_err()
                        {
                            tracing::warn!("DelegationIssued signature invalid — rejected");
                        } else if let Some(ref p) = self.profile {
                            // DelegationIssued is broadcast; only store delegations that
                            // explicitly target this profile's identity key.
                            if delegation.delegate_pk == p.public_key {
                                if let Some(group) = self
                                    .local_groups
                                    .iter_mut()
                                    .find(|g| g.group_pk == delegation.group_pk)
                                {
                                    group.delegation =
                                        Some(rip_identity::storage::StoredDelegation {
                                            group_pk: delegation.group_pk,
                                            delegate_pk: delegation.delegate_pk,
                                            permissions_grantable: delegation.permissions_grantable,
                                            expires_at: delegation.expires_at,
                                            issued_at: delegation.issued_at,
                                            signature: delegation.signature,
                                        });
                                    let cred_dir = p.data_dir.join("credentials");
                                    let _ =
                                        rip_identity::storage::save_group_data(&cred_dir, group);
                                }
                                self.status_message = "Admin delegation received".into();
                            }
                        }
                    }
                    VoiceEvent::Revoked { notice } => {
                        let gpk = self.active_group_pk();
                        if gpk.is_none_or(|gpk| {
                            rip_identity::revocation::verify_revocation(&notice, &gpk).is_err()
                        }) {
                            tracing::warn!("Revocation signature invalid — ignored");
                        } else if let Some(ref p) = self.profile {
                            if notice.revoked_pk == p.public_key {
                                self.status_message = format!("You were kicked: {}", notice.reason);
                                if let Some(ref tx) = self.voice_cmd_tx {
                                    let _ = tx.send(VoiceCommand::LeaveSession);
                                }
                                self.in_call = false;
                                self.in_call_group_panel = false;
                                self.screen = Screen::Home;
                                self.participants.clear();

                                if let Some(group) = self
                                    .local_groups
                                    .iter_mut()
                                    .find(|g| g.group_pk == notice.group_pk)
                                {
                                    group.credential = None;
                                    group.pending_invite = None;
                                    let cred_dir = p.data_dir.join("credentials");
                                    let _ =
                                        rip_identity::storage::save_group_data(&cred_dir, group);
                                }
                            } else {
                                if let Some(group) = self
                                    .local_groups
                                    .iter_mut()
                                    .find(|g| g.group_pk == notice.group_pk)
                                {
                                    let stored = rip_identity::storage::StoredRevocation {
                                        group_pk: notice.group_pk,
                                        revoked_pk: notice.revoked_pk,
                                        reason: notice.reason.clone(),
                                        timestamp: notice.timestamp,
                                        issuer_pk: notice.issuer_pk,
                                        signature: notice.signature,
                                    };
                                    if !group
                                        .revocations
                                        .iter()
                                        .any(|r| r.revoked_pk == stored.revoked_pk)
                                    {
                                        group.revocations.push(stored);
                                    }
                                    let cred_dir = p.data_dir.join("credentials");
                                    let _ =
                                        rip_identity::storage::save_group_data(&cred_dir, group);
                                }
                                self.status_message = format!("Member revoked: {}", notice.reason);
                                self.participants.retain(|_p| true);
                            }
                        } else {
                            self.status_message = format!("Revoked: {}", notice.reason);
                            if let Some(ref tx) = self.voice_cmd_tx {
                                let _ = tx.send(VoiceCommand::LeaveSession);
                            }
                            self.in_call = false;
                            self.in_call_group_panel = false;
                            self.screen = Screen::Home;
                            self.participants.clear();
                        }
                    }
                    VoiceEvent::RoleChanged { assignment } => {
                        let group_pk = self.active_group_pk();
                        let verified = group_pk.is_some_and(|gpk| {
                            rip_identity::role::verify_role_assignment(&assignment, &gpk).is_ok()
                        });
                        if !verified {
                            tracing::warn!("RoleChanged signature invalid — ignored");
                        } else if let Some(p) = self.participants.iter_mut().find(|p| {
                            p.member_pk == Some(assignment.target_pk)
                                || p.signing_pk == Some(assignment.target_pk)
                        }) {
                            p.permissions = Some(assignment.new_permissions);
                            self.status_message = format!(
                                "Role changed to {}",
                                assignment.new_permissions.role_name()
                            );
                        }
                    }
                    VoiceEvent::PeerIdentityVerified {
                        id,
                        signing_pk,
                        identity_pk,
                    } => {
                        if let Some(p) = self.participants.iter_mut().find(|p| p.id == id) {
                            p.signing_pk = Some(signing_pk);
                            if let Some(ipk) = identity_pk {
                                p.identity_pk = Some(ipk);
                            }
                        }

                        if let Some(pc) = self.pending_credentials.remove(&id) {
                            self.try_apply_peer_credential(
                                &pc.credential,
                                pc.sender_id,
                                pc.delegation.as_ref(),
                            );
                        }

                        self.send_credential_to_peers();
                    }
                    VoiceEvent::PeerCredentialPresented {
                        credential,
                        sender_id,
                        delegation,
                    } => {
                        if !self.try_apply_peer_credential(
                            &credential,
                            sender_id,
                            delegation.as_ref(),
                        ) {
                            if let Some(sid) = sender_id {
                                self.pending_credentials.insert(
                                    sid,
                                    PendingCredential {
                                        credential,
                                        sender_id,
                                        delegation,
                                    },
                                );
                            }
                        }
                    }
                }
                Task::none()
            }
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let content = match self.screen {
            Screen::CreateProfile => self.view_create_profile(),
            Screen::SelectProfile => self.view_select_profile(),
            Screen::BetaKeyRequired => self.view_beta_key_prompt(),
            Screen::Home => self.view_home(),
            Screen::InCall => self.view_in_call(),
            Screen::Settings => views::settings::view(
                &self.settings,
                self.capturing_ptt,
                &self.input_devices,
                &self.output_devices,
                &self.update_state,
            ),
        };
        column![
            container(content).height(Length::Fill),
            Self::view_status_bar(self.resource_stats, self.settings.font_scale),
        ]
        .height(Length::Fill)
        .into()
    }

    fn view_status_bar(stats: Option<(u64, f32)>, font_scale: f32) -> Element<'static, Message> {
        let sz = theme::scaled_size(10, font_scale);
        let label = match stats {
            Some((ram, cpu)) => {
                let ram_mb = ram / (1024 * 1024);
                format!("RAM {} MB  ·  CPU {:.0}%", ram_mb, cpu.clamp(0.0, 999.0))
            }
            None => "—".to_string(),
        };
        container(
            row![
                Space::new().width(Length::Fill),
                text(label).size(sz).color(theme::TEXT_MUTED),
            ]
            .align_y(iced::Alignment::Center),
        )
        .width(Length::Fill)
        .height(Length::Fixed(theme::STATUS_BAR_HEIGHT))
        .padding([0, 8])
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_DARK)),
            border: iced::Border {
                width: 1.0,
                color: theme::BG_SURFACE,
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
    }

    fn subscription(&self) -> Subscription<Message> {
        let voice_sub = voice_engine::subscription().map(Message::VoiceEngineEvent);

        // Global OS-level input hook — PTT works even when a game has focus.
        let global_sub = global_input::subscription().map(Message::GlobalInput);

        // RAM/CPU stats for status bar — tick every second.
        let stats_sub =
            iced::time::every(Duration::from_secs(1)).map(|_| Message::ResourceStatsTick);

        // Voice wizard debug log — tick every 100ms when wizard is running and log enabled.
        let wizard_log_sub =
            if self.show_voice_wizard && self.loopback_running && self.settings.wizard_debug_log {
                Some(iced::time::every(Duration::from_millis(100)).map(|_| Message::WizardLogTick))
            } else {
                None
            };

        // iced event listener is only needed for binding capture (the user is
        // always focused on the settings screen when doing this).
        let mut subs = vec![voice_sub, global_sub, stats_sub];
        if let Some(w) = wizard_log_sub {
            subs.push(w);
        }
        if self.capturing_ptt {
            subs.push(iced::event::listen().map(Message::RuntimeEvent));
        }
        Subscription::batch(subs)
    }

    // ── Profile views ──────────────────────────────────────────────────

    fn view_create_profile(&self) -> Element<'_, Message> {
        let show_back = self.profile_names.len() >= 2;
        views::profile::create_profile(
            &self.profile_name_input,
            &self.status_message,
            show_back,
            self.settings.font_scale,
        )
    }

    fn view_select_profile(&self) -> Element<'_, Message> {
        views::profile::select_profile(
            &self.profile_names,
            self.selected_profile_name.clone(),
            &self.status_message,
            self.settings.font_scale,
        )
    }

    fn view_beta_key_prompt(&self) -> Element<'_, Message> {
        let scale = self.settings.font_scale;

        responsive(move |size| {
            let s = |n: u16| theme::scaled_size(n, scale);

            let input = iced::widget::text_input("Paste your beta key…", &self.beta_key_input)
                .on_input(Message::BetaKeyChanged)
                .on_submit(Message::SubmitBetaKey)
                .padding(10)
                .secure(true);

            let form = column![
                views::widgets::brand_logo(70.0, scale),
                Space::new().height(24),
                text("Beta Access")
                    .size(s(22))
                    .color(theme::TEXT_PRIMARY)
                    .width(Length::Fill)
                    .align_x(iced::Alignment::Center),
                Space::new().height(8),
                text("This server requires a valid access key.")
                    .size(s(13))
                    .color(theme::TEXT_MUTED)
                    .width(Length::Fill)
                    .align_x(iced::Alignment::Center),
                Space::new().height(24),
                text("Beta Key").size(s(12)).color(theme::TEXT_MUTED),
                input,
                Space::new().height(16),
                views::widgets::accent_button("Continue", Message::SubmitBetaKey, scale),
                views::widgets::ghost_button("Cancel", Message::CancelBetaKey, scale),
            ]
            .spacing(4)
            .align_x(iced::Alignment::Center);

            views::profile::view_onboarding_layout(form.into(), &self.status_message, scale, size)
        })
        .into()
    }

    // ── Home view ────────────────────────────────────────────────────

    fn view_home(&self) -> Element<'_, Message> {
        if let Some(ref state) = self.recovery_state {
            return views::home::recovery_banner(&state.channel_name, self.settings.font_scale);
        }

        if (self.profile.is_none() && self.signal_url.is_empty()) || self.show_add_server {
            return self.view_connect_form();
        }

        let sidebar = views::sidebar::view(
            &self.groups,
            &self.local_groups,
            self.selected_group.as_deref(),
            self.selected_channel.as_deref(),
            self.in_call,
            self.settings.font_scale,
        );

        let main_content = if self.show_voice_wizard {
            views::voice_wizard::view(
                self.loopback_running,
                self.loopback_delay_ms,
                self.wizard_vad_sensitivity,
                self.wizard_noise_suppression_amount,
                self.wizard_echo_cancellation,
                self.wizard_speaker_safe_mode,
                self.settings.font_scale,
                self.settings.wizard_debug_log,
                &self.wizard_log_display,
            )
        } else {
            self.view_main_panel()
        };

        let content = row![sidebar, main_content];

        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BG_MID)),
                ..Default::default()
            })
            .into()
    }

    fn view_connect_form(&self) -> Element<'_, Message> {
        views::home::connect_form(
            &self.user_name,
            &self.server_url_input,
            DEFAULT_SIGNAL_URL,
            self.loading,
            &self.status_message,
            self.settings.font_scale,
        )
    }

    fn send_delegation_to_peer(
        &self,
        owner_kp: &rip_identity::keypair::Keypair,
        group_pk: [u8; 32],
        delegate_pk: [u8; 32],
    ) {
        let deleg = rip_identity::delegation::create_delegation(
            owner_kp,
            group_pk,
            delegate_pk,
            rip_identity::permissions::Permissions::ROLE_ADMIN,
            None,
        );
        if let Ok(d) = deleg {
            let payload =
                rip_signaling::protocol::SignalPayload::DelegationIssued { delegation: d };
            if let Ok(json) = serde_json::to_string(&payload) {
                if let Some(ref tx) = self.voice_cmd_tx {
                    let _ = tx.send(VoiceCommand::SendSignalPayload(json));
                }
            }
        }
    }

    fn load_signer_for_group(
        &self,
        group: &LocalGroupData,
    ) -> Option<rip_identity::keypair::Keypair> {
        if let Some(ref p) = self.profile {
            if let Some(ref enc) = group.owner_key_enc {
                if let Ok(seed) =
                    rip_identity::storage::unseal_owner_key(enc, &p.keypair_seed, &group.group_pk)
                {
                    return Some(rip_identity::keypair::Keypair::from_seed(&seed));
                }
            }
        }
        if let Some(ref p) = self.profile {
            let key_path = p.data_dir.join("identity.key");
            let has_admin_cred = group
                .credential
                .as_ref()
                .map(|c| {
                    c.permissions
                        .contains(rip_identity::permissions::Permissions::ADMIN)
                })
                .unwrap_or(false);
            if group.delegation.is_some() || has_admin_cred {
                return rip_identity::keypair::Keypair::load_from_file(&key_path).ok();
            }
        }
        None
    }

    fn my_permissions_for_active_group(&self) -> Option<rip_identity::permissions::Permissions> {
        let gid = self.selected_group.as_ref()?;
        let idx = gid.parse::<usize>().ok()?;
        let group = self.local_groups.get(idx)?;
        group.credential.as_ref().map(|c| c.permissions)
    }

    fn active_group_pk(&self) -> Option<[u8; 32]> {
        let gid = self.selected_group.as_ref()?;
        let idx = gid.parse::<usize>().ok()?;
        self.local_groups.get(idx).map(|g| g.group_pk)
    }

    fn is_member_revoked(&self, member_pk: &[u8; 32]) -> bool {
        let gid = match self.selected_group.as_ref() {
            Some(g) => g,
            None => return false,
        };
        let idx = match gid.parse::<usize>().ok() {
            Some(i) => i,
            None => return false,
        };
        match self.local_groups.get(idx) {
            Some(group) => group.revocations.iter().any(|r| r.revoked_pk == *member_pk),
            None => false,
        }
    }

    fn send_credential_to_peers(&self) {
        let tx = match self.voice_cmd_tx {
            Some(ref tx) => tx,
            None => return,
        };
        let (cred, deleg) = match self.credential_and_delegation_for_active_group() {
            Some(pair) => pair,
            None => return,
        };
        let payload = rip_signaling::protocol::SignalPayload::PresentCredential {
            credential: cred,
            sender_id: self.my_id,
            delegation: deleg,
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = tx.send(VoiceCommand::SendSignalPayload(json));
        }
    }

    /// Returns the credential and, when admin-issued, the delegation cert
    /// for the active group.
    fn credential_and_delegation_for_active_group(
        &self,
    ) -> Option<(MemberCredential, Option<AdminDelegation>)> {
        let gid = self.selected_group.as_ref()?;
        let idx = gid.parse::<usize>().ok()?;
        let group = self.local_groups.get(idx)?;
        let cred = MemberCredential::from(group.credential.as_ref()?.clone());
        let deleg = group
            .issuer_delegation
            .as_ref()
            .map(|sd| AdminDelegation::from(sd.clone()));
        Some((cred, deleg))
    }

    /// Verify a peer-presented credential (with full chain verification)
    /// and update the matching participant's permissions.
    fn try_apply_peer_credential(
        &mut self,
        credential: &MemberCredential,
        sender_id: Option<u32>,
        delegation: Option<&rip_identity::delegation::AdminDelegation>,
    ) -> bool {
        let group_pk = match self.active_group_pk() {
            Some(pk) => pk,
            None => return false,
        };

        if credential.group_pk != group_pk {
            tracing::warn!("Peer credential group_pk mismatch — ignored");
            return false;
        }

        let peer_revocations: Vec<_> = self
            .local_groups
            .iter()
            .find(|g| g.group_pk == group_pk)
            .map(|g| {
                g.revocations
                    .iter()
                    .map(|r| rip_identity::revocation::RevocationNotice {
                        group_pk: r.group_pk,
                        revoked_pk: r.revoked_pk,
                        reason: r.reason.clone(),
                        timestamp: r.timestamp,
                        issuer_pk: r.issuer_pk,
                        signature: r.signature,
                    })
                    .collect()
            })
            .unwrap_or_default();

        if let Err(e) = rip_identity::credential::verify_credential_chain(
            credential,
            &group_pk,
            delegation,
            &peer_revocations,
        ) {
            tracing::warn!("Peer credential chain INVALID — rejected: {e}");
            return false;
        }

        if self.is_member_revoked(&credential.member_pk) {
            tracing::warn!("Peer credential belongs to a revoked member — rejected");
            return false;
        }

        if !self.verify_unique_member_pk(&credential.member_pk, sender_id) {
            return false;
        }

        self.apply_credential_to_participant(credential, sender_id)
    }

    fn verify_unique_member_pk(&self, mpk: &[u8; 32], sender_id: Option<u32>) -> bool {
        let already_claimed = self
            .participants
            .iter()
            .any(|p| p.member_pk == Some(*mpk) && Some(p.id) != sender_id);
        if already_claimed {
            tracing::warn!("Peer credential member_pk already claimed by another participant");
            return false;
        }
        true
    }

    fn apply_credential_to_participant(
        &mut self,
        credential: &MemberCredential,
        sender_id: Option<u32>,
    ) -> bool {
        let idx = sender_id.and_then(|sid| self.participants.iter().position(|p| p.id == sid));

        if let Some(i) = idx {
            let p = &mut self.participants[i];
            p.permissions = Some(credential.permissions);
            p.member_pk = Some(credential.member_pk);
            tracing::info!(
                peer = %p.name,
                role = %credential.permissions.role_name(),
                "Peer credential verified — role applied"
            );
            true
        } else {
            false
        }
    }

    fn view_main_panel(&self) -> Element<'_, Message> {
        use views::home::{GroupPanelData, MainPanelContent};

        let panel_content = if let Some(ref gid) = self.selected_group {
            let (group_name, ch_count, is_local) = self.resolve_selected_group(gid);
            if !group_name.is_empty() {
                let create_channel_msg = if is_local {
                    Message::CreateChannelLocal(self.channel_name_input.clone())
                } else {
                    Message::CreateChannel
                };
                let invite = is_local
                    .then(|| gid.parse::<usize>().ok())
                    .flatten()
                    .and_then(|idx| self.build_invite_data(idx));

                MainPanelContent::Group(GroupPanelData {
                    group_name,
                    ch_count,
                    channel_name_input: &self.channel_name_input,
                    create_channel_msg,
                    invite,
                })
            } else {
                MainPanelContent::NoGroup(self.build_no_group_data())
            }
        } else {
            MainPanelContent::NoGroup(self.build_no_group_data())
        };

        views::home::main_panel(
            panel_content,
            &self.status_message,
            self.settings.font_scale,
        )
    }

    /// Resolve (data_dir, channel_key) for the current channel. None when not in a channel.
    fn chat_channel_path(&self) -> Option<(std::path::PathBuf, String)> {
        let p = self.profile.as_ref()?;
        let (_, channel_key) = chat_store::resolve_channel_path(
            &p.data_dir,
            self.selected_group.as_deref(),
            self.selected_channel.as_deref(),
            &self.local_groups,
            &self.groups,
        )?;
        Some((p.data_dir.clone(), channel_key))
    }

    /// Compute content height and spacer heights for chat virtualization.
    fn chat_layout_heights(
        index: &chat_store::ChannelIndex,
        visible_start: usize,
        loaded_len: usize,
        viewport_h: f32,
    ) -> (f32, f32, f32) {
        let total = index.entries.len();
        if total == 0 {
            return (0.0, 0.0, 0.0);
        }
        let content_height = chat_cumulative_height(index, total, viewport_h);
        let top = chat_cumulative_height(index, visible_start, viewport_h);
        let bottom =
            content_height - chat_cumulative_height(index, visible_start + loaded_len, viewport_h);
        (content_height, top, bottom.max(0.0))
    }

    /// Load chat index and last N messages from store when joining a channel.
    fn load_chat_for_channel(&mut self) {
        self.chat_model.clear();
        let Some((data_dir, channel_key)) = self.chat_channel_path() else {
            return;
        };
        let root = chat_store::channel_chat_root(&data_dir, &channel_key);
        let Ok(index) = chat_store::load_index(&root) else {
            return;
        };
        self.chat_model.index = index.clone();
        let len = self.chat_model.index.entries.len();
        let start = len.saturating_sub(100);
        self.chat_model.load_visible_range(&root, start, len);
    }

    /// Extract (group_name, channel_count, is_local) for the selected group ID.
    fn resolve_selected_group(&self, gid: &str) -> (String, usize, bool) {
        if let Ok(idx) = gid.parse::<usize>() {
            if let Some(g) = self.local_groups.get(idx) {
                return (g.group_name.clone(), g.channels.len(), true);
            }
        }
        if let Some(g) = self.groups.iter().find(|g| g.id == gid) {
            return (g.name.clone(), g.channels.len(), false);
        }
        (String::new(), 0, false)
    }

    /// Build invite data for a local group by index. Returns `None` when the
    /// group does not exist.
    fn build_invite_data(&self, group_idx: usize) -> Option<views::home::InviteData<'_>> {
        let group = self.local_groups.get(group_idx)?;
        let has_invite_perm = group
            .credential
            .as_ref()
            .map(|c| {
                c.permissions
                    .contains(rip_identity::permissions::Permissions::CREATE_INVITE)
            })
            .unwrap_or(false);
        let can_invite =
            has_invite_perm || group.owner_key_enc.is_some() || group.delegation.is_some();
        Some(views::home::InviteData {
            group_idx,
            can_invite,
            is_owner: group.owner_key_enc.is_some(),
            generated_link: self.generated_invite_link.as_deref(),
            show_pending_hint: !can_invite && group.pending_invite.is_some(),
        })
    }

    fn build_no_group_data(&self) -> views::home::NoGroupData<'_> {
        views::home::NoGroupData {
            has_any_group: !self.groups.is_empty() || !self.local_groups.is_empty(),
            has_profile: self.profile.is_some(),
            group_name_input: &self.group_name_input,
            invite_link_input: &self.invite_link_input,
        }
    }

    // ── In-call view ─────────────────────────────────────────────────

    fn view_in_call(&self) -> Element<'_, Message> {
        let sidebar = views::sidebar::view(
            &self.groups,
            &self.local_groups,
            self.selected_group.as_deref(),
            self.selected_channel.as_deref(),
            self.in_call,
            self.settings.font_scale,
        );

        // Group panel overlay: user clicked the group header while in call.
        // Show group info (invite links, channel list, etc.) + controls bar,
        // without touching the voice session.
        if self.in_call_group_panel {
            let group_panel = self.view_main_panel();
            let controls =
                views::controls::view(self.muted, self.deafened, self.settings.font_scale);
            let center_col = column![group_panel, controls];
            return container(row![
                sidebar,
                container(center_col)
                    .width(Length::Fill)
                    .height(Length::Fill)
            ])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BG_MID)),
                ..Default::default()
            })
            .into();
        }

        let expanded_bytes = self
            .chat_expanded_image
            .and_then(|i| self.chat_model.get(i))
            .and_then(|m| m.image_data.as_deref());
        let (chat_content_height, chat_top_spacer, chat_bottom_spacer) = Self::chat_layout_heights(
            self.chat_model.index(),
            self.chat_model.visible_start(),
            self.chat_model.messages().len(),
            self.chat_viewport_height.unwrap_or(CHAT_VIEWPORT_DEFAULT),
        );
        let main = views::in_call::view(
            &self.participants,
            self.my_id,
            self.my_permissions_for_active_group(),
            &self.channel_name,
            self.chat_model.total_count(),
            self.chat_model.visible_start(),
            self.chat_model.messages(),
            &self.chat_input,
            self.chat_input_id.clone(),
            self.chat_scroll_id.clone(),
            self.chat_expanded_image,
            self.chat_viewport_height,
            chat_content_height,
            chat_top_spacer,
            chat_bottom_spacer,
            expanded_bytes,
            self.is_migrating,
            self.settings.font_scale,
        );

        let controls = views::controls::view(self.muted, self.deafened, self.settings.font_scale);

        let center_col = column![main, controls];

        let mut content_row = row![sidebar];

        if self.show_diagnostics {
            let diag = views::diagnostics::view(&self.stats, self.settings.font_scale);
            content_row = content_row.push(
                column![container(center_col)
                    .width(Length::Fill)
                    .height(Length::Fill),]
                .width(Length::Fill),
            );
            content_row = content_row.push(diag);
        } else {
            content_row = content_row.push(
                container(center_col)
                    .width(Length::Fill)
                    .height(Length::Fill),
            );
        }

        container(content_row)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BG_MID)),
                ..Default::default()
            })
            .into()
    }

    // ── Runtime event handler (binding capture only) ───────────────────

    fn handle_runtime_event(&mut self, event: iced::Event) {
        if !self.capturing_ptt {
            return;
        }

        match event {
            iced::Event::Keyboard(keyboard::Event::KeyPressed { ref key, .. }) => {
                // Ignore bare modifier keys — wait for a "real" key.
                if is_modifier_key(key) {
                    return;
                }
                self.settings.ptt_binding = Some(PttBinding::Keyboard(SerKey::from_iced(key)));
                self.capturing_ptt = false;
                self.settings.save();
            }

            iced::Event::Mouse(mouse::Event::ButtonPressed(btn)) => {
                // Don't capture Left click — it's used for the UI buttons.
                if btn == mouse::Button::Left {
                    return;
                }
                self.settings.ptt_binding = Some(PttBinding::Mouse(SerMouseButton::from_iced(btn)));
                self.capturing_ptt = false;
                self.settings.save();
            }

            _ => {}
        }
    }

    // ── Global input handler (PTT works even when unfocused) ────────

    fn handle_global_input(&mut self, event: global_input::GlobalInputEvent) {
        use global_input::GlobalInputEvent;

        // Ignore global events while capturing a new binding.
        if self.capturing_ptt {
            return;
        }

        if !self.in_call || self.settings.voice_mode != VoiceMode::PushToTalk {
            return;
        }

        let binding = match self.settings.ptt_binding {
            Some(ref b) => b,
            None => return,
        };

        match event {
            GlobalInputEvent::KeyPressed(ref ser_key) => {
                if !self.ptt_held {
                    if let PttBinding::Keyboard(ref bound) = binding {
                        if bound == ser_key {
                            self.ptt_held = true;
                            self.muted = false;
                            sounds::unmute(self.settings.notification_volume);
                            if let Some(ref tx) = self.voice_cmd_tx {
                                let _ = tx.send(VoiceCommand::SetMuted(false));
                                let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                                    &self.settings.voice_mode,
                                    self.muted,
                                )));
                            }
                        }
                    }
                }
            }
            GlobalInputEvent::KeyReleased(ref ser_key) => {
                if self.ptt_held {
                    if let PttBinding::Keyboard(ref bound) = binding {
                        if bound == ser_key {
                            self.ptt_held = false;
                            self.muted = true;
                            sounds::mute(self.settings.notification_volume);
                            if let Some(ref tx) = self.voice_cmd_tx {
                                let _ = tx.send(VoiceCommand::SetMuted(true));
                                let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                                    &self.settings.voice_mode,
                                    self.muted,
                                )));
                            }
                        }
                    }
                }
            }
            GlobalInputEvent::MousePressed(ref ser_btn) => {
                if !self.ptt_held {
                    if let PttBinding::Mouse(ref bound) = binding {
                        if bound == ser_btn {
                            self.ptt_held = true;
                            self.muted = false;
                            sounds::unmute(self.settings.notification_volume);
                            if let Some(ref tx) = self.voice_cmd_tx {
                                let _ = tx.send(VoiceCommand::SetMuted(false));
                                let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                                    &self.settings.voice_mode,
                                    self.muted,
                                )));
                            }
                        }
                    }
                }
            }
            GlobalInputEvent::MouseReleased(ref ser_btn) => {
                if self.ptt_held {
                    if let PttBinding::Mouse(ref bound) = binding {
                        if bound == ser_btn {
                            self.ptt_held = false;
                            self.muted = true;
                            sounds::mute(self.settings.notification_volume);
                            if let Some(ref tx) = self.voice_cmd_tx {
                                let _ = tx.send(VoiceCommand::SetMuted(true));
                                let _ = tx.send(VoiceCommand::SetVadGate(effective_vad_gate(
                                    &self.settings.voice_mode,
                                    self.muted,
                                )));
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Returns `true` for standalone modifier keys (Shift, Ctrl, Alt, Super)
/// so they aren't captured as the PTT binding by themselves.
fn is_modifier_key(key: &keyboard::Key) -> bool {
    matches!(
        key,
        keyboard::Key::Named(
            keyboard::key::Named::Shift
                | keyboard::key::Named::Control
                | keyboard::key::Named::Alt
                | keyboard::key::Named::Super
                | keyboard::key::Named::Meta
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_audio_config_reflects_processing_settings() {
        let mut app = App::new_for_tests();
        app.settings.input_device = Some("Mic".into());
        app.settings.output_device = Some("Speakers".into());
        app.settings.input_volume = 0.8;
        app.settings.output_volume = 0.6;
        app.settings.voice_mode = VoiceMode::VoiceActivity;
        app.settings.vad_sensitivity = 0.72;
        app.settings.echo_cancellation = false;
        app.settings.speaker_safe_mode = true;
        app.settings.noise_suppression_amount = 0.35;

        let config = app.current_audio_config();
        assert_eq!(config.input_device.as_deref(), Some("Mic"));
        assert_eq!(config.output_device.as_deref(), Some("Speakers"));
        assert_eq!(config.input_volume, 0.8);
        assert_eq!(config.output_volume, 0.6);
        assert!(config.vad_gate_enabled);
        assert_eq!(config.vad_sensitivity, 0.72);
        assert!(!config.echo_cancellation);
        assert!(config.speaker_safe_mode);
        assert_eq!(config.noise_suppression_amount, 0.35);

        // PTT mode when muted: no VAD gate (sensitivity not applied).
        app.settings.voice_mode = VoiceMode::PushToTalk;
        app.muted = true;
        let config_ptt_muted = app.current_audio_config();
        assert!(!config_ptt_muted.vad_gate_enabled);

        // PTT mode when unmuted (PTT held): VAD gate on, same as Voice Activity.
        app.muted = false;
        let config_ptt_unmuted = app.current_audio_config();
        assert!(config_ptt_unmuted.vad_gate_enabled);
    }

    #[test]
    fn key_prompt_is_reactive_and_cancellable() {
        let mut app = App::new_for_tests();
        let _ = app.update(Message::GroupsLoaded(vec![]));
        assert_eq!(app.screen, Screen::Home);
        let _ = app.update(map_api_error(api_client::ApiError::BetaKeyRequired));
        assert_eq!(app.screen, Screen::BetaKeyRequired);
        let _ = app.update(Message::SubmitBetaKey);
        assert!(!app.loading);
        let _ = app.update(Message::BetaKeyChanged("draft".into()));
        let _ = app.update(Message::CancelBetaKey);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.settings.beta_key.is_none());
        assert!(app.beta_key_input.is_empty());
    }

    #[test]
    fn set_vad_sensitivity_sends_processing_command() {
        let mut app = App::new_for_tests();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.voice_cmd_tx = Some(tx);

        let _ = app.update(Message::SetVadSensitivity(0.64));

        assert_eq!(app.settings.vad_sensitivity, 0.64);
        assert!(matches!(
            rx.try_recv(),
            Ok(VoiceCommand::SetVadSensitivity(v)) if (v - 0.64).abs() < 1e-6
        ));
    }

    #[test]
    fn processing_toggles_send_runtime_commands() {
        let mut app = App::new_for_tests();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.voice_cmd_tx = Some(tx);

        let _ = app.update(Message::SetEchoCancellation(false));
        let _ = app.update(Message::SetSpeakerSafeMode(true));
        let _ = app.update(Message::SetNoiseSuppressionAmount(0.2));

        assert!(!app.settings.echo_cancellation);
        assert!(app.settings.speaker_safe_mode);
        assert_eq!(app.settings.noise_suppression_amount, 0.2);
        assert!(matches!(
            rx.try_recv(),
            Ok(VoiceCommand::SetEchoCancellation(false))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(VoiceCommand::SetSpeakerSafeMode(true))
        ));
        assert!(matches!(
            rx.try_recv(),
            Ok(VoiceCommand::SetNoiseSuppressionAmount(v)) if (v - 0.2).abs() < 1e-6
        ));
    }

    #[test]
    fn push_to_talk_mode_mutes_live_call_and_disables_vad_gate() {
        let mut app = App::new_for_tests();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.voice_cmd_tx = Some(tx);
        app.in_call = true;
        app.muted = false;

        let _ = app.update(Message::SetVoiceMode(VoiceMode::PushToTalk));

        assert!(app.muted);
        // SetMuted and SetVoiceMode both send; order: SetMuted first, then SetVadGate.
        assert!(matches!(rx.try_recv(), Ok(VoiceCommand::SetMuted(true))));
        assert!(matches!(rx.try_recv(), Ok(VoiceCommand::SetVadGate(false))));
    }
}
