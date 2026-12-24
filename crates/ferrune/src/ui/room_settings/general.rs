//! General: the room's profile, its addresses, where it's listed, and the way out.

use std::sync::Arc;

use ferrune_core::{Command, Permission, RoomConfig, RoomEdit};
use ferrune_l10n::tr;
use rune::{El, FileDialogOptions, TextEdit, Tx, col, row, text};
use rune_kit::{Select, SelectAppearance, SelectOption};

use super::{RoomSettingsState, SettingsView, edit, hint, labelled, leave_room_or_space, locked, maybe_button, open_delete, view_mut};
use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::{
        settings::{description, section, toggle},
        url_preview,
        widgets::{Kind, avatar, button, field, icon_button},
    },
};

/// The dropdown entry for having no main address; not a valid one.
const NO_ADDRESS: &str = "none";
const MAIN_ADDRESS: &str = "room-settings-main-address";

pub(super) fn view(s: &State, state: &RoomSettingsState, view: &SettingsView, config: &RoomConfig, t: &Theme, menus: &mut Vec<El>) -> El {
    col()
        .child(profile(s, view, config, t))
        .child(addresses(state, view, config, t, menus))
        .child(
            section(t, tr!("Room list"))
                .child(toggle(t, "room-settings-favourite", tr!("Favourite"), None, config.favourite, true, |s, on, _| {
                    if let Some(room) = view_mut(s).map(|view| view.room.clone()) {
                        s.send(Command::SetFavourite { room, favourite: on });
                    }
                }))
                .child(toggle(
                    t,
                    "room-settings-low-priority",
                    tr!("Low priority"),
                    Some(tr!("Show this room at the bottom of the list, under the Low priority filter.")),
                    config.low_priority,
                    true,
                    |s, on, _| {
                        if let Some(room) = view_mut(s).map(|view| view.room.clone()) {
                            s.send(Command::SetLowPriority { room, low_priority: on });
                        }
                    },
                )),
        )
        .children((!config.is_space).then(|| section(t, tr!("Link previews")).child(url_preview::room_toggle(s, t, &config.id, config.encrypted))))
        .child(ending(config, t))
}

/// The profile fields the user changed and may save: `None` for an unchanged one.
fn changes(view: &SettingsView, config: &RoomConfig) -> (Option<String>, Option<String>) {
    let changed = |edit: &TextEdit, saved: &Option<Arc<str>>| {
        let typed = edit.text.trim();
        (typed != saved.as_deref().unwrap_or_default()).then(|| typed.to_owned())
    };
    (
        changed(&view.name, &config.name).filter(|_| config.can(Permission::Name)),
        changed(&view.topic, &config.topic).filter(|_| config.can(Permission::Topic)),
    )
}

fn profile(s: &State, view: &SettingsView, config: &RoomConfig, t: &Theme) -> El {
    let picture = avatar(s, t, &config.id, &config.display_name, config.avatar.as_ref(), 64.0);
    let mut buttons = row().gap(8.0);
    let avatar_locked = locked(config, Permission::Avatar);
    let editable = avatar_locked.is_none();
    buttons = buttons.child(maybe_button(t, "room-settings-avatar", tr!("Upload"), Kind::Secondary, editable.then_some(choose_avatar as fn(&mut State, &mut Tx))));
    if config.avatar.is_some() && editable {
        buttons = buttons
            .child(button(t, "room-settings-avatar-remove", tr!("Remove"), Kind::Tertiary, false).on_press(|s: &mut State| edit(s, RoomEdit::RemoveAvatar)));
    }
    let mut beside = col().gap(4.0).items_start().grow(1.0).shrink().child(buttons);
    if let Some(reason) = avatar_locked {
        beside = beside.child(hint(t, &reason));
    }

    let (name_locked, topic_locked) = (locked(config, Permission::Name), locked(config, Permission::Topic));
    let mut fields = section(t, tr!("Profile"))
        .gap(16.0)
        .child(row().gap(16.0).center_y().child(picture).child(beside))
        .child(labelled(t, "room-settings-name", if config.is_space { tr!("Space name") } else { tr!("Room name") }, &view.name, name_locked.as_deref(), |view| &mut view.name))
        .child(labelled(t, "room-settings-topic", if config.is_space { tr!("Description") } else { tr!("Topic") }, &view.topic, topic_locked.as_deref(), |view| &mut view.topic));
    if name_locked.is_none() || topic_locked.is_none() {
        let changed = changes(view, config) != (None, None);
        fields = fields.child(
            row()
                .gap(8.0)
                .justify_end()
                .children(changed.then(|| button(t, "room-settings-revert", tr!("Cancel"), Kind::Tertiary, false).on_press(revert)))
                .child(maybe_button(t, "room-settings-save", tr!("Save"), Kind::Primary, changed.then_some(save as fn(&mut State, &mut Tx)))),
        );
    }
    fields
}

