//! The sticker picker and the dialog for managing sticker packs.

use std::{path::PathBuf, sync::Arc};

use ferrune_core::{
    Command, Sticker, StickerPack, StickerRequest, StickerUpdate,
    vm::{Media, MediaRef, MediaSize},
};
use ferrune_l10n::{tr, trn};
use rune::{
    Align, Color, Cursor, El, FileDialogOptions, Key, KeyEvent, ScrollSpec, Side, SurfaceFit, TextEdit, Tx, col, el, icon, row, text,
    text_input,
};
use rune_kit::{Dialog, Switch};

use crate::{
    app::{ComposerMode, RoomView, Session, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        composer,
        widgets::{Kind, button as compound_button, button_disabled, field, icon_button},
    },
};

const COLUMNS: usize = 4;
const CELL: f32 = 64.0;
const GAP: f32 = 8.0;
const WIDTH: f32 = COLUMNS as f32 * CELL + (COLUMNS as f32 - 1.0) * GAP + 24.0;
/// Recently used stickers kept for the session, most recent first.
const RECENT: usize = 16;

#[derive(Clone)]
struct Recent {
    pack: Arc<str>,
    sticker: Sticker,
}

#[derive(Clone)]
struct Entry {
    key: String,
    pack_id: Arc<str>,
    /// `None` once the pack is gone.
    pack_name: Option<Arc<str>>,
    sticker: Sticker,
}

struct Section {
    /// The pack's name; `None` for the recently used stickers.
    title: Option<Arc<str>>,
    rows: Vec<Vec<usize>>,
}

struct Picker {
    /// The room or thread view to send into.
    view: Arc<str>,
    /// The thread root when the picker was opened from a thread.
    thread_root: Option<Arc<str>>,
    /// The event a reply is composed for, if any.
    reply_to: Option<Arc<str>>,
    /// The composer button the popover anchors to.
    anchor: String,
    search: TextEdit,
    selected: usize,
    hovered: Option<usize>,
    entries: Vec<Entry>,
    sections: Vec<Section>,
    /// Every visual row across all sections, for arrow-key navigation.
    rows: Vec<Vec<usize>>,
}

struct EditSticker {
    shortcode: Arc<str>,
    new_shortcode: TextEdit,
    body: TextEdit,
}

#[derive(Default)]
struct Manage {
    /// Whose composer the dialog was opened from.
    view: Arc<str>,
    name: TextEdit,
    name_dirty: bool,
    submitted: Option<(String, String)>,
    add_path: Option<PathBuf>,
    add_name: Option<Arc<str>>,
    add_shortcode: TextEdit,
    add_body: TextEdit,
    editing: Option<EditSticker>,
}

#[derive(Default)]
pub struct StickerState {
    pub(crate) packs: Box<[StickerPack]>,
    recent: Vec<Recent>,
    picker: Option<Picker>,
    manage: Option<Manage>,
}

impl StickerState {
    fn prune_recent(&mut self) {
        let packs = &self.packs;
        self.recent.retain(|recent| match packs.iter().find(|pack| pack.id == recent.pack) {
            Some(pack) => pack.stickers.iter().any(|sticker| sticker.shortcode == recent.sticker.shortcode),
            None => true,
        });
    }

    fn refresh(&mut self) {
        let Some(picker) = &mut self.picker else { return };
        let query = picker.search.text.trim().to_lowercase();
        let searching = !query.is_empty();

        let mut entries: Vec<Entry> = Vec::new();
        let mut sections: Vec<Section> = Vec::new();
        let mut rows: Vec<Vec<usize>> = Vec::new();

        let mut add_section = |title: Option<Arc<str>>, items: Vec<Entry>| {
            if items.is_empty() {
                return;
            }
            let start = entries.len();
            entries.extend(items);
            let mut section_rows = Vec::new();
            for chunk in (start..entries.len()).collect::<Vec<_>>().chunks(COLUMNS) {
                section_rows.push(chunk.to_vec());
                rows.push(chunk.to_vec());
            }
            sections.push(Section { title, rows: section_rows });
        };

        if !searching && !self.recent.is_empty() {
            let items = self
                .recent
                .iter()
                .map(|recent| {
                    let pack_name = self.packs.iter().find(|pack| pack.id == recent.pack).map(|pack| pack.name.clone());
                    Entry {
                        key: format!("sticker-recent-{}-{}", recent.pack, recent.sticker.shortcode),
                        pack_id: recent.pack.clone(),
                        pack_name,
                        sticker: recent.sticker.clone(),
                    }
                })
                .collect();
            add_section(None, items);
        }

        for pack in &self.packs {
            if !pack.usage.sticker {
                continue;
            }
            let items: Vec<Entry> = pack
                .stickers
                .iter()
                .filter(|sticker| {
                    !searching
                        || sticker.shortcode.to_lowercase().contains(&query)
                        || sticker.body.to_lowercase().contains(&query)
                })
                .map(|sticker| Entry {
                    key: format!("sticker-{}-{}", pack.id, sticker.shortcode),
                    pack_id: pack.id.clone(),
                    pack_name: Some(pack.name.clone()),
                    sticker: sticker.clone(),
                })
                .collect();
            add_section(Some(pack.name.clone()), items);
        }

        picker.entries = entries;
        picker.sections = sections;
        picker.rows = rows;
        if picker.entries.is_empty() {
            picker.selected = 0;
            picker.hovered = None;
        } else {
            picker.selected = picker.selected.min(picker.entries.len() - 1);
            if picker.hovered.is_some_and(|index| index >= picker.entries.len()) {
                picker.hovered = None;
            }
        }
    }

