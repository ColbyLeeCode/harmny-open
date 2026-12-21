//! Profile creation and selection screens.
//!
//! Pure layout: receives plain data, emits `Message`s. No business logic.

use iced::widget::{
    center, column, container, pick_list, responsive, row, text, text_input, Space,
};
use iced::{font, Element, Font, Length};

use crate::theme;
use crate::Message;

use super::widgets::{accent_button, brand_logo, ghost_button, status_line};

// ── Create profile ───────────────────────────────────────────────────────────

/// Full-screen "Create Profile" form.
/// When `show_back` is true, displays a "Back" button to return to profile selection.
pub fn create_profile<'a>(
    name_input: &'a str,
    status: &'a str,
    show_back: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    responsive(move |size| {
        let mut form = column![
            brand_logo(70.0, font_scale),
            Space::new().height(24),
            text("Create Profile")
                .size(theme::scaled_size(22, font_scale))
                .color(theme::TEXT_PRIMARY)
                .width(Length::Fill)
                .align_x(iced::Alignment::Center),
            Space::new().height(24),
            text("Display Name")
                .size(theme::scaled_size(12, font_scale))
                .color(theme::TEXT_MUTED),
            text_input("Enter your name", name_input)
                .on_input(Message::ProfileNameChanged)
                .on_submit(Message::CreateProfile(name_input.to_string()))
                .padding(10),
            Space::new().height(16),
            accent_button(
                "Create",
                Message::CreateProfile(name_input.to_string()),
                font_scale
            ),
        ];

        if show_back {
            form = form.push(Space::new().height(8)).push(ghost_button(
                "Back",
                Message::BackToSelectProfile,
                font_scale,
            ));
        }

        view_onboarding_layout(
            form.spacing(4).align_x(iced::Alignment::Center).into(),
            status,
            font_scale,
            size,
        )
    })
    .into()
}

pub fn select_profile<'a>(
    profiles: &'a [String],
    selected: Option<String>,
    status: &'a str,
    font_scale: f32,
) -> Element<'a, Message> {
    let confirm_name = selected.clone().unwrap_or_default();

    responsive(move |size| {
        let s = |n: u16| theme::scaled_size(n, font_scale);

        let form = column![
            brand_logo(70.0, font_scale),
            Space::new().height(24),
            text("Select Profile")
                .size(s(22))
                .color(theme::TEXT_PRIMARY)
                .width(Length::Fill)
                .align_x(iced::Alignment::Center),
            Space::new().height(20),
            pick_list(profiles.to_vec(), selected.clone(), Message::SelectProfile)
                .placeholder("Choose a profile")
                .width(Length::Fill)
                .padding(10),
            Space::new().height(16),
            accent_button(
                "Continue",
                Message::ProfileSelected(confirm_name.clone()),
                font_scale
            ),
            Space::new().height(12),
            ghost_button("Create new profile", Message::ShowCreateProfile, font_scale),
        ]
        .spacing(6)
        .align_x(iced::Alignment::Center);

        view_onboarding_layout(form.into(), status, font_scale, size)
    })
    .into()
}

/// A unified onboarding layout that switches between a single card (narrow)
/// and a high-fidelity split-pane card (wide).
pub(crate) fn view_onboarding_layout<'a>(
    form: Element<'a, Message>,
    status: &'a str,
    font_scale: f32,
    size: iced::Size,
) -> Element<'a, Message> {
    let main_col = column![
        form,
        Space::new().height(16),
        status_line(status, font_scale)
    ]
    .width(340)
    .align_x(iced::Alignment::Center);

    let card_content: Element<'a, Message> = if size.width > 850.0 {
        row![
            container(main_col).padding(40),
            container(Space::new().width(1).height(400.0)).style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BORDER_DEFAULT)),
                ..Default::default()
            }),
            container(view_changelog_content(font_scale))
                .width(340)
                .padding(40)
                .align_x(iced::Alignment::Center),
        ]
        .align_y(iced::Alignment::Center)
        .into()
    } else {
        container(main_col).padding(32).into()
    };

    container(center(container(card_content).style(|_t| {
        container::Style {
            background: Some(iced::Background::Color(theme::BG_SURFACE)),
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: 1.0,
                color: theme::BORDER_DEFAULT,
            },
            ..Default::default()
        }
    })))
    .width(Length::Fill)
    .height(Length::Fill)
    .style(|_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_PAGE)),
        ..Default::default()
    })
    .into()
}

pub(crate) fn view_changelog_content<'a>(font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);

    let title = column![
        text("v.0.1.2")
            .size(s(12))
            .color(theme::TEXT_MUTED)
            .font(Font::MONOSPACE),
        text("Live Beta")
            .size(s(24))
            .color(theme::ACCENT)
            .font(Font {
                weight: font::Weight::Bold,
                ..Default::default()
            }),
    ]
    .spacing(4);

    let feature_item = |txt: &'static str| {
        row![
            text("•").size(s(14)).color(theme::ACCENT),
            text(txt).size(s(14)).color(theme::TEXT_SECONDARY),
        ]
        .spacing(12)
        .align_y(iced::Alignment::Center)
    };

    let features = column![
        feature_item("Decentralized voice chat"),
        feature_item("End-to-end encryption"),
        feature_item("Low-latency SFU bridge"),
        feature_item("Public/Private group keys"),
        feature_item("Role-based permissions"),
    ]
    .spacing(12);

    column![
        title,
        Space::new().height(32),
        text("CURRENT FEATURES")
            .size(s(10))
            .color(theme::TEXT_FAINT)
            .font(Font {
                weight: font::Weight::Bold,
                ..Default::default()
            }),
        Space::new().height(12),
        features,
    ]
    .width(280)
    .into()
}
