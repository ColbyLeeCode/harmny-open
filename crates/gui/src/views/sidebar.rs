//! Group list + channel list sidebar.

use iced::widget::{button, column, container, row, scrollable, text, Space};
use iced::{Element, Length};

// Removed logo bytes as they are now in widgets.rs

use rip_identity::storage::LocalGroupData;
use rip_signaling::protocol::{GroupInfo, SessionStatus};

use super::widgets::brand_logo;
use crate::theme;
use crate::Message;

/// Render the sidebar showing groups and channels.
pub fn view<'a>(
    groups: &'a [GroupInfo],
    local_groups: &'a [LocalGroupData],
    selected_group: Option<&'a str>,
    selected_channel: Option<&'a str>,
    in_call: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let mut col = column![]
        .spacing(2)
        .width(Length::Fixed(theme::SIDEBAR_WIDTH));

    // Logo / title area: logo-mark icon as the "H" + "armny" text
    let logo_brand = brand_logo(44.0, font_scale);

    col = col.push(
        container(logo_brand)
            .padding([8.0, theme::PADDING])
            .width(Length::Fill),
    );

    col = col.push(
        container(Space::new().height(0))
            .width(Length::Fill)
            .height(1)
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BG_SURFACE)),
                ..Default::default()
            }),
    );

    col = col.push(Space::new().height(6));

    // Section label
    col = col.push(
        container(text("GROUPS").size(s(10)).color(theme::TEXT_FAINT))
            .padding([4.0, theme::PADDING]),
    );

    let mut groups_col = column![].spacing(2).padding([0.0, 6.0]);

    // Local groups from disk.
    for (idx, group) in local_groups.iter().enumerate() {
        let id_str = format!("{}", idx);
        let is_selected = selected_group == Some(id_str.as_str());
        groups_col = groups_col.push(group_button(
            &group.group_name,
            &id_str,
            is_selected,
            font_scale,
        ));
    }

    // Legacy server groups.
    for group in groups {
        let is_selected = selected_group == Some(group.id.as_str());
        groups_col = groups_col.push(group_button(
            &group.name,
            &group.id,
            is_selected,
            font_scale,
        ));
    }

    col = col.push(scrollable(groups_col).height(Length::FillPortion(1)));

    // Channel list for selected group.
    col = push_channel_list(
        col,
        groups,
        local_groups,
        selected_group,
        selected_channel,
        in_call,
        font_scale,
    );

    // Bottom row.
    col = col.push(Space::new().height(Length::Fill));
    col = col.push(bottom_bar(font_scale));

    container(col)
        .style(|_t| container::Style {
            background: Some(iced::Background::Color(theme::BG_DARK)),
            border: iced::Border {
                width: 0.0,
                ..Default::default()
            },
            ..Default::default()
        })
        .height(Length::Fill)
        .into()
}

