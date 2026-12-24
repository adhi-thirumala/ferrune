//! Exporting a room's history to a web page, plain text or JSON.
//!
//! The walk goes back in time but a chat reads forward, so an export takes two passes: the first
//! walks back, spooling each finished message to an unnamed temporary file; the second reads the
//! spool from its end, fetching attachments and writing the export. Memory holds one page of
//! events or one attachment at a time, plus a line for each message that was replied to.
//!
//! Everything is written under a temporary name beside the destination and renamed at the end, so
//! a cancelled or failed export leaves nothing. The work runs on a blocking thread that checks
//! for cancellation around every wait, and closes its files before removing them.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use ferrune_l10n::{date, tr, trn};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use matrix_sdk::{
    Client, Room,
    deserialized_responses::TimelineEvent,
    media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings},
    ruma::{OwnedEventId, OwnedMxcUri, OwnedUserId, events::room::MediaSource},
};
use matrix_sdk_ui::timeline::TimelineItemContent;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::warn;

use super::{
    FileKind, HistoryUpdate, Name, Names, content,
    fold::{Effect, Fold, Item, Poll},
    html_page::Html,
    walk::{Scope, Walker},
};
use crate::{
    Event,
    convert::{convert_content, one_line, room_name},
    engine::Ctx,
    problem::{Problem, problem},
    vm::{Content, Location, Media, RichText, TextKind},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportFormat {
    #[default]
    Html,
    Text,
    Json,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Html => "html",
            ExportFormat::Text => "txt",
            ExportFormat::Json => "json",
        }
    }
}

/// How far back an export goes, from the newest message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportRange {
    Beginning,
    /// This many messages, not counting changes to the room.
    Last(u32),
    /// Back to this event, the oldest one the timeline shows.
    Since(Arc<str>),
}

#[derive(Clone, Debug)]
pub struct ExportOptions {
    pub room: Arc<str>,
    pub format: ExportFormat,
    pub range: ExportRange,
    /// Include attachments up to this many bytes in total.
    pub attachments: Option<u64>,
    /// The file to write, replacing it if it exists. With attachments, the folder to create; if
    /// it exists the export goes beside it, numbered.
    pub destination: PathBuf,
    /// Write times for people in 24-hour time. Plain text stamps always are, to sort well.
    pub hour_24: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportState {
    /// Walking back; this many messages so far.
    Reading { messages: u64 },
    /// Writing the messages, fetching attachments on the way.
    Writing { done: u64, total: u64 },
    Done {
        /// The file or folder written.
        path: PathBuf,
        messages: u64,
        attachments: u64,
        /// Attachments left out: over the size limit, or failing to download.
        skipped: u64,
    },
    Cancelled,
    Failed(String),
}

/// A name for the export of a room called `room`, without an extension, fit for any filesystem.
pub fn export_name(room: &str) -> String {
    file_name(&tr!(
        "{room} - Chat export {date}",
        room = one_line(room),
        date = ZonedDateTime::now().strftime("%Y-%m-%d"),
    ))
}

/// Why an export ended early.
enum Stop {
    Cancelled,
    Failed(Problem),
}

impl From<io::Error> for Stop {
    fn from(err: io::Error) -> Self {
        Self::Failed(err.into())
    }
}

impl From<serde_json::Error> for Stop {
    fn from(err: serde_json::Error) -> Self {
        Self::Failed(err.into())
    }
}

/// Exports `room` until done or the returned guard drops. The session's end waits for the
/// clean-up.
pub(super) fn start(ctx: Arc<Ctx>, room: Room, options: ExportOptions) -> DropGuard {
    let cancel = CancellationToken::new();
    let guard = cancel.clone().drop_guard();
    ctx.tasks().spawn_to_end(async move {
        let exporter = Exporter {
            ctx: ctx.clone(),
            names: Names::new(room.clone()),
            room,
            options,
            runtime: Handle::current(),
            cancel,
            reported: None,
            quotes: HashMap::new(),
        };
        let state = match tokio::task::spawn_blocking(move || exporter.run()).await {
            Ok(Ok(done)) => done,
            Ok(Err(Stop::Cancelled)) => ExportState::Cancelled,
            Ok(Err(Stop::Failed(err))) => {
                warn!("export failed: {}", err.log);
                ExportState::Failed(err.shown)
            }
            Err(err) => ExportState::Failed(err.to_string()),
        };
        ctx.emit(Event::History(HistoryUpdate::Export(state)));
    });
    guard
}

/// What the top of an export says about it.
pub(super) struct About {
    pub room: Arc<str>,
    pub room_id: String,
    pub topic: Option<String>,
    pub by: Arc<str>,
    pub by_id: String,
    pub at: ZonedDateTime,
    pub messages: u64,
    pub clock: Clock,
}

/// How hours and minutes are written, as the timeline does.
#[derive(Clone, Copy, Default)]
pub(super) struct Clock {
    pub hour_24: bool,
}

impl Clock {
    pub fn time(self, at: &ZonedDateTime) -> String {
        date::time(at.time(), self.hour_24)
    }

