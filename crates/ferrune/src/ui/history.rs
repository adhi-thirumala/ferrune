//! The room's files panel and the export chat dialog.

use std::{borrow::Cow, path::PathBuf, sync::Arc};

use ferrune_core::{
    Command, ExportFormat, ExportOptions, ExportRange, ExportState, FileKind, FileTab, FilesState, HistoryRequest, HistoryUpdate,
    RoomFiles, SharedFile, export_name, file_size,
    vm::MediaSize,
};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, FileDialogOptions, GridSection, GridSectionItem, ScrollPos, ScrollSpec, SurfaceFit, Tx, col, el, icon, row, text};
use rune_kit::{Dialog, NumberField, NumberFieldState, Progress, RadioGroup, RadioItem, SegmentedControl, Spinner};

use crate::{
    app::{Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        lightbox, navigate,
        room_info::{PANEL_W, Panel, panel_header},
        settings::toggle,
        time,
        widgets::{Kind, button, icon_button},
    },
};

const GRID_GAP: f32 = 4.0;
const GRID_COLUMNS: f32 = 3.0;
const GRID_PAD: f32 = 16.0;
const TILE: f32 = (PANEL_W - 2.0 * GRID_PAD - (GRID_COLUMNS - 1.0) * GRID_GAP) / GRID_COLUMNS;
const FILE_ROW_H: f32 = 64.0;
const MONTH_H: f32 = 40.0;
/// Ask for more once this close to the end of the list.
const NEAR_END: f32 = 600.0;
/// Fewer files than this may not fill the panel, so nothing would scroll to ask for more.
const FEW: usize = 24;

/// Element's limits for an export's attachments, in MB, and its message count.
const SIZE_RANGE: std::ops::RangeInclusive<f64> = 1.0..=2000.0;
const COUNT_RANGE: std::ops::RangeInclusive<f64> = 1.0..=100_000_000.0;

#[derive(Default)]
pub struct HistoryState {
    /// The browsed room's files; the engine keeps them live until another room's are opened.
    pub files: Option<RoomFiles>,
    version: u64,
    pub tab: FileTab,
    /// The shown tab's files by month, newest first.
    months: Vec<Month>,
    pub export: Option<Box<Export>>,
}

struct Month {
    label: String,
    /// Its element key, in English so it stays the same when the language changes.
    key: String,
    /// Index of its first file in the tab's list.
    start: usize,
    count: usize,
}

/// The export dialog.
pub struct Export {
    room: Arc<str>,
    room_name: Arc<str>,
    /// The oldest event the timeline has loaded.
    oldest: Option<Arc<str>>,
    format: ExportFormat,
    range: Range,
    count: NumberFieldState,
    attachments: bool,
    /// The most attachments to include, in MB.
    limit: NumberFieldState,
    /// The export's progress or outcome, once started.
    pub state: Option<ExportState>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Range {
    Beginning,
    Loaded,
    Last,
}

pub fn apply(s: &mut State, update: HistoryUpdate, _tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let history = &mut session.features.history;
    match update {
        HistoryUpdate::Files(files) => {
            history.files = Some(files);
            history.arrange();
            fill(s);
        }
        HistoryUpdate::Export(state) => {
            if let Some(export) = &mut history.export {
                // Cancelled: back to the choices.
                export.state = (state != ExportState::Cancelled).then_some(state);
            }
        }
    }
}

impl HistoryState {
    /// Groups the shown tab's files by month.
    fn arrange(&mut self) {
        self.version += 1;
        self.months.clear();
        let Some(files) = &self.files else { return };
        for (i, file) in files.tab(self.tab).iter().enumerate() {
            let label = time::month(file.ts);
            match self.months.last_mut() {
                Some(month) if month.label == label => month.count += 1,
                _ => self.months.push(Month { label, key: month_key(file.ts), start: i, count: 1 }),
            }
        }
    }