    fn show_picker(&mut self, view: Arc<str>, thread_root: Option<Arc<str>>, reply_to: Option<Arc<str>>, anchor: String) {
        self.picker = Some(Picker {
            view,
            thread_root,
            reply_to,
            anchor,
            search: TextEdit::default(),
            selected: 0,
            hovered: None,
            entries: Vec::new(),
            sections: Vec::new(),
            rows: Vec::new(),
        });
        self.refresh();
    }

    pub(crate) fn preview_packs(&mut self, packs: Box<[StickerPack]>) {
        self.packs = packs;
        self.prune_recent();
        self.refresh();
    }

    /// Sets the recently used stickers for headless scenes.
    pub(crate) fn preview_recent(&mut self, recent: Vec<(Arc<str>, Sticker)>) {
        self.recent = recent.into_iter().map(|(pack, sticker)| Recent { pack, sticker }).collect();
    }

    /// Opens the picker over `view` without a `Tx`, for headless scenes.
    pub(crate) fn preview_picker(&mut self, view: Arc<str>, anchor: String) {
        self.show_picker(view, None, None, anchor);
        if let Some(picker) = &mut self.picker {
            picker.hovered = Some(0);
        }
    }
}

pub fn apply(s: &mut State, update: StickerUpdate, _tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let state = &mut session.features.stickers;
    match update {
        StickerUpdate::Packs { room: _, packs } => {
            state.packs = packs;
            state.prune_recent();
            if let Some(manage) = &mut state.manage {
                if let Some(own) = state.packs.iter().find(|pack| pack.own)
                    && (!manage.name_dirty || manage.name.text.trim() == own.name.as_ref())
                {
                    manage.name_dirty = false;
                    manage.name.replace_text(own.name.as_ref());
                }
                if let Some(editing) = &manage.editing {
                    let exists = state
                        .packs
                        .iter()
                        .find(|pack| pack.own)
                        .is_some_and(|pack| pack.stickers.iter().any(|sticker| sticker.shortcode == editing.shortcode));
                    if !exists {
                        manage.editing = None;
                    }
                }
            }
            state.refresh();
        }
        StickerUpdate::Added { shortcode } => {
            if let Some(manage) = &mut state.manage
                && manage.submitted.as_ref().is_some_and(|(code, body)| {
                        code == shortcode.as_ref() && code == manage.add_shortcode.text.trim() && *body == manage.add_body.text.trim()
                })
            {
                manage.submitted = None;
                manage.add_path = None;
                manage.add_name = None;
                manage.add_shortcode.replace_text("");
                manage.add_body.replace_text("");
            }
        }
    }
}

fn anchor_key(view: &RoomView) -> String {
    if view.is_thread { format!("sticker-button-{}", view.id) } else { "sticker-button".to_owned() }
}

/// The composer's sticker button; `None` hides it.
pub fn button(t: &Theme, view: &RoomView) -> Option<El> {
    let view_id = view.id.clone();
    let anchor = anchor_key(view);
    Some(
        icon_button(t, &anchor, &icons::STICKER, tr!("Stickers"), 32.0)
            .on_press(move |s: &mut State, tx: &mut Tx| open(s, view_id.clone(), tx)),
    )
}

fn view_of<'a>(session: &'a Session, id: &str) -> Option<&'a RoomView> {
    let room = session.room.as_ref()?;
    if &*room.id == id { Some(room) } else { room.right.thread.as_deref().filter(|thread| &*thread.id == id) }
}