fn group_button<'a>(
    name: &str,
    id: &str,
    is_selected: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let sz = theme::scaled_size(13, font_scale);
    let label = text(name.to_owned()).size(sz).color(if is_selected {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_MUTED
    });

    let bg = if is_selected {
        theme::BG_SURFACE
    } else {
        iced::Color::TRANSPARENT
    };
    let id_owned = id.to_string();

    button(
        container(label)
            .padding([7.0, theme::PADDING])
            .width(Length::Fill),
    )
    .on_press(Message::SelectGroup(id_owned))
    .style(move |_t, status| {
        let bg_color = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_SURFACE,
            _ => bg,
        };
        let left_accent = if is_selected { 2.0 } else { 0.0 };
        button::Style {
            background: Some(iced::Background::Color(bg_color)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: left_accent,
                color: theme::ACCENT,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

fn push_channel_list<'a>(
    mut col: iced::widget::Column<'a, Message>,
    groups: &'a [GroupInfo],
    local_groups: &'a [LocalGroupData],
    selected_group: Option<&'a str>,
    selected_channel: Option<&'a str>,
    in_call: bool,
    font_scale: f32,
) -> iced::widget::Column<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let Some(gid) = selected_group else {
        return col;
    };

    col = col.push(Space::new().height(8));
    col = col.push(
        container(Space::new().height(0))
            .width(Length::Fill)
            .height(1)
            .style(|_t| container::Style {
                background: Some(iced::Background::Color(theme::BG_SURFACE)),
                ..Default::default()
            }),
    );
    col = col.push(Space::new().height(8));
    col = col.push(
        container(text("CHANNELS").size(s(10)).color(theme::TEXT_FAINT))
            .padding([4.0, theme::PADDING]),
    );

    let mut ch_col = column![].spacing(2).padding([0.0, 6.0]);

    // Check local groups first.
    if let Ok(idx) = gid.parse::<usize>() {
        if let Some(group) = local_groups.get(idx) {
            for (ch_idx, ch) in group.channels.iter().enumerate() {
                let ch_sel_id = format!("{}", ch_idx);
                let is_sel = selected_channel == Some(ch_sel_id.as_str()) && in_call;
                ch_col = ch_col.push(local_channel_button(
                    &ch.name, idx, ch_idx, is_sel, font_scale,
                ));
            }
            col = col.push(scrollable(ch_col).height(Length::FillPortion(2)));
            return col;
        }
    }

    // Legacy server group channels.
    if let Some(group) = groups.iter().find(|g| g.id == gid) {
        for ch in &group.channels {
            let is_sel = selected_channel == Some(ch.id.as_str());
            ch_col = ch_col.push(server_channel_button(ch, gid, is_sel, in_call, font_scale));
        }
    }

    col = col.push(scrollable(ch_col).height(Length::FillPortion(2)));
    col
}

fn local_channel_button<'a>(
    name: &str,
    group_idx: usize,
    ch_idx: usize,
    is_selected: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let dot = text("\u{25CF} ").size(s(10)).color(theme::TEXT_FAINT);
    let label = text(name.to_owned()).size(s(12)).color(if is_selected {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_MUTED
    });
    let content = row![dot, label].align_y(iced::Alignment::Center);

    let bg = if is_selected {
        theme::BG_SURFACE
    } else {
        iced::Color::TRANSPARENT
    };

    button(
        container(content)
            .padding([6.0, theme::PADDING])
            .width(Length::Fill),
    )
    .on_press(Message::JoinLocalChannel(group_idx, ch_idx))
    .style(move |_t, status| {
        let bg_color = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_SURFACE,
            _ => bg,
        };
        let border_width = if is_selected { 2.0 } else { 0.0 };
        button::Style {
            background: Some(iced::Background::Color(bg_color)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: border_width,
                color: theme::VIOLET,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

fn server_channel_button<'a>(
    ch: &'a rip_signaling::protocol::ChannelInfo,
    gid: &str,
    is_selected: bool,
    in_call: bool,
    font_scale: f32,
) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let status_color = match ch.status {
        SessionStatus::Online => theme::GREEN,
        SessionStatus::Starting => theme::AMBER,
        SessionStatus::Offline => theme::TEXT_FAINT,
    };
    let dot = text("\u{25CF} ").size(s(10)).color(status_color);
    let label = text(&ch.name).size(s(12)).color(if is_selected {
        theme::TEXT_PRIMARY
    } else {
        theme::TEXT_MUTED
    });
    let count = if ch.participants > 0 {
        text(format!(" ({})", ch.participants))
            .size(s(11))
            .color(theme::TEXT_FAINT)
    } else {
        text("").size(s(11))
    };
    let content = row![dot, label, count].align_y(iced::Alignment::Center);

    let bg = if is_selected && in_call {
        theme::BG_SURFACE
    } else {
        iced::Color::TRANSPARENT
    };
    let ch_id = ch.id.clone();
    let gid2 = gid.to_string();

    button(
        container(content)
            .padding([6.0, theme::PADDING])
            .width(Length::Fill),
    )
    .on_press(Message::JoinChannel(gid2, ch_id))
    .style(move |_t, status| {
        let bg_color = match status {
            button::Status::Hovered | button::Status::Pressed => theme::BG_SURFACE,
            _ => bg,
        };
        let border_width = if is_selected && in_call { 2.0 } else { 0.0 };
        button::Style {
            background: Some(iced::Background::Color(bg_color)),
            text_color: theme::TEXT_PRIMARY,
            border: iced::Border {
                radius: theme::CORNER_RADIUS_SMALL.into(),
                width: border_width,
                color: theme::VIOLET,
            },
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill)
    .into()
}

fn bottom_bar<'a>(font_scale: f32) -> Element<'a, Message> {
    let s = |n: u16| theme::scaled_size(n, font_scale);
    let add_server_btn = button(
        container(text("+ Add Server").size(s(12)).color(theme::TEXT_MUTED)).center_x(Length::Fill),
    )
    .on_press(Message::ShowAddServer)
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
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(Length::Fill);

    let settings_btn = button(
        container(text("\u{2699}").size(s(16)).color(theme::TEXT_MUTED))
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .on_press(Message::OpenSettings)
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
            shadow: iced::Shadow::default(),
            snap: false,
        }
    })
    .width(38)
    .height(32)
    .padding(0);

    container(row![add_server_btn, settings_btn].spacing(6))
        .padding([theme::PADDING, theme::PADDING])
        .into()
}