    fn file(&self, section: usize, index: usize) -> Option<&Arc<SharedFile>> {
        self.files.as_ref()?.tab(self.tab).get(self.months.get(section)?.start + index)
    }
}

fn history(s: &State) -> Option<&HistoryState> {
    s.session().map(|session| &session.features.history)
}

/// Looks for more of the shown tab's files, if there may be any.
fn more(s: &mut State) {
    let Some(history) = s.session_mut().map(|session| &mut session.features.history) else { return };
    let tab = history.tab;
    if let Some(files) = history.files.as_mut().filter(|f| !matches!(f.state, FilesState::Loading | FilesState::End)) {
        files.state = FilesState::Loading;
        s.send(Command::History(HistoryRequest::MoreFiles(tab)));
    }
}

/// Looks for more while the shown tab has too few files to scroll.
fn fill(s: &mut State) {
    let short = history(s).is_some_and(|history| {
        history.files.as_ref().is_some_and(|files| files.state == FilesState::Idle && files.tab(history.tab).len() < FEW)
    });
    if short {
        more(s);
    }
}

fn show_tab(s: &mut State, tab: FileTab) {
    if let Some(session) = s.session_mut() {
        session.features.history.tab = tab;
        session.features.history.arrange();
    }
    fill(s);
}

/// The files panel beside the room.
pub fn panel(_s: &State, session: &Session, t: &Theme) -> El {
    let history = &session.features.history;
    let room = session.room.as_ref().map(|room| &room.id);
    let tabs = SegmentedControl::new(&[tr!("Media"), tr!("Files")], Some(usize::from(history.tab == FileTab::Files)))
        .key("files-tabs")
        .label(tr!("Kind of files"))
        .as_tabs()
        .width(None)
        .on_pick(|s: &mut State, picked, _| show_tab(s, if picked == 0 { FileTab::Media } else { FileTab::Files }))
        .build(&t.kit());
    let body = match history.files.as_ref().filter(|files| Some(&files.room) == room) {
        Some(files) if files.tab(history.tab).is_empty() => empty(t, history.tab, files),
        Some(files) => list(t, history, files),
        None => loading(t, None).grow(1.0),
    };
    col()
        .w_full()
        .h_full()
        .child(panel_header(t, tr!("Files"), Some(Panel::Info)))
        .child(el().w_full().px(GRID_PAD).pt(12.0).pb(4.0).child(tabs))
        .child(body)
}

fn item_key(s: &State, item: GridSectionItem) -> Cow<'_, str> {
    let key = history(s).and_then(|history| match item {
        GridSectionItem::Header(section) => Some(format!("month-{}", history.months.get(section)?.key)),
        GridSectionItem::Tile { section, index } => Some(format!("file-{}", history.file(section, index)?.event)),
    });
    key.map_or("gone".into(), Cow::Owned)
}

/// The English month heading a month's element key is made of, so the key doesn't change with
/// the language.
fn month_key(ts: i64) -> String {
    const MONTHS: [&str; 12] = [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
    ];
    let Some(at) = jiff::Timestamp::from_millisecond(ts).ok().map(|ts| ts.to_zoned_datetime(jiff::tz::TimeZone::system())) else {
        return String::new();
    };
    format!("{} {}", MONTHS[at.month() as usize - 1], at.year())
}

fn list(t: &Theme, history: &HistoryState, files: &RoomFiles) -> El {
    let media = history.tab == FileTab::Media;
    let build = move |s: &State, item: GridSectionItem| {
        let t = Theme::get(s.dark.get());
        let Some(history) = self::history(s) else { return el() };
        match item {
            GridSectionItem::Header(section) => match history.months.get(section) {
                Some(month) => row()
                    .role("heading")
                    .w_full()
                    .h(MONTH_H)
                    .items_end()
                    .pb(8.0)
                    .fill(t.bg_canvas)
                    .child(text(month.label.as_str()).font(font::BODY_SM_SEMI).color(t.text_secondary)),
                None => el(),
            },
            GridSectionItem::Tile { section, index } => match history.file(section, index) {
                Some(file) if media => tile(s, t, file),
                Some(file) => file_row(t, file),
                None => el(),
            },
        }
    };
    let sections = history.months.iter().map(|month| GridSection::new(month.count).header_height(MONTH_H).sticky());
    let cell = if media { (TILE, TILE) } else { (PANEL_W - 2.0 * GRID_PAD, FILE_ROW_H) };
    let grid = col()
        .key(if media { "files-grid" } else { "files-rows" })
        .role("list")
        .label(if media { tr!("Media") } else { tr!("Files") })
        .w_full()
        .gap(if media { GRID_GAP } else { 0.0 })
        .virtual_grid_sections(sections, cell, item_key, build)
        .virtual_grid_cols(if media { GRID_COLUMNS as usize } else { 1 })
        .virtual_rows_version((history.version, media, t.dark));
    col()
        .key(if media { "files-media-scroll" } else { "files-files-scroll" })
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(GRID_PAD)
        .scroll(ScrollSpec::default())
        .on_scroll_offset_state(|s: &mut State, pos: ScrollPos, _: &mut Tx| {
            let idle = self::history(s).and_then(|h| h.files.as_ref()).is_some_and(|files| files.state == FilesState::Idle);
            if idle && pos.max[1] - pos.offset[1] < NEAR_END {
                more(s);
            }
        })
        .child(grid)
        .child(footer(t, files))
}

