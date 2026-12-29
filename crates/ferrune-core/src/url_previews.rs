//! Link previews, fetched through the homeserver.
//!
//! The homeserver fetches the page and answers with OpenGraph-like data (with `og:image` an
//! MXC URI and `matrix:image:size` its size in bytes), so the client never contacts the site
//! itself. Answers, negative ones included, are cached in memory and identical concurrent
//! requests share one fetch.
//!
//! Element's privacy rule applies: in an encrypted room previews are off unless the user opted
//! in for that room, because the server learns every link it previews. The per-room choice is
//! Element's room account data `org.matrix.room.preview_urls` (`{"disable": bool}`).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex},
};

use ferrune_l10n::msg;
use matrix_sdk::{
    Client, Room,
    ruma::{
        MxcUri,
        api::client::config::get_room_account_data,
        events::{AnyRoomAccountDataEventContent, RoomAccountDataEventType},
        serde::Raw,
    },
};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

use crate::{
    Event,
    engine::Ctx,
    problem::{Problem, problem},
    vm::{Block, Content, Inline, InlineStyle, MediaRef, RichText, TextKind},
};

/// Element's room account data event for a per-room preview choice.
const PREVIEW_URLS_EVENT: &str = "org.matrix.room.preview_urls";
/// Preview answers kept in memory per session, negative ones included.
const CACHE_LIMIT: usize = 256;
/// Previews fetched from the homeserver at once.
const CONCURRENCY: usize = 4;
/// Links previewed per message; the rest are ignored.
const MAX_LINKS: usize = 8;
/// Longest title, description and site name kept from a server's answer.
const MAX_TITLE: usize = 300;
const MAX_DESCRIPTION: usize = 1000;
const MAX_SITE: usize = 100;

/// One link preview card, parsed from the homeserver's OpenGraph answer.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkPreview {
    /// The link the preview belongs to.
    pub url: Arc<str>,
    pub site_name: Option<Arc<str>>,
    pub title: Option<Arc<str>>,
    pub description: Option<Arc<str>>,
    /// `og:image`, an MXC URI.
    pub image: Option<MediaRef>,
    /// `og:image:width` and `og:image:height`, when the server gave both.
    pub image_size: Option<(u32, u32)>,
    /// `matrix:image:size`, the image's size in bytes.
    pub image_bytes: Option<u64>,
}

/// What the UI asks for.
#[derive(Debug)]
pub enum PreviewRequest {
    /// Previews for the links of a message in `room`. The room's policy is checked here too, so
    /// a room that hasn't opted in never sends a link to the server.
    Fetch { room: Arc<str>, links: Box<[Arc<str>]> },
    /// Read the room's `org.matrix.room.preview_urls` account data.
    LoadRoom { room: Arc<str> },
    /// Write the room's `org.matrix.room.preview_urls` account data.
    SetRoomEnabled { room: Arc<str>, enabled: bool },
}

/// What the engine answers.
#[derive(Debug)]
pub enum PreviewUpdate {
    /// Answers for links, in the order asked; `None` means no preview is available.
    Previews(Box<[(Arc<str>, Option<LinkPreview>)]>),
    /// A room's override from account data; `None` means the room has none.
    Room { room: Arc<str>, enabled: Option<bool> },
}

pub(crate) struct UrlPreviews {
    ctx: Arc<Ctx>,
    client: Client,
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    permits: Semaphore,
}

#[derive(Default)]
struct State {
    /// Results by link; `None` is a negative answer.
    cache: HashMap<Arc<str>, Option<LinkPreview>>,
    /// Insertion order of `cache`, for evicting the oldest.
    order: VecDeque<Arc<str>>,
    /// Links being fetched right now, so concurrent requests share one fetch.
    inflight: HashSet<Arc<str>>,
    /// Per-room overrides read from account data; a present `None` means no override.
    rooms: HashMap<Arc<str>, Option<bool>>,
}

