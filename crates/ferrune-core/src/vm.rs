//! View models: plain, immutable snapshots the UI thread renders.
//!
//! Everything here is built on the engine's Tokio workers from matrix-sdk types, so the UI
//! never touches the SDK, never awaits and never parses HTML. Values are shared behind `Arc`
//! and replaced wholesale on change, which keeps diff application on the UI side O(log n).

use std::{ops::Range, sync::Arc};

use ferrune_call::VideoFeed;
use ferrune_l10n::tr;
use matrix_sdk::ruma::{MxcUri, events::room::MediaSource};
use matrix_sdk_base::crypto::matrix_sdk_qrcode;
use matrix_sdk_ui::timeline::TimelineEventItemId;

use crate::geo::Place;

/// A piece of remote media the UI can ask the engine to fetch. `key` is stable per source
/// and size, so the UI can cache decoded images by it.
#[derive(Clone, Debug)]
pub struct MediaRef {
    key: Arc<str>,
    pub(crate) source: Arc<MediaSource>,
}

impl MediaRef {
    pub(crate) fn new(source: MediaSource) -> Self {
        let key: Arc<str> = match &source {
            MediaSource::Plain(uri) => Arc::from(uri.as_str()),
            MediaSource::Encrypted(file) => Arc::from(file.url.as_str()),
        };
        Self { key, source: Arc::new(source) }
    }

    pub(crate) fn plain(uri: &MxcUri) -> Self {
        Self::new(MediaSource::Plain(uri.to_owned()))
    }

    /// A reference to `mxc` that no engine call will resolve, for UI previews and tests.
    pub fn preview(mxc: &str) -> Self {
        Self::new(MediaSource::Plain(mxc.into()))
    }

    pub fn key(&self) -> &Arc<str> {
        &self.key
    }
}

impl PartialEq for MediaRef {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

/// How large the UI wants a piece of media: a server-side thumbnail of at most this many
/// pixels per side, or the original file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaSize {
    Thumbnail(u32),
    Original,
}

/// A room member, as composer autocomplete offers it.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub user_id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub user_id: Arc<str>,
    pub device_id: Arc<str>,
    pub display_name: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
}

/// One row of the room list.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomSummary {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub avatar: Option<MediaRef>,
    pub is_dm: bool,
    pub is_invite: bool,
    /// A join request was sent and is waiting for an admin.
    pub knocked: bool,
    pub is_space: bool,
    pub encrypted: bool,
    pub favourite: bool,
    pub low_priority: bool,
    pub marked_unread: bool,
    pub has_call: bool,
    pub unread_messages: u64,
    pub unread_mentions: u64,
    pub unread_notifications: u64,
    pub notify: NotifyMode,
    pub latest: Option<LatestPreview>,
}