/// Below the files: whether there are more, and how far back this looked.
fn footer(t: &Theme, files: &RoomFiles) -> El {
    let note = |line: String| text(line).font(font::BODY_SM).color(t.text_secondary).wrap().align(rune::Align::Center);
    match &files.state {
        FilesState::Loading => loading(t, files.searched_to).py(24.0),
        FilesState::Idle => el().h(24.0),
        FilesState::End => col().w_full().py(24.0).center().child(note(tr!("You've reached the start of this room.").into())),
        FilesState::Paused | FilesState::Failed(_) => again(t, files).py(24.0),
    }
}

fn loading(t: &Theme, searched_to: Option<i64>) -> El {
    let line = match searched_to {
        Some(ts) => tr!("Looking for files. Searched back to {date}.", date = time::day(ts)),
        None => tr!("Looking for files…").into(),
    };
    col()
        .w_full()
        .center()
        .gap(12.0)
        .role("status")
        .child(Spinner::new().size(20.0).color(t.icon_secondary).build(&t.kit()))
        .child(text(line).font(font::BODY_SM).color(t.text_secondary).wrap().align(rune::Align::Center))
}

/// A search that stopped short, with a button to go on.
fn again(t: &Theme, files: &RoomFiles) -> El {
    let (line, label) = match &files.state {
        FilesState::Failed(err) => (tr!("Couldn't load more files: {error}", error = err), tr!("Try again")),
        _ => match files.searched_to {
            Some(ts) => (tr!("Searched back to {date}.", date = time::day(ts)), tr!("Keep looking")),
            None => (tr!("There may be older files.").into(), tr!("Keep looking")),
        },
    };
    col()
        .w_full()
        .center()
        .gap(12.0)
        .child(text(line).font(font::BODY_SM).color(t.text_secondary).wrap().align(rune::Align::Center))
        .child(button(t, "files-more", label, Kind::Secondary, false).on_press(more))
}

fn empty(t: &Theme, tab: FileTab, files: &RoomFiles) -> El {
    let centered = || col().w_full().grow(1.0).min_h(0.0).center().px(32.0).gap(16.0);
    let (glyph, title, body) = match tab {
        FileTab::Media => (&icons::IMAGE, tr!("No media yet"), tr!("Photos and videos shared in this room will show up here.")),
        FileTab::Files => (&icons::FILES, tr!("No files yet"), tr!("Documents, audio and other files shared in this room will show up here.")),
    };
    match &files.state {
        FilesState::Loading | FilesState::Idle => centered().child(loading(t, files.searched_to)),
        FilesState::Paused | FilesState::Failed(_) => {
            centered().child(icon(glyph, 40.0).color(t.icon_tertiary)).child(again(t, files))
        }
        FilesState::End => centered()
            .child(icon(glyph, 40.0).color(t.icon_tertiary))
            .child(text(title).font(font::BODY_LG_SEMI).color(t.text_primary))
            .child(text(body).font(font::BODY_MD).color(t.text_secondary).wrap().align(rune::Align::Center)),
    }
}

