//! Security & privacy: encryption, who can join, who can read the history, guests.

use std::sync::Arc;

use ferrune_core::{Access, HistoryAccess, Permission, RoomConfig, RoomEdit, SpaceOption};
use rune::{El, ScrollSpec, col, el, row, text};
use rune_kit::Checkbox;

use super::{Confirm, UpgradeForm, confirm, edit, form_buttons, form_dialog, hint, locked, radio, radio_group, view_mut};
use crate::{
    app::State,
    theme::{Theme, font},
    ui::{
        settings::{description, form_heading, section, toggle},
        widgets::{Kind, avatar, button},
    },
};

pub(super) fn view(config: &RoomConfig, t: &Theme) -> El {
    let mut body = col();
    if !config.is_space {
        body = body.child(encryption(config, t));
    }
    body.child(joining(config, t)).child(history(config, t)).child(guests(config, t))
}

fn encryption(config: &RoomConfig, t: &Theme) -> El {
    let reason = locked(config, Permission::Encryption).filter(|_| !config.encrypted);
    let help = reason.as_deref().unwrap_or("Once enabled, encryption cannot be disabled.");
    section(t, "Encryption").child(toggle(
        t,
        "room-settings-encryption",
        "Encrypted",
        Some(help),
        config.encrypted,
        !config.encrypted && reason.is_none(),
        |s, _, _| {
            let Some(view) = view_mut(s) else { return };
            let public = view.config.as_ref().is_some_and(|config| config.access == Access::Public);
            let body = if public {
                "It's not recommended to add encryption to public rooms. Anyone can find and join them, so anyone can read their messages. Encryption will make receiving and sending messages slower, and it can never be turned off."
            } else {
                "Once enabled, encryption for a room cannot be disabled. Messages sent in an encrypted room cannot be seen by the server, only by the participants of the room. Enabling encryption may prevent many bots and bridges from working correctly."
            };
            let room = view.room.clone();
            confirm(s, Some(Confirm { title: "Enable encryption?".into(), body: body.into(), action: "Enable encryption", room, edit: RoomEdit::Encrypt }));
        },
    ))
}

/// The ways to join, as the dialog lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Invite,
    Spaces,
    Knock,
    Public,
}

fn joining(config: &RoomConfig, t: &Theme) -> El {
    let reason = locked(config, Permission::JoinRule);
    let editable = reason.is_none();
    let (current, spaces, knock) = match &config.access {
        Access::Invite => (Some(Way::Invite), 0, false),
        Access::Knock => (Some(Way::Knock), 0, false),
        Access::Public => (Some(Way::Public), 0, false),
        Access::Spaces { spaces, knock } => (Some(Way::Spaces), spaces.len(), *knock),
        Access::Other => (None, 0, false),
    };
    let what = if config.is_space { "space" } else { "room" };
    let upgrade = |supported: bool, help: &'static str| {
        if supported { help.to_owned() } else { format!("{help} This {what} needs an upgrade first.") }
    };
    let can_upgrade = config.can(Permission::Upgrade);
    let ways = [
        (Way::Invite, "Private (invite only)", "Only invited people can join.".to_owned(), true),
        (Way::Spaces, "Space members", upgrade(config.supports_spaces, "Anyone in a space you choose can find and join."), config.supports_spaces || can_upgrade),
        (Way::Knock, "Ask to join", upgrade(config.supports_knock, "People cannot join unless access is granted."), config.supports_knock || can_upgrade),
        (Way::Public, "Public", "Anyone can find and join.".to_owned(), true),
    ];
    let group = ways.into_iter().fold(radio_group("room-access", "Who can join"), |group, (way, label, help, possible)| {
        group.item(
            radio(&format!("room-access-{way:?}"), label, &help, current == Some(way), editable && possible).on_select(move |s: &mut State| choose(s, way)),
        )
    });
    let mut body = section(t, "Access")
        .child(description(t, &format!("Decide who can join {}.", config.display_name)))
        .children(reason.as_deref().map(|reason| hint(t, reason)))
        .child(group.build(&t.kit()));
    if config.access == Access::Other {
        body = body.child(hint(t, "Another app set a rule Ferrune doesn't know. Choosing one here replaces it."));
    }
    if current == Some(Way::Spaces) {
        body = body
            .child(
                row()
                    .gap(12.0)
                    .center_y()
                    .child(text(if spaces == 1 { "Members of 1 space can join.".to_owned() } else { format!("Members of {spaces} spaces can join.") }).font(font::BODY_MD).color(t.text_primary))
                    .children(editable.then(|| {
                        button(t, "room-access-spaces", "Edit spaces", Kind::Secondary, false).on_press(open_picker)
                    })),
            )
            .children(config.supports_knock_spaces.then(|| {
                toggle(t, "room-access-knock", "Let everyone else ask to join", None, knock, editable, |s, on, _| {
                    let Some(Access::Spaces { spaces, .. }) = view_mut(s).and_then(|v| v.config.as_ref()).map(|c| c.access.clone()) else { return };
                    edit(s, RoomEdit::Access(Access::Spaces { spaces, knock: on }));
                })
            }));
    }
    if current == Some(Way::Knock) {
        body = body.child(toggle(
            t,
            "room-access-listed",
            &format!("Make this {what} visible in the public room directory"),
            None,
            config.listed == Some(true),
            config.listed.is_some() && config.can(Permission::MainAddress),
            |s, on, _| edit(s, RoomEdit::Listed(on)),
        ));
    }
    body
}

