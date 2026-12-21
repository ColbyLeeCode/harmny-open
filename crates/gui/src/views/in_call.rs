//! In-call view: participant tiles with speaking indicators and chat.

use iced::advanced::image::Handle;
use iced::widget::{
    button, column, container, image, pick_list, row, scrollable, slider, stack, text, text_input,
    Space,
};
use iced::{Element, Length};
use rip_identity::permissions::Permissions;

use crate::theme;
use crate::Message;

/// Max size for expanded/fullscreen overlay.
const CHAT_IMAGE_EXPANDED_MAX: f32 = 900.0;
/// Max display width when image is larger than panel (scale down).
const CHAT_IMAGE_MAX_DISPLAY_WIDTH: f32 = 800.0;
/// Max image height as fraction of chat viewport (30%).
const CHAT_IMAGE_VIEWPORT_RATIO: f32 = 0.3;
/// Default viewport height when not yet known.
const CHAT_VIEWPORT_DEFAULT: f32 = 300.0;
/// Row height for text-only messages.
const CHAT_ROW_HEIGHT: f32 = 60.0;
/// Header + padding for image rows (must match main::CHAT_IMAGE_ROW_HEADER).
const CHAT_IMAGE_ROW_HEADER: f32 = 44.0;

/// A single chat message for display.
#[derive(Debug, Clone)]
pub struct ChatEntry {
    pub id: u32,
    pub name: String,
    pub text: String,
    pub timestamp: u64,
    /// Decoded image bytes (PNG/JPEG/GIF/WebP) when present.
    pub image_data: Option<Vec<u8>>,
}

/// Info about a participant for display.
#[derive(Debug, Clone)]
pub struct ParticipantState {
    pub id: u32,
    pub name: String,
    pub speaking_level: f32,
    pub is_active_speaker: bool,
    /// Local playback volume for this user (0.0 = muted, 1.0 = default, 2.0 = boosted).
    pub volume: f32,
    /// Permissions/role of this participant (None = unknown).
    pub permissions: Option<Permissions>,
    /// Ephemeral Ed25519 signing public key (from KeyAnnounce, per-session).
    pub signing_pk: Option<[u8; 32]>,
    /// Persistent identity key from credential (binds session to group membership).
    pub member_pk: Option<[u8; 32]>,
    /// Persistent identity key announced via KeyAnnounce (from identity.key).
    /// Used for credential/delegation issuance so roles survive session restarts.
    pub identity_pk: Option<[u8; 32]>,
}

/// Render the in-call participant grid with chat panel.
pub fn view<'a>(
    participants: &'a [ParticipantState],
    my_id: Option<u32>,
    my_permissions: Option<Permissions>,
    channel_name: &'a str,
    chat_total: usize,
    chat_visible_start: usize,
    chat_messages: &'a [ChatEntry],
    chat_input: &'a str,
    chat_input_id: iced::widget::Id,
    chat_scroll_id: iced::widget::Id,
    chat_expanded_image: Option<usize>,
    chat_viewport_height: Option<f32>,
    chat_content_height: f32,
    chat_top_spacer: f32,
    chat_bottom_spacer: f32,
    chat_expanded_image_bytes: Option<&'a [u8]>,
    is_migrating: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let _s = |n: u16| theme::scaled_size(n, font_scale);

    let mut content = column![].spacing(theme::SPACING);

    content = content.push(header(channel_name, participants.len(), font_scale));

    let mut tiles_row = row![].spacing(theme::SPACING);
    for p in participants {
        let is_me = my_id == Some(p.id);
        tiles_row = tiles_row.push(participant_tile(p, is_me, my_permissions, font_scale));
    }

    let tiles_container = container(tiles_row.wrap())
        .padding(theme::PADDING)
        .width(Length::Fill);

    let participants_section = if is_migrating {
        stack![tiles_container, migration_overlay(font_scale),]
    } else {
        stack![tiles_container]
    };

    content = content.push(participants_section);

    content = content.push(chat_panel(
        chat_total,
        chat_visible_start,
        chat_messages,
        chat_input,
        chat_input_id,
        chat_scroll_id,
        chat_expanded_image,
        chat_viewport_height,
        chat_content_height,
        chat_top_spacer,
        chat_bottom_spacer,
        font_scale,
    ));

    let base = container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_PAGE)),
            ..Default::default()
        });

    let stacked = if let (Some(idx), Some(bytes)) = (chat_expanded_image, chat_expanded_image_bytes)
    {
        stack![base, expanded_image_overlay(bytes, idx, font_scale),]
    } else {
        stack![base]
    };

    stacked.into()
}

