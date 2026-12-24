//! Help & About: versions and updates, the homeserver and this session, and the logs folder.

use rune::{El, Tx, col, icon};

use super::{description, fact, section, updates};
use crate::{
    app::{Session, State},
    icons,
    theme::Theme,
    ui::widgets::{Kind, button},
};

pub(super) fn view(s: &State, session: &Session, t: &Theme) -> El {
    let homeserver = session.settings_data.account.as_ref().map_or("Loading…", |info| &info.homeserver);
    let about = section(t, "About")
        .child(fact(t, "Ferrune version", crate::update::VERSION))
        .child(fact(t, "Homeserver", homeserver))
        .child(fact(t, "User ID", &session.account.user_id))
        .child(fact(t, "Session ID", &session.account.device_id));
    let logs = section(t, "Troubleshooting")
        .child(description(t, "Ferrune writes a log of the last few days. Include it when you report a problem."))
        .child(
            button(t, "settings-open-logs", "Open logs folder", Kind::Secondary, false)
                .child(icon(&icons::FOLDER, 16.0).color(t.icon_secondary).ml(4.0))
                .on_press(|s: &mut State, tx: &mut Tx| {
                    if let Err(err) = tx.open_path(&s.desktop.logs) {
                        s.toast(format!("Couldn't open the logs folder: {err:?}"), true);
                    }
                }),
        );
    col().child(about).child(updates::about(s, t)).child(logs)
}