/// A photo or video: opens in the viewer, with a way into the chat on hover or focus.
fn tile(s: &State, t: &Theme, file: &Arc<SharedFile>) -> El {
    let media = &file.media;
    let video = file.kind == FileKind::Video;
    let key = format!("tile-{}", file.event);
    // Encrypted rooms have no other thumbnails than those sent along.
    let source = media.thumbnail.as_ref().or((!video).then_some(&media.source));
    let size = MediaSize::Thumbnail((TILE * 2.0) as u32);
    let mut picture = el()
        .key(key.clone())
        .role("button")
        .label(tr!("{name}, from {sender}, {date}", name = media.name.as_ref(), sender = file.sender_name.as_ref(), date = time::day(file.ts)))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(TILE, TILE)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.bg_subtle_secondary)
        .center()
        .on_press({
            let file = file.clone();
            move |s: &mut State| open(s, &file)
        });
    let pixels = source.and_then(|source| s.images.pixels(s.engine.as_ref(), source, size));
    if let Some(pixels) = &pixels {
        picture = picture.pixels_fit(pixels, SurfaceFit::Fill);
    } else if !video {
        picture = picture.child(icon(&icons::IMAGE, 24.0).color(t.icon_tertiary));
    }
    if video {
        picture = picture.child(
            el().size(32.0, 32.0).radius(16.0).fill(Color::BLACK.alpha(0.55)).center().child(icon(&icons::PLAY_SOLID, 16.0).color(Color::WHITE)),
        );
        if let Some(ms) = media.duration_ms {
            picture = picture.child(
                el().pin(Some(6.0), None, None, Some(6.0))
                    .px(6.0)
                    .radius(8.0)
                    .fill(Color::BLACK.alpha(0.55))
                    .child(text(duration(ms)).font(font::BODY_XS).color(Color::WHITE)),
            );
        }
    }
    let event = file.event.clone();
    let jump = el()
        .key(format!("tile-jump-{}", file.event))
        .role("button")
        .label(tr!("Show in chat"))
        .help(tr!("Show in chat"))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .pin(None, Some(6.0), Some(6.0), None)
        .size(28.0, 28.0)
        .radius(14.0)
        .center()
        .fill(Color::BLACK.alpha(0.55))
        .hover_fill(Color::BLACK.alpha(0.8))
        .group_opacity(0.0, 1.0)
        .child(icon(&icons::ARROW_UP_RIGHT, 16.0).color(Color::WHITE))
        .on_press(move |s: &mut State, tx: &mut Tx| show_in_chat(s, &event, tx));
    el().role("listitem").size(TILE, TILE).hover_group().child(picture).child(jump)
}

/// "1:05", or "1:02:05" from an hour.
fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

fn file_row(t: &Theme, file: &Arc<SharedFile>) -> El {
    let media = &file.media;
    let glyph = if file.kind == FileKind::Audio { &icons::AUDIO } else { &icons::DOCUMENT };
    let mut details = vec![file.sender_name.to_string(), time::list(file.ts)];
    if let Some(size) = media.size {
        details.insert(0, file_size(size));
    }
    let event = file.event.clone();
    let (source, name) = (media.source.clone(), media.name.clone());
    row()
        .role("listitem")
        .label(tr!("{name}, from {sender}, {date}", name = media.name.as_ref(), sender = file.sender_name.as_ref(), date = time::day(file.ts)))
        .w_full()
        .h(FILE_ROW_H)
        .gap(12.0)
        .center_y()
        .child(el().size(40.0, 40.0).radius(20.0).fill(t.bg_subtle_secondary).center().child(icon(glyph, 20.0).color(t.icon_primary)))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text(media.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                .child(text(details.join(" · ")).font(font::BODY_SM).color(t.text_secondary).truncate()),
        )
        .child(
            row()
                .child(
                    icon_button(t, &format!("file-jump-{}", file.event), &icons::ARROW_UP_RIGHT, tr!("Show in chat"), 32.0)
                        .on_press(move |s: &mut State, tx: &mut Tx| show_in_chat(s, &event, tx)),
                )
                .child(icon_button(t, &format!("file-download-{}", file.event), &icons::DOWNLOAD, tr!("Download"), 32.0).on_press(
                    move |_: &mut State, tx: &mut Tx| {
                        let source = source.clone();
                        let options = FileDialogOptions { file_name: Some(name.to_string()), ..Default::default() };
                        tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| match answer {
                            Ok(Some(path)) => s.send(Command::SaveMedia { media: source, path }),
                            Ok(None) => {}
                            Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
                        });
                    },
                )),
        )
}

fn show_in_chat(s: &mut State, event: &Arc<str>, tx: &mut Tx) {
    if let Some(room) = s.session().and_then(|s| s.room.as_ref()).map(|room| room.id.clone()) {
        navigate::to_event(s, room, event.clone(), tx);
    }
}

