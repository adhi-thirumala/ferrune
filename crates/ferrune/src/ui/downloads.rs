//! The popup that follows files being downloaded to disk: a bar once one takes a while, then
//! whether it worked.

use std::path::PathBuf;

use ferrune_core::{Command, SaveState, file_size, vm::MediaRef};
use ferrune_l10n::tr;
use rune::{El, FileDialogOptions, LiveRegion, ScrollSpec, Tx, TxHandler, col, icon, row, text};
use rune_kit::{Progress, Toast};

use crate::{
    app::{Session, State},
    icons,
    theme::{Theme, font},
    ui::widgets::{Kind, button, icon_button},
};

/// Seconds a download runs before its bar shows, so quick ones don't flash one.
const SHOW_AFTER: f64 = 0.5;
/// Seconds a finished download stays.
const DONE_FOR: f64 = 6.0;

#[derive(Default)]
pub struct DownloadsState {
    /// Oldest first.
    list: Vec<Download>,
    last: u64,
    /// The pointer is over the popup, which keeps finished downloads in it.
    hovered: bool,
}

struct Download {
    id: u64,
    media: MediaRef,
    path: PathBuf,
    state: SaveState,
    /// In the popup: at the latest once it ended.
    shown: bool,
    /// When a running download shows, or a finished one goes, on the app's clock. Set by the
    /// next [`poll`].
    due: Option<f64>,
}

const STARTING: SaveState = SaveState::Running { received: 0, total: None };

impl DownloadsState {
    fn start(&mut self, media: MediaRef, path: PathBuf) -> Command {
        self.last += 1;
        self.list.push(Download { id: self.last, media: media.clone(), path: path.clone(), state: STARTING, shown: false, due: None });
        Command::SaveMedia { id: self.last, media, path }
    }

    fn retry(&mut self, id: u64) -> Option<Command> {
        let download = self.list.iter_mut().find(|download| download.id == id)?;
        download.state = STARTING;
        Some(Command::SaveMedia { id, media: download.media.clone(), path: download.path.clone() })
    }

    /// Takes a download off the list, cancelling it if it still runs.
    fn close(&mut self, id: u64) -> Option<Command> {
        let index = self.list.iter().position(|download| download.id == id)?;
        let running = matches!(self.list.remove(index).state, SaveState::Running { .. });
        running.then_some(Command::CancelSave(id))
    }
}

fn send(s: &mut State, command: impl FnOnce(&mut DownloadsState) -> Option<Command>) {
    if let Some(command) = s.session_mut().and_then(|session| command(&mut session.features.downloads)) {
        s.send(command);
    }
}

/// Asks where to save the file `name`, and downloads it there.
pub fn save_as(media: MediaRef, name: &str, tx: &mut Tx) {
    let options = FileDialogOptions { file_name: Some(name.to_owned()), ..Default::default() };
    tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| match answer {
        Ok(Some(path)) => send(s, |downloads| Some(downloads.start(media, path))),
        Ok(None) => {}
        Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
    });
}

/// Notes how a download is going, unless it was cancelled meanwhile.
pub fn apply(s: &mut State, id: u64, state: SaveState) {
    let Some(session) = s.session_mut() else { return };
    let Some(download) = session.features.downloads.list.iter_mut().find(|download| download.id == id) else { return };
    if !matches!(state, SaveState::Running { .. }) {
        (download.shown, download.due) = (true, None);
    }
    download.state = state;
}

/// Shows downloads that take a while and drops finished ones; true when the popup changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some(session) = s.session_mut() else { return false };
    let DownloadsState { list, hovered, .. } = &mut session.features.downloads;
    // A popup that went away under the pointer doesn't report it leaving.
    *hovered &= list.iter().any(|download| download.shown);
    let mut changed = false;
    list.retain_mut(|download| {
        let done = download.state == SaveState::Done;
        if download.shown && (!done || *hovered) {
            download.due = None;
            return true;
        }
        let due = *download.due.get_or_insert(tx.clock() + if done { DONE_FOR } else { SHOW_AFTER });
        if tx.clock() < due {
            tx.wake_at(due);
            return true;
        }
        download.shown = true;
        changed = true;
        !done
    });
    changed
}