impl RoomSummary {
    /// Whether the row draws bold with a dot or count, as Element's room list does.
    pub fn is_unread(&self) -> bool {
        self.marked_unread || self.unread_notifications > 0 || self.unread_mentions > 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotifyMode {
    #[default]
    Default,
    AllMessages,
    MentionsAndKeywords,
    Mute,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LatestPreview {
    /// Sender display name, `None` in DMs and for own messages, as Element shows them.
    pub sender: Option<Arc<str>>,
    pub text: Arc<str>,
    pub ts: i64,
    pub failed: bool,
}

/// Room list filters, matching the chips above Element's room list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RoomFilter {
    #[default]
    All,
    Unreads,
    People,
    Rooms,
    Mentions,
    Invites,
    Favourites,
    LowPriority,
}

impl RoomFilter {
    pub const CHIPS: [RoomFilter; 7] = [
        RoomFilter::Unreads,
        RoomFilter::People,
        RoomFilter::Rooms,
        RoomFilter::Mentions,
        RoomFilter::Invites,
        RoomFilter::Favourites,
        RoomFilter::LowPriority,
    ];

    /// What the chip says, in the app's language.
    pub fn label(self) -> &'static str {
        match self {
            RoomFilter::All => tr!(ctx: "room filter", "All"),
            RoomFilter::Unreads => tr!("Unreads"),
            RoomFilter::People => tr!("People"),
            RoomFilter::Rooms => tr!("Rooms"),
            RoomFilter::Mentions => tr!("Mentions"),
            RoomFilter::Invites => tr!("Invites"),
            RoomFilter::Favourites => tr!("Favourites"),
            RoomFilter::LowPriority => tr!("Low priority"),
        }
    }
}

/// The header and composer state of the open room.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomDetails {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub topic: Option<Arc<str>>,
    pub avatar: Option<MediaRef>,
    pub encrypted: bool,
    pub is_dm: bool,
    pub joined_members: u64,
    pub can_send: bool,
    pub can_redact_others: bool,
    pub is_invite: bool,
    /// A join request was sent and is waiting for an admin.
    pub knocked: bool,
    pub inviter: Option<Arc<str>>,
    /// The room was replaced and nobody should talk in it any more.
    pub tombstoned: bool,
    /// The room that replaced this one.
    pub successor: Option<RoomLink>,
    /// The room this one replaced.
    pub predecessor: Option<RoomLink>,
    /// The user left the room or was removed from it.
    pub left: bool,
    pub is_space: bool,
    /// Anyone can join without an invite.
    pub public: bool,
    pub alias: Option<Arc<str>>,
    pub favourite: bool,
    pub low_priority: bool,
    pub notify: NotifyMode,
    /// Messages since the user's read receipt, and those of them that mention the user.
    pub unread_messages: u64,
    pub unread_mentions: u64,
    /// Pinned event IDs, in pin order.
    pub pinned: Box<[Arc<str>]>,
    pub perms: Permissions,
}

/// A room and the servers to join it through, whether or not the user is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomLink {
    pub id: Arc<str>,
    pub via: Box<[Arc<str>]>,
}

/// What the power levels let this user do in the open room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Permissions {
    pub invite: bool,
    pub kick: bool,
    pub ban: bool,
    /// Change the name, topic and avatar.
    pub edit_details: bool,
    pub pin: bool,
    /// Change other users' power levels.
    pub roles: bool,
    /// Replace the room with a newer version.
    pub upgrade: bool,
}

/// Opaque handle naming a timeline event in commands (local echo or remote event).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemKey(pub(crate) TimelineEventItemId);

impl ItemKey {
    /// A key that names no real event, for UI previews and tests.
    pub fn preview(id: &str) -> Self {
        Self(TimelineEventItemId::TransactionId(id.into()))
    }
}

#[derive(Clone, Debug)]
pub enum TimelineRow {
    DateDivider { ts: i64 },
    /// The SDK's own read marker, not to be drawn: it moves as soon as messages are marked, and
    /// lands too late where messages were missing and get filled in. The unread messages begin
    /// after the event [`Event::ReadMarker`](crate::Event::ReadMarker) names.
    ReadMarker,
    Start,
    Event(Box<EventRow>),
}

#[derive(Clone, Debug)]
pub struct EventRow {
    /// Stable across updates of the same item; use as the row key.
    pub id: Arc<str>,
    pub item: ItemKey,
    pub event_id: Option<Arc<str>>,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub sender_avatar: Option<MediaRef>,
    pub own: bool,
    pub ts: i64,
    pub content: Content,
    pub reply: Option<ReplyPreview>,
    pub thread: Option<ThreadInfo>,
    pub reactions: Box<[Reaction]>,
    /// Users whose latest read receipt is on this event, most recent first.
    pub receipts: Arc<[ReadReceipt]>,
    pub edited: bool,
    pub send: SendState,
    pub shield: Shield,
    pub editable: bool,
    pub can_reply: bool,
}