    pub fn date_time(self, at: &ZonedDateTime) -> String {
        tr!("{date}, {time}", date = date::long(at.date()), time = self.time(at))
    }
}

/// A message or change to the room, ready to write.
pub(super) struct Entry<'a> {
    /// Its place in the export, from 1.
    pub number: u64,
    pub item: &'a Item,
    pub name: Arc<str>,
    pub at: ZonedDateTime,
    pub body: Body,
    pub reply: Option<Quote>,
    /// The start of the thread it is in.
    pub thread: Option<Quote>,
    pub reactions: Vec<(&'a str, Vec<Arc<str>>)>,
    /// The sender's picture, for formats that show it.
    pub avatar: Option<Avatar>,
}

/// A sender's picture: numbered, with its data the first time it is needed.
pub(super) struct Avatar {
    pub number: usize,
    pub data_uri: Option<String>,
}

/// One line about another message.
#[derive(Clone)]
pub(super) struct Quote {
    /// Its place in the export, if it is in it.
    pub number: Option<u64>,
    pub name: Arc<str>,
    pub text: Arc<str>,
}

pub(super) enum Body {
    Text { kind: TextKind, text: RichText, only_emoji: bool },
    File { kind: FileKind, media: Media, saved: Saved },
    Poll(Poll),
    Location(Location),
    /// A change to the room.
    State(Arc<str>),
    /// Something else the timeline shows as a line.
    Note(Arc<str>),
    Undecryptable(String),
    Redacted,
}

/// What became of an attachment.
pub(super) enum Saved {
    /// Beside the export, at this relative path.
    At(String),
    Not(&'static str),
}

impl Body {
    pub fn is_state(&self) -> bool {
        matches!(self, Body::State(_))
    }