fn open(s: &mut State, file: &SharedFile) {
    lightbox::show(s, file.media.clone(), file.kind == FileKind::Video, file.sender.clone(), file.sender_name.clone(), file.ts);
}

/// Opens the export dialog for the open room.
pub fn open_export(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let Some(room) = &session.room else { return };
    let oldest = room.items.iter().find_map(|item| event(item)?.event_id.clone());
    session.features.history.export = Some(Box::new(Export {
        room: room.id.clone(),
        room_name: room.details.as_ref().map_or_else(|| room.id.clone(), |details| details.name.clone()),
        oldest,
        format: ExportFormat::Html,
        range: Range::Beginning,
        // Element's defaults.
        count: NumberFieldState::new(Some(100.0)),
        attachments: false,
        limit: NumberFieldState::new(Some(8.0)),
        state: None,
    }));
}

fn export_mut(s: &mut State) -> Option<&mut Export> {
    s.session_mut()?.features.history.export.as_deref_mut()
}

fn running(export: &Export) -> bool {
    matches!(export.state, Some(ExportState::Reading { .. } | ExportState::Writing { .. }))
}

/// Closes the dialog, unless an export is running: that is cancelled first.
fn close_export(s: &mut State) {
    if let Some(session) = s.session_mut()
        && session.features.history.export.as_deref().is_some_and(|export| !running(export))
    {
        session.features.history.export = None;
    }
}

/// The feature's dialogs and menus, above the window.
pub fn layer(_s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let Some(export) = &session.features.history.export else { return };
    let (title, body) = match &export.state {
        None => (tr!("Export chat"), form(t, export)),
        Some(state @ (ExportState::Reading { .. } | ExportState::Writing { .. })) => (tr!("Exporting chat"), progress(t, export, state)),
        Some(ExportState::Done { path, messages, attachments, skipped }) => {
            (tr!("Export successful"), done(t, export, path, *messages, *attachments, *skipped))
        }
        Some(ExportState::Failed(err)) => (tr!("Export failed"), failed(t, err)),
        Some(ExportState::Cancelled) => return,
    };
    let running = running(export);
    Dialog::new("export", title)
        .child(body)
        .open(true)
        .body_padded(true)
        .width(480.0)
        .fit()
        .close_button(!running)
        .click_outside(false)
        .on_close(close_export)
        .build(&t.kit(), layer);
}

fn heading(t: &Theme, label: &str) -> El {
    text(label).font(font::BODY_MD_SEMI).color(t.text_primary)
}

fn paragraph(t: &Theme, line: impl Into<String>) -> El {
    text(line.into()).font(font::BODY_MD).color(t.text_secondary).wrap()
}

fn number(t: &Theme, key: &str, label: &str, state: &NumberFieldState, range: std::ops::RangeInclusive<f64>, field: fn(&mut Export) -> &mut NumberFieldState) -> El {
    NumberField::new(state)
        .label(label)
        .range(range)
        .integer()
        .allow_empty(false)
        .stepper(true)
        .width(Some(128.0))
        .on_edit_opt(move |s: &mut State| export_mut(s).map(field))
        .build(&t.kit())
        .key(key)
}

