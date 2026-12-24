//! Link previews under messages.
//!
//! The engine fetches and parses previews; views ask for the links of rows they actually draw
//! (the timeline virtualises rows) and read the cached cards back. Up to two cards show per
//! message, the rest behind Element's "Show N other previews", and a close button hides that
//! message's previews for the session.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use ferrune_core::{
    Command, LinkPreview, PreviewRequest, PreviewUpdate,
    vm::{EventRow, MediaSize, RoomDetails},
};
use rune::{Cursor, El, SurfaceFit, Tx, col, el, icon, row, text};

use crate::{
    app::{RoomView, State},
    icons,
    theme::{Theme, font},
    ui::settings::toggle,
};

/// Cards shown before the rest hide behind "Show N other previews", as in Element.
const SHOWN: usize = 2;
/// Answers kept in the UI's own map; the engine's cache is bounded too.
const MAX_CACHED: usize = 512;
/// Pixels asked for a preview thumbnail; Element asks for a 320px crop.
const THUMB_PX: u32 = 320;
/// Height of a preview's cover image.
const IMAGE_H: f32 = 120.0;
/// Widest a preview card grows.
const CARD_W: f32 = 480.0;

#[derive(Default)]
pub struct PreviewState {
    inner: RefCell<Cache>,
}

#[derive(Default)]
struct Cache {
    /// Answers by link; `None` means no preview is available.
    previews: HashMap<Arc<str>, Option<LinkPreview>>,
    /// Insertion order of `previews`, for evicting the oldest.
    order: VecDeque<Arc<str>>,
    /// Links asked for and still waiting.
    pending: HashSet<Arc<str>>,
    /// Messages whose previews the user closed, for this session.
    hidden: HashSet<Arc<str>>,
    /// Messages showing every preview instead of the first two.
    expanded: HashSet<Arc<str>>,
    /// Per-room overrides from room account data; `None` means no override.
    rooms: HashMap<Arc<str>, Option<bool>>,
    /// Rooms whose override was already asked for.
    asked: HashSet<Arc<str>>,
}

impl PreviewState {
    /// Asks the engine for the room's per-room choice the first time it is needed.
    fn ensure_room(&self, s: &State, room: &Arc<str>) {
        let first = self.inner.borrow_mut().asked.insert(room.clone());
        if first {
            s.send(Command::UrlPreview(PreviewRequest::LoadRoom { room: room.clone() }));
        }
    }

    /// Whether previews are on in a room: a per-room choice wins, otherwise previews follow
    /// the preference and are off in encrypted rooms because the server learns each link.
    fn enabled(&self, s: &State, room: &str, encrypted: bool) -> bool {
        self.inner.borrow().rooms.get(room).copied().flatten().unwrap_or(s.desktop.prefs.url_previews && !encrypted)
    }

    /// Adds previews for the headless scenes.
    pub(crate) fn seed(&self, previews: impl IntoIterator<Item = LinkPreview>) {
        let mut cache = self.inner.borrow_mut();
        for preview in previews {
            remember(&mut cache, preview.url.clone(), Some(preview));
        }
    }
}

fn remember(cache: &mut Cache, link: Arc<str>, preview: Option<LinkPreview>) {
    if !cache.previews.contains_key(&link) {
        cache.order.push_back(link.clone());
    }
    cache.previews.insert(link, preview);
    while cache.order.len() > MAX_CACHED {
        if let Some(old) = cache.order.pop_front() {
            cache.previews.remove(&old);
        }
    }
}

pub fn apply(s: &mut State, update: PreviewUpdate, _tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    let mut refetch = false;
    match update {
        PreviewUpdate::Previews(previews) => {
            let mut cache = session.features.url_previews.inner.borrow_mut();
            for (link, preview) in previews.into_vec() {
                cache.pending.remove(&link);
                remember(&mut cache, link, preview);
            }
        }
        PreviewUpdate::Room { room, enabled } => {
            let mut cache = session.features.url_previews.inner.borrow_mut();
            let previous = cache.rooms.insert(room, enabled);
            if enabled == Some(true) && previous.flatten() != Some(true) {
                refetch = true;
            }
        }
    }
    if refetch {
        clear_negatives(&mut session.features.url_previews.inner.borrow_mut());
    }
    bump(session);
}