    /// The body as plain text, for text exports and for the readable text in JSON.
    pub fn plain(&self, sender: &str) -> String {
        match self {
            Body::Text { kind: TextKind::Emote, text, .. } => format!("* {sender} {}", text.plain()),
            Body::Text { text, .. } => text.plain(),
            Body::File { kind, media, saved } => {
                let name = one_line(&media.name);
                let mut file = match media.size {
                    Some(size) => tr!("{name}, {size}", name, size = file_size(size)),
                    None => name.to_string(),
                };
                if let Saved::Not(why) = saved {
                    file = tr!("{file}. {why}", file, why);
                }
                let mut out = match kind {
                    FileKind::Image => tr!("[Image: {file}]", file),
                    FileKind::Video => tr!("[Video: {file}]", file),
                    FileKind::Audio => tr!("[Audio: {file}]", file),
                    FileKind::File => tr!("[File: {file}]", file),
                };
                if let Saved::At(path) = saved {
                    out.push(' ');
                    out.push_str(path);
                }
                if let Some(caption) = &media.caption {
                    out.push('\n');
                    out.push_str(&caption.plain());
                }
                out
            }
            Body::Poll(poll) => {
                let mut out = tr!("Poll: {question}", question = poll.question);
                for (answer, votes) in &poll.answers {
                    out.push_str("\n- ");
                    match votes {
                        Some(votes) => out.push_str(&trn!("{answer} ({n} vote)", "{answer} ({n} votes)", *votes, answer)),
                        None => out.push_str(answer),
                    }
                }
                if poll.ended {
                    out.push('\n');
                    out.push_str(tr!("The poll has ended."));
                }
                out
            }
            Body::Location(location) => {
                let about = location.description.as_ref().unwrap_or(&location.body);
                match location.place {
                    Some(place) => tr!(
                        "[Location: {latitude}, {longitude}] {about}",
                        latitude = place.latitude(),
                        longitude = place.longitude(),
                        about,
                    ),
                    None => tr!("[Location] {about}", about),
                }
            }
            Body::State(line) | Body::Note(line) => line.to_string(),
            Body::Undecryptable(why) => tr!("[Unable to decrypt: {reason}]", reason = why),
            Body::Redacted => tr!("[Message deleted]").into(),
        }
    }
}

/// Writes one format.
pub(super) trait Sheet {
    fn start(&mut self, out: &mut dyn Write, about: &About) -> io::Result<()>;
    fn entry(&mut self, out: &mut dyn Write, entry: &Entry) -> io::Result<()>;
    fn end(&mut self, out: &mut dyn Write) -> io::Result<()>;
}

struct Exporter {
    ctx: Arc<Ctx>,
    room: Room,
    names: Names,
    options: ExportOptions,
    runtime: Handle,
    cancel: CancellationToken,
    /// When progress was last reported.
    reported: Option<Instant>,
    /// Messages others reply to or thread under; `None` until reached.
    quotes: HashMap<OwnedEventId, Option<Quote>>,
}

impl Exporter {
    fn run(mut self) -> Result<ExportState, Stop> {
        let destination = self.options.destination.clone();
        let parent = destination.parent().ok_or_else(|| Stop::Failed(problem!(tr!("There is no folder to write to."))))?.to_owned();
        self.report(ExportState::Reading { messages: 0 });
        // Names of people who left, too. Without them, their IDs do.
        let room = self.room.clone();
        if let Err(err) = self.wait(room.sync_members())? {
            warn!("exporting without a full member list: {err}");
        }
        let mut spool = Spool::new(tempfile::tempfile_in(&parent)?);
        let messages = self.read(&mut spool)?;

        let mut sheet: Box<dyn Sheet> = match self.options.format {
            ExportFormat::Html => Box::new(Html::default()),
            ExportFormat::Text => Box::new(Text),
            ExportFormat::Json => Box::new(Json::default()),
        };
        // Both temporary names vanish when dropped before they are renamed.
        let hidden = || {
            let mut builder = tempfile::Builder::new();
            builder.prefix(".ferrune-export-");
            builder
        };
        let (path, attachments, skipped) = match self.options.attachments {
            None => {
                let mut file = hidden().tempfile_in(&parent)?;
                self.write(&mut spool, messages, &mut *sheet, file.as_file_mut(), None)?;
                file.persist(&destination).map_err(|err| err.error)?;
                (destination, 0, 0)
            }
            Some(limit) => {
                let folder = hidden().tempdir_in(&parent)?;
                let mut attachments = Attachments::new(folder.path().to_owned(), limit);
                let mut file = File::create(folder.path().join(format!("messages.{}", self.options.format.extension())))?;
                self.write(&mut spool, messages, &mut *sheet, &mut file, Some(&mut attachments))?;
                drop(file);
                let path = free_path(&destination);
                std::fs::rename(folder.path(), &path)?;
                // Moved away, so there is nothing left to remove.
                let _ = folder.keep();
                (path, attachments.saved, attachments.skipped)
            }
        };
        Ok(ExportState::Done { path, messages, attachments, skipped })
    }

    /// Runs `future` here, unless the export is cancelled.
    fn wait<T>(&self, future: impl Future<Output = T>) -> Result<T, Stop> {
        self.runtime.block_on(self.cancel.run_until_cancelled(future)).ok_or(Stop::Cancelled)
    }

    /// Reports progress, at most ten times a second.
    fn report(&mut self, state: ExportState) {
        if self.reported.is_none_or(|at| at.elapsed() > Duration::from_millis(100)) {
            self.reported = Some(Instant::now());
            self.ctx.emit(Event::History(HistoryUpdate::Export(state)));
        }
    }

    /// Walks back over the range, spooling what shows. Returns how many messages there are.
    fn read(&mut self, spool: &mut Spool) -> Result<u64, Stop> {
        let rules = self.room.clone_info().room_version_rules_or_default();
        let mut walker = Walker::new(self.room.clone(), Scope::Everything);
        let mut fold = Fold::default();
        let mut messages = 0;
        while let Some(events) = self.wait(walker.next())?.map_err(|err| Stop::Failed(err.into()))? {
            for event in &events {
                if let Some(mut item) = fold.apply(Effect::of(event, &rules)) {
                    if item.undecryptable.is_some() {
                        item.undecryptable = Some(self.wait(undecryptable(&self.room, event, &item.sender))?.into());
                    }
                    for quoted in [item.reply_to(), item.thread_root()].into_iter().flatten() {
                        self.quotes.entry(quoted).or_default();
                    }
                    messages += u64::from(!item.is_state());
                    spool.push(&item)?;
                }
                let last = match &self.options.range {
                    ExportRange::Beginning => false,
                    ExportRange::Last(count) => messages >= u64::from(*count),
                    ExportRange::Since(oldest) => event.event_id().is_some_and(|id| id.as_str() == &**oldest),
                };
                if last {
                    return Ok(messages);
                }
            }
            self.report(ExportState::Reading { messages });
        }
        Ok(messages)
    }

