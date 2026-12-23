//! Spaces: the joined spaces in the space bar and the selected space's home, which lists its
//! rooms and subspaces, joined or not.

use std::sync::Arc;

use ferrune_core::{Command, Event, JoinRule, SpaceChild, SpaceHome};
use rune::{Color, Cursor, El, ScrollSpec, Tx, col, el, icon, row, text};

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::{
        create_room, knocks,
        widgets::{Kind, avatar, badge, button, dot},
    },
};

pub fn apply(s: &mut State, event: Event) {
    let Some(session) = s.session_mut() else { return };
    match event {
        Event::Spaces(spaces) => {
            let gone = session.space.as_ref().is_some_and(|id| !spaces.iter().any(|space| space.id == *id));
            session.spaces = spaces;
            if gone {
                select(s, None);
            }
        }
        Event::SpaceHome(home) => session.space_home = home,
        _ => {}
    }
}

/// Narrows the room list to `space` and shows its home, or goes back to all rooms.
pub fn select(s: &mut State, space: Option<Arc<str>>) {
    let Some(session) = s.session_mut() else { return };
    if session.space == space {
        return;
    }
    session.space = space.clone();
    session.space_home = None;
    if space.is_some() && session.room.take().is_some() {
        session.selected = None;
        s.send(Command::CloseRoom);
    }
    s.send(Command::SelectSpace(space));
}

/// A space's square avatar, as Element draws them.
fn space_avatar(s: &State, t: &Theme, id: &str, name: &str, media: Option<&ferrune_core::vm::MediaRef>, size: f32) -> El {
    let radius = (size / 4.0).round();
    avatar(s, t, id, name, media, size).radius(radius).clip_rounded(radius)
}

/// The space bar's buttons: Home, then every top-level space with its unread state.
pub fn bar(s: &State, session: &Session, t: &Theme) -> El {
    let button = |key: String, label: &str, selected: bool, content: El| {
        el().key(key)
            .role("tab")
            .label(label)
            .help(label)
            .a11y_selected(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(48.0, 48.0)
            .radius(14.0)
            .center()
            .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
            .hover_fill(if selected { t.bg_tertiary_selected } else { t.bg_tertiary_hovered })
            .child(content)
    };
    let home = button("space-home".into(), "Home", session.space.is_none(), icon(&icons::HOME_SOLID, 24.0).color(t.icon_primary))
        .on_press(|s: &mut State| select(s, None));
    let spaces = session.spaces.iter().filter(|space| space.level == 0).map(|space| {
        let mut content = el().child(space_avatar(s, t, &space.id, &space.name, space.avatar.as_ref(), 36.0));
        if space.mentions > 0 {
            content = content.child(badge(t, space.mentions, true).absolute(22.0, -6.0));
        } else if space.unread > 0 {
            content = content.child(dot(t.icon_primary).absolute(32.0, -2.0));
        }
        let id = space.id.clone();
        button(format!("space-{}", space.id), &space.name, session.space.as_deref() == Some(&*space.id), content)
            .on_press(move |s: &mut State| select(s, Some(id.clone())))
    });
    col()
        .key("space-list")
        .role("tablist")
        .label("Spaces")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(8.0)
        .center_y()
        .scroll(ScrollSpec::default())
        .child(home)
        .children(spaces)
}

/// The selected space's name for the room list header.
pub fn title(session: &Session) -> Option<&str> {
    let id = session.space.as_deref()?;
    session.spaces.iter().find(|space| *space.id == *id).map(|space| &*space.name)
}

/// The space home: its name, topic and member count, then its rooms and subspaces.
pub fn home(s: &State, home: &SpaceHome, t: &Theme) -> El {
    let parent = home.id.clone();
    let mut header = col()
        .gap(12.0)
        .child(
            row()
                .gap(16.0)
                .center_y()
                .child(space_avatar(s, t, &home.id, &home.name, home.avatar.as_ref(), 64.0))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .gap(4.0)
                        .child(text(home.name.as_ref()).font(font::HEADING_LG).color(t.text_primary).wrap())
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(icon(&icons::GROUP, 16.0).color(t.icon_secondary))
                                .child(text(members(home.members)).font(font::BODY_MD).color(t.text_secondary)),
                        ),
                )
                .child(
                    button(t, "space-add-room", "Add room", Kind::Secondary, false)
                        .on_press(move |s: &mut State| create_room::open_create(s, Some(parent.clone()))),
                ),
        );
    if let Some(topic) = &home.topic {
        header = header.child(text(topic.as_ref()).font(font::BODY_MD).color(t.text_secondary).wrap());
    }
    let mut list = col().key("space-children").role("list").label("Rooms in this space").gap(4.0);
    if home.children.is_empty() && !home.loading {
        list = list.child(text("This space has no rooms yet.").font(font::BODY_MD).color(t.text_secondary).py(16.0));
    }
    list = list.children(home.children.iter().map(|child| child_row(s, t, child)));
    if home.loading {
        list = list.child(text("Loading rooms…").role("status").font(font::BODY_SM).color(t.text_secondary).py(12.0));
    } else if !home.end_reached {
        list = list.child(
            button(t, "space-more", "Show more rooms", Kind::Tertiary, false).self_start().on_press(|s: &mut State| s.send(Command::PaginateSpace)),
        );
    }
    col()
        .key("space-home")
        .grow(1.0)
        .shrink()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_canvas)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .w_full()
                .max_w(800.0)
                .self_center()
                .px(32.0)
                .py(32.0)
                .gap(24.0)
                .child(header)
                .child(text("Rooms").font(font::HEADING_SM).color(t.text_primary))
                .child(list),
        )
}