fn form(t: &Theme, export: &Export) -> El {
    let kit = t.kit();
    let mut formats = RadioGroup::new().key("export-format").label(tr!("Format")).hide_label().gap(8.0);
    for (format, label) in [(ExportFormat::Html, tr!("Web page (HTML)")), (ExportFormat::Text, tr!("Plain text")), (ExportFormat::Json, tr!("JSON"))] {
        formats = formats.item(RadioItem::new(label, export.format == format).on_select(move |s: &mut State| {
            if let Some(export) = export_mut(s) {
                export.format = format;
            }
        }));
    }
    let mut ranges = RadioGroup::new().key("export-range").label(tr!("Messages")).hide_label().gap(8.0);
    for (range, label) in [
        (Range::Beginning, tr!("From the beginning")),
        (Range::Loaded, tr!("What the timeline shows now")),
        (Range::Last, tr!("A number of recent messages")),
    ] {
        ranges = ranges.item(
            RadioItem::new(label, export.range == range)
                .disabled(range == Range::Loaded && export.oldest.is_none())
                .on_select(move |s: &mut State| {
                    if let Some(export) = export_mut(s) {
                        export.range = range;
                    }
                }),
        );
    }
    let labelled = |label: &str, field: El| {
        row().gap(12.0).center_y().child(text(label).font(font::BODY_MD).color(t.text_primary).grow(1.0)).child(field)
    };
    let mut body = col()
        .gap(12.0)
        .child(paragraph(
            t,
            tr!(
                "Save messages from {room} to this computer. The export isn't encrypted, so keep it somewhere safe.",
                room = export.room_name.as_ref()
            ),
        ))
        .child(heading(t, tr!("Format")))
        .child(formats.build(&kit))
        .child(heading(t, tr!("Messages")))
        .child(ranges.build(&kit));
    if export.range == Range::Last {
        body = body.child(labelled(
            tr!("Number of messages"),
            number(t, "export-count", tr!("Number of messages"), &export.count, COUNT_RANGE, |e| &mut e.count),
        ));
    }
    body = body.child(toggle(
        t,
        "export-attachments",
        tr!("Include attachments"),
        Some(tr!("Saves a folder with the messages and their files.")),
        export.attachments,
        true,
        |s, on, _| {
            if let Some(export) = export_mut(s) {
                export.attachments = on;
            }
        },
    ));
    if export.attachments {
        body = body.child(labelled(
            tr!("Size limit for all attachments (MB)"),
            number(t, "export-limit", tr!("Size limit in megabytes"), &export.limit, SIZE_RANGE, |e| &mut e.limit),
        ));
    }
    body.child(actions([
        button(t, "export-cancel", tr!("Cancel"), Kind::Secondary, true).on_press(close_export),
        button(t, "export-start", tr!("Export"), Kind::Primary, true).on_press(choose_destination),
    ]))
}

fn actions(buttons: [El; 2]) -> El {
    row().gap(12.0).justify_end().pt(8.0).children(buttons)
}

/// Asks where to save: a file, or with attachments the folder to create the export's in.
fn choose_destination(s: &mut State, tx: &mut Tx) {
    let Some(export) = export_mut(s) else { return };
    let name = export_name(&export.room_name);
    if export.attachments {
        let options = FileDialogOptions {
            title: tr!("Choose a folder for the export").into(),
            confirm_label: Some(tr!("Export").into()),
            ..FileDialogOptions::default()
        };
        tx.open_folder(options, move |s: &mut State, answer, _: &mut Tx| match answer {
            Ok(Some(folder)) => start(s, folder.join(name)),
            Ok(None) => {}
            Err(err) => s.toast(tr!("Couldn't open the folder chooser: {error}", error = err), true),
        });
    } else {
        let extension = export.format.extension();
        let label = match export.format {
            ExportFormat::Html => tr!("Web page"),
            ExportFormat::Text => tr!("Plain text"),
            ExportFormat::Json => tr!("JSON"),
        };
        let options = FileDialogOptions {
            title: tr!("Export chat").into(),
            file_name: Some(format!("{name}.{extension}")),
            confirm_label: Some(tr!("Export").into()),
            ..FileDialogOptions::default()
        }
        .filter(label, &[extension]);
        tx.save_file(options, |s: &mut State, answer, _: &mut Tx| match answer {
            Ok(Some(path)) => start(s, path),
            Ok(None) => {}
            Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
        });
    }
}

/// What `state` holds, within `range` even while the field is being typed in.
fn value(state: &NumberFieldState, range: std::ops::RangeInclusive<f64>) -> f64 {
    state.value().unwrap_or(*range.start()).clamp(*range.start(), *range.end())
}

fn start(s: &mut State, destination: PathBuf) {
    let Some(export) = export_mut(s) else { return };
    let options = ExportOptions {
        room: export.room.clone(),
        format: export.format,
        range: match (export.range, &export.oldest) {
            (Range::Last, _) => ExportRange::Last(value(&export.count, COUNT_RANGE) as u32),
            (Range::Loaded, Some(oldest)) => ExportRange::Since(oldest.clone()),
            _ => ExportRange::Beginning,
        },
        attachments: export.attachments.then(|| (value(&export.limit, SIZE_RANGE) as u64) << 20),
        destination,
        hour_24: time::is_24_hour(),
    };
    export.state = Some(ExportState::Reading { messages: 0 });
    s.send(Command::History(HistoryRequest::Export(options)));
}