    /// Writes the spooled messages, oldest first.
    fn write(
        &mut self,
        spool: &mut Spool,
        messages: u64,
        sheet: &mut dyn Sheet,
        file: &mut File,
        mut attachments: Option<&mut Attachments>,
    ) -> Result<(), Stop> {
        let mut out = BufWriter::new(file);
        let own = self.room.own_user_id().to_owned();
        let about = About {
            room: one_line(&room_name(&self.room)),
            room_id: self.room.room_id().to_string(),
            topic: self.room.topic().filter(|topic| !topic.trim().is_empty()),
            by: self.name(&own)?.display,
            by_id: own.to_string(),
            at: ZonedDateTime::now(),
            messages,
            clock: Clock { hour_24: self.options.hour_24 },
        };
        sheet.start(&mut out, &about)?;
        let total = spool.count;
        let mut avatars = HashMap::new();
        spool.rewind()?;
        let mut number = 0;
        while let Some(item) = spool.pop()? {
            if self.cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            number += 1;
            let name = self.name(&item.sender)?;
            let at = zoned(item.ts);
            let mut body = self.body(&item, &name.display)?;
            if let (Body::File { media, saved, .. }, Some(attachments)) = (&mut body, attachments.as_deref_mut()) {
                *saved = self.save(media, &at, attachments)?;
            }
            if let Some(quote) = self.quotes.get_mut(&item.id) {
                *quote = Some(Quote { number: Some(number), name: name.display.clone(), text: quote_text(&body, &name.display) });
            }
            let mut reactions = Vec::with_capacity(item.reactions.len());
            // Newest first in the walk, so the first used comes last.
            for (key, senders) in item.reactions.iter().rev() {
                let mut names = Vec::with_capacity(senders.len());
                for sender in senders.iter().rev() {
                    names.push(self.name(sender)?.display);
                }
                reactions.push((key.as_str(), names));
            }
            let entry = Entry {
                number,
                reply: item.reply_to().map(|id| self.quote(id)).transpose()?,
                thread: item.thread_root().map(|id| self.quote(id)).transpose()?,
                avatar: match (self.options.format, body.is_state()) {
                    (ExportFormat::Html, false) => self.avatar(&item.sender, name.avatar, &mut avatars)?,
                    _ => None,
                },
                item: &item,
                name: name.display,
                at,
                body,
                reactions,
            };
            sheet.entry(&mut out, &entry)?;
            self.report(ExportState::Writing { done: number, total });
        }
        sheet.end(&mut out)?;
        out.flush()?;
        Ok(())
    }

    fn name(&mut self, user: &OwnedUserId) -> Result<Name, Stop> {
        let Self { runtime, cancel, names, .. } = self;
        runtime.block_on(cancel.run_until_cancelled(names.get(user))).ok_or(Stop::Cancelled)
    }

    fn body(&self, item: &Item, name: &str) -> Result<Body, Stop> {
        if item.redacted {
            return Ok(Body::Redacted);
        }
        if let Some(why) = &item.undecryptable {
            return Ok(Body::Undecryptable(why.clone()));
        }
        if let Some(poll) = item.poll() {
            return Ok(Body::Poll(poll));
        }
        let file = |kind, media| Body::File { kind, media, saved: Saved::Not(tr!("Not included in this export.")) };
        Ok(match self.wait(content(&self.room, item, name))? {
            Some(Content::Text { kind, body, only_emoji, .. }) => Body::Text { kind, text: body, only_emoji },
            Some(Content::Image(media) | Content::Sticker(media)) => file(FileKind::Image, media),
            Some(Content::Video(media)) => file(FileKind::Video, media),
            Some(Content::Audio(media)) => file(FileKind::Audio, media),
            Some(Content::File(media)) => file(FileKind::File, media),
            Some(Content::Location(location)) => Body::Location(location),
            Some(Content::State { text, .. }) => Body::State(text),
            Some(Content::Redacted) => Body::Redacted,
            Some(other) => Body::Note(other.summary()),
            None => Body::Note(tr!("Couldn't read this {kind} event", kind = item.kind).into()),
        })
    }

