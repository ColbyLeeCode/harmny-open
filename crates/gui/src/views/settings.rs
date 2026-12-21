//! Settings view: voice mode, audio devices, volumes, and push-to-talk.

use iced::widget::{
    button, column, container, pick_list, row, scrollable, slider, text, text_input, Space,
};
use iced::{Element, Length};

use super::widgets::accent_button;
use crate::settings::{Settings, VoiceMode};
use crate::theme;
use crate::updater;
use crate::Message;

const LABEL: &str = "Default";

pub fn view<'a>(
    settings: &Settings,
    capturing_ptt: bool,
    input_devices: &[String],
    output_devices: &[String],
    update_state: &updater::UpdateState,
) -> Element<'a, Message> {
    let scale = settings.font_scale;
    let content = column![
        header(scale),
        Space::new().height(16),
        update_section(settings, update_state, scale),
        Space::new().height(12),
        audio_section(settings, input_devices, output_devices, scale),
        Space::new().height(12),
        voice_mode_section(settings, capturing_ptt, scale),
        Space::new().height(12),
        notification_section(settings, scale),
        Space::new().height(12),
        font_size_section(settings, scale),
        Space::new().height(12),
        beta_key_section(settings, scale),
        Space::new().height(12),
        chat_history_section(settings, scale),
        Space::new().height(12),
        reset_section(scale),
        Space::new().height(16),
    ]
    .spacing(0)
    .max_width(480)
    .padding(theme::PADDING);

    scrollable_page(content)
}

fn scrollable_page(content: iced::widget::Column<'_, Message>) -> Element<'_, Message> {
    container(scrollable(container(content).width(Length::Fill).padding(16)).height(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        })
        .into()
}

fn section_card(inner: iced::widget::Column<'_, Message>) -> Element<'_, Message> {
    container(inner.padding(14))
        .width(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_DARK)),
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            ..Default::default()
        })
        .into()
}

// ── Header ──────────────────────────────────────────────────────────────────

fn header<'a>(scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let back_btn = button(
        container(text("\u{2190} Back").size(s(13)).color(theme::TEXT_PRIMARY))
            .center_x(60)
            .center_y(28),
    )
    .on_press(Message::CloseSettings)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    });

    row![
        back_btn,
        Space::new().width(12),
        text("Settings").size(s(20)).color(theme::TEXT_PRIMARY),
    ]
    .align_y(iced::Alignment::Center)
    .into()
}

// ── Audio devices ───────────────────────────────────────────────────────────

fn audio_section<'a>(
    settings: &Settings,
    input_devices: &[String],
    output_devices: &[String],
    scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let inner = column![
        text("Audio Devices").size(s(14)).color(theme::TEXT_PRIMARY),
        Space::new().height(10),
        device_row(
            "Input Device",
            &settings.input_device,
            input_devices,
            true,
            scale
        ),
        Space::new().height(6),
        volume_slider(
            "Input Volume",
            settings.input_volume,
            Message::SetInputVolume,
            scale
        ),
        Space::new().height(12),
        device_row(
            "Output Device",
            &settings.output_device,
            output_devices,
            false,
            scale
        ),
        Space::new().height(6),
        volume_slider(
            "Output Volume",
            settings.output_volume,
            Message::SetOutputVolume,
            scale
        ),
        Space::new().height(10),
        text("Changes apply immediately, including during an active call.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
        Space::new().height(10),
        accent_button("Voice wizard", Message::OpenVoiceWizard, scale),
    ];

    section_card(inner)
}

fn device_row<'a>(
    label: &'a str,
    selected: &Option<String>,
    devices: &[String],
    is_input: bool,
    scale: f32,
) -> Element<'a, Message> {
    let mut opts: Vec<String> = vec![LABEL.into()];
    opts.extend(devices.iter().cloned());
    let sel = selected.clone().unwrap_or_else(|| LABEL.into());

    let msg_fn: fn(String) -> Message = if is_input {
        Message::SetInputDevice
    } else {
        Message::SetOutputDevice
    };

    let sz = theme::scaled_size(12, scale);
    column![
        text(label).size(sz).color(theme::TEXT_MUTED),
        Space::new().height(4),
        pick_list(opts, Some(sel), msg_fn)
            .width(300)
            .text_size(sz)
            .padding(6),
    ]
    .into()
}

