//! Bottom control bar: mute, deafen, disconnect.

use iced::widget::{button, container, row, text, tooltip, Space};
use iced::{Element, Length};

use crate::theme;
use crate::Message;

/// Render the bottom control bar.
pub fn view<'a>(muted: bool, deafened: bool, font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let mute_label = if muted { "Unmute" } else { "Mute" };
    let mute_icon = if muted {
        "\u{1F507}\u{FE0E}"
    } else {
        "\u{1F399}\u{FE0E}"
    };
    let mute_color = if muted { theme::RED } else { theme::BG_SURFACE };

    let deafen_label = if deafened { "Undeafen" } else { "Deafen" };
    let deafen_icon = if deafened {
        "\u{1F50A}\u{FE0E}"
    } else {
        "\u{1F3A7}\u{FE0E}"
    };
    let deafen_color = if deafened {
        theme::RED
    } else {
        theme::BG_SURFACE
    };

    let mute_btn = tooltip(
        button(
            container(text(mute_icon).size(s(15)).color(theme::TEXT_PRIMARY))
                .center_x(10)
                .center_y(32),
        )
        .on_press(Message::ToggleMute)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
                _ => mute_color,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: theme::TEXT_PRIMARY,
                border: iced::Border {
                    radius: theme::CORNER_RADIUS.into(),
                    width: 0.0,
                    color: iced::Color::TRANSPARENT,
                },
                shadow: iced::Shadow::default(),
                snap: false,
            }
        })
        .width(42),
        text(mute_label).size(s(11)).color(theme::TEXT_PRIMARY),
        tooltip::Position::Top,
    )
    .style(|_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_SURFACE)),
        text_color: Some(theme::TEXT_PRIMARY),
        border: iced::Border {
            radius: theme::CORNER_RADIUS_SMALL.into(),
            width: 1.0,
            color: theme::BORDER_DEFAULT,
        },
        ..Default::default()
    });

    let deafen_btn = tooltip(
        button(
            container(text(deafen_icon).size(s(15)).color(theme::TEXT_PRIMARY))
                .center_x(42)
                .center_y(32),
        )
        .on_press(Message::ToggleDeafen)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
                _ => deafen_color,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: theme::TEXT_PRIMARY,
                border: iced::Border {
                    radius: theme::CORNER_RADIUS.into(),
                    width: 0.0,
                    color: iced::Color::TRANSPARENT,
                },
                shadow: iced::Shadow::default(),
                snap: false,
            }
        })
        .width(42),
        text(deafen_label).size(s(11)).color(theme::TEXT_PRIMARY),
        tooltip::Position::Top,
    )
    .style(|_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_SURFACE)),
        text_color: Some(theme::TEXT_PRIMARY),
        border: iced::Border {
            radius: theme::CORNER_RADIUS_SMALL.into(),
            width: 1.0,
            color: theme::BORDER_DEFAULT,
        },
        ..Default::default()
    });

    let disconnect_btn = tooltip(
        button(
            container(text("\u{23FB}").size(s(16)).color(theme::TEXT_PRIMARY))
                .center_x(42)
                .center_y(32),
        )
        .on_press(Message::Disconnect)
        .style(|_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => theme::ROSE_LIGHT,
                _ => theme::RED,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: theme::TEXT_PRIMARY,
                border: iced::Border {
                    radius: theme::CORNER_RADIUS.into(),
                    width: 0.0,
                    color: iced::Color::TRANSPARENT,
                },
                shadow: iced::Shadow::default(),
                snap: false,
            }
        })
        .width(42),
        text("Disconnect").size(s(11)).color(theme::TEXT_PRIMARY),
        tooltip::Position::Top,
    )
    .style(|_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_SURFACE)),
        text_color: Some(theme::TEXT_PRIMARY),
        border: iced::Border {
            radius: theme::CORNER_RADIUS_SMALL.into(),
            width: 1.0,
            color: theme::BORDER_DEFAULT,
        },
        ..Default::default()
    });

    let diag_btn = button(
        container(text("Stats").size(s(12)).color(theme::TEXT_MUTED))
            .center_x(52)
            .center_y(32),
    )
    .on_press(Message::ToggleDiagnostics)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_DARK,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_MUTED,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(52);

    container(
        row![
            Space::new().width(Length::Fill),
            mute_btn,
            deafen_btn,
            disconnect_btn,
            Space::new().width(Length::Fill),
            diag_btn,
        ]
        .spacing(theme::SPACING)
        .align_y(iced::Alignment::Center),
    )
    .padding([6.0, theme::PADDING])
    .width(Length::Fill)
    .height(Length::Fixed(theme::CONTROLS_HEIGHT))
    .style(|_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_DARK)),
        border: iced::Border {
            width: 0.0,
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}
