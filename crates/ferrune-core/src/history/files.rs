//! The files shared in a room, newest first: found by walking back on demand and kept live.

use std::{cmp::Ordering, collections::HashMap, future::Future, pin::Pin, sync::Arc};

use eyeball_im::VectorDiff;
use imbl::Vector;
use matrix_sdk::{
    Room,
    deserialized_responses::TimelineEvent,
    event_cache::{EventsOrigin, RoomEventCacheUpdate},
    ruma::{OwnedEventId, room_version_rules::RoomVersionRules},
};
use tokio::sync::{broadcast::error::RecvError, mpsc};
use tracing::warn;

use super::{
    HistoryUpdate, Names, content,
    fold::{Edit, Effect, Fold, Item},
    walk::{Scope, Walker},
};
use crate::{
    Event,
    engine::Ctx,
    vm::{Content, Media},
};

/// How many more files each request looks for.
const PAGE: usize = 40;
/// How many events a request reads before asking whether to go on, so opening the files of a
/// long encrypted room without any doesn't download all of it.
const SCAN: usize = 3000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileTab {
    /// Images and videos.
    #[default]
    Media,
    /// Everything else, audio included.
    Files,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Video,
    Audio,
    File,
}

impl FileKind {
    pub fn tab(self) -> FileTab {
        match self {
            FileKind::Image | FileKind::Video => FileTab::Media,
            FileKind::Audio | FileKind::File => FileTab::Files,
        }
    }
}

/// A file someone shared in a room.
#[derive(Clone, Debug)]
pub struct SharedFile {
    /// The message it is in.
    pub event: Arc<str>,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub ts: i64,
    pub kind: FileKind,
    pub media: Media,
}

/// The files found in a room so far, newest first.
#[derive(Clone, Debug)]
pub struct RoomFiles {
    pub room: Arc<str>,
    pub media: Vector<Arc<SharedFile>>,
    pub files: Vector<Arc<SharedFile>>,
    pub state: FilesState,
    /// When the oldest event looked at was sent.
    pub searched_to: Option<i64>,
}

