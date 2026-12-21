//! Shared widget helpers — all layout primitives used across multiple views.
//!
//! Every function here is a *pure* constructor: it takes plain data and returns
//! an `Element`. No business logic, no state access.

use iced::advanced::image::Handle;
use iced::widget::{button, container, image, row, stack, text, Space};
use iced::{Element, Length};

use crate::theme;
use crate::Message;

/// Embedded logo-mark icon (the "H" in harmny).
pub const LOGO_BYTES: &[u8] = include_bytes!("../../../../assets/icons/logo-mark.png");

/// Full brand logo: the "H-wave" icon + "armny" text.
pub fn brand_logo<'a>(size: f32, font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let icon_handle = Handle::from_bytes(LOGO_BYTES.to_vec());

    let icon_size = size;
    // The "H" is on the left of the PNG, so we offset the text to overlap the whitespace.
    // Proportions from original sidebar: 40px offset for 44px icon (~0.9x).
    let icon_offset = size * 0.9;
    let text_size = size * 0.6;

    let logo_icon = image(icon_handle)
        .width(icon_size)
        .height(icon_size)
        .content_fit(iced::ContentFit::Contain);

    let logo_text = row![
        Space::new().width(icon_offset),
        text("armny")
            .size(s(text_size as u16))
            .color(theme::TEXT_PRIMARY),
    ]
    .width(Length::Shrink)
    .height(icon_size)
    .align_y(iced::Alignment::Center);

    let brand_block = stack![logo_text, container(logo_icon).width(Length::Shrink),]
        .width(Length::Shrink)
        .height(icon_size);

    container(brand_block).width(Length::Shrink).into()
}

// ── Button styles ────────────────────────────────────────────────────────────

/// Accent-colored full-width button (primary call-to-action).
pub fn accent_button(label: &str, msg: Message, font_scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(13, font_scale);
    button(
        container(text(label.to_string()).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(Length::Fill)
            .padding(8),
    )
    .on_press(msg)
    .style(|_t, status| {
        let (bg, border_color) = match status {
            button::Status::Hovered | button::Status::Pressed => {
                (theme::ACCENT_LIGHT, theme::ACCENT_LIGHT)
            }
            _ => (theme::ACCENT, theme::ACCENT),
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 0.0,
                color: border_color,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

/// Inline surface-colored button (back/secondary actions).
#[allow(dead_code)]
pub fn surface_button(
    label: &str,
    msg: Message,
    w: u32,
    h: u32,
    font_scale: f32,
) -> Element<'_, Message> {
    let sz = theme::scaled_size(13, font_scale);
    button(
        container(text(label.to_string()).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(w)
            .center_y(h),
    )
    .on_press(msg)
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
                color: theme::BORDER_DEFAULT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .into()
}

/// Dark-toned dismiss/secondary button (ghost style with subtle border).
pub fn ghost_button(label: &str, msg: Message, font_scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(13, font_scale);
    button(
        container(text(label.to_string()).size(sz).color(theme::TEXT_MUTED))
            .width(Length::Fill)
            .align_x(iced::Alignment::Center)
            .padding([6, 16]),
    )
    .on_press(msg)
    .style(|_t, status| {
        let (bg, border) = match status {
            button::Status::Hovered | button::Status::Pressed => {
                (theme::BG_SURFACE, theme::TEXT_FAINT)
            }
            _ => (theme::BG_DARK, theme::BG_HOVER),
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_MUTED,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: border,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

// ── Containers ───────────────────────────────────────────────────────────────

/// Full-screen page container with `BG_PAGE` background.
#[allow(dead_code)]
pub fn page_container(content: impl Into<Element<'static, Message>>) -> Element<'static, Message> {
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        })
        .into()
}

// ── Status text ──────────────────────────────────────────────────────────────

/// One-line status/error message, or invisible placeholder when empty.
pub fn status_line(msg: &str, font_scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(12, font_scale);
    if msg.is_empty() {
        text("").size(sz).into()
    } else {
        text(msg).size(sz).color(theme::RED).into()
    }
}