fn choose_avatar(_: &mut State, tx: &mut Tx) {
    let options = FileDialogOptions { title: tr!("Choose a room picture").into(), ..FileDialogOptions::default() }
        .filter(tr!("Images"), &["png", "jpg", "jpeg", "gif", "webp"]);
    tx.open_file(options, |s: &mut State, result, _: &mut Tx| match result {
        Ok(Some(path)) => edit(s, RoomEdit::Avatar(path)),
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

fn save(s: &mut State, _: &mut Tx) {
    let Some((name, topic)) = view_mut(s).and_then(|view| Some(changes(view, view.config.as_ref()?))) else { return };
    if let Some(name) = name {
        edit(s, RoomEdit::Name(name));
    }
    if let Some(topic) = topic {
        edit(s, RoomEdit::Topic(topic));
    }
}

fn revert(s: &mut State, _: &mut Tx) {
    let Some(view) = view_mut(s) else { return };
    let Some(config) = &view.config else { return };
    view.name = TextEdit::new(config.name.as_deref().unwrap_or_default());
    view.topic = TextEdit::new(config.topic.as_deref().unwrap_or_default());
}

fn addresses(state: &RoomSettingsState, view: &SettingsView, config: &RoomConfig, t: &Theme, menus: &mut Vec<El>) -> El {
    let reason = locked(config, Permission::MainAddress);
    let editable = reason.is_none();
    let subheading = |title: &str| text(title).role("heading").font(font::BODY_MD_SEMI).color(t.text_primary);

    let local = config.local_addresses.as_deref().unwrap_or_default();
    let mut choices: Vec<&Arc<str>> = config.main_address.iter().chain(&config.alt_addresses).chain(local).collect();
    choices.sort_unstable();
    choices.dedup();
    let options = std::iter::once(SelectOption::new(NO_ADDRESS, tr!("No main address")))
        .chain(choices.into_iter().map(|address| SelectOption::new(address.as_ref(), address.as_ref())));
    let main = Select::options(MAIN_ADDRESS, options)
        .label(tr!("Main address"))
        .appearance(SelectAppearance::Field)
        .width(400.0)
        .menu_width(400.0)
        .current(Some(config.main_address.as_deref().unwrap_or(NO_ADDRESS)))
        .disabled(!editable)
        .open(state.select.as_deref() == Some(MAIN_ADDRESS))
        .on_toggle(|s: &mut State| super::roles::toggle_select(s, MAIN_ADDRESS))
        .on_close(super::roles::close_select)
        .on_choose(|s: &mut State, address: &str, _: &mut Tx| {
            super::roles::close_select(s);
            let address = (address != NO_ADDRESS).then(|| Arc::from(address));
            if view_mut(s).and_then(|view| view.config.as_ref()).is_some_and(|config| config.main_address != address) {
                edit(s, RoomEdit::MainAddress(address));
            }
        })
        .build(&t.kit(), menus);

    let is_space = config.is_space;
    let listed_label = if is_space {
        tr!("List this space in the public directory of {server}", server = config.server)
    } else {
        tr!("List this room in the public directory of {server}", server = config.server)
    };
    let mut published = col()
        .gap(12.0)
        .child(subheading(tr!("Published addresses")))
        .child(description(t, if is_space {
            tr!("Anyone on any server can use a published address to join your space. To publish an address, add it as a local address first.")
        } else {
            tr!("Anyone on any server can use a published address to join your room. To publish an address, add it as a local address first.")
        }))
        .child(col().gap(6.0).items_start().child(text(tr!("Main address")).font(font::BODY_SM_MEDIUM).color(t.text_primary)).child(main))
        .children(reason.as_deref().map(|reason| hint(t, reason)))
        .child(toggle(
            t,
            "room-settings-listed",
            &listed_label,
            Some(tr!("People can find it by searching there. Who can join doesn't change.")),
            config.listed == Some(true),
            editable && config.listed.is_some(),
            |s, on, _| edit(s, RoomEdit::Listed(on)),
        ))
        .children(config.alt_addresses.iter().map(|address| {
            address_row(t, "published", address, editable, RoomEdit::UnpublishAddress(address.clone()))
        }));
    if editable {
        published = published.child(adder(t, "room-settings-publish", &view.published, tr!("Publish another address, such as #name:example.org"), publish, |view| &mut view.published));
    }

    let local_desc = if is_space {
        tr!("People on {server} can find the space by these addresses.", server = config.server)
    } else {
        tr!("People on {server} can find the room by these addresses.", server = config.server)
    };
    let mut own = col()
        .gap(12.0)
        .pt(12.0)
        .child(subheading(tr!("Local addresses")))
        .child(description(t, &local_desc));
    own = match &config.local_addresses {
        None => own.child(hint(t, tr!("Loading addresses…"))),
        Some(addresses) if addresses.is_empty() => own.child(hint(t, tr!("There are no local addresses."))),
        Some(addresses) => own.children(addresses.iter().map(|address| address_row(t, "local", address, true, RoomEdit::RemoveAddress(address.clone())))),
    };
    own = own.child(adder(t, "room-settings-address", &view.address, tr!("Add a local address"), add_address, |view| &mut view.address));
    section(t, if is_space { tr!("Space addresses") } else { tr!("Room addresses") }).child(published).child(own)
}

fn address_row(t: &Theme, kind: &str, address: &Arc<str>, editable: bool, remove: RoomEdit) -> El {
    let mut line = row()
        .key(format!("room-address-{kind}-{address}"))
        .w_full()
        .h(36.0)
        .pl(12.0)
        .pr(4.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.bg_subtle_secondary)
        .child(text(address.as_ref()).font(font::BODY_MD).color(t.text_primary).selectable(true).truncate().grow(1.0).shrink());
    if editable {
        line = line.child(
            icon_button(t, &format!("room-address-{kind}-remove-{address}"), &icons::CLOSE, &tr!("Remove {address}", address = address.as_ref()), 28.0)
                .on_press(move |s: &mut State| edit(s, remove.clone())),
        );
    }
    line
}

fn adder(t: &Theme, key: &str, value: &TextEdit, placeholder: &str, submit: fn(&mut State, &mut Tx), access: fn(&mut SettingsView) -> &mut TextEdit) -> El {
    let ready = !value.text.trim().is_empty();
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            field(t, key, value, placeholder, font::BODY_MD)
                .grow(1.0)
                .shrink()
                .on_edit_opt(move |s: &mut State| view_mut(s).map(access))
                .on_submit(submit),
        )
        .child(maybe_button(t, &format!("{key}-add"), tr!("Add"), Kind::Secondary, ready.then_some(submit)))
}

fn add_address(s: &mut State, _: &mut Tx) {
    let Some(address) = view_mut(s).map(|view| view.address.text.trim().to_owned()).filter(|a| !a.is_empty()) else { return };
    edit(s, RoomEdit::AddAddress(address));
}

fn publish(s: &mut State, _: &mut Tx) {
    let Some(address) = view_mut(s).map(|view| view.published.text.trim().to_owned()).filter(|a| !a.is_empty()) else { return };
    edit(s, RoomEdit::PublishAddress(address));
}

fn ending(config: &RoomConfig, t: &Theme) -> El {
    let (leave, delete) = if config.is_space { (tr!("Leave space"), tr!("Delete space")) } else { (tr!("Leave room"), tr!("Delete room")) };
    let (id, name, is_space) = (config.id.clone(), config.display_name.clone(), config.is_space);
    let leave_button = button(t, "room-settings-leave", leave, Kind::Destructive, false)
        .on_press(move |s: &mut State| leave_room_or_space(s, id.clone(), name.clone(), is_space));
    let id = config.id.clone();
    let delete_button = button(t, "room-settings-delete", delete, Kind::Destructive, false).on_press(move |s: &mut State| open_delete(s, id.clone()));
    section(t, leave)
        .border_sides([0.0; 4], t.separator)
        .child(row().child(leave_button))
        .child(description(
            t,
            if config.is_space {
                tr!("Deleting removes everyone from the space, takes it out of the directory and leaves it for good. Its rooms stay.")
            } else {
                tr!("Deleting removes everyone from the room, takes it out of the directory and leaves it for good.")
            },
        ))
        .child(row().child(delete_button))
}