impl RoomFiles {
    pub fn tab(&self, tab: FileTab) -> &Vector<Arc<SharedFile>> {
        match tab {
            FileTab::Media => &self.media,
            FileTab::Files => &self.files,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FilesState {
    /// There may be more; ask with [`MoreFiles`](super::HistoryRequest::MoreFiles).
    Idle,
    #[default]
    Loading,
    /// A long stretch had few files; there may be more, but the user should ask for them.
    Paused,
    /// Every file is listed.
    End,
    /// Loading failed for this reason; asking again retries.
    Failed(Arc<str>),
}

/// When the running search stops.
struct Goal {
    until: Until,
    /// Events left to read.
    budget: usize,
}

enum Until {
    /// This tab lists this many files.
    Count(FileTab, usize),
    /// Events older than this were read.
    Before(i64),
}

impl Goal {
    fn more(files: &RoomFiles, tab: FileTab) -> Self {
        Self { until: Until::Count(tab, files.tab(tab).len() + PAGE), budget: SCAN }
    }
}

type Page = Result<Option<Vec<TimelineEvent>>, matrix_sdk::Error>;
type Walk = Pin<Box<dyn Future<Output = (Walker, Page)> + Send>>;

/// The next page, along with the walker, so a live event arriving meanwhile doesn't drop the walk.
fn step(mut walker: Walker) -> Walk {
    Box::pin(async move {
        let page = walker.next().await;
        (walker, page)
    })
}

/// Lists the files of `room` until dropped, looking further back for each of `requests`.
pub(super) async fn browse(ctx: Arc<Ctx>, room: Room, id: Arc<str>, mut requests: mpsc::UnboundedReceiver<FileTab>) {
    let files = RoomFiles {
        room: id,
        media: Vector::new(),
        files: Vector::new(),
        state: FilesState::Loading,
        searched_to: None,
    };
    ctx.emit(Event::History(HistoryUpdate::Files(files.clone())));

    // Before the walk, so nothing falls between the two.
    let live = async { Some(room.client().event_cache()?.room(room.room_id()).await) }.await;
    let (_handles, mut live) = match live {
        Some(Ok((cache, handles))) => match cache.subscribe().await {
            Ok((_, live)) => (Some(handles), Some(live)),
            Err(err) => {
                warn!("new files won't show up by themselves: {err}");
                (Some(handles), None)
            }
        },
        Some(Err(err)) => {
            warn!("new files won't show up by themselves: {err}");
            (None, None)
        }
        None => (None, None),
    };
    // If the server won't say, assume it can't see the files.
    let encrypted = room.latest_encryption_state().await.map_or(true, |state| !matches!(state, matrix_sdk::EncryptionState::NotEncrypted));
    let scope = if encrypted { Scope::Everything } else { Scope::ServerFiles };

    let mut goal = Some(Goal::more(&files, FileTab::Media));
    let mut browser = Browser {
        rules: room.clone_info().room_version_rules_or_default(),
        names: Names::new(room.clone()),
        room: room.clone(),
        fold: Fold::default(),
        items: HashMap::new(),
        files,
    };
    let mut walker = None;
    let mut walk = Some(step(Walker::new(room.clone(), scope)));
    loop {
        tokio::select! {
            tab = requests.recv() => {
                let Some(tab) = tab else { return };
                goal = Some(Goal::more(&browser.files, tab));
                let Some(walker) = walker.take() else { continue };
                browser.files.state = FilesState::Loading;
                walk = Some(step(walker));
            }
            (back, page) = async { walk.as_mut().expect("checked").await }, if walk.is_some() => {
                walk = None;
                let state = match (page, &mut goal) {
                    (Ok(None), _) => FilesState::End,
                    (Err(err), _) => {
                        warn!("couldn't load files: {err}");
                        FilesState::Failed(err.to_string().into())
                    }
                    (Ok(Some(events)), goal) => {
                        for event in &events {
                            browser.event(event).await;
                        }
                        let oldest = events.last().and_then(|e| e.timestamp()).map(|ts| ts.0.into());
                        browser.files.searched_to = oldest.or(browser.files.searched_to);
                        match goal {
                            Some(goal) => {
                                goal.budget = goal.budget.saturating_sub(events.len());
                                let reached = match goal.until {
                                    Until::Count(tab, count) => browser.files.tab(tab).len() >= count,
                                    Until::Before(ts) => oldest.is_some_and(|oldest| oldest < ts),
                                };
                                match reached {
                                    true => FilesState::Idle,
                                    false if goal.budget == 0 => FilesState::Paused,
                                    false => FilesState::Loading,
                                }
                            }
                            None => FilesState::Idle,
                        }
                    }
                };
                if state == FilesState::Loading {
                    walk = Some(step(back));
                } else {
                    goal = None;
                    // Past the start there is nothing to ask for.
                    walker = (state != FilesState::End).then_some(back);
                }
                browser.files.state = state;
            }
            update = async { live.as_mut().expect("checked").recv().await }, if live.is_some() => {
                let mut missed = false;
                match update {
                    // The walk finds paginated events itself.
                    Ok(RoomEventCacheUpdate::UpdateTimelineEvents(update)) if !matches!(update.origin, EventsOrigin::Pagination) => {
                        for diff in update.diffs {
                            match diff {
                                VectorDiff::Append { values } => {
                                    for event in &values {
                                        browser.event(event).await;
                                    }
                                }
                                VectorDiff::PushBack { value }
                                | VectorDiff::PushFront { value }
                                | VectorDiff::Insert { value, .. }
                                | VectorDiff::Set { value, .. } => browser.event(&value).await,
                                // The timeline starts over, after a gap in the sync for one.
                                VectorDiff::Clear | VectorDiff::Reset { .. } => missed = true,
                                VectorDiff::PopFront
                                | VectorDiff::PopBack
                                | VectorDiff::Remove { .. }
                                | VectorDiff::Truncate { .. } => {}
                            }
                        }
                    }
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => missed = true,
                    Err(RecvError::Closed) => {
                        live = None;
                        continue;
                    }
                }
                if missed {
                    // Walk again from the top, at least past the newest file listed.
                    browser.fold = Fold::default();
                    goal = Some(match browser.newest() {
                        Some(ts) => Goal { until: Until::Before(ts), budget: usize::MAX },
                        None => Goal::more(&browser.files, FileTab::Media),
                    });
                    walker = None;
                    walk = Some(step(Walker::new(room.clone(), scope)));
                    browser.files.state = FilesState::Loading;
                }
            }
        }
        ctx.emit(Event::History(HistoryUpdate::Files(browser.files.clone())));
    }
}

struct Browser {
    room: Room,
    rules: RoomVersionRules,
    names: Names,
    fold: Fold,
    /// The listed files' messages, to edit and to find them by.
    items: HashMap<OwnedEventId, (Item, Arc<SharedFile>)>,
    files: RoomFiles,
}

impl Browser {
    /// Takes an event in, live or from the walk, in any order.
    async fn event(&mut self, event: &TimelineEvent) {
        let effect = Effect::of(event, &self.rules);
        match &effect {
            Effect::Redact { target } => {
                if let Some((_, file)) = self.items.remove(target) {
                    self.remove(&file);
                }
            }
            Effect::Edit { target, edit } => {
                if self.edit(target, edit).await {
                    return;
                }
            }
            Effect::Show(item) if self.items.contains_key(&item.id) => {
                // The event cache replaces events once redacted.
                if item.redacted && let Some((_, file)) = self.items.remove(&item.id) {
                    self.remove(&file);
                }
                return;
            }
            Effect::Show(_) => {}
            // Of no interest to files, so not worth remembering.
            Effect::React { .. } | Effect::Vote { .. } | Effect::EndPoll { .. } | Effect::None => return,
        }
        if let Some(item) = self.fold.apply(effect)
            && let Some(file) = self.file(&item).await
        {
            self.insert(file.clone());
            self.items.insert(item.id.clone(), (item, file));
        }
    }

    /// Edits a listed file; whether it is listed.
    async fn edit(&mut self, target: &OwnedEventId, edit: &Edit) -> bool {
        let Some((mut item, old)) = self.items.remove(target) else { return false };
        if !item.edit(edit) {
            self.items.insert(target.clone(), (item, old));
            return true;
        }
        self.remove(&old);
        if let Some(file) = self.file(&item).await {
            self.insert(file.clone());
            self.items.insert(target.clone(), (item, file));
        }
        true
    }

    /// The file in this message, if it has one.
    async fn file(&mut self, item: &Item) -> Option<Arc<SharedFile>> {
        if item.kind != "m.room.message" || item.redacted {
            return None;
        }
        let msgtype = item.content()?.get("msgtype")?.as_str()?;
        if !matches!(msgtype, "m.image" | "m.video" | "m.audio" | "m.file") {
            return None;
        }
        let name = self.names.get(&item.sender).await.display;
        let (kind, media) = match content(&self.room, item, &name).await? {
            Content::Image(media) => (FileKind::Image, media),
            Content::Video(media) => (FileKind::Video, media),
            Content::Audio(media) => (FileKind::Audio, media),
            Content::File(media) => (FileKind::File, media),
            _ => return None,
        };
        Some(Arc::new(SharedFile {
            event: Arc::from(item.id.as_str()),
            sender: Arc::from(item.sender.as_str()),
            sender_name: name,
            ts: item.ts,
            kind,
            media,
        }))
    }

    fn list(&mut self, tab: FileTab) -> &mut Vector<Arc<SharedFile>> {
        match tab {
            FileTab::Media => &mut self.files.media,
            FileTab::Files => &mut self.files.files,
        }
    }

    fn insert(&mut self, file: Arc<SharedFile>) {
        let list = self.list(file.kind.tab());
        if let Err(at) = list.binary_search_by(|other| newest_first(other, &file)) {
            list.insert(at, file);
        }
    }

    fn remove(&mut self, file: &SharedFile) {
        let list = self.list(file.kind.tab());
        if let Ok(at) = list.binary_search_by(|other| newest_first(other, file)) {
            list.remove(at);
        }
    }

    fn newest(&self) -> Option<i64> {
        [&self.files.media, &self.files.files].into_iter().filter_map(|list| list.front()).map(|file| file.ts).max()
    }
}

fn newest_first(a: &SharedFile, b: &SharedFile) -> Ordering {
    b.ts.cmp(&a.ts).then_with(|| a.event.cmp(&b.event))
}