impl EventRow {
    /// State and membership events draw as small centred lines, not message bubbles.
    pub fn is_message(&self) -> bool {
        !matches!(self.content, Content::State { .. })
    }
}

#[derive(Clone, Debug)]
pub enum Content {
    Text { kind: TextKind, body: RichText, only_emoji: bool },
    Image(Media),
    Video(Media),
    Audio(Media),
    File(Media),
    Sticker(Media),
    Location(Location),
    LiveLocation(LiveLocation),
    Poll(Poll),
    Redacted,
    Undecryptable { reason: &'static str },
    /// A room state change, such as a membership or profile change.
    State { kind: StateKind, text: Arc<str> },
    Call(Arc<str>),
    Unsupported(Arc<str>),
}

impl Content {
    /// One line used for reply quotes, room list previews and notifications.
    pub fn summary(&self) -> Arc<str> {
        match self {
            Content::Text { body, kind: TextKind::Emote, .. } => format!("* {}", body.plain()).into(),
            Content::Text { body, .. } => body.plain().into(),
            Content::Image(m) => caption_or(m, tr!("Image")),
            Content::Video(m) => caption_or(m, tr!("Video")),
            Content::Audio(m) => caption_or(m, if m.voice.is_some() { tr!("Voice message") } else { tr!("Audio") }),
            Content::File(m) => caption_or(m, tr!("File")),
            Content::Sticker(m) => caption_or(m, tr!("Sticker")),
            Content::Location(l) => l.description.clone().unwrap_or_else(|| tr!("Shared location").into()),
            Content::LiveLocation(_) => tr!("Live location").into(),
            Content::Poll(poll) => tr!("Poll: {question}", question = poll.question).into(),
            Content::Redacted => tr!("Message deleted").into(),
            Content::Undecryptable { .. } => tr!("Unable to decrypt message").into(),
            Content::State { text, .. } | Content::Call(text) | Content::Unsupported(text) => text.clone(),
        }
    }
}

/// A poll on the timeline, as the card renders it.
#[derive(Clone, Debug)]
pub struct Poll {
    pub question: Arc<str>,
    pub answers: Box<[PollAnswer]>,
    /// Selections cast across every answer.
    pub total_votes: u32,
    /// Voters see the results before the poll ends.
    pub disclosed: bool,
    pub max_selections: u32,
    pub ended: bool,
    /// This user may end the poll: it is their own, or they can redact others' events.
    pub can_end: bool,
    /// This user may edit the poll: it is their own, still open and nobody has voted.
    pub can_edit: bool,
}

/// One answer of a poll, with its current standing.
#[derive(Clone, Debug)]
pub struct PollAnswer {
    /// Identifies the answer in responses; stable across edits.
    pub id: Arc<str>,
    pub text: Arc<str>,
    pub votes: u32,
    pub mine: bool,
    /// Among the most-voted answers once the poll has ended.
    pub winner: bool,
}

/// What a [`Content::State`] row reports, so the UI can hide membership and profile changes
/// without reading their text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateKind {
    /// Someone joined, left, was invited, removed or banned.
    Membership,
    Avatar,
    DisplayName,
    /// Any other room state change, always shown.
    Other,
}

fn caption_or(media: &Media, fallback: &str) -> Arc<str> {
    media.caption.as_ref().map_or_else(|| Arc::from(fallback), |c| c.plain().into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Text,
    Emote,
    Notice,
}

#[derive(Clone, Debug)]
pub struct Media {
    pub name: Arc<str>,
    pub source: MediaRef,
    pub thumbnail: Option<MediaRef>,
    pub mime: Option<Arc<str>>,
    pub size: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    /// Set for voice messages: their loudness over time, from 0 to 1; empty if not sent.
    pub voice: Option<Arc<[f32]>>,
    pub caption: Option<RichText>,
}

/// A place someone shared (`m.location`).
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// `None` when the event names no valid place, which leaves only `body` to show.
    pub place: Option<Place>,
    pub body: Arc<str>,
    pub description: Option<Arc<str>>,
    /// Where the sender was, rather than a pin they dropped.
    pub own: bool,
    /// When the sender was there, in milliseconds since the epoch.
    pub ts: Option<i64>,
}