    /// One line about `id`, fetched if it is older than the export.
    fn quote(&mut self, id: OwnedEventId) -> Result<Quote, Stop> {
        if let Some(Some(quote)) = self.quotes.get(&id) {
            return Ok(quote.clone());
        }
        let rules = self.room.clone_info().room_version_rules_or_default();
        let event = self.wait(self.room.load_or_fetch_event(&id, None))?;
        let quote = match event.map(|event| Fold::default().apply(Effect::of(&event, &rules))) {
            Ok(Some(item)) => {
                let name = self.name(&item.sender)?.display;
                let body = self.body(&item, &name)?;
                Quote { number: None, text: quote_text(&body, &name), name }
            }
            _ => Quote { number: None, name: "".into(), text: tr!("An earlier message").into() },
        };
        self.quotes.insert(id, Some(quote.clone()));
        Ok(quote)
    }

    fn avatar(
        &self,
        user: &OwnedUserId,
        picture: Option<OwnedMxcUri>,
        known: &mut HashMap<OwnedUserId, Option<usize>>,
    ) -> Result<Option<Avatar>, Stop> {
        if let Some(number) = known.get(user) {
            return Ok(number.map(|number| Avatar { number, data_uri: None }));
        }
        let data_uri = match picture {
            Some(uri) => {
                let format = MediaFormat::Thumbnail(MediaThumbnailSettings::new(AVATAR.into(), AVATAR.into()));
                let request = MediaRequestParameters { source: MediaSource::Plain(uri), format };
                let bytes = self.wait(self.room.client().media().get_media_content(&request, true).into_future())?;
                bytes.ok().and_then(|bytes| data_uri(&bytes))
            }
            None => None,
        };
        let number = data_uri.is_some().then_some(known.len());
        known.insert(user.clone(), number);
        Ok(number.map(|number| Avatar { number, data_uri }))
    }

    /// Downloads an attachment into the export, if there is room for it.
    fn save(&self, media: &Media, at: &ZonedDateTime, attachments: &mut Attachments) -> Result<Saved, Stop> {
        let full = || Saved::Not(tr!("Left out to keep the export within its size limit."));
        let left = attachments.limit - attachments.used;
        // Only the sender's claim; `download` counts for itself.
        if media.size.is_some_and(|size| size > left) {
            attachments.skipped += 1;
            return Ok(full());
        }
        let bytes = match self.wait(download(&self.room.client(), media, left))? {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                attachments.skipped += 1;
                return Ok(full());
            }
            Err(err) => {
                warn!("exporting without an attachment: {err}");
                attachments.skipped += 1;
                return Ok(Saved::Not(tr!("Couldn't be downloaded.")));
            }
        };
        let name = attachments.name(media, at);
        std::fs::create_dir_all(attachments.folder.join(ATTACHMENTS))?;
        std::fs::write(attachments.folder.join(ATTACHMENTS).join(&name), &bytes)?;
        attachments.used += bytes.len() as u64;
        attachments.saved += 1;
        Ok(Saved::At(format!("{ATTACHMENTS}/{name}")))
    }
}

/// An attachment's file, or `None` once it turns out to be over `limit` bytes. Reads the media
/// cache but doesn't fill it, which would push out what the timeline shows.
async fn download(client: &Client, media: &Media, limit: u64) -> Result<Option<Vec<u8>>, matrix_sdk::Error> {
    let request = MediaRequestParameters { source: (*media.source.source).clone(), format: MediaFormat::File };
    let within = |bytes: Vec<u8>| Some(bytes).filter(|bytes| bytes.len() as u64 <= limit);
    let library = client.media();
    if let Some(bytes) = library.get_cached_media_content(&request).await? {
        return Ok(within(bytes));
    }
    let mut fetch = library.get_media_content(&request, false);
    let mut progress = fetch.subscribe_to_recv_progress();
    let mut fetch = fetch.into_future();
    loop {
        tokio::select! {
            bytes = &mut fetch => return Ok(within(bytes?)),
            Some(progress) = progress.next() => {
                if progress.current as u64 > limit {
                    return Ok(None);
                }
            }
        }
    }
}

/// Pixels per side of the avatars in a page: 32pt at twice the density.
const AVATAR: u32 = 64;
/// Bigger pictures would bloat the page.
const AVATAR_BYTES: usize = 64 * 1024;
/// The folder of an export its attachments are in.
const ATTACHMENTS: &str = "attachments";

/// A small picture as a `data:` URI, typed by its contents rather than by what its server says.
fn data_uri(bytes: &[u8]) -> Option<String> {
    let mime = match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        _ => return None,
    };
    (bytes.len() <= AVATAR_BYTES)
        .then(|| format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)))
}