/// Opens the sticker picker for the composer of `view_id` (the room or its open thread).
pub fn open(s: &mut State, view_id: Arc<str>, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let Some(view) = view_of(session, &view_id) else { return };
    let thread_root = view.is_thread.then(|| view.id.clone());
    let reply_to = match &view.mode {
        ComposerMode::Reply(row) => event(row).and_then(|event| event.event_id.clone()),
        _ => None,
    };
    let anchor = anchor_key(view);
    session.features.stickers.show_picker(view_id, thread_root, reply_to, anchor);
    s.send(Command::Sticker(StickerRequest::Load));
    tx.focus("sticker-search", false);
}

fn close(s: &mut State, tx: &mut Tx) {
    if let Some(picker) = s.session_mut().and_then(|session| session.features.stickers.picker.take()) {
        composer::refocus(s, &picker.view, tx);
    }
}

/// Opens the dialog for managing the user's pack and room packs.
pub fn open_manage(s: &mut State) {
    let Some(session) = s.session_mut() else { return };
    let state = &mut session.features.stickers;
    let view = state.picker.take().map(|picker| picker.view).unwrap_or_default();
    let mut manage = Manage { view, ..Manage::default() };
    if let Some(own) = state.packs.iter().find(|pack| pack.own) {
        manage.name = TextEdit::new(own.name.as_ref());
    }
    state.manage = Some(manage);
}

fn close_manage(s: &mut State, tx: &mut Tx) {
    if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.take()) {
        composer::refocus(s, &manage.view, tx);
    }
}

/// Sends the sticker at `index` of the picker's current entries.
fn pick(s: &mut State, index: usize, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let Some(picker) = session.features.stickers.picker.take() else { return };
    let Some(entry) = picker.entries.get(index).cloned() else { return };
    let Picker { view, thread_root, reply_to, .. } = picker;

    let state = &mut session.features.stickers;
    state.recent.retain(|recent| !(recent.pack == entry.pack_id && recent.sticker.shortcode == entry.sticker.shortcode));
    state.recent.insert(0, Recent { pack: entry.pack_id.clone(), sticker: entry.sticker.clone() });
    state.recent.truncate(RECENT);

    let target = view_of(session, &view);
    let thread = target.is_some_and(|target| target.is_thread);
    if target.is_some_and(|target| matches!(target.mode, ComposerMode::Reply(_))) {
        composer::cancel_mode(s, &view);
    }

    s.send_in(&view, Command::Sticker(StickerRequest::Send { sticker: entry.sticker, reply_to, thread_root }));
    if thread {
        tx.focus("thread-composer", false);
        tx.scroll_to_bottom("thread-timeline");
    } else {
        tx.focus("composer", false);
        tx.scroll_to_bottom("timeline");
    }
}

/// Adds a received sticker to the user's own pack.
pub fn add_received(s: &mut State, media: &Media) {
    let body = media.name.to_string();
    let request = StickerRequest::AddFromSticker {
        shortcode: body.clone(),
        body,
        url: media.source.key().to_string(),
        width: media.width,
        height: media.height,
        size: media.size,
        mimetype: media.mime.as_ref().map(|mime| mime.to_string()),
    };
    s.send(Command::Sticker(request));
}

enum KeyAction {
    None,
    Close,
    Pick(usize),
}

fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    if key.mods.shift || key.mods.cmd || key.mods.alt || key.mods.ctrl {
        return false;
    }
    let action = {
        let Some(picker) = s.session_mut().and_then(|session| session.features.stickers.picker.as_mut()) else {
            return false;
        };
        if picker.entries.is_empty() {
            if key.key == Key::Escape { KeyAction::Close } else { return false }
        } else {
            match key.key {
                Key::Left | Key::Right | Key::Up | Key::Down => {
                    let Some((row_index, col_index)) = picker.rows.iter().enumerate().find_map(|(row_index, row)| {
                        row.iter().position(|index| *index == picker.selected).map(|col| (row_index, col))
                    }) else {
                        return false;
                    };
                    let target = match key.key {
                        Key::Left => {
                            if col_index > 0 {
                                Some((row_index, col_index - 1))
                            } else if row_index > 0 {
                                picker.rows.get(row_index - 1).map(|row| (row_index - 1, row.len().saturating_sub(1)))
                            } else {
                                None
                            }
                        }
                        Key::Right => {
                            if col_index + 1 < picker.rows[row_index].len() {
                                Some((row_index, col_index + 1))
                            } else if row_index + 1 < picker.rows.len() {
                                Some((row_index + 1, 0))
                            } else {
                                None
                            }
                        }
                        Key::Up => (row_index > 0).then(|| {
                            let row = &picker.rows[row_index - 1];
                            (row_index - 1, col_index.min(row.len().saturating_sub(1)))
                        }),
                        Key::Down => (row_index + 1 < picker.rows.len()).then(|| {
                            let row = &picker.rows[row_index + 1];
                            (row_index + 1, col_index.min(row.len().saturating_sub(1)))
                        }),
                        _ => None,
                    };
                    if let Some((row, col)) = target
                        && let Some(index) = picker.rows.get(row).and_then(|row| row.get(col)).copied()
                    {
                        picker.selected = index;
                        picker.hovered = None;
                        if let Some(entry) = picker.entries.get(index) {
                            tx.scroll_into_view(entry.key.clone());
                        }
                    }
                    KeyAction::None
                }
                Key::Enter => KeyAction::Pick(picker.selected),
                Key::Escape => KeyAction::Close,
                _ => return false,
            }
        }
    };
    match action {
        KeyAction::None => matches!(key.key, Key::Left | Key::Right | Key::Up | Key::Down),
        KeyAction::Close => {
            close(s, tx);
            true
        }
        KeyAction::Pick(index) => {
            pick(s, index, tx);
            true
        }
    }
}