fn migration_overlay<'a>(font_scale: f32) -> Element<'a, Message> {
    let label = text("Migrating...")
        .size(theme::scaled_size(14, font_scale))
        .color(theme::ACCENT);
    container(label)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgba(
                0.047, 0.039, 0.035, 0.85,
            ))),
            ..Default::default()
        })
        .into()
}

fn expanded_image_overlay<'a>(
    bytes: &'a [u8],
    _index: usize,
    font_scale: f32,
) -> Element<'a, Message> {
    let handle = Handle::from_bytes(bytes.to_vec());
    let (w, h) = image_display_size_expanded(bytes);
    let img = image(handle)
        .width(w)
        .height(h)
        .content_fit(iced::ContentFit::Contain);

    let close_btn = button(
        text("\u{2715} Close")
            .size(theme::scaled_size(12, font_scale))
            .color(theme::TEXT_PRIMARY),
    )
    .on_press(Message::ChatImageExpand(None))
    .padding([8, 14])
    .style(|_t, status| button::Style {
        background: Some(iced::Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
            _ => theme::BG_SURFACE,
        })),
        border: iced::Border {
            radius: theme::CORNER_RADIUS_SMALL.into(),
            ..Default::default()
        },
        ..Default::default()
    });

    let content = column![
        close_btn,
        Space::new().height(12),
        container(img).style(|_t| container::Style {
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                ..Default::default()
            },
            ..Default::default()
        }),
    ]
    .spacing(0)
    .align_x(iced::Alignment::Center);

    let inner = container(content)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .padding(theme::PADDING);

    button(
        container(inner)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .on_press(Message::ChatImageExpand(None))
    .padding(0)
    .style(|_t, _| button::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgba(
            0.047, 0.039, 0.035, 0.92,
        ))),
        ..Default::default()
    })
    .into()
}

fn image_display_size_expanded(bytes: &[u8]) -> (f32, f32) {
    imagesize::blob_size(bytes)
        .ok()
        .map(|d| {
            let w = d.width as f32;
            let h = d.height as f32;
            let ratio = h / w;
            let disp_w = CHAT_IMAGE_EXPANDED_MAX;
            let disp_h = (disp_w * ratio).min(CHAT_IMAGE_EXPANDED_MAX);
            (disp_w, disp_h)
        })
        .unwrap_or((CHAT_IMAGE_EXPANDED_MAX, 400.0))
}