/// Why `event` can't be read, as the timeline says it.
async fn undecryptable(room: &Room, event: &TimelineEvent, sender: &OwnedUserId) -> &'static str {
    let content = TimelineItemContent::from_event(room, event.clone()).await;
    match content.map(|content| convert_content(&content, sender, &matrix_sdk_ui::timeline::TimelineDetails::Unavailable)) {
        Some(Content::Undecryptable { reason, .. }) => reason,
        _ => tr!("This message couldn't be decrypted"),
    }
}

fn quote_text(body: &Body, sender: &str) -> Arc<str> {
    one_line(&match body {
        Body::File { media: Media { caption: Some(caption), .. }, .. } => caption.plain(),
        Body::File { media, .. } => media.name.to_string(),
        body => body.plain(sender),
    })
}

fn zoned(ms: i64) -> ZonedDateTime {
    Timestamp::from_millisecond(ms).unwrap_or(Timestamp::UNIX_EPOCH).to_zoned_datetime(TimeZone::system())
}

/// "1.4 MB".
pub fn file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return tr!("{size} B", size = bytes);
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < 3 {
        value /= 1024.0;
        unit += 1;
    }
    let size = format_args!("{value:.1}");
    match unit {
        0 => tr!("{size} KB", size),
        1 => tr!("{size} MB", size),
        2 => tr!("{size} GB", size),
        _ => tr!("{size} TB", size),
    }
}

/// Finished messages on disk, written newest first and read oldest first: each one's JSON,
/// then its length.
struct Spool {
    file: BufWriter<File>,
    end: u64,
    count: u64,
}

impl Spool {
    fn new(file: File) -> Self {
        Self { file: BufWriter::new(file), end: 0, count: 0 }
    }

    fn push(&mut self, item: &Item) -> Result<(), Stop> {
        let json = serde_json::to_vec(item)?;
        let length = u32::try_from(json.len()).map_err(|_| Stop::Failed(problem!(tr!("An event is too big to export."))))?;
        self.file.write_all(&json)?;
        self.file.write_all(&length.to_le_bytes())?;
        self.end += u64::from(length) + 4;
        self.count += 1;
        Ok(())
    }

    fn rewind(&mut self) -> io::Result<()> {
        self.file.flush()
    }

    fn pop(&mut self) -> Result<Option<Item>, Stop> {
        if self.end == 0 {
            return Ok(None);
        }
        let file = self.file.get_mut();
        let mut length = [0; 4];
        file.seek(SeekFrom::Start(self.end - 4))?;
        file.read_exact(&mut length)?;
        let length = u32::from_le_bytes(length);
        self.end -= u64::from(length) + 4;
        let mut json = vec![0; length as usize];
        file.seek(SeekFrom::Start(self.end))?;
        file.read_exact(&mut json)?;
        Ok(Some(serde_json::from_slice(&json)?))
    }
}

/// The attachments written so far.
struct Attachments {
    folder: PathBuf,
    limit: u64,
    used: u64,
    saved: u64,
    skipped: u64,
    /// Names in use, lowercased since some filesystems ignore case.
    names: HashSet<String>,
}

impl Attachments {
    fn new(folder: PathBuf, limit: u64) -> Self {
        Self { folder, limit, used: 0, saved: 0, skipped: 0, names: HashSet::new() }
    }

    /// A free file name for an attachment sent `at`. Starting with the time keeps the folder in
    /// order, and no name special to the system.
    fn name(&mut self, media: &Media, at: &ZonedDateTime) -> String {
        let mut name = file_name(&format!("{} {}", at.strftime("%Y-%m-%d %H-%M-%S"), media.name));
        if Path::new(&name).extension().is_none()
            && let Some(extension) = media.mime.as_deref().and_then(mime_guess::get_mime_extensions_str).and_then(|e| e.first())
        {
            name.push('.');
            name.push_str(extension);
        }
        let mut free = name.clone();
        let mut copy = 1;
        while !self.names.insert(free.to_lowercase()) {
            copy += 1;
            free = numbered(&name, copy);
        }
        free
    }
}