/// The downloads to show, newest first, in a card for the toasts' corner. The list scrolls
/// beyond `max_h`.
pub fn popup(session: &Session, t: &Theme, max_h: f32) -> Option<El> {
    let mut rows = session.features.downloads.list.iter().rev().filter(|download| download.shown).peekable();
    rows.peek()?;
    let list = col()
        .key("downloads-list")
        .role("list")
        .label(tr!("Downloads"))
        .w_full()
        .max_h(max_h)
        .gap(16.0)
        .scroll(ScrollSpec::default())
        .children(rows.map(|download| download_row(t, download)));
    let card = Toast::custom("downloads", list)
        .width(360.0)
        // Its rows announce how they end; progress would never stop talking.
        .role("group")
        .live_region(LiveRegion::Off)
        .on_hover_change(|s: &mut State, hovered, _| {
            if let Some(session) = s.session_mut() {
                session.features.downloads.hovered = hovered;
            }
        });
    // A press on the card stops there, rather than at what it covers.
    Some(card.build(&t.kit()).on_press(TxHandler::any(|tx| tx.live_only())).preserve_focus_on_press(true))
}

fn download_row(t: &Theme, download: &Download) -> El {
    let id = download.id;
    let name = download.path.file_name().unwrap_or_default().to_string_lossy();
    let line = |line: String| text(line).font(font::BODY_SM).color(t.text_secondary);
    let body = col().grow(1.0).shrink().min_w(0.0).gap(4.0).child(text(&*name).font(font::BODY_MD_SEMI).color(t.text_primary).truncate());
    let (glyph, color, body, close) = match &download.state {
        SaveState::Running { received, total } => {
            let fraction = total.map(|total| *received as f32 / total as f32);
            let mut detail = file_size(*received);
            if let (Some(total), Some(fraction)) = (total, fraction) {
                detail = tr!("{received} of {total}", received = detail, total = file_size(*total));
                detail = format!("{} · {detail}", tr!("{percent}%", percent = (fraction * 100.0).round()));
            }
            let bar = Progress::new(fraction).height(4.0).color(t.bg_accent).track_color(t.border_interactive_secondary).build(&t.kit());
            let body = body.child(bar.label(tr!("Downloading {name}", name))).child(line(detail).font_features([(*b"tnum", 1)]));
            (&icons::DOWNLOAD, t.icon_secondary, body, tr!("Cancel download"))
        }
        SaveState::Done => {
            let path = download.path.clone();
            let show = button(t, &format!("save-show-{id}"), tr!("Show in folder"), Kind::Secondary, false).on_press(move |s: &mut State, tx: &mut Tx| {
                if let Err(err) = tx.reveal_path(&path) {
                    s.toast(tr!("Couldn't open the folder: {error}", error = format!("{err:?}")), true);
                }
            }).preserve_focus_on_press(true);
            let body = body.child(line(tr!("Download complete").into()).role("status")).child(row().pt(4.0).child(show));
            (&icons::CHECK_CIRCLE_SOLID, t.icon_success, body, tr!("Dismiss"))
        }
        SaveState::Failed(problem) => {
            let retry = button(t, &format!("save-retry-{id}"), tr!("Retry"), Kind::Secondary, false)
                .on_press(move |s: &mut State| send(s, |downloads| downloads.retry(id)))
                .preserve_focus_on_press(true);
            let body = body.child(line(problem.clone()).wrap().role("alert")).child(row().pt(4.0).child(retry));
            (&icons::ERROR_SOLID, t.icon_critical, body, tr!("Dismiss"))
        }
    };
    row()
        .key(format!("save-{id}"))
        .role("listitem")
        .label(&*name)
        .w_full()
        .gap(12.0)
        .items_start()
        .child(icon(glyph, 20.0).color(color))
        .child(body)
        .child(icon_button(t, &format!("save-close-{id}"), &icons::CLOSE, close, 24.0).on_press(move |s: &mut State| send(s, |downloads| downloads.close(id))).preserve_focus_on_press(true))
}