fn chat_panel<'a>(
    total: usize,
    visible_start: usize,
    messages: &'a [ChatEntry],
    input: &'a str,
    input_id: iced::widget::Id,
    scroll_id: iced::widget::Id,
    expanded_index: Option<usize>,
    viewport_height: Option<f32>,
    content_height: f32,
    top_spacer: f32,
    bottom_spacer: f32,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);

    let content: Element<'_, Message> = if total == 0 {
        container(text("No messages yet").size(s(11)).color(theme::TEXT_FAINT))
            .width(Length::Fill)
            .padding(theme::PADDING)
            .into()
    } else {
        let top_spacer_w = Space::new()
            .width(Length::Fill)
            .height(Length::Fixed(top_spacer));
        let rows: Vec<Element<'_, Message>> = messages
            .iter()
            .enumerate()
            .map(|(j, m)| {
                let global_idx = visible_start + j;
                chat_row(
                    global_idx,
                    m,
                    expanded_index == Some(global_idx),
                    viewport_height,
                    font_scale,
                )
            })
            .collect();
        let bottom_spacer_w = Space::new()
            .width(Length::Fill)
            .height(Length::Fixed(bottom_spacer.max(0.0)));
        let col = column![top_spacer_w, column(rows).spacing(2), bottom_spacer_w,].spacing(0);
        container(col.width(Length::Fill).padding(theme::PADDING))
            .width(Length::Fill)
            .height(Length::Fixed(content_height))
            .into()
    };

    let scroll = scrollable(content)
        .id(scroll_id)
        .height(Length::Fill)
        .anchor_bottom()
        .on_scroll(|vp: iced::widget::scrollable::Viewport| {
            Message::ChatViewportChanged(vp.absolute_offset_reversed().y, vp.bounds().height)
        });

    let input_row = row![
        text_input("Type a message...", input)
            .id(input_id)
            .on_input(Message::ChatInputChanged)
            .on_submit(Message::ChatSubmit)
            .padding([6, 10])
            .size(s(12)),
        button(text("\u{1F4CE}").size(s(14)).color(theme::TEXT_MUTED),)
            .on_press(Message::ChatAttachImage)
            .padding([6, 10])
            .style(|_t, status| {
                let bg = match status {
                    button::Status::Hovered | button::Status::Pressed => theme::BG_HOVER,
                    _ => theme::BG_SURFACE,
                };
                button::Style {
                    background: Some(iced::Background::Color(bg)),
                    text_color: theme::TEXT_MUTED,
                    border: iced::Border {
                        radius: theme::CORNER_RADIUS_SMALL.into(),
                        width: 1.0,
                        color: theme::BORDER_DEFAULT,
                    },
                    ..Default::default()
                }
            }),
    ]
    .spacing(theme::SPACING);

    let panel = column![scroll, container(input_row).padding([6, 10])]
        .spacing(0)
        .height(Length::Fill);

    container(panel)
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

fn chat_row(
    index: usize,
    m: &ChatEntry,
    _is_expanded: bool,
    viewport_height: Option<f32>,
    font_scale: f32,
) -> Element<'_, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let ts = format_timestamp(m.timestamp);
    let header = row![
        text(ts).size(s(10)).color(theme::TEXT_FAINT),
        Space::new().width(6),
        text(format!("{}:", m.name))
            .size(s(11))
            .color(theme::ACCENT_LIGHT),
    ]
    .align_y(iced::Alignment::Center);

    let content: Element<'_, Message> = if let Some(ref bytes) = m.image_data {
        let handle = Handle::from_bytes(bytes.clone());
        let vh = viewport_height.unwrap_or(CHAT_VIEWPORT_DEFAULT);
        let max_h = (CHAT_IMAGE_VIEWPORT_RATIO * vh).max(80.0);
        let (img_w, img_h) = imagesize::blob_size(bytes)
            .ok()
            .map(|d| {
                let ow = d.width as f32;
                let oh = d.height as f32;
                let disp_h = oh.min(max_h);
                let disp_w = (disp_h / oh) * ow;
                (disp_w.min(CHAT_IMAGE_MAX_DISPLAY_WIDTH), disp_h)
            })
            .unwrap_or((CHAT_IMAGE_MAX_DISPLAY_WIDTH, max_h));
        let img = image(handle)
            .width(Length::Fixed(img_w))
            .height(Length::Fixed(img_h))
            .content_fit(iced::ContentFit::Contain);
        let img = container(img)
            .width(Length::Fill)
            .align_x(iced::Alignment::Start);
        let img = button(img)
            .on_press(Message::ChatImageExpand(Some(index)))
            .padding(0)
            .style(|_t, status| {
                let border = match status {
                    button::Status::Hovered | button::Status::Pressed => 1.5,
                    _ => 0.0,
                };
                button::Style {
                    background: Some(iced::Background::Color(theme::BG_SURFACE)),
                    border: iced::Border {
                        radius: theme::CORNER_RADIUS_SMALL.into(),
                        width: border,
                        color: theme::ACCENT,
                    },
                    ..Default::default()
                }
            });
        if m.text.is_empty() {
            column![header, Space::new().height(2), img]
                .spacing(0)
                .into()
        } else {
            column![
                header,
                Space::new().height(2),
                row![
                    Space::new().width(12),
                    text(&m.text).size(s(12)).color(theme::TEXT_PRIMARY)
                ],
                Space::new().height(2),
                img,
            ]
            .spacing(0)
            .into()
        }
    } else {
        row![
            header,
            Space::new().width(6),
            text(&m.text).size(s(12)).color(theme::TEXT_SECONDARY)
        ]
        .align_y(iced::Alignment::Center)
        .into()
    };

    let row_height = if m.image_data.is_some() {
        let vh = viewport_height.unwrap_or(CHAT_VIEWPORT_DEFAULT);
        CHAT_IMAGE_ROW_HEADER + (CHAT_IMAGE_VIEWPORT_RATIO * vh)
    } else {
        CHAT_ROW_HEIGHT
    };

    container(content)
        .width(Length::Fill)
        .height(Length::Fixed(row_height))
        .clip(true)
        .into()
}