/// `name` made safe for any filesystem: one component, without separators, reserved or
/// invisible characters, and short enough.
fn file_name(name: &str) -> String {
    /// Filesystems take 255 bytes; leaves room for a number and an extension.
    const MAX: usize = 180;
    let safe: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            // Direction overrides can make "exe.png" out of "gnp.exe".
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}' | '\u{FEFF}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let safe = safe.trim_matches([' ', '.']);
    let (stem, extension) = match safe.rsplit_once('.') {
        Some((stem, extension)) if extension.len() <= 16 => (stem, Some(extension)),
        _ => (safe, None),
    };
    let mut out = stem[..stem.floor_char_boundary(MAX)].to_owned();
    if let Some(extension) = extension {
        out.push('.');
        out.push_str(extension);
    }
    out
}

/// "photo (2).png".
fn numbered(name: &str, number: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{stem} ({number}).{extension}"),
        None => format!("{name} ({number})"),
    }
}

/// `path`, or the first numbered variant of it that doesn't exist.
fn free_path(path: &Path) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut free = path.to_owned();
    let mut copy = 1;
    while free.symlink_metadata().is_ok() {
        copy += 1;
        free = path.with_file_name(format!("{name} ({copy})"));
    }
    free
}

/// A line per message, with the rest of longer ones indented so that no message can pass for
/// several.
struct Text;

impl Sheet for Text {
    fn start(&mut self, out: &mut dyn Write, about: &About) -> io::Result<()> {
        writeln!(out, "{}", about.room)?;
        if let Some(topic) = &about.topic {
            writeln!(out, "{}", tr!("Topic: {topic}", topic = topic.trim().replace('\n', "\n    ")))?;
        }
        let at = about.clock.date_time(&about.at);
        let exported = trn!(
            "Exported by {name} ({user}) on {date}. Messages: {n}.",
            "Exported by {name} ({user}) on {date}. Messages: {n}.",
            about.messages,
            name = about.by,
            user = about.by_id,
            date = at,
        );
        writeln!(out, "{exported}\n")
    }

    fn entry(&mut self, out: &mut dyn Write, entry: &Entry) -> io::Result<()> {
        write!(out, "[{}] ", entry.at.strftime("%Y-%m-%d %H:%M:%S"))?;
        let body = entry.body.plain(&entry.name);
        let mut lines = body.lines();
        let first = lines.next().unwrap_or_default();
        match &entry.body {
            Body::State(_) | Body::Text { kind: TextKind::Emote, .. } => write!(out, "{first}")?,
            _ => write!(out, "{}", tr!("{sender}: {message}", sender = entry.name, message = first))?,
        }
        if entry.item.edited.is_some() && !entry.body.is_state() {
            write!(out, " {}", tr!("(edited)"))?;
        }
        writeln!(out)?;
        for line in lines {
            writeln!(out, "    {line}")?;
        }
        if let Some(reply) = &entry.reply {
            writeln!(out, "    {}", tr!("[In reply to {message}]", message = quoted(reply)))?;
        }
        if let Some(thread) = &entry.thread {
            writeln!(out, "    {}", tr!("[In the thread of {message}]", message = quoted(thread)))?;
        }
        if entry.item.thread_replies > 0 {
            let replies = trn!("[Replies in thread: {n}]", "[Replies in thread: {n}]", entry.item.thread_replies);
            writeln!(out, "    {replies}")?;
        }
        if !entry.reactions.is_empty() {
            let reactions: Vec<_> = entry.reactions.iter().map(|(key, names)| format!("{} {}", one_line(key), names.join(", "))).collect();
            writeln!(out, "    {}", tr!("[Reactions: {reactions}]", reactions = reactions.join("; ")))?;
        }
        Ok(())
    }

    fn end(&mut self, _: &mut dyn Write) -> io::Result<()> {
        Ok(())
    }
}

fn quoted(quote: &Quote) -> String {
    if quote.name.is_empty() {
        return quote.text.to_string();
    }
    tr!("{sender}: {message}", sender = quote.name, message = quote.text)
}

/// One object with the room's details and a list of messages: each with its readable parts and
/// its Matrix content.
#[derive(Default)]
struct Json {
    any: bool,
}

const RFC3339: &str = "%Y-%m-%dT%H:%M:%S%:z";

#[derive(Serialize)]
struct JsonMessage<'a> {
    event_id: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_key: Option<&'a str>,
    sender: &'a str,
    sender_name: &'a str,
    timestamp: i64,
    date: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    edited: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    unable_to_decrypt: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<OwnedEventId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread: Option<OwnedEventId>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reactions: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attachment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<&'a Map<String, Value>>,
}

