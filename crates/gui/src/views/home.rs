//! Home screen, connect form, and main content panel.
//!
//! Pure layout: all business logic (permission checks, group lookups, etc.)
//! is done in `main.rs`. This module only builds widgets from the resulting
//! plain data. To change layout, edit this file; to change behaviour, edit
//! `main.rs`.

use iced::widget::{button, center, column, container, row, text, text_input, Space};
use iced::{Element, Length};

use crate::theme;
use crate::Message;

use super::widgets::{accent_button, ghost_button, status_line};

// ── Recovery banner ──────────────────────────────────────────────────────────

/// Full-screen recovery banner shown when a previous session is detected.
pub fn recovery_banner(channel_name: &str, font_scale: f32) -> Element<'_, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let banner = column![
        text("Previous session detected")
            .size(s(16))
            .color(theme::TEXT_PRIMARY),
        text(format!(
            "You were in \"{}\" — would you like to rejoin?",
            channel_name
        ))
        .size(s(13))
        .color(theme::TEXT_MUTED),
        Space::new().height(12),
        row![
            rejoin_button(font_scale),
            ghost_button("Dismiss", Message::DismissRecovery, font_scale),
        ]
        .spacing(10),
    ]
    .spacing(6)
    .padding(20);

    container(center(banner))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        })
        .into()
}

fn rejoin_button<'a>(font_scale: f32) -> Element<'a, Message> {
    let sz = theme::scaled_size(13, font_scale);
    button(
        container(text("Rejoin").size(sz).color(theme::TEXT_PRIMARY))
            .width(Length::Fill)
            .align_x(iced::Alignment::Center)
            .padding([7, 18]),
    )
    .on_press(Message::RejoinSession)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::ACCENT_LIGHT,
            _ => theme::ACCENT,
        };
        button::Style {
            background: Some(iced::Background::Color(bg)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                ..Default::default()
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

// ── Connect form ─────────────────────────────────────────────────────────────

/// Full-screen "Connect to Server" form (legacy / add-server flow).
pub fn connect_form<'a>(
    user_name: &'a str,
    server_url_input: &'a str,
    placeholder_url: &'a str,
    loading: bool,
    status: &'a str,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let connect_label = if loading { "Connecting..." } else { "Connect" };

    let form = column![
        text("Connect to Server")
            .size(s(18))
            .color(theme::TEXT_PRIMARY),
        Space::new().height(16),
        text("Display Name").size(s(12)).color(theme::TEXT_MUTED),
        text_input("Your name", user_name)
            .on_input(Message::UserNameChanged)
            .padding(8),
        Space::new().height(8),
        text("Server URL").size(s(12)).color(theme::TEXT_MUTED),
        text_input(placeholder_url, server_url_input)
            .on_input(Message::ServerUrlChanged)
            .on_submit(Message::ConnectToServer)
            .padding(8),
        Space::new().height(14),
        connect_button(connect_label, font_scale),
    ]
    .spacing(4)
    .max_width(340);

    let wrapper = column![
        form,
        Space::new().height(8),
        status_line(status, font_scale)
    ]
    .align_x(iced::Alignment::Center);

    container(center(wrapper))
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        })
        .into()
}

fn connect_button(label: &str, font_scale: f32) -> Element<'_, Message> {
    let sz = theme::scaled_size(13, font_scale);
    button(
        container(text(label.to_string()).size(sz).color(theme::TEXT_PRIMARY))
            .center_x(Length::Fill)
            .padding(8),
    )
    .on_press(Message::ConnectToServer)
    .style(|_t, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => theme::ACCENT_LIGHT,
            _ => theme::ACCENT,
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
    .width(Length::Fill)
    .into()
}

// ── Main panel data structs ───────────────────────────────────────────────────

/// Data for rendering the invite/security sub-section inside a group panel.
pub struct InviteData<'a> {
    pub group_idx: usize,
    /// `true` when the user has permission to create invites.
    pub can_invite: bool,
    /// `true` when the current user is the group owner (show Re-key option).
    pub is_owner: bool,
    pub generated_link: Option<&'a str>,
    /// Show "awaiting credential" hint for members who joined via invite but
    /// have not yet received their credential from the group owner.
    pub show_pending_hint: bool,
}

/// Data for rendering a group's content in the main panel.
pub struct GroupPanelData<'a> {
    /// Owned so callers can pass locally-computed group names.
    pub group_name: String,
    pub ch_count: usize,
    pub channel_name_input: &'a str,
    /// Message to send when the user creates a new channel.
    pub create_channel_msg: Message,
    pub invite: Option<InviteData<'a>>,
}

/// Data for the "no group selected" empty state.
pub struct NoGroupData<'a> {
    pub has_any_group: bool,
    pub has_profile: bool,
    pub group_name_input: &'a str,
    pub invite_link_input: &'a str,
}

/// What the main panel should display.
pub enum MainPanelContent<'a> {
    Group(GroupPanelData<'a>),
    NoGroup(NoGroupData<'a>),
}

// ── Main panel ────────────────────────────────────────────────────────────────

/// Main content area (right of sidebar) on the Home screen.
pub fn main_panel<'a>(
    content: MainPanelContent<'a>,
    status: &'a str,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let mut col = column![].spacing(theme::SPACING).padding(theme::PADDING);

    match content {
        MainPanelContent::Group(data) => {
            col = push_group_panel(col, data, font_scale);
        }
        MainPanelContent::NoGroup(data) => {
            col = push_no_group(col, data, font_scale);
        }
    }

    if !status.is_empty() {
        col = col.push(Space::new().height(Length::Fill));
        col = col.push(text(status).size(s(11)).color(theme::TEXT_FAINT));
    }

    container(col)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        })
        .into()
}