fn choose(s: &mut State, way: Way) {
    let Some(view) = view_mut(s) else { return };
    let Some(config) = &view.config else { return };
    let access = match way {
        Way::Invite => Access::Invite,
        Way::Knock => Access::Knock,
        Way::Public => Access::Public,
        Way::Spaces => return open_picker(s),
    };
    if config.access == access {
        return;
    }
    if way == Way::Knock && !config.supports_knock {
        view.upgrade = UpgradeForm::for_access(config, access);
        return;
    }
    if way == Way::Public && config.encrypted {
        let (title, room) = (format!("Make {} public?", config.display_name), view.room.clone());
        let body = "It's not recommended to make encrypted rooms public. It will mean anyone can find and join the room, so anyone can read messages, and you'll get none of the benefits of encryption.";
        return confirm(s, Some(Confirm { title, body: body.into(), action: "Make public", room, edit: RoomEdit::Access(access) }));
    }
    edit(s, RoomEdit::Access(access));
}

fn open_picker(s: &mut State) {
    let Some(view) = view_mut(s) else { return };
    let Some(config) = &view.config else { return };
    // The first time, the spaces the room is in are the likely ones.
    let picked = match &config.access {
        Access::Spaces { spaces, .. } => spaces.to_vec(),
        _ => config.spaces.iter().filter(|space| space.parent).map(|space| space.id.clone()).collect(),
    };
    view.spaces = Some(picked);
}

fn close_picker(s: &mut State) {
    if let Some(view) = view_mut(s) {
        view.spaces = None;
    }
}