fn picker_view(s: &State, t: &Theme, state: &StickerState) -> El {
    let Some(picker) = &state.picker else { return el() };
    let search = text_input(&picker.search, font::BODY_MD)
        .key("sticker-search")
        .single_line()
        .label(tr!("Search stickers"))
        .placeholder(tr!("Search stickers"), t.text_secondary)
        .color(t.text_primary)
        .grow(1.0)
        .shrink()
        .on_edit_opt(|s: &mut State| s.session_mut().and_then(|session| session.features.stickers.picker.as_mut()).map(|picker| &mut picker.search))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(session) = s.session_mut() {
                let state = &mut session.features.stickers;
                if let Some(picker) = &mut state.picker {
                    picker.selected = 0;
                    picker.hovered = None;
                }
                state.refresh();
            }
        })
        .on_submit(|s: &mut State, tx: &mut Tx| {
            let Some(index) = s
                .session()
                .and_then(|session| session.features.stickers.picker.as_ref())
                .filter(|picker| !picker.entries.is_empty())
                .map(|picker| picker.selected)
            else {
                return;
            };
            pick(s, index, tx);
        });
    let header = row()
        .mx(12.0)
        .my(12.0)
        .h(36.0)
        .gap(6.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .shrink()
                .h(36.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.bg_canvas)
                .border(1.0, t.border_interactive_primary)
                .child(icon(&icons::SEARCH, 18.0).color(t.icon_secondary))
                .child(search),
        )
        .child(icon_button(t, "stickers-manage-open", &icons::SETTINGS, tr!("Manage stickers"), 32.0).on_press(|s: &mut State| open_manage(s)));

    let searching = !picker.search.text.trim().is_empty();
    let mut content = col().key("sticker-packs").grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).px(12.0).pb(12.0);
    if searching {
        content = content.child(text(trn!("{n} result", "{n} results", picker.entries.len())).font(font::BODY_SM_SEMI).color(t.text_secondary).py(8.0));
    }
    if picker.entries.is_empty() {
        content = content.child(empty_state(t, searching));
    } else {
        for section in &picker.sections {
            content = content.child(text(section.title.as_deref().unwrap_or(tr!("Recently used"))).font(font::BODY_SM_SEMI).color(t.text_secondary).py(8.0));
            for row_indices in &section.rows {
                let mut line = row().gap(GAP);
                for &index in row_indices {
                    if let Some(entry) = picker.entries.get(index) {
                        line = line.child(cell(s, t, picker, index, entry));
                    }
                }
                content = content.child(line);
            }
        }
    }

    let preview_index = picker.hovered.or_else(|| (!picker.entries.is_empty()).then_some(picker.selected));
    let preview = match preview_index.and_then(|index| picker.entries.get(index)) {
        Some(entry) => row().gap(8.0).center_y().child(
            col()
                .grow(1.0)
                .shrink()
                .child(text(entry.sticker.body.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
                .child(
                    text(tr!(
                        ":{shortcode}: · {pack}",
                        shortcode = entry.sticker.shortcode,
                        pack = entry.pack_name.as_deref().unwrap_or(tr!("Stickers"))
                    ))
                        .font(font::BODY_SM)
                        .color(t.text_secondary)
                        .truncate(),
                ),
        ),
        None => row().center_y().child(text(tr!("Pick a sticker")).font(font::BODY_MD).color(t.text_secondary)),
    };

    let body = col()
        .key("sticker-picker-body")
        .on_key_preview(on_key)
        .w_full()
        .h_full()
        .child(header)
        .child(content)
        .child(preview.h(56.0).px(16.0).border_sides([1.0, 0.0, 0.0, 0.0], t.separator));
    let popover = col()
        .key("sticker-picker")
        .role("dialog")
        .label(tr!("Stickers"))
        .w(WIDTH)
        .h(480.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(t.bg_canvas_level1)
        .border(1.0, t.separator)
        .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
        .on_escape(close)
        .anchored(picker.anchor.clone(), Side::Top, Align::End, 8.0)
        .child(body);
    let backdrop = el().key("sticker-picker-backdrop").absolute(0.0, 0.0).w_full().h_full().on_press(close);
    el().absolute(0.0, 0.0).w_full().h_full().child(backdrop).child(popover)
}

fn empty_state(t: &Theme, searching: bool) -> El {
    if searching {
        return col().py(48.0).center().child(text(tr!("No stickers match your search")).font(font::BODY_MD).color(t.text_secondary));
    }
    col()
        .py(32.0)
        .px(12.0)
        .center()
        .gap(8.0)
        .child(
            el().size(48.0, 48.0)
                .radius(24.0)
                .fill(t.bg_subtle_secondary)
                .center()
                .child(icon(&icons::STICKER, 24.0).color(t.icon_secondary)),
        )
        .child(text(tr!("No stickers yet")).font(font::BODY_MD_SEMI).color(t.text_primary))
        .child(
            text(tr!("Add images to your own sticker pack, or enable a pack from a room. Stickers work in every room, including encrypted ones."))
                .font(font::BODY_SM)
                .color(t.text_secondary)
                .wrap()
                .align(Align::Center),
        )
        .child(
            compound_button(t, "stickers-empty-manage", tr!("Manage stickers"), Kind::Secondary, false).on_press(|s: &mut State| open_manage(s)),
        )
}

fn cell(s: &State, t: &Theme, picker: &Picker, index: usize, entry: &Entry) -> El {
    let selected = picker.selected == index;
    let media = entry.sticker.media.clone();
    let mut tile = el().key(entry.key.clone())
        .role("button")
        .label(entry.sticker.body.as_ref())
        .help(format!(":{}:", entry.sticker.shortcode))
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(CELL, CELL)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(t.bg_subtle_secondary)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .border(if selected { 2.0 } else { 1.0 }, if selected { t.border_focused } else { t.separator })
        .on_hover_change(move |s: &mut State, inside: bool, _: &mut Tx| {
            if let Some(session) = s.session_mut()
                && let Some(picker) = session.features.stickers.picker.as_mut()
            {
                if inside {
                    picker.hovered = Some(index);
                } else if picker.hovered == Some(index) {
                    picker.hovered = None;
                }
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| pick(s, index, tx));
    if let Some(pixels) = s.images.pixels(s.engine.as_ref(), &media, MediaSize::Thumbnail((CELL * 2.0) as u32)) {
        tile = tile.pixels_fit(&pixels, SurfaceFit::Fit);
    } else {
        tile = tile.child(icon(&icons::STICKER, 28.0).color(t.icon_tertiary));
    }
    tile
}

fn thumb(s: &State, t: &Theme, media: &MediaRef) -> El {
    let mut tile = el().size(40.0, 40.0).radius(8.0).clip_rounded(8.0).fill(t.bg_subtle_secondary).center();
    if let Some(pixels) = s.images.pixels(s.engine.as_ref(), media, MediaSize::Thumbnail(80)) {
        tile = tile.pixels_fit(&pixels, SurfaceFit::Fit);
    } else {
        tile = tile.child(icon(&icons::STICKER, 20.0).color(t.icon_tertiary));
    }
    tile
}

fn rename(s: &mut State) {
    let Some(manage) = s.session().and_then(|session| session.features.stickers.manage.as_ref()) else { return };
    let name = manage.name.text.trim();
    if !name.is_empty() {
        s.send(Command::Sticker(StickerRequest::RenamePack { name: name.to_owned() }));
    }
}

fn changed(s: &mut State, _: &mut Tx) {
    if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()) {
        manage.submitted = None;
    }
}

fn manage_dialog(s: &State, t: &Theme, state: &StickerState, manage: &Manage) -> Dialog {
    let own = state.packs.iter().find(|pack| pack.own);
    let current_name = own.map_or("My stickers", |pack| pack.name.as_ref());
    let name_ready = !manage.name.text.trim().is_empty() && manage.name.text.trim() != current_name;
    let rename_button = if name_ready {
        compound_button(t, "stickers-rename", tr!("Rename"), Kind::Secondary, false).on_press(rename)
    } else {
        button_disabled(t, "stickers-rename", tr!("Rename"), false)
    };
    let name_field = field(t, "stickers-pack-name", &manage.name, tr!("Pack name"), font::BODY_MD)
        .on_edit_opt(|s: &mut State| s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()).map(|manage| &mut manage.name))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()) {
                manage.name_dirty = true;
            }
        })
        .on_submit(|s: &mut State, _: &mut Tx| rename(s));

    let add_ready = manage.add_path.is_some() && !manage.add_shortcode.text.trim().is_empty();
    let choose = compound_button(
        t,
        "stickers-add-choose",
        if manage.add_path.is_some() { tr!("Change image") } else { tr!("Choose image") },
        Kind::Secondary,
        false,
    )
    .on_press(|_: &mut State, tx: &mut Tx| {
        let options = FileDialogOptions { title: tr!("Choose a sticker image").into(), ..FileDialogOptions::default() }
            .filter(tr!("Images"), &["png", "jpg", "jpeg", "gif", "webp"]);
        tx.open_file(options, |s: &mut State, result, _: &mut Tx| match result {
            Ok(Some(path)) => {
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "sticker".into());
                if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()) {
                    manage.submitted = None;
                    manage.add_path = Some(path);
                    manage.add_name = Some(Arc::from(name.as_str()));
                    if manage.add_shortcode.text.trim().is_empty() {
                        manage.add_shortcode.replace_text(slug(&name));
                    }
                }
            }
            Ok(None) => {}
            Err(err) => s.toast(tr!("Couldn't open the file chooser: {error}", error = err), true),
        });
    });
    let chosen = text(manage.add_name.as_deref().unwrap_or(tr!("No image chosen")))
        .font(font::BODY_SM)
        .color(if manage.add_path.is_some() { t.text_primary } else { t.text_secondary })
        .grow(1.0)
        .shrink()
        .truncate();
    let shortcode = field(t, "stickers-add-shortcode", &manage.add_shortcode, tr!("Shortcode"), font::BODY_MD)
        .w(150.0)
        .on_edit_opt(|s: &mut State| {
            s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()).map(|manage| &mut manage.add_shortcode)
        }).on_input_change(changed);
    let body = field(t, "stickers-add-body", &manage.add_body, tr!("Description (optional)"), font::BODY_MD)
        .grow(1.0)
        .shrink()
        .on_edit_opt(|s: &mut State| {
            s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()).map(|manage| &mut manage.add_body)
        }).on_input_change(changed);
    let add = if add_ready {
        compound_button(t, "stickers-add-submit", tr!("Add sticker"), Kind::Primary, false).on_press(|s: &mut State| {
            let request = s
                .session_mut()
                .and_then(|session| session.features.stickers.manage.as_mut())
                .and_then(|manage| {
                    let path = manage.add_path.clone()?;
                    let shortcode = manage.add_shortcode.text.trim().to_owned();
                    if shortcode.is_empty() {
                        return None;
                    }
                    let body = manage.add_body.text.trim().to_owned();
                    manage.submitted = Some((shortcode.clone(), body.clone()));
                    Some(StickerRequest::AddOwn { path, shortcode, body })
                });
            if let Some(request) = request {
                s.send(Command::Sticker(request));
            }
        })
    } else {
        button_disabled(t, "stickers-add-submit", tr!("Add sticker"), false)
    };
    let add_form = col()
        .gap(8.0)
        .child(text(tr!("Add a sticker")).font(font::BODY_SM_SEMI).color(t.text_secondary))
        .child(row().gap(8.0).center_y().child(choose).child(chosen))
        .child(row().gap(8.0).child(shortcode).child(body).child(add));

    let mut list = col().gap(2.0);
    if let Some(own) = own {
        for sticker in &own.stickers {
            list = list.child(own_row(s, t, manage, sticker));
        }
    }
    if own.is_none_or(|pack| pack.stickers.is_empty()) {
        list = list.child(
            text(tr!("You haven't added any stickers yet. Choose an image above to make your first one."))
                .font(font::BODY_SM)
                .color(t.text_secondary)
                .wrap(),
        );
    }

    let my_section = col()
        .gap(12.0)
        .child(text(tr!("My stickers")).font(font::HEADING_SM).color(t.text_primary))
        .child(row().gap(8.0).center_y().child(name_field).child(rename_button))
        .child(add_form)
        .child(list);

    let mut room_list = col().gap(2.0);
    let mut has_room_pack = false;
    for pack in state.packs.iter().filter(|pack| !pack.own) {
        let (Some(room), Some(state_key)) = (pack.room.clone(), pack.state_key.clone()) else { continue };
        has_room_pack = true;
        let on = pack.enabled;
        let toggle = Switch::new(on)
            .key(format!("sticker-pack-toggle-{}", pack.id))
            .label(tr!("Use {pack} in every room", pack = pack.name))
            .hide_label()
            .flat()
            .track_on_color(t.bg_accent)
            .on_toggle_tx(move |s: &mut State, _: &mut Tx| {
                s.send(Command::Sticker(StickerRequest::SetRoomPackEnabled {
                    room: room.clone(),
                    state_key: state_key.clone(),
                    enabled: !on,
                }));
            })
            .build(&t.kit());
        let thumb_media = pack.avatar.clone().or_else(|| pack.stickers.first().map(|sticker| sticker.media.clone()));
        let room_name = pack.room_name.as_deref().unwrap_or(tr!("Room"));
        let source = trn!("{room} · {n} sticker", "{room} · {n} stickers", pack.stickers.len(), room = room_name);
        let mut line = row()
            .key(format!("sticker-pack-{}", pack.id))
            .w_full()
            .gap(12.0)
            .center_y()
            .py(6.0)
            .child(match &thumb_media {
                Some(media) => thumb(s, t, media),
                None => el().size(40.0, 40.0).radius(8.0).fill(t.bg_subtle_secondary).center().child(icon(&icons::STICKER, 20.0).color(t.icon_tertiary)),
            })
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(text(pack.name.as_ref()).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                    .child(text(source).font(font::BODY_SM).color(t.text_secondary).truncate()),
            )
            .child(toggle);
        if let Some(attribution) = &pack.attribution {
            line = line.help(attribution.as_ref());
        }
        room_list = room_list.child(line);
    }
    if !has_room_pack {
        room_list = room_list.child(
            text(tr!("This room doesn't have any sticker packs yet. Packs added to this room or its spaces will appear here."))
                .font(font::BODY_SM)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    let room_section = col()
        .gap(12.0)
        .child(text(tr!("Room packs")).font(font::HEADING_SM).color(t.text_primary))
        .child(
            text(tr!("Packs from this room and its parent spaces are available here. Turn one on to use it in every room."))
                .font(font::BODY_SM)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(room_list);

    Dialog::new("stickers-manage", tr!("Stickers"))
        .open(true)
        .width(600.0)
        .fit()
        .body_padded(true)
        .body_scrollable(true)
        .on_close_tx(close_manage)
        .child(col().gap(20.0).child(my_section).child(room_section))
}

fn own_row(s: &State, t: &Theme, manage: &Manage, sticker: &Sticker) -> El {
    if let Some(editing) = manage.editing.as_ref().filter(|editing| editing.shortcode == sticker.shortcode) {
        let shortcode = field(t, "sticker-edit-shortcode", &editing.new_shortcode, tr!("Shortcode"), font::BODY_MD)
            .w(150.0)
            .on_edit_opt(|s: &mut State| {
                s.session_mut()
                    .and_then(|session| session.features.stickers.manage.as_mut())
                    .and_then(|manage| manage.editing.as_mut())
                    .map(|editing| &mut editing.new_shortcode)
            });
        let body = field(t, "sticker-edit-body", &editing.body, tr!("Description"), font::BODY_MD)
            .grow(1.0)
            .shrink()
            .on_edit_opt(|s: &mut State| {
                s.session_mut()
                    .and_then(|session| session.features.stickers.manage.as_mut())
                    .and_then(|manage| manage.editing.as_mut())
                    .map(|editing| &mut editing.body)
            });
        let save = compound_button(t, "sticker-edit-save", tr!("Save"), Kind::Primary, false).on_press(|s: &mut State| {
            let request = s
                .session_mut()
                .and_then(|session| session.features.stickers.manage.as_mut())
                .and_then(|manage| {
                    let new_shortcode = manage.editing.as_ref()?.new_shortcode.text.trim().to_owned();
                    if new_shortcode.is_empty() {
                        return None;
                    }
                    let editing = manage.editing.take()?;
                    let body = editing.body.text.trim().to_owned();
                    Some(StickerRequest::EditOwn { shortcode: editing.shortcode.to_string(), new_shortcode, body })
                });
            if let Some(request) = request {
                s.send(Command::Sticker(request));
            }
        });
        let cancel = compound_button(t, "sticker-edit-cancel", tr!("Cancel"), Kind::Tertiary, false).on_press(|s: &mut State| {
            if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()) {
                manage.editing = None;
            }
        });
        return row()
            .key(format!("sticker-own-edit-{}", sticker.shortcode))
            .gap(8.0)
            .center_y()
            .py(4.0)
            .child(shortcode)
            .child(body)
            .child(save)
            .child(cancel);
    }
    let edit_shortcode = sticker.shortcode.clone();
    let edit_body = sticker.body.clone();
    let remove_shortcode = sticker.shortcode.clone();
    row()
        .key(format!("sticker-own-{}", sticker.shortcode))
        .gap(10.0)
        .center_y()
        .py(4.0)
        .child(thumb(s, t, &sticker.media))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .child(text(format!(":{}:", sticker.shortcode)).font(font::BODY_MD_MEDIUM).color(t.text_primary).truncate())
                .child(text(sticker.body.as_ref()).font(font::BODY_SM).color(t.text_secondary).truncate()),
        )
        .child(
            icon_button(t, &format!("sticker-edit-{}", sticker.shortcode), &icons::EDIT, tr!("Edit sticker"), 28.0).on_press(
                move |s: &mut State| {
                    if let Some(manage) = s.session_mut().and_then(|session| session.features.stickers.manage.as_mut()) {
                        manage.editing = Some(EditSticker {
                            shortcode: edit_shortcode.clone(),
                            new_shortcode: TextEdit::new(&*edit_shortcode),
                            body: TextEdit::new(&*edit_body),
                        });
                    }
                },
            ),
        )
        .child(
            icon_button(t, &format!("sticker-delete-{}", sticker.shortcode), &icons::DELETE, tr!("Delete sticker"), 28.0).on_press(
                move |s: &mut State| {
                    s.send(Command::Sticker(StickerRequest::RemoveOwn { shortcode: remove_shortcode.to_string() }));
                },
            ),
        )
}