/// Drops negative answers so links a room refused while previews were off are asked for again.
fn clear_negatives(cache: &mut Cache) {
    cache.previews.retain(|_, preview| preview.is_some());
    cache.order.retain(|link| cache.previews.contains_key(link));
    cache.pending.clear();
}

/// Redraws the open room and thread, whose rows now have new previews.
fn bump(session: &mut crate::app::Session) {
    if let Some(room) = session.room.as_mut() {
        room.version += 1;
        if let Some(thread) = room.right.thread.as_deref_mut() {
            thread.version += 1;
        }
    }
}

/// The previews of the links in a message, below its text.
pub fn below(s: &State, t: &Theme, _view: &RoomView, event: &EventRow) -> Option<El> {
    let links = ferrune_core::preview_links(&event.content);
    if links.is_empty() {
        return None;
    }
    let session = s.session()?;
    let room = session.room.as_ref()?;
    let previews = &session.features.url_previews;
    if previews.inner.borrow().hidden.contains(&event.id) {
        return None;
    }
    let encrypted = room.details.as_ref().is_some_and(|details| details.encrypted);
    previews.ensure_room(s, &room.id);
    if !previews.enabled(s, &room.id, encrypted) {
        return None;
    }

    let expanded = previews.inner.borrow().expanded.contains(&event.id);
    let shown_links = if expanded { links.as_slice() } else { &links[..links.len().min(SHOWN)] };
    let missing: Box<[Arc<str>]> = {
        let mut cache = previews.inner.borrow_mut();
        let mut missing = Vec::new();
        for link in shown_links {
            if !cache.previews.contains_key(link) && cache.pending.insert(link.clone()) {
                missing.push(link.clone());
            }
        }
        missing.into_boxed_slice()
    };
    if !missing.is_empty() {
        s.send(Command::UrlPreview(PreviewRequest::Fetch { room: room.id.clone(), links: missing }));
    }

    let cards: Vec<LinkPreview> = {
        let cache = previews.inner.borrow();
        shown_links.iter().filter_map(|link| cache.previews.get(link).and_then(Option::clone)).collect()
    };
    if cards.is_empty() {
        return None;
    }
    Some(group(s, t, event, &cards, links.len(), expanded))
}

