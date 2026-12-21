//! Voice wizard: loopback test panel for voice quality tuning.

use iced::widget::{button, column, container, row, scrollable, slider, text, Space};
use iced::{Element, Length};

use crate::theme;
use crate::Message;

pub fn view<'a>(
    loopback_running: bool,
    loopback_delay_ms: u32,
    vad_sensitivity: f32,
    noise_suppression: f32,
    echo_cancellation: bool,
    speaker_safe_mode: bool,
    font_scale: f32,
    debug_log_enabled: bool,
    log_display: &'a str,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let delay_f32 = loopback_delay_ms as f32;
    let vad_pct = (vad_sensitivity * 100.0).round() as u32;
    let noise_pct = (noise_suppression * 100.0).round() as u32;

    let delay_slider = slider(50.0..=500.0, delay_f32, Message::SetLoopbackDelay)
        .step(10.0)
        .width(200);

    let vad_slider = slider(0.0..=1.0, vad_sensitivity, Message::SetWizardVadSensitivity)
        .step(0.01)
        .width(200);

    let noise_slider = slider(
        0.0..=1.0,
        noise_suppression,
        Message::SetWizardNoiseSuppression,
    )
    .step(0.01)
    .width(200);

    let echo_on_btn = button(text("Echo: On").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::SetWizardEchoCancellation(true))
        .style(toggle_button_style(echo_cancellation))
        .padding([4, 10]);

    let echo_off_btn = button(text("Echo: Off").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::SetWizardEchoCancellation(false))
        .style(toggle_button_style(!echo_cancellation))
        .padding([4, 10]);

    let speaker_on_btn = button(text("Speaker: On").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::SetWizardSpeakerSafeMode(true))
        .style(toggle_button_style(speaker_safe_mode))
        .padding([4, 10]);

    let speaker_off_btn = button(text("Speaker: Off").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::SetWizardSpeakerSafeMode(false))
        .style(toggle_button_style(!speaker_safe_mode))
        .padding([4, 10]);

    let start_stop_btn = if loopback_running {
        button(
            container(text("Stop").size(s(13)).color(theme::TEXT_PRIMARY))
                .center_x(Length::Fill)
                .padding(6),
        )
        .on_press(Message::StopVoiceWizard)
        .style(accent_button_style)
        .width(120)
    } else {
        button(
            container(text("Start").size(s(13)).color(theme::TEXT_PRIMARY))
                .center_x(Length::Fill)
                .padding(6),
        )
        .on_press(Message::StartVoiceWizard)
        .style(accent_button_style)
        .width(120)
    };

    let close_btn = button(
        container(text("< Close").size(s(13)).color(theme::TEXT_PRIMARY))
            .center_x(Length::Fill)
            .padding(6),
    )
    .on_press(Message::CloseVoiceWizard)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: theme::BG_HOVER,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    });

    let mut col = column![
        row![
            close_btn,
            Space::new().width(12),
            text("Voice wizard").size(s(18)).color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(16),
        text("Delay (ms)").size(s(12)).color(theme::TEXT_MUTED),
        Space::new().height(4),
        row![
            delay_slider,
            Space::new().width(8),
            text(format!("{} ms", loopback_delay_ms))
                .size(s(13))
                .color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(12),
        text("Input Sensitivity")
            .size(s(12))
            .color(theme::TEXT_MUTED),
        Space::new().height(2),
        row![
            text("Less").size(s(11)).color(theme::TEXT_MUTED),
            Space::new().width(6),
            vad_slider,
            Space::new().width(6),
            text("More").size(s(11)).color(theme::TEXT_MUTED),
            Space::new().width(8),
            text(format!("{}%", vad_pct))
                .size(s(12))
                .color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(8),
        text("Noise Suppression")
            .size(s(12))
            .color(theme::TEXT_MUTED),
        Space::new().height(2),
        row![
            noise_slider,
            Space::new().width(8),
            text(format!("{}%", noise_pct))
                .size(s(12))
                .color(theme::TEXT_PRIMARY),
        ]
        .align_y(iced::Alignment::Center),
        Space::new().height(8),
        text("Echo Cancellation")
            .size(s(12))
            .color(theme::TEXT_MUTED),
        Space::new().height(2),
        row![echo_on_btn, Space::new().width(6), echo_off_btn],
        Space::new().height(8),
        text("Laptop Speaker Mode")
            .size(s(12))
            .color(theme::TEXT_MUTED),
        Space::new().height(2),
        row![speaker_on_btn, Space::new().width(6), speaker_off_btn],
        Space::new().height(16),
        start_stop_btn,
        Space::new().height(12),
        debug_log_toggle(debug_log_enabled, font_scale),
    ]
    .spacing(4)
    .max_width(400)
    .padding(theme::PADDING);

    if debug_log_enabled {
        col = col.push(Space::new().height(8));
        col = col.push(log_section(loopback_running, log_display, font_scale));
    }

    let content = col.push(Space::new().height(12)).push(
        text("Speak to hear yourself after the delay. Uses same path as in-call.")
            .size(s(11))
            .color(theme::TEXT_MUTED),
    );

    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_MID)),
            ..Default::default()
        })
        .into()
}

fn debug_log_toggle<'a>(enabled: bool, font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let label = if enabled {
        "Debug Log: On"
    } else {
        "Debug Log: Off"
    };
    let on_btn = button(text("On").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::ToggleWizardDebugLog(true))
        .style(toggle_button_style(enabled))
        .padding([4, 10]);
    let off_btn = button(text("Off").size(s(12)).color(theme::TEXT_PRIMARY))
        .on_press(Message::ToggleWizardDebugLog(false))
        .style(toggle_button_style(!enabled))
        .padding([4, 10]);
    row![
        text(label).size(s(12)).color(theme::TEXT_MUTED),
        Space::new().width(8),
        on_btn,
        Space::new().width(6),
        off_btn,
    ]
    .align_y(iced::Alignment::Center)
    .into()
}

fn log_section(loopback_running: bool, log_display: &str, font_scale: f32) -> Element<'_, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let display = if loopback_running || !log_display.is_empty() {
        if log_display.is_empty() {
            "Starting…"
        } else {
            log_display
        }
    } else {
        "Start to begin logging."
    };

    let log_area = scrollable(
        container(
            text(display)
                .size(s(11))
                .font(iced::Font::MONOSPACE)
                .color(theme::TEXT_MUTED),
        )
        .padding(8)
        .width(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_DARK)),
            ..Default::default()
        }),
    )
    .height(Length::Fixed(120.0));

    let copy_btn = button(
        container(text("Copy log").size(s(12)).color(theme::TEXT_PRIMARY))
            .center_x(Length::Fill)
            .padding([4, 10]),
    )
    .on_press(Message::CopyWizardLog)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: theme::BG_HOVER,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    });

    column![log_area, Space::new().height(6), copy_btn]
        .spacing(0)
        .into()
}

fn accent_button_style(_t: &iced::Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
        _ => theme::ACCENT,
    };
    button::Style {
        background: Some(iced::Background::Color(bg)),
        text_color: theme::TEXT_PRIMARY,
        border: iced::Border {
            radius: theme::CORNER_RADIUS.into(),
            width: 1.0,
            color: theme::BG_HOVER,
        },
        shadow: iced::Shadow::default(),
        snap: false,
    }
}

fn toggle_button_style(selected: bool) -> impl Fn(&iced::Theme, button::Status) -> button::Style {
    move |_t: &iced::Theme, status: button::Status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => {
                if selected {
                    theme::ACCENT
                } else {
                    theme::BG_SURFACE
                }
            }
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: theme::BG_HOVER,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    }
}