/// Shows downloads of files called so, for scenes.
pub fn preview(session: &mut Session, downloads: impl IntoIterator<Item = (&'static str, SaveState)>) {
    let state = &mut session.features.downloads;
    for (name, progress) in downloads {
        state.start(MediaRef::preview("mxc://example.org/file"), PathBuf::from("/home/alice/Downloads").join(name));
        let download = state.list.last_mut().expect("just added");
        (download.state, download.shown) = (progress, true);
    }
}

#[cfg(test)]
mod tests {
    use ferrune_core::Event;
    use rune::{App, AppSpec, Env, Runtime, prefs::Prefs};

    use super::*;
    use crate::{desktop::Desktop, ui::scenes::SCENES};

    /// The app without a window or engine in `scene`: tests play the engine.
    fn app(scene: &str) -> Runtime<State> {
        let spec = AppSpec {
            poll: Some(crate::ui::poll),
            ..AppSpec::new("Ferrune", (1280.0, 820.0), || State::new(None, Desktop::new(Prefs::memory(), "logs".into())), crate::ui::view)
        };
        let mut app = App::new(spec).headless_runtime((1280.0, 820.0), Env::default());
        SCENES.iter().find(|(name, _)| *name == scene).expect("a scene").1(&mut app.state);
        wait(&mut app, 1.0);
        app
    }

    fn wait(app: &mut Runtime<State>, seconds: f64) {
        for _ in 0..(seconds * 20.0).round() as usize {
            app.frame(0.05);
        }
    }

    /// Starts a download, as the file chooser's answer does.
    fn start(app: &mut Runtime<State>, name: &str) {
        let path = PathBuf::from("/downloads").join(name);
        app.update(|s, _| send(s, |downloads| Some(downloads.start(MediaRef::preview("mxc://example.org/file"), path))));
        app.frame(0.0);
    }

    fn report(app: &mut Runtime<State>, id: u64, state: SaveState) {
        app.update(|s, tx| s.apply(Event::Save { id, state }, tx));
        app.frame(0.0);
    }

    fn running(received: u64, total: Option<u64>) -> SaveState {
        SaveState::Running { received, total }
    }

    fn shows(app: &Runtime<State>, text: &str) -> bool {
        app.elements().iter().any(|element| element.text.as_deref() == Some(text))
    }

    #[test]
    fn a_bar_shows_only_once_a_download_takes_a_while() {
        let mut app = app("home");
        start(&mut app, "film.mkv");
        wait(&mut app, 0.4);
        report(&mut app, 1, running(1 << 20, Some(4 << 20)));
        assert!(app.find("downloads").is_none(), "not yet");
        wait(&mut app, 0.2);
        assert!(app.find_by_role("progressbar", "Downloading film.mkv").is_ok());
        assert!(shows(&app, "25% · 1.0 MB of 4.0 MB"));
        report(&mut app, 1, running(5 << 20, None));
        assert!(shows(&app, "5.0 MB"), "the server didn't tell the size");
    }

    #[test]
    fn a_finished_download_says_so_and_goes_by_itself() {
        let mut app = app("home");
        start(&mut app, "notes.pdf");
        report(&mut app, 1, SaveState::Done);
        assert!(shows(&app, "Download complete"), "even a quick one");
        assert!(app.find("save-show-1").is_some());
        assert!(app.find_all_by_role("progressbar", "Downloading notes.pdf").is_empty());
        wait(&mut app, 5.0);
        assert!(shows(&app, "Download complete"));

        let (x, y) = app.find("downloads").expect("the popup");
        app.pointer_move(x, y);
        wait(&mut app, 10.0);
        assert!(shows(&app, "Download complete"), "stays under the pointer");
        app.pointer_move(10.0, 10.0);
        wait(&mut app, 8.0);
        assert!(app.find("downloads").is_none());
    }

    #[test]
    fn a_failed_download_stays_and_can_be_retried() {
        let mut app = app("home");
        start(&mut app, "notes.pdf");
        report(&mut app, 1, SaveState::Failed("Couldn't save the file: disk full".into()));
        wait(&mut app, 60.0);
        assert!(shows(&app, "Couldn't save the file: disk full"));
        app.click("save-retry-1");
        app.frame(0.0);
        assert!(app.find_by_role("progressbar", "Downloading notes.pdf").is_ok());

        report(&mut app, 1, SaveState::Failed("Couldn't save the file: disk full".into()));
        let downloads = &mut app.state.session_mut().expect("signed in").features.downloads;
        let Some(Command::SaveMedia { id: 1, media, path }) = downloads.retry(1) else { panic!("asks for the file again") };
        assert_eq!((&**media.key(), path), ("mxc://example.org/file", PathBuf::from("/downloads/notes.pdf")));
    }

    #[test]
    fn each_download_has_its_row_until_cancelled_or_signed_out() {
        let mut app = app("home");
        start(&mut app, "a.zip");
        start(&mut app, "b.zip");
        wait(&mut app, 1.0);
        let row = |app: &Runtime<State>, name: &str| app.find_by_role("listitem", name).is_ok();
        assert!(row(&app, "a.zip") && row(&app, "b.zip"));
        app.click("save-close-1");
        report(&mut app, 1, SaveState::Done);
        wait(&mut app, 1.0);
        assert!(!row(&app, "a.zip") && row(&app, "b.zip"), "a cancelled download is over, whatever arrives late");
        let downloads = &mut app.state.session_mut().expect("signed in").features.downloads;
        assert!(matches!(downloads.close(2), Some(Command::CancelSave(2))));

        start(&mut app, "c.zip");
        wait(&mut app, 1.0);
        assert!(app.find("downloads").is_some());
        app.update(|s, tx| s.apply(Event::LoggedOut { reason: None }, tx));
        wait(&mut app, 1.0);
        assert!(app.find("downloads").is_none());
    }

    #[test]
    fn downloads_can_be_cancelled_over_the_media_viewer_and_beside_toasts() {
        let mut app = app("lightbox");
        start(&mut app, "film.mkv");
        app.update(|s, _| s.toast("Link copied", false));
        wait(&mut app, 2.0);
        let rect = |app: &Runtime<State>, key: &str| app.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("shown").rect;
        let (toast, popup) = (rect(&app, "toast-1"), rect(&app, "downloads"));
        assert!(toast[1] + toast[3] <= popup[1], "{toast:?} above {popup:?}");
        app.click("save-close-1");
        wait(&mut app, 1.0);
        assert!(app.find("downloads").is_none());
        assert!(app.state.session().expect("signed in").lightbox.is_some(), "the viewer stays open");
    }

    #[test]
    fn a_press_on_the_popup_stays_there_and_leaves_the_caret() {
        let mut app = app("home");
        assert!(app.accessibility_action("composer", rune::a11y::Action::Focus, None));
        start(&mut app, "one.mkv");
        start(&mut app, "two.mkv");
        wait(&mut app, 1.0);
        let focused = |app: &Runtime<State>| app.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
        let (x, y) = app.find("downloads").expect("the popup");
        app.pointer_move(x, y);
        app.pointer_down(x, y);
        app.pointer_up(x, y);
        app.frame(0.1);
        assert_eq!(focused(&app).as_deref(), Some("composer"));

        app.click("save-close-1");
        app.frame(0.1);
        assert!(app.find("save-1").is_none() && app.find("save-2").is_some());
        assert_eq!(focused(&app).as_deref(), Some("composer"), "a space typed next doesn't cancel the other");
    }
}