/// The stack of cards for one message, with the toggle for links past the limit.
fn group(s: &State, t: &Theme, event: &EventRow, cards: &[LinkPreview], total: usize, expanded: bool) -> El {
    let mut stack = col().key(format!("{}-previews", event.id)).gap(6.0).self_start().w_full().max_w(CARD_W);
    for (index, preview) in cards.iter().enumerate() {
        stack = stack.child(card(s, t, &event.id, index, preview));
    }
    if total > SHOWN {
        let (id, expand) = (event.id.clone(), !expanded);
        let label = if expanded {
            "Show fewer previews".to_owned()
        } else if total - SHOWN == 1 {
            "Show 1 other preview".to_owned()
        } else {
            format!("Show {} other previews", total - SHOWN)
        };
        stack = stack.child(
            el()
                .key(format!("{}-previews-more", event.id))
                .role("button")
                .label(label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .self_start()
                .radius(6.0)
                .px(4.0)
                .py(2.0)
                .hover_fill(t.bg_tertiary_hovered)
                .child(text(label).font(font::BODY_SM_SEMI).color(t.text_link))
                .on_press(move |s: &mut State, _: &mut Tx| set_expanded(s, id.clone(), expand)),
        );
    }
    stack
}

/// One preview card, as Element draws it: cover image when the page has one, then the link's
/// icon, title, clamped description and site name, with the external-link and close buttons.
fn card(s: &State, t: &Theme, event_id: &Arc<str>, index: usize, preview: &LinkPreview) -> El {
    let url = preview.url.clone();
    let title = preview.title.as_deref().or(preview.site_name.as_deref()).unwrap_or(&url);
    let label = format!("Link preview: {title}");
    let mut body = col()
        .key(format!("{event_id}-preview-{index}"))
        .role("group")
        .label(label)
        .w_full()
        .min_w(0.0)
        .radius(12.0)
        .border(1.0, t.separator)
        .fill(t.bg_subtle_secondary)
        .clip_rounded(12.0);

    if let Some(image) = &preview.image {
        let mut cover = el()
            .key(format!("{event_id}-preview-{index}-image"))
            .role("link")
            .label(format!("Open {url}"))
            .href(&*url)
            .cursor(Cursor::Pointer)
            .w_full()
            .h(IMAGE_H)
            .fill(t.bg_subtle_primary);
        if let Some(pixels) = s.images.pixels(s.engine.as_ref(), image, MediaSize::Thumbnail(THUMB_PX)) {
            cover = cover.pixels_fit(&pixels, SurfaceFit::Fill);
        } else if s.images.failed(image, MediaSize::Thumbnail(THUMB_PX))
            && let Some(pixels) = s.images.pixels(s.engine.as_ref(), image, MediaSize::Original)
        {
            // A server that can't thumbnail the page's image may still serve the image itself.
            cover = cover.pixels_fit(&pixels, SurfaceFit::Fill);
        }
        body = body.child(cover);
    }

    let mut text_column = col()
        .grow(1.0)
        .shrink()
        .gap(2.0)
        .child(text(title).font(font::BODY_MD_SEMI).color(t.text_link).truncate().href(&*url));
    if let Some(description) = &preview.description {
        text_column = text_column.child(text(description.as_ref()).font(font::BODY_SM).color(t.text_secondary).wrap().max_lines(2));
    }
    if preview.title.is_some()
        && let Some(site) = &preview.site_name
    {
        text_column = text_column.child(text(site.as_ref()).font(font::BODY_XS).color(t.text_secondary).truncate());
    }

    let (event_id, close_url) = (event_id.clone(), url.clone());
    let footer = row()
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .child(
            el()
                .size(36.0, 36.0)
                .radius(8.0)
                .center()
                .fill(t.bg_canvas)
                .border(1.0, t.separator)
                .child(icon(&icons::LINK, 18.0).color(t.icon_secondary)),
        )
        .child(text_column)
        .child(
            el()
                .key(format!("{event_id}-preview-{index}-open"))
                .role("link")
                .label(format!("Open {close_url}"))
                .href(&*close_url)
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_tertiary_hovered)
                .child(icon(&icons::ARROW_UP_RIGHT, 16.0).color(t.icon_tertiary)),
        )
        .child(
            el()
                .key(format!("{event_id}-preview-{index}-hide"))
                .role("button")
                .label("Hide link previews")
                .help("Hide the link previews of this message")
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .radius(6.0)
                .center()
                .hover_fill(t.bg_tertiary_hovered)
                .child(icon(&icons::CLOSE, 16.0).color(t.icon_secondary))
                .on_press(move |s: &mut State, _: &mut Tx| hide(s, event_id.clone())),
        );
    body.child(footer)
}

/// Hides a message's previews for this session.
fn hide(s: &mut State, event: Arc<str>) {
    let Some(session) = s.session_mut() else { return };
    session.features.url_previews.inner.borrow_mut().hidden.insert(event);
    bump(session);
}

fn set_expanded(s: &mut State, event: Arc<str>, expand: bool) {
    let Some(session) = s.session_mut() else { return };
    {
        let mut cache = session.features.url_previews.inner.borrow_mut();
        if expand {
            cache.expanded.insert(event);
        } else {
            cache.expanded.remove(&event);
        }
    }
    bump(session);
}

/// The per-room "URL previews" switch in the room info panel, with Element's explanation for
/// encrypted rooms.
pub fn room_toggle(s: &State, t: &Theme, room: &RoomView, details: &RoomDetails) -> El {
    let session = s.session();
    if let Some(session) = session {
        session.features.url_previews.ensure_room(s, &room.id);
    }
    let on = session.map(|session| session.features.url_previews.enabled(s, &room.id, details.encrypted)).unwrap_or(false);
    let help = if details.encrypted {
        "Link previews are off by default in encrypted rooms because your homeserver learns every link it previews. Turning them on sends the links in this room to your homeserver."
    } else {
        "Show link previews under messages in this room."
    };
    toggle(t, "room-settings-url-previews", "URL previews", Some(help), on, true, |s, on, _| set_room_enabled(s, on))
}

fn set_room_enabled(s: &mut State, enabled: bool) {
    let Some(session) = s.session_mut() else { return };
    let Some(room) = session.room.as_ref().map(|room| room.id.clone()) else { return };
    {
        let mut cache = session.features.url_previews.inner.borrow_mut();
        cache.rooms.insert(room.clone(), Some(enabled));
        cache.asked.insert(room.clone());
        if enabled {
            clear_negatives(&mut cache);
        }
    }
    bump(session);
    s.send(Command::UrlPreview(PreviewRequest::SetRoomEnabled { room, enabled }));
}