fn volume_slider<'a>(
    label: &'a str,
    value: f32,
    on_change: fn(f32) -> Message,
    scale: f32,
) -> Element<'a, Message> {
    let pct = (value * 100.0).round() as u32;
    let sz = theme::scaled_size(12, scale);

    column![
        row![
            text(label).size(sz).color(theme::TEXT_MUTED),
            Space::new().width(Length::Fill),
            text(format!("{}%", pct))
                .size(sz)
                .color(theme::TEXT_PRIMARY),
        ],
        Space::new().height(4),
        slider(0.0..=1.0, value, on_change).step(0.01).width(300),
    ]
    .into()
}

// ── Voice mode + PTT / VAD ──────────────────────────────────────────────────

fn voice_mode_section<'a>(
    settings: &Settings,
    capturing_ptt: bool,
    scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let va_active = settings.voice_mode == VoiceMode::VoiceActivity;
    let ptt_active = settings.voice_mode == VoiceMode::PushToTalk;

    let va_btn = mode_button(
        "Voice Activity",
        va_active,
        Message::SetVoiceMode(VoiceMode::VoiceActivity),
        scale,
    );
    let ptt_btn = mode_button(
        "Push to Talk",
        ptt_active,
        Message::SetVoiceMode(VoiceMode::PushToTalk),
        scale,
    );

    let hint = if ptt_active {
        "Microphone transmits only while the bound key is held. Sensitivity applies when transmitting."
    } else {
        "Microphone transmits when you speak. Sensitivity applies to both modes."
    };

    let mut inner = column![
        text("Voice Mode").size(s(14)).color(theme::TEXT_PRIMARY),
        Space::new().height(8),
        row![va_btn, Space::new().width(8), ptt_btn],
        Space::new().height(6),
        text(hint).size(s(11)).color(theme::TEXT_FAINT),
    ];

    if ptt_active {
        inner = inner.push(Space::new().height(12));
        inner = inner.push(separator());
        inner = inner.push(Space::new().height(10));
        inner = inner.push(ptt_binding_row(settings, capturing_ptt, scale));
    }

    // Sensitivity applies to both VA and PTT; always show.
    inner = inner.push(Space::new().height(12));
    inner = inner.push(separator());
    inner = inner.push(Space::new().height(10));
    inner = inner.push(vad_sensitivity_row(settings, scale));

    inner = inner.push(Space::new().height(12));
    inner = inner.push(separator());
    inner = inner.push(Space::new().height(10));
    inner = inner.push(echo_cancellation_row(settings, scale));
    inner = inner.push(Space::new().height(12));
    inner = inner.push(speaker_safe_mode_row(settings, scale));
    inner = inner.push(Space::new().height(12));
    inner = inner.push(noise_suppression_row(settings, scale));

    section_card(inner)
}

fn separator<'a>() -> Element<'a, Message> {
    container(Space::new().height(0))
        .width(Length::Fill)
        .style(|_t| container::Style {
            border: iced::Border {
                width: 0.0,
                ..Default::default()
            },
            background: Some(iced::Background::Color(theme::BG_SURFACE)),
            ..Default::default()
        })
        .height(1)
        .into()
}