impl UrlPreviews {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self {
            ctx,
            client,
            shared: Arc::new(Shared { state: Mutex::new(State::default()), permits: Semaphore::new(CONCURRENCY) }),
        }
    }

    pub fn handle(&mut self, request: PreviewRequest) {
        match request {
            PreviewRequest::Fetch { room, links } => self.fetch(room, links.into_vec()),
            PreviewRequest::LoadRoom { room } => self.load_room(room),
            PreviewRequest::SetRoomEnabled { room, enabled } => self.set_room_enabled(room, enabled),
        }
    }

    /// Answers cached links at once and fetches the rest.
    fn fetch(&self, room: Arc<str>, links: Vec<Arc<str>>) {
        let mut cached = Vec::new();
        let mut missing = Vec::new();
        {
            let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            for link in links.iter() {
                match state.cache.get(link) {
                    Some(preview) => cached.push((link.clone(), preview.clone())),
                    None => missing.push(link.clone()),
                }
            }
        }
        if !cached.is_empty() {
            self.ctx.emit(Event::UrlPreview(PreviewUpdate::Previews(cached.into_boxed_slice())));
        }
        for link in missing {
            let (ctx, client, shared) = (self.ctx.clone(), self.client.clone(), self.shared.clone());
            let room = room.clone();
            self.ctx.tasks().spawn(async move { fetch_one(ctx, client, shared, room, link).await });
        }
    }

    fn load_room(&self, room: Arc<str>) {
        let (ctx, client, shared) = (self.ctx.clone(), self.client.clone(), self.shared.clone());
        self.ctx.tasks().spawn(async move {
            let enabled = match client.get_room(&crate::engine::room_id(&room)) {
                Some(room) => room_override(&shared, &room).await,
                None => None,
            };
            ctx.emit(Event::UrlPreview(PreviewUpdate::Room { room, enabled }));
        });
    }

    fn set_room_enabled(&self, room: Arc<str>, enabled: bool) {
        let previous = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let previous = state.rooms.get(&room).copied();
            // Set before the write finishes, so a fetch asked for right after the toggle sees it.
            state.rooms.insert(room.clone(), Some(enabled));
            previous
        };
        let (ctx, client, shared) = (self.ctx.clone(), self.client.clone(), self.shared.clone());
        self.ctx.tasks().spawn(async move {
            let Some(room_obj) = client.get_room(&crate::engine::room_id(&room)) else {
                ctx.error(msg!("Couldn't update link previews"), problem!(tr!("unknown room")));
                return;
            };
            let content = Raw::new(&json!({ "disable": !enabled }))
                .map(|raw| raw.cast_unchecked::<AnyRoomAccountDataEventContent>())
                .map_err(Problem::from);
            let result = match content {
                Ok(content) => {
                    room_obj.set_account_data_raw(RoomAccountDataEventType::from(PREVIEW_URLS_EVENT), content).await.map_err(Problem::from)
                }
                Err(err) => Err(err),
            };
            match result {
                Ok(_) => ctx.emit(Event::UrlPreview(PreviewUpdate::Room { room, enabled: Some(enabled) })),
                Err(err) => {
                    ctx.error(msg!("Couldn't update link previews"), err);
                    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    match previous {
                        Some(previous) => state.rooms.insert(room.clone(), previous),
                        None => state.rooms.remove(&room),
                    };
                    drop(state);
                    ctx.emit(Event::UrlPreview(PreviewUpdate::Room { room, enabled: previous.flatten() }));
                }
            }
        });
    }
}

/// Fetches one link if its room allows previews and no other task is fetching it.
async fn fetch_one(ctx: Arc<Ctx>, client: Client, shared: Arc<Shared>, room: Arc<str>, link: Arc<str>) {
    let Some(room_obj) = client.get_room(&crate::engine::room_id(&room)) else {
        ctx.emit(Event::UrlPreview(PreviewUpdate::Previews(Box::new([(link, None)]))));
        return;
    };
    let override_ = room_override(&shared, &room_obj).await;
    let encrypted = room_obj.encryption_state().is_encrypted();
    if !room_allows(encrypted, override_) {
        // Not cached: another room or a later opt-in may ask for this link.
        ctx.emit(Event::UrlPreview(PreviewUpdate::Previews(Box::new([(link, None)]))));
        return;
    }
    {
        let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.cache.contains_key(&link) || !state.inflight.insert(link.clone()) {
            return;
        }
    }
    let answer = {
        let _permit = shared.permits.acquire().await.ok();
        match client.media().get_media_preview(&link, None).await {
            Ok(data) => Some(data.and_then(|raw| parse_preview(&link, raw.get()))),
            Err(err) => {
                tracing::debug!("couldn't preview {link}: {err}");
                // Transport errors aren't cached, so a later try can succeed.
                None
            }
        }
    };
    let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
    state.inflight.remove(&link);
    let preview = match answer {
        Some(preview) => {
            remember(&mut state, link.clone(), preview.clone());
            preview
        }
        None => None,
    };
    drop(state);
    ctx.emit(Event::UrlPreview(PreviewUpdate::Previews(Box::new([(link, preview)]))));
}