fn members(count: u64) -> String {
    format!("{count} {}", if count == 1 { "member" } else { "members" })
}

fn child_row(s: &State, t: &Theme, child: &SpaceChild) -> El {
    let mut subtitle = members(child.members);
    if let Some(topic) = child.topic.as_deref().and_then(|topic| topic.lines().next()) {
        subtitle.push_str(" · ");
        subtitle.push_str(topic);
    }
    let mut name = row().gap(6.0).center_y().child(text(child.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).shrink().truncate());
    if child.is_space {
        name = name.child(icon(&icons::SPACE, 14.0).color(t.icon_tertiary).help("Space"));
    }
    if child.suggested {
        name = name.child(text("Suggested").font(font::BODY_XS).color(t.text_secondary).px(6.0).radius(4.0).fill(t.bg_subtle_secondary));
    }
    let picture = if child.is_space {
        space_avatar(s, t, &child.id, &child.name, child.avatar.as_ref(), 40.0)
    } else {
        avatar(s, t, &child.id, &child.name, child.avatar.as_ref(), 40.0)
    };
    let mut line = row()
        .key(format!("space-child-{}", child.id))
        .role("listitem")
        .label(child.name.as_ref())
        .px(12.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .radius(12.0)
        .hover_fill(t.bg_tertiary_hovered)
        .child(picture)
        .child(col().grow(1.0).shrink().gap(2.0).child(name).child(text(subtitle).font(font::BODY_SM).color(t.text_secondary).truncate()));
    let id = child.id.clone();
    if child.joined {
        line = line.focusable(true).cursor(Cursor::Pointer).child(icon(&icons::CHEVRON_RIGHT, 20.0).color(t.icon_tertiary));
        if child.is_space {
            line.on_press(move |s: &mut State| select(s, Some(id.clone())))
        } else {
            line.on_press(move |s: &mut State, tx: &mut Tx| s.open_room(id.clone(), tx))
        }
    } else {
        let via = child.via.clone();
        if child.join_rule.is_knock() {
            let name = child.name.clone();
            line.child(button(t, &format!("space-ask-{}", child.id), "Ask to join", Kind::Primary, false).on_press(move |s: &mut State| {
                knocks::ask(s, id.clone(), name.clone(), via.clone())
            }))
        } else if child.join_rule == JoinRule::Invite {
            line.child(text("Invite only").font(font::BODY_XS).color(t.text_secondary))
        } else {
            line.child(button(t, &format!("space-join-{}", child.id), "Join", Kind::Primary, false).on_press(move |s: &mut State| {
                s.send(Command::JoinByAddress { address: id.to_string(), via: via.clone() })
            }))
        }
    }
}