fn vad_sensitivity_row<'a>(settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let pct = (settings.vad_sensitivity * 100.0).round() as u32;

    column![
        text("Input Sensitivity")
            .size(s(13))
            .color(theme::TEXT_PRIMARY),
        Space::new().height(3),
        text("Applies to Voice Activity and Push to Talk.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
        Space::new().height(6),
        row![
            text("Less").size(s(11)).color(theme::TEXT_FAINT),
            Space::new().width(8),
            slider(
                0.0..=1.0,
                settings.vad_sensitivity,
                Message::SetVadSensitivity
            )
            .step(0.01)
            .width(200),
            Space::new().width(8),
            text("More").size(s(11)).color(theme::TEXT_FAINT),
            Space::new().width(12),
            text(format!("{}%", pct))
                .size(s(13))
                .color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
    ]
    .into()
}

fn echo_cancellation_row<'a>(_settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let label = "Off";

    column![
        row![
            text("Echo Cancellation")
                .size(s(13))
                .color(theme::TEXT_MUTED),
            Space::new().width(Length::Fill),
            locked_value_badge(label, scale),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(4),
        text("Locked at default. Keep this on when using speakers to reduce feedback loops.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ]
    .into()
}

fn speaker_safe_mode_row<'a>(_settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let label = "Off";

    column![
        row![
            text("Laptop Speaker Mode")
                .size(s(13))
                .color(theme::TEXT_MUTED),
            Space::new().width(Length::Fill),
            locked_value_badge(label, scale),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(4),
        text("Locked at default. Prioritizes reliability over full duplex by blocking transmit.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ]
    .into()
}

fn noise_suppression_row<'a>(_settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);

    column![
        row![
            text("Noise Suppression")
                .size(s(13))
                .color(theme::TEXT_MUTED),
            Space::new().width(Length::Fill),
            locked_value_badge("100%", scale),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(4),
        text("Locked at 100%. Reduces background noise while preserving speech.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ]
    .into()
}

fn ptt_binding_row<'a>(settings: &Settings, capturing: bool, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let badge = ptt_key_button(settings, capturing, scale);

    let mut btn_row = row![badge].align_y(iced::Alignment::Center);

    if settings.ptt_binding.is_some() && !capturing {
        btn_row = btn_row.push(Space::new().width(10));
        btn_row = btn_row.push(small_button(
            "Clear",
            theme::RED,
            Message::ClearPttBinding,
            scale,
        ));
    }

    column![
        text("Push-to-Talk Key")
            .size(s(13))
            .color(theme::TEXT_PRIMARY),
        Space::new().height(6),
        btn_row,
    ]
    .into()
}

fn ptt_key_button<'a>(settings: &Settings, capturing: bool, scale: f32) -> Element<'a, Message> {
    let sz = theme::scaled_size(13, scale);
    let (label, border_color, text_color) = if capturing {
        (
            "Press any key or mouse button...".to_string(),
            theme::AMBER,
            theme::AMBER,
        )
    } else if let Some(ref binding) = settings.ptt_binding {
        (binding.display_name(), theme::GREEN, theme::GREEN)
    } else {
        (
            "Click to set key".to_string(),
            theme::BG_HOVER,
            theme::TEXT_MUTED,
        )
    };

    let msg = if capturing {
        Message::CancelCapturePtt
    } else {
        Message::StartCapturePtt
    };

    button(container(text(label).size(sz).color(text_color)).padding([8, 14]))
        .on_press(msg)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => theme::BG_SURFACE,
                _ => theme::BG_DARK,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color,
                border: iced::Border {
                    radius: theme::CORNER_RADIUS_SMALL.into(),
                    width: 1.0,
                    color: border_color,
                },
                shadow: iced::Shadow::default(),
                snap: false,
            }
        })
        .into()
}

fn locked_value_badge(label: &str, scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(12, scale);
    container(text(label).size(sz).color(theme::TEXT_FAINT))
        .padding([5, 12])
        .center_x(56)
        .center_y(24)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_SURFACE)),
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            ..Default::default()
        })
        .width(56)
        .into()
}