/// Whether a room may ask the homeserver for previews: an explicit choice wins, otherwise only
/// unencrypted rooms may.
fn room_allows(encrypted: bool, override_: Option<bool>) -> bool {
    override_.unwrap_or(!encrypted)
}

fn remember(state: &mut State, link: Arc<str>, preview: Option<LinkPreview>) {
    if !state.cache.contains_key(&link) {
        state.order.push_back(link.clone());
    }
    state.cache.insert(link, preview);
    while state.order.len() > CACHE_LIMIT {
        if let Some(old) = state.order.pop_front() {
            state.cache.remove(&old);
        }
    }
}

/// Reads the room's preview override, loading it from account data the first time.
async fn room_override(shared: &Arc<Shared>, room: &Room) -> Option<bool> {
    let id: Arc<str> = Arc::from(room.room_id().as_str());
    if let Some(override_) = shared.state.lock().unwrap_or_else(|e| e.into_inner()).rooms.get(&id) {
        return *override_;
    }
    let override_ = load_override(room).await;
    shared.state.lock().unwrap_or_else(|e| e.into_inner()).rooms.insert(id, override_);
    override_
}

async fn load_override(room: &Room) -> Option<bool> {
    if let Ok(Some(event)) = room.account_data(RoomAccountDataEventType::from(PREVIEW_URLS_EVENT)).await
        && let Some(override_) = parse_room_override(event.json().get())
    {
        return Some(override_);
    }
    // The local store may not have this room's account data yet, so ask the server.
    let client = room.client();
    let user_id = client.user_id()?.to_owned();
    let request = get_room_account_data::v3::Request::new(
        user_id,
        room.room_id().to_owned(),
        RoomAccountDataEventType::from(PREVIEW_URLS_EVENT),
    );
    let response = client.send(request).await.ok()?;
    let value: Value = serde_json::from_str(response.account_data.json().get()).ok()?;
    value.get("disable")?.as_bool().map(|disable| !disable)
}

/// Reads `{"disable": bool}` from `org.matrix.room.preview_urls`; anything else is no override,
/// as Element's `RoomAccountSettingsHandler` treats it.
fn parse_room_override(json: &str) -> Option<bool> {
    let value: Value = serde_json::from_str(json).ok()?;
    let disable = value.get("content")?.get("disable")?.as_bool()?;
    Some(!disable)
}

/// Parses the homeserver's OpenGraph answer into a card, defensively: missing, mistyped or
/// non-MXC fields are dropped rather than failing the preview.
pub fn parse_preview(url: &str, json: &str) -> Option<LinkPreview> {
    let value: Value = serde_json::from_str(json).ok()?;
    let object = value.as_object()?;
    let title = field(object, "og:title").map(|text| clamp(text, MAX_TITLE));
    let description = field(object, "og:description").map(|text| clamp(text, MAX_DESCRIPTION));
    let site_name = field(object, "og:site_name").map(|text| clamp(text, MAX_SITE)).or_else(|| host_of(url).map(Arc::from));
    let image = field(object, "og:image")
        .filter(|uri| <&MxcUri>::from(&**uri).is_valid())
        .map(|uri| MediaRef::preview(&uri));
    if title.is_none() && description.is_none() && image.is_none() {
        return None;
    }
    let width = number(object, "og:image:width").and_then(|n| u32::try_from(n).ok()).filter(|w| *w > 0);
    let height = number(object, "og:image:height").and_then(|n| u32::try_from(n).ok()).filter(|h| *h > 0);
    Some(LinkPreview {
        url: Arc::from(url),
        site_name,
        title,
        description,
        image,
        image_size: width.zip(height),
        image_bytes: number(object, "matrix:image:size"),
    })
}

/// A string field; numbers and the first string of an array are accepted too, since servers
/// vary in what they send.
fn field(map: &Map<String, Value>, key: &str) -> Option<Arc<str>> {
    let text = match map.get(key)? {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        Value::Array(items) => items.iter().find_map(|item| item.as_str()).map(|text| text.trim().to_owned())?,
        _ => return None,
    };
    (!text.is_empty()).then(|| Arc::from(text))
}