fn format_timestamp(secs: u64) -> String {
    let hrs = (secs / 3600) % 24;
    let mins = (secs / 60) % 60;
    format!("{hrs}:{mins:02}")
}

fn header(channel_name: &str, count: usize, font_scale: f32) -> Element<'_, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let suffix = if count == 1 { "" } else { "s" };
    container(
        row![
            text(channel_name).size(s(16)).color(theme::TEXT_PRIMARY),
            Space::new().width(Length::Fill),
            text(format!("{count} participant{suffix}"))
                .size(s(12))
                .color(theme::TEXT_MUTED),
        ]
        .align_y(iced::Alignment::Center),
    )
    .padding([theme::PADDING, theme::PADDING])
    .style(|_t| container::Style {
        border: iced::Border {
            width: 0.0,
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

fn avatar(
    name: &str,
    border_width: f32,
    border_color: iced::Color,
    font_scale: f32,
) -> Element<'_, Message> {
    let initial = name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();

    container(
        text(initial)
            .size(theme::scaled_size(24, font_scale))
            .color(theme::TEXT_PRIMARY),
    )
    .width(48)
    .height(48)
    .center_x(48)
    .center_y(48)
    .style(move |_t| container::Style {
        background: Some(iced::Background::Color(theme::BG_HOVER)),
        border: iced::Border {
            radius: 24.0.into(),
            width: border_width,
            color: border_color,
        },
        ..Default::default()
    })
    .into()
}

fn volume_slider(id: u32, volume: f32, font_scale: f32) -> Element<'static, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let pct = (volume * 100.0) as u32;
    column![
        row![
            text("\u{1F50A}").size(s(10)).color(theme::TEXT_FAINT),
            Space::new().width(Length::Fill),
            text(format!("{pct}%")).size(s(10)).color(theme::TEXT_FAINT),
        ],
        slider(0.0..=2.0, volume, move |v| Message::SetUserVolume(id, v))
            .step(0.01)
            .width(94),
    ]
    .spacing(2)
    .into()
}

fn role_badge(perms: Permissions, font_scale: f32) -> Element<'static, Message> {
    let (label, color) = if perms.contains(Permissions::OWNER) {
        ("Owner", theme::AMBER)
    } else if perms.contains(Permissions::ADMIN) {
        ("Admin", theme::GREEN)
    } else if perms.contains(Permissions::KICK) {
        ("Mod", theme::VIOLET_LIGHT)
    } else if perms.contains(Permissions::SPEAK) {
        ("Member", theme::TEXT_MUTED)
    } else {
        ("Listener", theme::TEXT_FAINT)
    };
    text(label)
        .size(theme::scaled_size(9, font_scale))
        .color(color)
        .into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RoleOption {
    label: &'static str,
    perms: Permissions,
}

impl std::fmt::Display for RoleOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label)
    }
}

fn assignable_roles() -> [RoleOption; 4] {
    [
        RoleOption {
            label: "Admin",
            perms: Permissions::ROLE_ADMIN,
        },
        RoleOption {
            label: "Moderator",
            perms: Permissions::ROLE_MODERATOR,
        },
        RoleOption {
            label: "Member",
            perms: Permissions::ROLE_MEMBER,
        },
        RoleOption {
            label: "Listener",
            perms: Permissions::ROLE_LISTENER,
        },
    ]
}

