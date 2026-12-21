//! Diagnostics / stats panel.

use iced::widget::{column, container, text};
use iced::{Element, Length};

use crate::theme;
use crate::Message;

/// Voice session statistics.
#[derive(Debug, Clone, Default)]
pub struct VoiceStats {
    pub frames_sent: u64,
    pub frames_recv: u64,
    pub e2ee_peers: usize,
    pub decrypt_failures: u64,
    pub is_host: bool,
    pub my_role: String,
}

/// Render the diagnostics panel.
pub fn view<'a>(stats: &'a VoiceStats, font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let sent_secs = stats.frames_sent as f64 * 0.02;
    let recv_secs = stats.frames_recv as f64 * 0.02;

    let content = column![
        text("Diagnostics").size(s(13)).color(theme::TEXT_PRIMARY),
        text("").size(4),
        stat_row("Role", stats.my_role.clone(), font_scale),
        stat_row(
            "Sent",
            format!("{} ({:.0}s)", stats.frames_sent, sent_secs),
            font_scale
        ),
        stat_row(
            "Recv",
            format!("{} ({:.0}s)", stats.frames_recv, recv_secs),
            font_scale
        ),
        stat_row("E2EE peers", stats.e2ee_peers.to_string(), font_scale),
        stat_row(
            "Decrypt errs",
            stats.decrypt_failures.to_string(),
            font_scale
        ),
    ]
    .spacing(3);

    container(content)
        .padding(theme::PADDING)
        .width(Length::Fixed(164.0))
        .height(Length::Fill)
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

fn stat_row(label: &str, value: String, font_scale: f32) -> Element<'static, Message> {
    let sz = theme::scaled_size(10, font_scale);
    iced::widget::row![
        text(label.to_owned())
            .size(sz)
            .color(theme::TEXT_MUTED)
            .width(Length::Fixed(72.0)),
        text(value).size(sz).color(theme::TEXT_PRIMARY),
    ]
    .into()
}