fn small_button(
    label: &str,
    bg_color: iced::Color,
    msg: Message,
    scale: f32,
) -> Element<'_, Message> {
    let sz = theme::scaled_size(12, scale);
    button(
        container(text(label).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(56)
            .center_y(24),
    )
    .on_press(msg)
    .style(move |_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => bg_color,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: 0.0,
                color: iced::Color::TRANSPARENT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(56)
    .into()
}

// ── Notification volume ─────────────────────────────────────────────────────

fn notification_section<'a>(settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let pct = (settings.notification_volume * 100.0).round() as u32;
    let label = if pct == 0 {
        "Off".to_string()
    } else {
        format!("{}%", pct)
    };

    let inner = column![
        text("Notification Sounds")
            .size(s(14))
            .color(theme::TEXT_PRIMARY),
        Space::new().height(8),
        row![
            slider(
                0.0..=1.0,
                settings.notification_volume,
                Message::SetNotificationVolume
            )
            .step(0.01)
            .width(220),
            Space::new().width(12),
            text(label).size(s(13)).color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(6),
        text("Volume for join, leave, mute, and unmute sounds.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ];

    section_card(inner)
}

// ── Beta key ────────────────────────────────────────────────────────

fn beta_key_section<'a>(settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let current = settings.beta_key.clone().unwrap_or_default();
    let status_label = if current.is_empty() { "Not set" } else { "Set" };

    let input = text_input("Paste beta key…", &current)
        .on_input(Message::BetaKeyChanged)
        .on_submit(Message::SubmitBetaKey)
        .size(s(12))
        .padding(8)
        .width(280)
        .secure(true);

    let inner = column![
        row![
            text("Beta Key").size(s(14)).color(theme::TEXT_PRIMARY),
            Space::new().width(Length::Fill),
            text(status_label).size(s(11)).color(if current.is_empty() {
                theme::TEXT_FAINT
            } else {
                theme::GREEN
            }),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(8),
        input,
        Space::new().height(6),
        text("Optional. Press Enter to save if your server requires a key.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ];

    section_card(inner)
}

// ── Chat history ────────────────────────────────────────────────────────

const CHAT_LIMIT_OPTIONS: [(Option<u64>, &str); 4] = [
    (None, "Unlimited"),
    (Some(50), "50 MB"),
    (Some(100), "100 MB"),
    (Some(500), "500 MB"),
];

fn chat_history_section<'a>(settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let opts: Vec<String> = CHAT_LIMIT_OPTIONS
        .iter()
        .map(|(_, label)| (*label).into())
        .collect();
    let sel: String = CHAT_LIMIT_OPTIONS
        .iter()
        .find(|(v, _)| *v == settings.chat_storage_limit_mb)
        .map(|(_, label)| (*label).to_string())
        .unwrap_or_else(|| "Unlimited".to_string());

    let inner = column![
        text("Chat History").size(s(14)).color(theme::TEXT_PRIMARY),
        Space::new().height(8),
        column![
            text("Storage limit").size(s(12)).color(theme::TEXT_MUTED),
            Space::new().height(4),
            pick_list(opts, Some(sel), |label| {
                let v = CHAT_LIMIT_OPTIONS
                    .iter()
                    .find(|(_, l)| *l == label)
                    .and_then(|(v, _)| *v);
                Message::SetChatStorageLimitMb(v)
            },)
            .width(200)
            .text_size(s(12))
            .padding(6),
        ],
        Space::new().height(6),
        text("Oldest messages are deleted when over limit. Applies per profile.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ];

    section_card(inner)
}

// ── Font size ───────────────────────────────────────────────────────────────

fn font_size_section<'a>(settings: &Settings, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let pct = (settings.font_scale * 100.0).round() as u32;

    let inner = column![
        text("Font Size").size(s(14)).color(theme::TEXT_PRIMARY),
        Space::new().height(8),
        row![
            text("Small").size(s(11)).color(theme::TEXT_FAINT),
            Space::new().width(8),
            slider(0.75..=1.5, settings.font_scale, Message::SetFontScale)
                .step(0.05)
                .width(200),
            Space::new().width(8),
            text("Large").size(s(11)).color(theme::TEXT_FAINT),
            Space::new().width(12),
            text(format!("{}%", pct))
                .size(s(13))
                .color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(6),
        text("Scales text across the app. Changes apply immediately.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
    ];

    section_card(inner)
}

// ── Auto-update ─────────────────────────────────────────────────────────────

const VERSION_LABEL: &str = concat!("v", env!("CARGO_PKG_VERSION"));

fn update_section<'a>(
    settings: &Settings,
    state: &updater::UpdateState,
    scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);

    if !updater::configured() {
        return section_card(column![text(
            "Updates are managed by the person who built this copy."
        )
        .size(s(12))]);
    }
    let auto_btn = mode_button(
        if settings.auto_update {
            "Auto: On"
        } else {
            "Auto: Off"
        },
        settings.auto_update,
        Message::ToggleAutoUpdate(!settings.auto_update),
        scale,
    );

    let mut inner = column![
        row![
            text("Updates").size(s(14)).color(theme::TEXT_PRIMARY),
            Space::new().width(Length::Fill),
            locked_value_badge(VERSION_LABEL, scale),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(10),
        row![
            auto_btn,
            Space::new().width(8),
            check_update_button(state, scale)
        ]
        .align_y(iced::Alignment::Center),
    ];

    inner = inner.push(Space::new().height(8));
    inner = inner.push(update_status_row(state, scale));

    section_card(inner)
}

fn check_update_button<'a>(state: &updater::UpdateState, scale: f32) -> Element<'a, Message> {
    let sz = theme::scaled_size(13, scale);
    let busy = matches!(
        state,
        updater::UpdateState::Checking
            | updater::UpdateState::Downloading(_)
            | updater::UpdateState::Verifying
    );
    let label = if busy { "Checking..." } else { "Check Now" };

    let btn = button(
        container(text(label).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(110)
            .center_y(30),
    )
    .style(move |_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: if busy { 0.0 } else { 1.0 },
                color: theme::BORDER_DEFAULT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(110);

    if busy {
        btn.into()
    } else {
        btn.on_press(Message::CheckForUpdate).into()
    }
}

fn update_status_row<'a>(state: &updater::UpdateState, scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    match state {
        updater::UpdateState::Idle => Space::new().height(0).into(),
        updater::UpdateState::UpToDate => text(format!("Up to date ({})", VERSION_LABEL))
            .size(s(11))
            .color(theme::GREEN)
            .into(),
        updater::UpdateState::Checking => text("Checking for updates...")
            .size(s(11))
            .color(theme::TEXT_FAINT)
            .into(),
        updater::UpdateState::Available(info) => {
            let label = format!("v{} available", info.version);
            row![
                text(label).size(s(12)).color(theme::GREEN),
                Space::new().width(12),
                accent_button("Install & Restart", Message::UpdateApply, scale),
            ]
            .align_y(iced::Alignment::Center)
            .into()
        }
        updater::UpdateState::Downloading(pct) => {
            let pct_display = (*pct * 100.0).round() as u32;
            row![
                text(format!("Downloading... {}%", pct_display))
                    .size(s(12))
                    .color(theme::AMBER),
                Space::new().width(12),
                container(Space::new())
                    .width(Length::Fixed(120.0 * pct))
                    .height(4)
                    .style(|_t| container::Style {
                        background: Some(iced::Background::Color(theme::ACCENT)),
                        border: iced::Border {
                            radius: 2.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            ]
            .align_y(iced::Alignment::Center)
            .into()
        }
        updater::UpdateState::Verifying => {
            text("Verifying...").size(s(11)).color(theme::AMBER).into()
        }
        updater::UpdateState::ReadyToRestart => text("Update ready — restarting...")
            .size(s(12))
            .color(theme::GREEN)
            .into(),
        updater::UpdateState::Failed(msg) => text(format!("Update failed: {msg}"))
            .size(s(11))
            .color(theme::RED)
            .into(),
    }
}

// ── Reset to defaults ───────────────────────────────────────────────────────

fn reset_section<'a>(scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, scale);
    let reset_btn = button(
        container(
            text("Reset to Defaults")
                .size(s(12))
                .color(theme::TEXT_PRIMARY),
        )
        .center_x(130)
        .center_y(28),
    )
    .on_press(Message::ResetSettingsToDefaults)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    });

    section_card(column![
        text("Restore defaults for all settings above.")
            .size(s(11))
            .color(theme::TEXT_FAINT),
        Space::new().height(8),
        reset_btn,
    ])
}

// ── Voice mode toggle button ────────────────────────────────────────────────

fn mode_button(label: &str, active: bool, msg: Message, scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(13, scale);
    let bg_normal = if active {
        theme::ACCENT
    } else {
        theme::BG_SURFACE
    };

    button(
        container(text(label).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(116)
            .center_y(30),
    )
    .on_press(msg)
    .style(move |_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => {
                if active {
                    theme::ACCENT_LIGHT
                } else {
                    theme::BG_HOVER
                }
            }
            _ => bg_normal,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: if active { 0.0 } else { 1.0 },
                color: if active {
                    iced::Color::TRANSPARENT
                } else {
                    theme::BORDER_DEFAULT
                },
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(116)
    .into()
}