impl Sheet for Json {
    fn start(&mut self, out: &mut dyn Write, about: &About) -> io::Result<()> {
        let head = json!({
            "room_id": about.room_id,
            "room_name": *about.room,
            "topic": about.topic,
            "exported_by": about.by_id,
            "exported_at": about.at.strftime(RFC3339).to_string(),
        });
        // Left open for the messages.
        let head = serde_json::to_string_pretty(&head)?;
        write!(out, "{},\n  \"messages\": [", head.trim_end_matches(['}', '\n']))
    }

    fn entry(&mut self, out: &mut dyn Write, entry: &Entry) -> io::Result<()> {
        let item = entry.item;
        let message = JsonMessage {
            event_id: item.id.as_str(),
            kind: &item.kind,
            state_key: item.state_key(),
            sender: item.sender.as_str(),
            sender_name: &entry.name,
            timestamp: item.ts,
            date: entry.at.strftime(RFC3339).to_string(),
            text: entry.body.plain(&entry.name),
            edited: item.edited.map(|ts| zoned(ts).strftime(RFC3339).to_string()),
            deleted: item.redacted,
            unable_to_decrypt: item.undecryptable.as_deref(),
            reply_to: item.reply_to(),
            thread: item.thread_root(),
            reactions: item.reactions.iter().rev().map(|(key, senders)| json!({ "key": key, "senders": senders })).collect(),
            attachment: match &entry.body {
                Body::File { saved: Saved::At(path), .. } => Some(path),
                _ => None,
            },
            content: item.content().filter(|_| !item.redacted),
        };
        out.write_all(if std::mem::replace(&mut self.any, true) { b",\n    " } else { b"\n    " })?;
        serde_json::to_writer(out, &message)?;
        Ok(())
    }

    fn end(&mut self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(b"\n  ]\n}\n")
    }
}

/// The media an attachment's file is fetched from, for the tests of other formats.
#[cfg(test)]
pub(super) fn test_media(name: &str) -> Media {
    Media {
        name: name.into(),
        source: crate::vm::MediaRef::preview("mxc://x/y"),
        thumbnail: None,
        mime: Some("image/png".into()),
        size: Some(2048),
        width: Some(40),
        height: Some(30),
        duration_ms: None,
        voice: None,
        caption: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_stay_in_their_folder_on_every_system() {
        for (from, to) in [
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..\\..\\evil.bat", "_.._evil.bat"),
            ("C:\\x", "C__x"),
            ("a\0b\nc.txt", "a_b_c.txt"),
            ("photo\u{202E}gnp.exe", "photo_gnp.exe"),
            ("  .hidden. ", "hidden"),
            ("na<me>.png", "na_me_.png"),
        ] {
            assert_eq!(file_name(from), to);
        }
        let long = file_name(&format!("{}.jpeg", "ü".repeat(400)));
        assert!(long.len() < 200 && long.ends_with(".jpeg"), "{long}");
    }

    #[test]
    fn attachments_never_overwrite_each_other() {
        let mut attachments = Attachments::new(PathBuf::new(), 0);
        let at = zoned(0);
        let names: Vec<_> = ["a.png", "A.PNG", "a.png", "..", "clip"].iter().map(|n| attachments.name(&test_media(n), &at)).collect();
        let unique: HashSet<_> = names.iter().map(|name| name.to_lowercase()).collect();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert!(names[2].ends_with("a (3).png"), "{names:?}");
        assert!(names[4].ends_with("clip.png"), "the type names the extension when the sender didn't: {names:?}");
        assert!(names.iter().all(|name| !name.contains('/') && !name.starts_with('.')));
    }

    #[test]
    fn the_spool_reads_back_in_reverse() {
        let item = |body: &str| {
            let event = json!({
                "event_id": format!("${body}"), "sender": "@a:x", "origin_server_ts": 1, "type": "m.room.message",
                "content": { "msgtype": "m.text", "body": body },
            });
            let raw = ruma::serde::Raw::from_json(serde_json::value::to_raw_value(&event).expect("json"));
            let rules = ruma::room_version_rules::RoomVersionRules::V11;
            Fold::default().apply(Effect::of(&TimelineEvent::from_plaintext(raw), &rules)).expect("a message")
        };
        let mut spool = Spool::new(tempfile::tempfile().expect("temporary file"));
        for body in ["newest", "middle", "oldest"] {
            assert!(spool.push(&item(body)).is_ok());
        }
        spool.rewind().expect("flush");
        let mut read = Vec::new();
        while let Ok(Some(item)) = spool.pop() {
            read.push(item.id.to_string());
        }
        assert_eq!(read, ["$oldest", "$middle", "$newest"]);
    }
}