fn progress(t: &Theme, export: &Export, state: &ExportState) -> El {
    let (line, value) = match state {
        ExportState::Writing { done, total } => {
            (tr!("Saved {done} of {total} events.", done, total), Some(*done as f32 / (*total).max(1) as f32))
        }
        ExportState::Reading { messages } => (tr!("Messages fetched so far: {messages}.", messages), None),
        _ => (String::new(), None),
    };
    col()
        .gap(16.0)
        .child(paragraph(
            t,
            tr!(
                "Saving messages from {room}. This can take a while for a long history.",
                room = export.room_name.as_ref()
            ),
        ))
        .child(
            Progress::new(value)
                .label(tr!("Export progress"))
                .color(t.bg_accent)
                .essential(true)
                .build(&t.kit())
                .key("export-progress"),
        )
        .child(text(line).key("export-count").role("status").font(font::BODY_SM).color(t.text_secondary))
        .child(
            row().justify_end().child(
                button(t, "export-stop", tr!("Cancel"), Kind::Secondary, true)
                    .on_press(|s: &mut State| s.send(Command::History(HistoryRequest::CancelExport))),
            ),
        )
}

fn done(t: &Theme, export: &Export, path: &std::path::Path, messages: u64, attachments: u64, skipped: u64) -> El {
    let mut body = col().gap(12.0).child(
        row()
            .gap(12.0)
            .items_start()
            .child(icon(&icons::CHECK_CIRCLE_SOLID, 24.0).color(t.icon_success))
            .child(
                paragraph(t, tr!("The export of {room} is ready. Messages: {messages}.", room = export.room_name.as_ref(), messages))
                    .grow(1.0)
                    .shrink(),
            ),
    );
    if export.attachments {
        body = body.child(paragraph(t, tr!("Attachments saved: {attachments}.", attachments)));
    }
    if skipped > 0 {
        body = body.child(paragraph(
            t,
            tr!("Attachments left out, over the size limit or unavailable: {skipped}.", skipped),
        ));
    }
    let (shown, folder) = (path.to_owned(), export.attachments);
    body.child(text(path.display().to_string()).font(font::BODY_SM).color(t.text_secondary).selectable(true).wrap()).child(actions([
        button(t, "export-close", tr!("Close"), Kind::Secondary, true).on_press(close_export),
        button(t, "export-open", tr!("Open folder"), Kind::Primary, true).on_press(move |s: &mut State, tx: &mut Tx| {
            // With attachments the export is a folder itself.
            let result = if folder { tx.open_path(&shown) } else { tx.reveal_path(&shown) };
            if let Err(err) = result {
                s.toast(tr!("Couldn't open the folder: {error}", error = format!("{err:?}")), true);
            }
        }),
    ]))
}

fn failed(t: &Theme, err: &str) -> El {
    col()
        .gap(12.0)
        .child(
            row()
                .role("alert")
                .gap(12.0)
                .items_start()
                .child(icon(&icons::ERROR_SOLID, 24.0).color(t.icon_critical))
                .child(paragraph(t, tr!("Couldn't export the chat: {error}", error = err)).grow(1.0).shrink()),
        )
        .child(paragraph(t, tr!("Nothing was saved.")))
        .child(actions([
            button(t, "export-close", tr!("Close"), Kind::Secondary, true).on_press(close_export),
            button(t, "export-retry", tr!("Try again"), Kind::Primary, true).on_press(|s: &mut State| {
                if let Some(export) = export_mut(s) {
                    export.state = None;
                }
            }),
        ]))
}

/// Chooses recent messages with attachments in the open export dialog, for scenes.
pub fn preview_choices(session: &mut Session) {
    let export = session.features.history.export.as_mut().expect("the dialog is open");
    (export.range, export.attachments) = (Range::Last, true);
}

/// The files panel showing `files`, for scenes.
pub fn preview(session: &mut Session, files: RoomFiles, tab: FileTab) {
    let history = &mut session.features.history;
    (history.files, history.tab) = (Some(files), tab);
    history.arrange();
}

#[cfg(test)]
mod tests {
    use ferrune_core::Landing;
    use rune::{Env, Runtime, a11y::Action};