/// A non-negative integer field, from a JSON number or a numeric string.
fn number(map: &Map<String, Value>, key: &str) -> Option<u64> {
    let parse = |value: &Value| match value {
        Value::Number(number) => number.as_u64().or_else(|| {
            number.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n.min(u64::MAX as f64) as u64)
        }),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    };
    match map.get(key)? {
        Value::Array(items) => items.iter().find_map(parse),
        value => parse(value),
    }
}

fn host_of(url: &str) -> Option<String> {
    url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_owned))
}

/// Keeps at most `max` characters of a server-supplied string.
fn clamp(text: Arc<str>, max: usize) -> Arc<str> {
    if text.chars().count() <= max {
        return text;
    }
    let end = text.char_indices().nth(max).map_or(text.len(), |(index, _)| index);
    Arc::from(text[..end].trim_end())
}

/// The http(s) links a message shows previews for, in order of appearance: links in code blocks,
/// quotes, inline code and mentions (including `matrix.to` / `matrix:` links) are skipped, as
/// Element's `UrlPreviewGroupViewModel` does. At most [`MAX_LINKS`] are returned.
pub fn preview_links(content: &Content) -> Vec<Arc<str>> {
    let Content::Text { kind, body, .. } = content else { return Vec::new() };
    if matches!(kind, TextKind::Notice) {
        return Vec::new();
    }
    links_in(body)
}

fn links_in(body: &RichText) -> Vec<Arc<str>> {
    let mut links: Vec<Arc<str>> = Vec::new();
    collect_blocks(&body.blocks, &mut links);
    links.truncate(MAX_LINKS);
    links
}

fn collect_blocks(blocks: &[Block], links: &mut Vec<Arc<str>>) {
    for block in blocks {
        match block {
            Block::Paragraph(inline) | Block::Heading(_, inline) => collect_inline(inline, links),
            // Element skips `pre`, `code` and `blockquote` subtrees.
            Block::Code { .. } | Block::Quote(_) | Block::Rule => {}
            Block::List { items, .. } => {
                for item in items {
                    collect_blocks(item, links);
                }
            }
        }
    }
}

fn collect_inline(inline: &Inline, links: &mut Vec<Arc<str>>) {
    let code: Vec<_> = inline
        .spans
        .iter()
        .filter(|span| matches!(span.style, InlineStyle::Code))
        .map(|span| span.range.clone())
        .collect();
    for span in &inline.spans {
        let InlineStyle::Link(url) = &span.style else { continue };
        if code.iter().any(|range| range.start < span.range.end && span.range.start < range.end) {
            continue;
        }
        if !previewable(url) {
            continue;
        }
        let text = inline.text.get(span.range.start as usize..span.range.end as usize).unwrap_or_default();
        if !link_shows_a_url(text, url) {
            continue;
        }
        if !links.iter().any(|seen| seen == url) {
            links.push(url.clone());
        }
    }
}

/// Element skips an anchor whose text is just the bare host (`example.com`) without a path.
fn link_shows_a_url(text: &str, url: &str) -> bool {
    if text.contains('/') {
        return true;
    }
    let Some(host) = url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase)) else { return true };
    !text.trim().to_ascii_lowercase().starts_with(&host)
}

