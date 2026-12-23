//! The composer's dialogs: adding a link, unknown commands, and what the commands `/help`,
//! `/topic` and `/upgraderoom` show.

use std::sync::Arc;

use ferrune_core::{Command, RoomAction};
use rune::{El, ScrollSpec, TextEdit, Tx, col, row, text};
use rune_kit::Dialog;

use crate::{
    app::{Session, State},
    theme::{Theme, font},
    ui::{
        commands::{COMMANDS, Category},
        composer::{self, ComposerDialog},
        format, uploads,
        widgets::{Kind, button, button_disabled, field},
    },
};

pub fn build(s: &State, session: &Session, t: &Theme, dialog: &ComposerDialog, layer: &mut Vec<El>) {
    match dialog {
        ComposerDialog::Upload(files) => uploads::dialog(s, t, files, layer),
        ComposerDialog::Link { target, text, url, .. } => link(t, target.url.is_some(), text, url, layer),
        ComposerDialog::UnknownCommand { name, .. } => unknown(t, name, layer),
        ComposerDialog::Help => help(session, t, layer),
        ComposerDialog::Topic(topic) => {
            let topic = topic.as_deref().unwrap_or("This room has no topic.");
            let body = text(topic).font(font::BODY_MD).color(t.text_primary).wrap().selectable(true);
            let ok = button(t, "topic-close", "OK", Kind::Primary, false).on_press(close);
            show(t, "topic", "Room topic", body, row().w_full().justify_end().child(ok), layer);
        }
        ComposerDialog::Upgrade { version } => upgrade(t, version, layer),
    }
}

fn show(t: &Theme, key: &str, title: &str, body: El, footer: El, layer: &mut Vec<El>) {
    Dialog::new(key, title).open(true).body_padded(true).width(480.0).fit().on_close(close).child(body).footer(footer).build(&t.kit(), layer);
}

fn close(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.features.composer.dialog = None;
    }
}

fn take(s: &mut State) -> Option<ComposerDialog> {
    s.session_mut()?.features.composer.dialog.take()
}

/// Closes the dialog, putting the caret back in view `id`'s composer.
fn back_to(s: &mut State, id: &str, tx: &mut Tx) {
    if let Some(view) = s.view_mut(id) {
        tx.focus(composer::key(view.is_thread, "composer"), false);
    }
}

fn link_fields(s: &mut State) -> Option<(&mut TextEdit, &mut TextEdit)> {
    match &mut s.session_mut()?.features.composer.dialog {
        Some(ComposerDialog::Link { text, url, .. }) => Some((text, url)),
        _ => None,
    }
}

fn link(t: &Theme, exists: bool, label: &TextEdit, url: &TextEdit, layer: &mut Vec<El>) {
    let ready = !url.text.trim().is_empty();
    let caption = |label: &'static str| text(label).font(font::BODY_SM_MEDIUM).color(t.text_primary);
    let body = col()
        .w_full()
        .gap(16.0)
        .child(
            col().gap(6.0).child(caption("Text")).child(
                field(t, "link-text", label, "Text", font::BODY_MD)
                    .on_edit_opt(|s: &mut State| link_fields(s).map(|fields| fields.0))
                    .on_submit(|_: &mut State, tx: &mut Tx| tx.focus("link-url", false)),
            ),
        )
        .child(
            col().gap(6.0).child(caption("Link")).child(
                field(t, "link-url", url, "https://", font::BODY_MD)
                    .label("Link")
                    .on_edit_opt(|s: &mut State| link_fields(s).map(|fields| fields.1))
                    .on_submit(|s: &mut State, tx: &mut Tx| set_link(s, true, tx)),
            ),
        );
    let mut footer = row().w_full().gap(8.0).justify_end();
    if exists {
        footer = footer.child(button(t, "link-remove", "Remove", Kind::Tertiary, false).on_press(|s: &mut State, tx: &mut Tx| set_link(s, false, tx)));
    }
    let save = match ready {
        true => button(t, "link-save", "Save", Kind::Primary, false).on_press(|s: &mut State, tx: &mut Tx| set_link(s, true, tx)),
        false => button_disabled(t, "link-save", "Save", false),
    };
    let footer = footer.child(button(t, "link-cancel", "Cancel", Kind::Secondary, false).on_press(close)).child(save);
    show(t, "link", if exists { "Edit link" } else { "Create a link" }, body, footer, layer);
}