fn can_change_role(my: Option<Permissions>, target: Option<Permissions>) -> bool {
    let my = match my {
        Some(p) => p,
        None => return false,
    };
    if !my.contains(Permissions::ADMIN) && !my.contains(Permissions::OWNER) {
        return false;
    }
    let target = target.unwrap_or(Permissions::empty());
    if target.contains(Permissions::OWNER) {
        return false;
    }
    !target.contains(Permissions::ADMIN) || my.contains(Permissions::OWNER)
}

fn role_picker(
    target_id: u32,
    target: Option<Permissions>,
    my: Permissions,
    font_scale: f32,
) -> Element<'static, Message> {
    let limit = if my.contains(Permissions::OWNER) {
        Permissions::ROLE_ADMIN.bits()
    } else {
        Permissions::ROLE_MODERATOR.bits()
    };
    let all = assignable_roles();
    let options: Vec<RoleOption> = all
        .iter()
        .filter(|r| r.perms.bits() <= limit)
        .cloned()
        .collect();
    let selected = target.and_then(|t| all.iter().find(|r| r.label == t.role_name()).cloned());
    pick_list(options, selected, move |r| {
        Message::PromoteMember(target_id, r.perms)
    })
    .text_size(theme::scaled_size(10, font_scale))
    .padding([3, 6])
    .width(94)
    .placeholder("Set role")
    .into()
}

fn can_kick(my_perms: Option<Permissions>, target_perms: Option<Permissions>) -> bool {
    let my = match my_perms {
        Some(p) if p.contains(Permissions::KICK) => p,
        _ => return false,
    };
    use rip_identity::permissions::Action;
    rip_identity::permissions::can_perform(my, Action::KickMember, target_perms)
}

fn small_action_btn(label: &str, msg: Message, font_scale: f32) -> Element<'static, Message> {
    button(
        text(label.to_string())
            .size(theme::scaled_size(9, font_scale))
            .color(theme::TEXT_PRIMARY),
    )
    .on_press(msg)
    .padding([3, 8])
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
    })
    .into()
}

fn participant_tile<'a>(
    p: &'a ParticipantState,
    is_me: bool,
    my_perms: Option<Permissions>,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let border_color = if p.is_active_speaker {
        theme::SPEAKING_GREEN
    } else {
        theme::BORDER_DEFAULT
    };
    let border_width = if p.is_active_speaker { 2.0 } else { 1.0 };

    let name_label = if is_me {
        format!("{} (you)", p.name)
    } else {
        p.name.clone()
    };

    let speaking_text: Element<'a, Message> = if p.is_active_speaker {
        text("Speaking")
            .size(s(10))
            .color(theme::SPEAKING_GREEN)
            .into()
    } else {
        text("").size(s(10)).into()
    };

    let mut col = column![
        avatar(&p.name, border_width, border_color, font_scale),
        text(name_label).size(s(12)).color(theme::TEXT_PRIMARY),
    ]
    .spacing(4)
    .align_x(iced::Alignment::Center);

    if !is_me && can_change_role(my_perms, p.permissions) {
        col = col.push(role_picker(
            p.id,
            p.permissions,
            my_perms.unwrap(),
            font_scale,
        ));
    } else if let Some(perms) = p.permissions {
        col = col.push(role_badge(perms, font_scale));
    }
    col = col.push(speaking_text);

    if !is_me {
        col = col.push(volume_slider(p.id, p.volume, font_scale));

        if can_kick(my_perms, p.permissions) {
            col = col.push(small_action_btn(
                "Kick",
                Message::KickMember(p.id),
                font_scale,
            ));
        }
    }

    container(col)
        .padding([10, 12])
        .width(116)
        .style(move |_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_DARK)),
            border: iced::Border {
                radius: theme::CORNER_RADIUS.into(),
                width: border_width,
                color: border_color,
            },
            ..Default::default()
        })
        .into()
}