fn slug(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let mut out = String::new();
    for c in stem.trim().chars() {
        if out.len() >= 32 {
            break;
        }
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "sticker".into() } else { out.to_owned() }
}

/// The feature's dialogs and menus, above the window.
pub fn layer(s: &State, session: &Session, t: &Theme, layer: &mut Vec<El>) {
    let state = &session.features.stickers;
    if state.picker.is_some() {
        layer.push(picker_view(s, t, state));
    }
    if let Some(manage) = &state.manage {
        manage_dialog(s, t, state, manage).build(&t.kit(), layer);
    }
}

#[cfg(test)]
mod tests {
    use rune::{Env, Key, KeyEvent, Mods, Runtime, a11y::{Action, ActionData}};

    use super::*;
    use crate::ui::{self, scenes::SCENES};

    fn dialog() -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(scene, _)| *scene == "stickers-manage").unwrap().1(&mut state);
        let mut app = Runtime::new(state, ui::view, (1280.0, 900.0), Env::default());
        app.frame(0.0);
        app
    }

    fn form(s: &mut State) -> &mut Manage {
        s.session_mut().unwrap().features.stickers.manage.as_mut().unwrap()
    }

    #[test]
    fn a_completed_upload_does_not_clear_the_next_form() {
        let mut app = dialog();
        let manage = form(&mut app.state);
        manage.add_path = Some("cat.png".into());
        manage.add_shortcode = TextEdit::new("cat2");
        app.frame(0.0);
        assert!(app.accessibility_action("stickers-add-submit", Action::Click, None));
        app.frame(0.0);
        let edit = ActionData::Value("Next description".into());
        assert!(app.accessibility_action("stickers-add-body", Action::SetValue, Some(edit)));
        app.frame(0.0);
        assert_eq!(form(&mut app.state).add_body.text, "Next description");
        apply(&mut app.state, StickerUpdate::Added { shortcode: "cat2".into() }, &mut Tx::default());
        assert_eq!(form(&mut app.state).add_body.text, "Next description");
    }

    #[test]
    fn a_failed_rename_preserves_the_unsaved_name() {
        let mut app = dialog();
        let packs = app.state.session().unwrap().features.stickers.packs.clone();
        app.click("stickers-pack-name");
        app.key(KeyEvent { key: Key::Text("new".into()), mods: Mods::default() });
        app.frame(0.0);
        let typed = form(&mut app.state).name.text.clone();
        assert!(typed.contains("new"));
        app.click("stickers-rename");
        apply(&mut app.state, StickerUpdate::Packs { room: None, packs }, &mut Tx::default());
        assert_eq!(form(&mut app.state).name.text, typed);
    }

    #[test]
    fn an_empty_shortcode_keeps_the_edited_description() {
        let mut app = dialog();
        app.click("sticker-edit-cat");
        let edit = form(&mut app.state).editing.as_mut().unwrap();
        edit.new_shortcode.clear();
        edit.body = TextEdit::new("a tabby");
        app.frame(0.0);
        app.click("sticker-edit-save");
        assert_eq!(form(&mut app.state).editing.as_ref().unwrap().body.text, "a tabby");
    }
}