    use super::*;
    use crate::ui::navigate::scenes::{opened, rows, unread};

    /// The app in the scene `name`, with no engine: tests play its part.
    fn scene(name: &str) -> State {
        let mut s = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        let (_, build) = crate::ui::scenes::SCENES.iter().find(|(scene, _)| *scene == name).expect("a scene");
        build(&mut s);
        s
    }

    fn state(s: &State) -> FilesState {
        history(s).and_then(|h| h.files.as_ref()).expect("files").state.clone()
    }

    fn found(s: &mut State, state: FilesState) {
        let files = history(s).and_then(|h| h.files.clone()).expect("files");
        apply(s, HistoryUpdate::Files(RoomFiles { state, ..files }), &mut Tx::default());
    }

    #[test]
    fn a_video_among_the_files_plays_in_the_viewer() {
        let mut s = scene("room-files-media");
        let files = history(&s).and_then(|h| h.files.clone()).expect("files").media;
        let video = files.iter().find(|file| file.kind == FileKind::Video).expect("a video");
        open(&mut s, video);
        let session = s.session().expect("signed in");
        let track = session.lightbox.as_ref().and_then(|l| l.video.as_ref()).expect("the viewer has a video");
        assert!(session.features.player.status(track).playing);
    }

    #[test]
    fn a_short_list_looks_further_by_itself_until_the_engine_pauses() {
        let mut s = scene("room-files");
        found(&mut s, FilesState::Idle);
        assert_eq!(state(&s), FilesState::Loading, "too few files to scroll for more");
        found(&mut s, FilesState::Paused);
        assert_eq!(state(&s), FilesState::Paused, "going on is up to the user");
        more(&mut s);
        assert_eq!(state(&s), FilesState::Loading);
        found(&mut s, FilesState::End);
        more(&mut s);
        assert_eq!(state(&s), FilesState::End);
    }

    #[test]
    fn a_running_export_stays_open_and_cancelling_returns_to_the_choices() {
        let mut s = scene("export-progress");
        close_export(&mut s);
        assert!(running(export_mut(&mut s).expect("still open")));
        apply(&mut s, HistoryUpdate::Export(ExportState::Cancelled), &mut Tx::default());
        assert_eq!(export_mut(&mut s).expect("still open").state, None);
        close_export(&mut s);
        assert!(export_mut(&mut s).is_none());
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..600 {
            if !rt.frame(1.0 / 60.0) {
                return;
            }
        }
        panic!("the view never came to rest");
    }

    /// Whether the message `key` is within the message list's bounds.
    fn on_screen(rt: &Runtime<State>, key: &str) -> bool {
        let rect = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect);
        let (Some(list), Some(found)) = (rect("timeline"), rect(key)) else { return false };
        found[1] >= list[1] && found[1] + found[3] <= list[1] + list[3]
    }

    #[test]
    fn show_in_chat_brings_the_message_into_view() {
        // Files in message 20, scrolled away, and in message 250 of a timeline not loaded.
        let mut s = scene("room-files");
        let found = history(&s).and_then(|h| h.files.clone()).expect("files");
        unread(&mut s, 0);
        let file = |event: &str| Arc::new(SharedFile { event: event.into(), ..(*found.files[0]).clone() });
        let files = RoomFiles { files: [file("$m250"), file("$m20")].into_iter().collect(), ..found.clone() };
        preview(s.session_mut().expect("a session"), files, FileTab::Files);
        s.room_mut().expect("a room").right.open = Panel::Files;
        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        settle(&mut rt);
        assert!(!on_screen(&rt, "m20"));

        assert!(rt.accessibility_action("file-jump-$m20", Action::Click, None), "the button can be pressed");
        settle(&mut rt);
        assert!(on_screen(&rt, "m20"), "a loaded message is scrolled to");

        assert!(rt.accessibility_action("file-jump-$m250", Action::Click, None));
        settle(&mut rt);
        let landing = Landing::Event { event: "$m250".into(), highlight: true };
        rt.update(|s, tx| s.apply(opened(2, false, landing, None, rows(230..270)), tx));
        settle(&mut rt);
        assert!(on_screen(&rt, "m250"), "the engine's answer shows the history around it");
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("file-jump-$m20")), "the panel stays open");
    }
}