fn previewable(url: &str) -> bool {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else { return false };
    let Some(host) = parsed.host_str() else { return false };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    host != "matrix.to" && !host.ends_with(".matrix.to")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use matrix_sdk::config::SyncSettings;
    use tokio::sync::mpsc;

    fn rich(blocks: Vec<Block>) -> RichText {
        RichText { blocks: blocks.into_boxed_slice() }
    }

    fn para(text: &str, spans: Vec<(&str, u32, u32)>) -> Block {
        Block::Paragraph(Inline {
            text: text.into(),
            spans: spans
                .into_iter()
                .map(|(url, start, end)| crate::vm::StyleSpan {
                    range: start..end,
                    style: InlineStyle::Link(url.into()),
                })
                .collect(),
        })
    }

    #[test]
    fn link_selection_skips_code_quotes_mentions_and_matrix_links() {
        let text = "See https://example.org/a and https://matrix.to/#/#room:example.org and http://example.net/b";
        let body = rich(vec![
            para(text, vec![("https://example.org/a", 4, 23), ("https://matrix.to/#/#room:example.org", 28, 63), ("http://example.net/b", 68, 86)]),
            Block::Quote(Box::new([para("https://quoted.example/", vec![("https://quoted.example/", 0, 22)])])),
            Block::Code { language: None, text: "https://code.example/".into() },
            Block::Paragraph(Inline {
                text: "https://inline-code.example/".into(),
                spans: vec![
                    crate::vm::StyleSpan { range: 0..27, style: InlineStyle::Code },
                    crate::vm::StyleSpan { range: 0..27, style: InlineStyle::Link("https://inline-code.example/".into()) },
                ]
                .into(),
            }),
            Block::Paragraph(Inline {
                text: "Alice".into(),
                spans: vec![crate::vm::StyleSpan { range: 0..5, style: InlineStyle::Mention("https://matrix.to/#/@alice:example.org".into()) }].into(),
            }),
            Block::List {
                start: None,
                items: Box::new([Box::new([para("https://list.example/", vec![("https://list.example/", 0, 20)])])]),
            },
        ]);
        let links = links_in(&body);
        assert_eq!(links.iter().map(|l| l.as_ref()).collect::<Vec<_>>(), vec!["https://example.org/a", "http://example.net/b", "https://list.example/"]);
    }

    #[test]
    fn link_selection_dedupes_and_skips_bare_host_anchors() {
        let body = rich(vec![
            para(
                "example.com and example.com/page and https://example.com/",
                vec![
                    ("https://example.com", 0, 11),
                    ("https://example.com/page", 16, 35),
                    ("https://example.com/", 40, 60),
                    ("https://example.com/", 40, 60),
                ],
            ),
            Block::Paragraph(Inline {
                text: "matrix:r/room:example.org".into(),
                spans: vec![crate::vm::StyleSpan { range: 0..24, style: InlineStyle::Link("matrix:r/room:example.org".into()) }].into(),
            }),
        ]);
        let links = links_in(&body);
        assert_eq!(links.iter().map(|l| l.as_ref()).collect::<Vec<_>>(), vec!["https://example.com/page", "https://example.com/"]);
    }

    #[test]
    fn link_selection_skips_notices_and_other_content() {
        let text = rich(vec![para("https://example.org/", vec![("https://example.org/", 0, 20)])]);
        assert!(preview_links(&Content::Text { kind: TextKind::Notice, body: text.clone(), only_emoji: false }).is_empty());
        assert_eq!(preview_links(&Content::Text { kind: TextKind::Text, body: text, only_emoji: false }).len(), 1);
        assert!(preview_links(&Content::Redacted).is_empty());
    }

    #[test]
    fn open_graph_parsing_is_defensive() {
        let preview = parse_preview(
            "https://example.org/article",
            r#"{
                "og:title": "  A simple site  ",
                "og:description": ["First description", "Second"],
                "og:site_name": "Example",
                "og:image": "mxc://example.org/image",
                "og:image:width": "640",
                "og:image:height": 480,
                "matrix:image:size": 12345,
                "og:type": "article"
            }"#,
        )
        .expect("a preview");
        assert_eq!(preview.url.as_ref(), "https://example.org/article");
        assert_eq!(preview.title.as_deref(), Some("A simple site"));
        assert_eq!(preview.description.as_deref(), Some("First description"));
        assert_eq!(preview.site_name.as_deref(), Some("Example"));
        assert_eq!(preview.image.as_ref().map(|image| image.key().as_ref()), Some("mxc://example.org/image"));
        assert_eq!(preview.image_size, Some((640, 480)));
        assert_eq!(preview.image_bytes, Some(12345));
    }

    #[test]
    fn open_graph_parsing_drops_bad_fields_and_requires_content() {
        // A non-MXC image is dropped; the host stands in for a missing site name.
        let preview = parse_preview(
            "https://www.example.org/a",
            r#"{"og:title": "Title", "og:image": "https://example.org/image.png", "og:image:width": -1, "og:image:height": 10}"#,
        )
        .expect("a preview");
        assert!(preview.image.is_none());
        assert_eq!(preview.image_size, None);
        assert_eq!(preview.site_name.as_deref(), Some("www.example.org"));
        assert_eq!(preview.image_bytes, None);

        assert!(parse_preview("https://example.org/", r#"{"og:type": "website"}"#).is_none());
        assert!(parse_preview("https://example.org/", "null").is_none());
        assert!(parse_preview("https://example.org/", "not json").is_none());
        assert!(parse_preview("https://example.org/", r#""a string""#).is_none());
    }

    #[test]
    fn open_graph_parsing_clamps_long_text() {
        let long = "a".repeat(2000);
        let preview = parse_preview("https://example.org/", &json!({ "og:title": long, "og:description": "b".repeat(2000) }).to_string()).expect("preview");
        assert_eq!(preview.title.as_ref().map(|t| t.chars().count()), Some(MAX_TITLE));
        assert_eq!(preview.description.as_ref().map(|t| t.chars().count()), Some(MAX_DESCRIPTION));
    }

    #[test]
    fn room_policy_allows_unencrypted_by_default_and_encrypted_only_when_enabled() {
        assert!(room_allows(false, None));
        assert!(room_allows(false, Some(true)));
        assert!(!room_allows(false, Some(false)));
        assert!(!room_allows(true, None));
        assert!(room_allows(true, Some(true)));
        assert!(!room_allows(true, Some(false)));
    }

    #[test]
    fn room_override_reads_element_account_data() {
        assert_eq!(parse_room_override(r#"{"type":"org.matrix.room.preview_urls","content":{"disable":true}}"#), Some(false));
        assert_eq!(parse_room_override(r#"{"content":{"disable":false}}"#), Some(true));
        assert_eq!(parse_room_override(r#"{"content":{"disable":"yes"}}"#), None);
        assert_eq!(parse_room_override(r#"{"content":{}}"#), None);
    }

    /// A tiny homeserver answering login, one sync and preview requests, recording what it saw.
    struct Mock {
        url: String,
        log: Arc<Mutex<Vec<(String, String, String)>>>,
        answers: Arc<Mutex<HashMap<String, String>>>,
        delay: Arc<Mutex<Duration>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Mock {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
            let addr: SocketAddr = listener.local_addr().expect("addr");
            let log: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
            let answers: Arc<Mutex<HashMap<String, String>>> = Arc::default();
            let delay: Arc<Mutex<Duration>> = Arc::default();
            let stop = Arc::new(AtomicBool::new(false));
            let (log2, answers2, delay2, stop2) = (log.clone(), answers.clone(), delay.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let (log, answers, delay) = (log2.clone(), answers2.clone(), delay2.clone());
                    std::thread::spawn(move || serve(stream, &log, &answers, &delay));
                }
            });
            Self { url: format!("http://{addr}"), log, answers, delay, stop, thread: Some(thread) }
        }

        fn answer(&self, url: &str, body: &str) {
            self.answers.lock().unwrap_or_else(|e| e.into_inner()).insert(url.to_owned(), body.to_owned());
        }

        fn delay(&self, delay: Duration) {
            *self.delay.lock().unwrap_or_else(|e| e.into_inner()) = delay;
        }

        fn preview_requests(&self) -> Vec<String> {
            self.log.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(_, path, _)| path.ends_with("/preview_url")).map(|(_, _, body)| body.clone()).collect()
        }

        fn requests(&self) -> Vec<(String, String, String)> {
            self.log.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(self.url.trim_start_matches("http://"));
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn serve(stream: TcpStream, log: &Mutex<Vec<(String, String, String)>>, answers: &Mutex<HashMap<String, String>>, delay: &Mutex<Duration>) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut stream = stream;
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            }
            if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let target = parts.next().unwrap_or_default().to_owned();
        let content_length: usize = lines
            .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
            .unwrap_or(0);
        let mut body = buffer[header_end..].to_vec();
        while body.len() < content_length {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => body.extend_from_slice(&chunk[..n]),
            }
        }
        body.truncate(content_length);
        let body = String::from_utf8_lossy(&body).into_owned();
        let (path, query) = target.split_once('?').map_or((target.as_str(), ""), |(path, query)| (path, query));
        log.lock().unwrap_or_else(|e| e.into_inner()).push((method.clone(), path.to_owned(), body.clone()));

        let (status, reply) = if path == "/_matrix/client/versions" {
            (200, r#"{"versions":["v1.11"],"unstable_features":{}}"#.to_owned())
        } else if path == "/_matrix/client/v3/login" {
            (200, r#"{"user_id":"@u:localhost","access_token":"token","device_id":"DEVICE"}"#.to_owned())
        } else if path == "/_matrix/client/v3/sync" {
            (200, sync_body())
        } else if path.ends_with("/preview_url") {
            let url = query.split('&').find_map(|pair| pair.strip_prefix("url=")).map(percent_decode).unwrap_or_default();
            std::thread::sleep(*delay.lock().unwrap_or_else(|e| e.into_inner()));
            let answer = answers.lock().unwrap_or_else(|e| e.into_inner()).get(&url).cloned();
            (200, answer.unwrap_or_else(|| "null".to_owned()))
        } else if method == "PUT" && path.contains("/account_data/") {
            (200, "{}".to_owned())
        } else {
            (404, r#"{"errcode":"M_UNRECOGNIZED","error":"not mocked"}"#.to_owned())
        };
        let response = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    fn percent_decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'%' if i + 2 < bytes.len() => {
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|hex| u8::from_str_radix(hex, 16).ok());
                    match hex {
                        Some(byte) => {
                            out.push(byte);
                            i += 3;
                        }
                        None => {
                            out.push(b'%');
                            i += 1;
                        }
                    }
                }
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                byte => {
                    out.push(byte);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// An encrypted room, and an unencrypted room with previews turned off in its account data.
    fn sync_body() -> String {
        let room = |encrypted: bool, account_data: &str| {
            let encryption = if encrypted {
                r#",{"type":"m.room.encryption","state_key":"","event_id":"$enc","sender":"@u:localhost","origin_server_ts":1,"content":{"algorithm":"m.megolm.v1.aes-sha2"}}"#
            } else {
                ""
            };
            format!(
                r#"{{
                    "state": {{"events": [
                        {{"type":"m.room.create","state_key":"","event_id":"$create","sender":"@u:localhost","origin_server_ts":1,"content":{{"creator":"@u:localhost","room_version":"10"}}}},
                        {{"type":"m.room.member","state_key":"@u:localhost","event_id":"$member","sender":"@u:localhost","origin_server_ts":1,"content":{{"membership":"join","displayname":"U"}}}}
                        {encryption}
                    ]}},
                    "timeline": {{"events": [], "limited": false, "prev_batch": "p1"}},
                    "ephemeral": {{"events": []}},
                    "account_data": {{"events": [{account_data}]}},
                    "summary": {{}},
                    "unread_notifications": {{}}
                }}"#
            )
        };
        let account_data = r#"{"type":"org.matrix.room.preview_urls","content":{"disable":true}}"#;
        format!(
            r#"{{
                "next_batch": "s1",
                "account_data": {{"events": []}},
                "presence": {{"events": []}},
                "rooms": {{
                    "invite": {{}},
                    "leave": {{}},
                    "join": {{
                        "!enc:localhost": {},
                        "!open:localhost": {}
                    }}
                }},
                "to_device": {{"events": []}},
                "device_lists": {{"changed": [], "left": []}},
                "device_one_time_keys_count": {{}}
            }}"#,
            room(true, ""),
            room(false, account_data)
        )
    }

    async fn setup(mock: &Mock) -> (Arc<Ctx>, mpsc::UnboundedReceiver<Event>, Client) {
        crate::init_tls();
        let client = Client::builder().homeserver_url(&mock.url).build().await.expect("client");
        client.matrix_auth().login_username("u", "password").await.expect("login");
        client.sync_once(SyncSettings::default()).await.expect("sync");
        let (tx, rx) = mpsc::unbounded_channel();
        let sink = Arc::new(move |event: Event| {
            tx.send(event).ok();
        });
        (crate::engine::test_ctx(sink), rx, client)
    }

    async fn previews(rx: &mut mpsc::UnboundedReceiver<Event>) -> Box<[(Arc<str>, Option<LinkPreview>)]> {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event in time").expect("channel open");
            if let Event::UrlPreview(PreviewUpdate::Previews(previews)) = event {
                return previews;
            }
        }
    }

    async fn room_update(rx: &mut mpsc::UnboundedReceiver<Event>) -> (Arc<str>, Option<bool>) {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("an event in time").expect("channel open");
            if let Event::UrlPreview(PreviewUpdate::Room { room, enabled }) = event {
                return (room, enabled);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetches_parses_and_negatively_caches_previews() {
        let mock = Mock::start();
        mock.answer("https://example.org/a", r#"{"og:title":"A simple site","og:description":"Brief","og:image":"mxc://example.org/img"}"#);
        let (ctx, mut rx, client) = setup(&mock).await;
        let mut feature = UrlPreviews::start(ctx, client);
        let room: Arc<str> = "!open:localhost".into();

        // The room's account data turned previews off, so nothing is asked of the server.
        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/a".into()]) });
        let answer = previews(&mut rx).await;
        assert!(answer[0].1.is_none());
        assert!(mock.preview_requests().is_empty(), "a room with previews disabled sends no request");

        feature.handle(PreviewRequest::LoadRoom { room: room.clone() });
        assert_eq!(room_update(&mut rx).await, (room.clone(), Some(false)));

        feature.handle(PreviewRequest::SetRoomEnabled { room: room.clone(), enabled: true });
        assert_eq!(room_update(&mut rx).await, (room.clone(), Some(true)));
        assert!(mock.requests().iter().any(|(method, path, body)| method == "PUT"
            && path.ends_with("/account_data/org.matrix.room.preview_urls")
            && body.contains(r#""disable":false"#)));

        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/a".into()]) });
        let answer = previews(&mut rx).await;
        let preview = answer[0].1.clone().expect("a preview");
        assert_eq!(preview.title.as_deref(), Some("A simple site"));
        assert_eq!(preview.image.as_ref().map(|image| image.key().as_ref()), Some("mxc://example.org/img"));
        assert_eq!(mock.preview_requests().len(), 1);

        // Negative answers are cached: a second request is answered without asking again.
        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/missing".into()]) });
        assert!(previews(&mut rx).await[0].1.is_none());
        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/missing".into()]) });
        assert!(previews(&mut rx).await[0].1.is_none());
        assert_eq!(mock.preview_requests().len(), 2, "the second request used the negative cache");

        // Cached answers come back immediately.
        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/a".into()]) });
        assert!(previews(&mut rx).await[0].1.is_some());
        assert_eq!(mock.preview_requests().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_requests_for_one_link_share_one_fetch() {
        let mock = Mock::start();
        mock.answer("https://example.org/slow", r#"{"og:title":"Slow"}"#);
        mock.delay(Duration::from_millis(250));
        let (ctx, mut rx, client) = setup(&mock).await;
        let mut feature = UrlPreviews::start(ctx, client);
        let room: Arc<str> = "!open:localhost".into();
        feature.handle(PreviewRequest::SetRoomEnabled { room: room.clone(), enabled: true });
        let _ = room_update(&mut rx).await;

        for _ in 0..3 {
            feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/slow".into()]) });
        }
        let answer = previews(&mut rx).await;
        assert_eq!(answer[0].1.as_ref().and_then(|p| p.title.as_deref()), Some("Slow"));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(mock.preview_requests().len(), 1, "one fetch serves every concurrent request");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn encrypted_room_sends_no_request_until_opted_in() {
        let mock = Mock::start();
        mock.answer("https://example.org/secret", r#"{"og:title":"Secret"}"#);
        let (ctx, mut rx, client) = setup(&mock).await;
        let mut feature = UrlPreviews::start(ctx, client);
        let room: Arc<str> = "!enc:localhost".into();

        feature.handle(PreviewRequest::LoadRoom { room: room.clone() });
        assert_eq!(room_update(&mut rx).await, (room.clone(), None), "the room has no override");

        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/secret".into()]) });
        assert!(previews(&mut rx).await[0].1.is_none());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(mock.preview_requests().is_empty(), "an encrypted room never previews a link by default");

        feature.handle(PreviewRequest::SetRoomEnabled { room: room.clone(), enabled: true });
        assert_eq!(room_update(&mut rx).await, (room.clone(), Some(true)));
        feature.handle(PreviewRequest::Fetch { room: room.clone(), links: Box::new(["https://example.org/secret".into()]) });
        let answer = previews(&mut rx).await;
        assert_eq!(answer[0].1.as_ref().and_then(|p| p.title.as_deref()), Some("Secret"));
        assert_eq!(mock.preview_requests().len(), 1);
    }

    #[test]
    fn cache_is_bounded_and_evicts_oldest() {
        let mut state = State::default();
        for i in 0..CACHE_LIMIT + 10 {
            remember(&mut state, Arc::from(format!("https://example.org/{i}")), None);
        }
        assert_eq!(state.cache.len(), CACHE_LIMIT);
        assert!(!state.cache.contains_key(&Arc::<str>::from("https://example.org/0")));
        assert!(state.cache.contains_key(&Arc::<str>::from(format!("https://example.org/{}", CACHE_LIMIT + 9))));
    }
}