/// Writes the dialog's link into the composer it was opened from, or takes the link away.
fn set_link(s: &mut State, keep: bool, tx: &mut Tx) {
    if keep && link_fields(s).is_none_or(|(_, url)| url.text.trim().is_empty()) {
        return;
    }
    let Some(ComposerDialog::Link { view: id, target, text, url }) = take(s) else { return };
    let url = format::link_url(&url.text);
    let label = match text.text.trim() {
        "" => url.as_str(),
        label => label,
    };
    if let Some(view) = s.view_mut(&id) {
        format::set_link(&mut view.composer, target.range, label, keep.then_some(&url));
    }
    composer::changed(s, &id);
    back_to(s, &id, tx);
}

fn unknown(t: &Theme, name: &str, layer: &mut Vec<El>) {
    let line = |line: String| text(line).font(font::BODY_MD).color(t.text_primary).wrap();
    let body = col()
        .w_full()
        .gap(12.0)
        .child(line(format!("Unrecognised command: /{name}")))
        .child(line("You can use /help to list available commands. Did you mean to send this as a message?".into()))
        .child(line("Hint: Begin your message with // to start it with a slash.".into()).color(t.text_secondary));
    let dismiss = |s: &mut State, tx: &mut Tx| {
        if let Some(ComposerDialog::UnknownCommand { view, .. }) = take(s) {
            back_to(s, &view, tx);
        }
    };
    let footer = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(button(t, "unknown-command-cancel", "Cancel", Kind::Secondary, false).on_press(dismiss))
        .child(button(t, "unknown-command-send", "Send as message", Kind::Primary, false).on_press(|s: &mut State, tx: &mut Tx| {
            if let Some(ComposerDialog::UnknownCommand { view, .. }) = take(s) {
                composer::send_as_message(s, &view, tx);
                back_to(s, &view, tx);
            }
        }));
    show(t, "unknown-command", "Unknown command", body, footer, layer);
}

fn help(session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let perms = session.room.as_ref().and_then(|room| room.details.as_ref()).map(|details| details.perms).unwrap_or_default();
    let mut body = col().key("command-list").w_full().h(480.0).gap(4.0).scroll(ScrollSpec::default());
    for (category, title) in Category::ALL {
        body = body.child(text(title).role("heading").font(font::BODY_MD_SEMI).color(t.text_primary).pt(12.0).pb(4.0));
        for command in COMMANDS.iter().filter(|command| command.category == category) {
            let color = if command.is_allowed(&perms) { t.text_primary } else { t.text_disabled };
            let names: Vec<String> = command.aliases.iter().map(|alias| format!("/{alias}")).collect();
            let mut description = col().grow(1.0).shrink().child(text(command.description).font(font::BODY_MD).color(t.text_secondary).wrap());
            if !names.is_empty() {
                description = description.child(text(format!("Aliases: {}", names.join(", "))).font(font::BODY_SM).color(t.text_secondary));
            }
            body = body.child(
                row()
                    .w_full()
                    .gap(16.0)
                    .py(4.0)
                    .child(text(command.usage()).font(font::BODY_MD_MEDIUM).color(color).w(220.0).wrap())
                    .child(description),
            );
        }
    }
    Dialog::new("command-help", "Commands").open(true).body_padded(true).width(640.0).fit().on_close(close).child(body).build(&t.kit(), layer);
}

fn upgrade(t: &Theme, version: &str, layer: &mut Vec<El>) {
    let line = |line: String| text(line).font(font::BODY_MD).color(t.text_primary).wrap();
    let body = col()
        .w_full()
        .gap(12.0)
        .child(line("Upgrading a room is an advanced action and is usually recommended when a room is unstable due to bugs, missing features or security vulnerabilities.".into()))
        .child(line(format!("This creates a new room with version {version} and closes this one. Its members have to join the new room to keep talking.")));
    let version: Arc<str> = version.into();
    let footer = row()
        .w_full()
        .gap(8.0)
        .justify_end()
        .child(button(t, "upgrade-cancel", "Cancel", Kind::Secondary, false).on_press(close))
        .child(button(t, "upgrade-confirm", "Upgrade", Kind::Primary, false).on_press(move |s: &mut State| {
            s.send(Command::RoomAction(RoomAction::Upgrade(version.to_string())));
            close(s);
        }));
    show(t, "upgrade", "Upgrade room", body, footer, layer);
}