/// Element's "Select spaces" dialog.
pub(super) fn space_picker(s: &State, t: &Theme, config: &RoomConfig, picked: &[Arc<str>], layer: &mut Vec<El>) {
    let line = |space: &SpaceOption| {
        let id = space.id.clone();
        let name = space.name.as_deref().unwrap_or(&space.id);
        row()
            .w_full()
            .gap(12.0)
            .py(6.0)
            .center_y()
            .child(avatar(s, t, &space.id, name, space.avatar.as_ref(), 32.0).radius(8.0).clip_rounded(8.0))
            .child(
                el().grow(1.0).shrink().child(
                    Checkbox::new(picked.contains(&space.id))
                        .label(name)
                        .label_with({
                            let name = name.to_owned();
                            move |_, ink| text(name.as_str()).font(font::BODY_MD).color(ink)
                        })
                        .on_toggle(move |s: &mut State| {
                            let Some(picked) = view_mut(s).and_then(|view| view.spaces.as_mut()) else { return };
                            match picked.iter().position(|space| *space == id) {
                                Some(at) => drop(picked.remove(at)),
                                None => picked.push(id.clone()),
                            }
                        })
                        .build(&t.kit())
                        .key(format!("room-space-{}", space.id)),
                ),
            )
    };
    let group = |title: &str, spaces: Vec<&SpaceOption>| {
        (!spaces.is_empty())
            .then(|| col().w_full().child(text(title).role("heading").font(font::BODY_SM_SEMI).color(t.text_secondary).pb(4.0)).children(spaces.into_iter().map(line)))
    };
    let (known, unknown): (Vec<_>, Vec<_>) = config.spaces.iter().partition(|space| space.name.is_some());
    let (parents, others): (Vec<_>, Vec<_>) = known.into_iter().partition(|space| space.parent);
    let mut list = col()
        .key("room-space-list")
        .w_full()
        .max_h(320.0)
        .gap(16.0)
        .scroll(ScrollSpec::default())
        .children(group("Spaces you're in that contain this room", parents))
        .children(group("Other spaces you're in", others))
        .children(group("Other spaces or rooms you might not know", unknown));
    if config.spaces.is_empty() {
        list = list.child(description(t, "You aren't in any space. Create or join one first."));
    }
    let save = button(t, "room-spaces-save", "Confirm", Kind::Primary, true).on_press(|s: &mut State| {
        let Some(view) = view_mut(s) else { return };
        let (Some(picked), Some(config)) = (view.spaces.take(), &view.config) else { return };
        let knock = matches!(config.access, Access::Spaces { knock: true, .. });
        let access = Access::Spaces { spaces: picked.into(), knock };
        if config.supports_spaces {
            edit(s, RoomEdit::Access(access));
        } else {
            view.upgrade = UpgradeForm::for_access(config, access);
        }
    });
    let mut body = col()
        .gap(16.0)
        .child(form_heading(t, "Select spaces", &format!("Members of the spaces you select can find and join {}.", config.display_name)))
        .child(list);
    if picked.is_empty() {
        body = body.child(hint(t, "With no space selected, only invited people can join."));
    }
    form_dialog(t, "room-spaces", 480.0, body.child(form_buttons(t, close_picker, save)), Some(close_picker), layer);
}

fn history(config: &RoomConfig, t: &Theme) -> El {
    let reason = locked(config, Permission::History);
    let editable = reason.is_none();
    if config.is_space {
        return section(t, "Preview").child(toggle(
            t,
            "room-settings-preview",
            "Preview space",
            Some(reason.as_deref().unwrap_or("Allow people to preview your space before they join.")),
            config.history == HistoryAccess::Anyone,
            editable,
            |s, on, _| edit(s, RoomEdit::History(if on { HistoryAccess::Anyone } else { HistoryAccess::Shared })),
        ));
    }
    let choices = [
        (HistoryAccess::Anyone, "Anyone", "Even people who aren't in the room."),
        (HistoryAccess::Shared, "Members only, since you select this option", "New members see everything sent from now on, including before they joined."),
        (HistoryAccess::Invited, "Members only, since they were invited", "New members see what was sent after their invitation."),
        (HistoryAccess::Joined, "Members only, since they joined", "New members see only what is sent after they join."),
    ];
    let group = choices
        .into_iter()
        // Nobody outside an encrypted room could read it.
        .filter(|(choice, ..)| *choice != HistoryAccess::Anyone || !config.encrypted || config.history == *choice)
        .fold(radio_group("room-history", "Who can read history"), |group, (choice, label, help)| {
            group.item(radio(&format!("room-history-{choice:?}"), label, help, config.history == choice, editable).on_select(move |s: &mut State| {
                if view_mut(s).and_then(|view| view.config.as_ref()).is_some_and(|config| config.history != choice) {
                    edit(s, RoomEdit::History(choice));
                }
            }))
        });
    section(t, "Who can read history?")
        .child(description(t, "Changes only apply to future messages in this room. The visibility of existing history will be unchanged."))
        .children(reason.as_deref().map(|reason| hint(t, reason)))
        .child(group.build(&t.kit()))
}

fn guests(config: &RoomConfig, t: &Theme) -> El {
    let reason = locked(config, Permission::GuestAccess);
    section(t, "Guests").border_sides([0.0; 4], t.separator).child(toggle(
        t,
        "room-settings-guests",
        "Enable guest access",
        Some(reason.as_deref().unwrap_or("People with supported apps will be able to join without having a registered account.")),
        config.guests == Some(true),
        config.guests.is_some() && reason.is_none(),
        |s, on, _| edit(s, RoomEdit::Guests(on)),
    ))
}
