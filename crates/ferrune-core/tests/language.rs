//! Live test of switching the language of a running engine, against the local homeserver. It has
//! its own process, since the language is the process's.
//!
//! ```sh
//! cargo test -p ferrune-core --test language -- --ignored
//! ```

#[allow(dead_code, reason = "shared with the other live test binaries")]
mod support;

use ferrune_core::{Command, JoinRule, NewRoom, vm::Content};
use ferrune_l10n::{Language, set_language};
use support::{Device, Model, User};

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
    a.send(Command::CreateRoom(NewRoom {
        name: "Languages".into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted: false,
        space: false,
        parent: None,
        invite: Box::new([]),
    }));
    let room = a.wait("new room", |m| m.navigations.first().cloned());
    a.send(Command::OpenRoom(room.clone()));
    a.wait("English", |m| reads(m, &room, " joined the room"));

    set_language(Language::German);
    a.send(Command::LanguageChanged);
    a.wait("German", |m| reads(m, &room, " hat den Raum betreten"));
}
