//! Live test of switching the language of a running engine, against the local homeserver. It has
//! its own process, since the language is the process's.
//!
//! ```sh
//! cargo test -p ferrune-core --test language -- --ignored
//! ```

#[allow(dead_code, reason = "shared with the other live test binaries")]
mod support;

use ferrune_core::{Command, NewRoom, vm::Content};
use ferrune_l10n::{Language, set_language};
use support::{Device, Model, User, join, navigate, new_room};

/// Both the open room `id` and its row in the room list have a line that ends in `text`.
fn reads(m: &Model, id: &str, text: &str) -> Option<()> {
    let in_room = m.events(id).any(|event| matches!(&event.content, Content::State { text: line, .. } if line.ends_with(text)));
    let in_list = m.summary(id)?.latest.as_ref()?.text.ends_with(text);
    (in_room && in_list).then_some(())
}

#[test]
#[ignore = "needs local homeserver"]
fn a_new_language_reaches_the_rows_the_ui_already_has() {
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    // Make Alice's join a live event. The creator's initial membership can
    // arrive as state only, leaving the room list without a latest event.
    let mut host = Device::login("host", &User::register("host"));
    let room = navigate(&mut host, Command::CreateRoom(NewRoom {
        encrypted: false,
        invite: Box::new([alice.id.as_str().into()]),
        ..new_room("Languages")
    }));
    join(&mut a, &room);
    a.send(Command::OpenRoom(room.clone()));
    a.wait("English", |m| reads(m, &room, " joined the room"));

    set_language(Language::German);
    a.send(Command::LanguageChanged);
    a.wait("German", |m| reads(m, &room, " hat den Raum betreten"));
}
