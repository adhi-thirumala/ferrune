//! Help & About: versions, the homeserver and this session, and the logs folder.

use ferrune_l10n::tr;
use rune::{El, Tx, col, icon};

use super::{description, fact, section};
use crate::{
    app::{Session, State},
    icons,
    theme::Theme,
    ui::widgets::{Kind, button},
};

pub(super) fn view(session: &Session, t: &Theme) -> El {
    let homeserver = session.settings_data.account.as_ref().map_or(tr!("Loading…"), |info| &info.homeserver);
    let about = section(t, tr!("About"))
        .child(fact(t, tr!("Ferrune version"), env!("CARGO_PKG_VERSION")))
        .child(fact(t, tr!("Homeserver"), homeserver))
        .child(fact(t, tr!("User ID"), &session.account.user_id))
        .child(fact(t, tr!("Session ID"), &session.account.device_id));
    let logs = section(t, tr!("Troubleshooting"))
        .child(description(t, tr!("Ferrune writes a log of the last few days. Include it when you report a problem.")))
        .child(
            button(t, "settings-open-logs", tr!("Open logs folder"), Kind::Secondary, false)
                .child(icon(&icons::FOLDER, 16.0).color(t.icon_secondary).ml(4.0))
                .on_press(|s: &mut State, tx: &mut Tx| {
                    if let Err(err) = tx.open_path(&s.desktop.logs) {
                        s.toast(tr!("Couldn't open the logs folder: {error}", error = format!("{err:?}")), true);
                    }
                }),
        );
    col().child(about).child(logs)
}