// ── Group panel ───────────────────────────────────────────────────────────────

fn push_group_panel<'a>(
    mut col: iced::widget::Column<'a, Message>,
    data: GroupPanelData<'a>,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    col = col.push(
        text(data.group_name.clone())
            .size(s(20))
            .color(theme::TEXT_PRIMARY),
    );
    col = col.push(Space::new().height(8));
    col = col.push(channel_create_row(
        data.channel_name_input,
        data.create_channel_msg,
        font_scale,
    ));
    col = col.push(Space::new().height(10));

    col = col.push(channel_hint(data.ch_count, font_scale));

    if let Some(invite) = data.invite {
        col = push_invite_section(col, invite, font_scale);
    }

    col
}

fn channel_create_row(
    ch_name_input: &str,
    create_msg: Message,
    font_scale: f32,
) -> Element<'_, Message> {
    let submit_msg = create_msg.clone();
    row![
        text_input("New channel name", ch_name_input)
            .on_input(Message::ChannelNameChanged)
            .on_submit(submit_msg)
            .padding(8)
            .width(Length::FillPortion(3)),
        channel_create_button(create_msg, font_scale),
    ]
    .spacing(8)
    .align_y(iced::Alignment::Center)
    .into()
}

fn channel_create_button(create_msg: Message, font_scale: f32) -> Element<'static, Message> {
    let sz = theme::scaled_size(12, font_scale);
    button(text("+ Channel").size(sz).color(theme::TEXT_PRIMARY))
        .on_press(create_msg)
        .style(|_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => theme::ACCENT_LIGHT,
                _ => theme::ACCENT,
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
        .padding([7, 14])
        .into()
}

fn channel_hint(ch_count: usize, font_scale: f32) -> Element<'static, Message> {
    let sz = theme::scaled_size(13, font_scale);
    let hint = if ch_count == 0 {
        "No channels yet. Create one above."
    } else {
        "Click a channel in the sidebar to join voice."
    };
    text(hint).size(sz).color(theme::TEXT_MUTED).into()
}

// ── Invite section ────────────────────────────────────────────────────────────

fn push_invite_section<'a>(
    mut col: iced::widget::Column<'a, Message>,
    data: InviteData<'a>,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    if !data.can_invite {
        if data.show_pending_hint {
            col = col.push(Space::new().height(10));
            col = col.push(
                text("Awaiting credential from group owner...")
                    .size(s(12))
                    .color(theme::AMBER),
            );
        }
        return col;
    }

    col = col.push(Space::new().height(16));
    col = col.push(text("Invite").size(s(14)).color(theme::TEXT_PRIMARY));
    col = col.push(accent_button(
        "Create Invite Link",
        Message::CreateInviteLink(data.group_idx),
        font_scale,
    ));

    if let Some(link) = data.generated_link {
        col = col.push(Space::new().height(6));
        col = col.push(
            row![
                text_input("", link)
                    .padding(8)
                    .width(Length::FillPortion(4)),
                accent_button("Copy", Message::CopyInviteLink, font_scale),
            ]
            .spacing(8)
            .align_y(iced::Alignment::Center),
        );
    }

    if data.is_owner {
        col = col.push(Space::new().height(16));
        col = col.push(text("Security").size(s(14)).color(theme::TEXT_PRIMARY));
        col = col.push(accent_button(
            "Re-key Group",
            Message::RekeyGroup(data.group_idx),
            font_scale,
        ));
        col = col.push(
            text("Generates new group identity. All members must be reinvited.")
                .size(s(10))
                .color(theme::TEXT_FAINT),
        );
    }

    col
}

// ── No group selected ─────────────────────────────────────────────────────────

fn push_no_group<'a>(
    mut col: iced::widget::Column<'a, Message>,
    data: NoGroupData<'a>,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    col = col.push(Space::new().height(48));

    let empty_label = if data.has_any_group {
        "Select a group from the sidebar."
    } else {
        "No groups yet."
    };
    let empty_size = if data.has_any_group { s(14) } else { s(18) };
    col = col.push(text(empty_label).size(empty_size).color(theme::TEXT_MUTED));

    if data.has_profile {
        col = push_create_group(col, data.group_name_input, font_scale);
        col = push_join_invite(col, data.invite_link_input, font_scale);
    }

    col
}

fn push_create_group<'a>(
    mut col: iced::widget::Column<'a, Message>,
    group_name_input: &'a str,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    col = col.push(Space::new().height(20));
    col = col.push(
        text("Create a group")
            .size(s(14))
            .color(theme::TEXT_PRIMARY),
    );
    col = col.push(
        row![
            text_input("Group name", group_name_input)
                .on_input(Message::GroupNameChanged)
                .on_submit(Message::CreateGroupLocal(group_name_input.to_string()))
                .padding(8)
                .width(Length::FillPortion(3)),
            accent_button(
                "Create",
                Message::CreateGroupLocal(group_name_input.to_string()),
                font_scale,
            ),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
    );
    col
}

fn push_join_invite<'a>(
    mut col: iced::widget::Column<'a, Message>,
    invite_link_input: &'a str,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    col = col.push(Space::new().height(20));
    col = col.push(
        text("Join via invite")
            .size(s(14))
            .color(theme::TEXT_PRIMARY),
    );
    col = col.push(
        row![
            text_input("Paste invite link", invite_link_input)
                .on_input(Message::InviteLinkInput)
                .on_submit(Message::RedeemInvite)
                .padding(8)
                .width(Length::FillPortion(3)),
            accent_button("Join", Message::RedeemInvite, font_scale),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
    );
    col
}