/// Someone's live location: the latest position they sent, updated in place.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveLocation {
    /// `None` until the first position arrives.
    pub place: Option<Place>,
    pub description: Option<Arc<str>>,
    /// When the latest position was taken, in milliseconds since the epoch.
    pub updated: Option<i64>,
    /// Not stopped; [`Self::is_live`] also looks at the clock.
    pub live: bool,
    /// When it ends by itself.
    pub until: i64,
}

impl LiveLocation {
    pub fn is_live(&self, now: i64) -> bool {
        self.live && now < self.until
    }
}

#[derive(Clone, Debug)]
pub struct ReplyPreview {
    pub event_id: Arc<str>,
    pub sender_name: Option<Arc<str>>,
    pub sender_avatar: Option<MediaRef>,
    pub text: Option<Arc<str>>,
}

#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub replies: u32,
    pub latest: Option<Arc<str>>,
}

#[derive(Clone, Debug)]
pub struct Reaction {
    pub key: Arc<str>,
    pub count: u32,
    pub mine: bool,
    pub senders: Box<[Arc<str>]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadReceipt {
    pub user: Arc<str>,
    /// When the receipt was sent, in milliseconds since the epoch; servers may omit it.
    pub ts: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendState {
    Remote,
    Sending,
    /// A file on its way to the server; the units only mean something as a fraction.
    Uploading { sent: u64, total: u64 },
    /// `reason` is the send queue's error, shown when hovering the failure.
    Failed { recoverable: bool, reason: Arc<str> },
    Sent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shield {
    None,
    Grey(&'static str),
    Red(&'static str),
}

/// Formatted message text, flattened from sanitized HTML into blocks of styled runs.
#[derive(Clone, Debug, Default)]
pub struct RichText {
    pub blocks: Box<[Block]>,
}

impl RichText {
    pub fn plain_text(text: &str) -> Self {
        Self { blocks: Box::new([Block::Paragraph(Inline::linkified(text))]) }
    }

    /// The text without formatting, blocks joined by newlines.
    pub fn plain(&self) -> String {
        let mut out = String::new();
        for block in &*self.blocks {
            block.push_plain(&mut out);
        }
        out.truncate(out.trim_end().len());
        out
    }
}

#[derive(Clone, Debug)]
pub enum Block {
    Paragraph(Inline),
    Heading(u8, Inline),
    Quote(Box<[Block]>),
    Code { language: Option<Arc<str>>, text: Arc<str> },
    /// `start` is `None` for bullet lists.
    List { start: Option<u64>, items: Box<[Box<[Block]>]> },
    Rule,
}

impl Block {
    fn push_plain(&self, out: &mut String) {
        match self {
            Block::Paragraph(inline) | Block::Heading(_, inline) => {
                out.push_str(&inline.text);
                out.push('\n');
            }
            Block::Quote(blocks) => blocks.iter().for_each(|b| b.push_plain(out)),
            Block::Code { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            Block::List { items, .. } => {
                items.iter().flat_map(|item| item.iter()).for_each(|b| b.push_plain(out));
            }
            Block::Rule => {}
        }
    }
}

/// A run of text with styled byte ranges (UTF-8 offsets into `text`).
#[derive(Clone, Debug, Default)]
pub struct Inline {
    pub text: Arc<str>,
    pub spans: Box<[StyleSpan]>,
}

impl Inline {
    /// Plain text with bare URLs turned into links.
    pub fn linkified(text: &str) -> Self {
        let mut finder = linkify::LinkFinder::new();
        finder.kinds(&[linkify::LinkKind::Url]);
        let spans = finder
            .links(text)
            .map(|link| StyleSpan {
                range: link.start() as u32..link.end() as u32,
                style: InlineStyle::Link(Arc::from(link.as_str())),
            })
            .collect();
        Self { text: Arc::from(text), spans }
    }
}

#[derive(Clone, Debug)]
pub struct StyleSpan {
    pub range: Range<u32>,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InlineStyle {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Superscript,
    Subscript,
    Spoiler,
    Color(u32),
    Link(Arc<str>),
    /// A user, room or event pill: the matrix.to / matrix: target.
    Mention(Arc<str>),
}

/// Typing users in the open room.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Typing {
    pub names: Box<[Arc<str>]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pagination {
    #[default]
    Idle,
    Loading,
    ReachedStart,
}

/// What this device knows about its own trust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeviceTrust {
    #[default]
    Unknown,
    Verified,
    Unverified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Recovery {
    #[default]
    Unknown,
    Enabled,
    Disabled,
    /// Secret storage exists but this device lacks some secrets.
    Incomplete,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Security {
    pub trust: DeviceTrust,
    pub recovery: Recovery,
    pub backup_enabled: bool,
    /// Another verified device of ours exists to verify against.
    pub has_other_devices: bool,
}

/// An interactive verification in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Verification {
    pub peer: VerificationPeer,
    pub stage: VerificationStage,
}

/// Who we are verifying with.
#[derive(Clone, Debug, PartialEq)]
pub struct VerificationPeer {
    pub user: Arc<str>,
    pub name: Arc<str>,
    /// Another device of our own account, not another user.
    pub own: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VerificationStage {
    /// They asked to verify; waiting for us to accept.
    Incoming { device: Arc<str>, device_name: Option<Arc<str>> },
    /// We asked; waiting for them to accept.
    Waiting,
    /// Both sides accepted, and there is no choice of method to offer: the emoji come next.
    Ready,
    /// Both sides accepted; either side now picks how to go on.
    Choose {
        /// Our code for them to scan, if they can.
        code: Option<QrCode>,
        /// They can show a code for us to scan.
        scan: bool,
        emoji: bool,
    },
    /// We are looking for their code. They can still pick a method meanwhile.
    Scanning {
        camera: ScanCamera,
        /// What was wrong with the last code or picture.
        hint: Option<Arc<str>>,
    },
    /// They scanned our code: ask whether they see the green shield.
    Scanned,
    /// We scanned their code, so we show the green shield; waiting for them to confirm it.
    Reciprocated,
    /// Compare these emoji with the other side.
    Emoji(Box<[(Arc<str>, Arc<str>)]>),
    /// We confirmed; waiting for them to.
    Confirming,
    Done,
    Cancelled(Arc<str>),
}

/// The camera while scanning a verification code.
#[derive(Clone, Debug, PartialEq)]
pub enum ScanCamera {
    Starting,
    Live(VideoFeed),
    /// No camera, no permission, or it failed; a picture of the code still works.
    Failed(Arc<str>),
}

/// A QR code's modules, without the quiet zone.
#[derive(Clone, Debug, PartialEq)]
pub struct QrCode {
    width: usize,
    dark: Arc<[bool]>,
}

impl QrCode {
    /// A code holding `data`, for UI previews and tests.
    pub fn preview(data: &[u8]) -> Self {
        matrix_sdk_qrcode::qrcode::QrCode::new(data).expect("data fits a QR code").into()
    }

    /// Modules per side.
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.width + x]
    }
}

impl From<matrix_sdk_qrcode::qrcode::QrCode> for QrCode {
    fn from(code: matrix_sdk_qrcode::qrcode::QrCode) -> Self {
        let width = code.width();
        let dark = code.into_colors().into_iter().map(|c| c == matrix_sdk_qrcode::qrcode::Color::Dark).collect();
        Self { width, dark }
    }
}
