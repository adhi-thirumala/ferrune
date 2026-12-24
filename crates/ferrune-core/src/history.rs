//! A room's whole history: its files, and exporting it.
//!
//! Both walk back through the room with [`Walker`], which reads and decrypts events, and
//! [`Fold`], which applies edits, reactions and redactions to them.

mod export;
mod files;
mod fold;
mod html_page;
mod walk;

use std::{collections::HashMap, sync::Arc};

use ferrune_l10n::{msg, tr};
use matrix_sdk::{
    Client, Room,
    ruma::{OwnedMxcUri, OwnedUserId},
};
use matrix_sdk_ui::timeline::{Profile, TimelineDetails, TimelineItemContent};
use tokio::sync::mpsc;
use tokio_util::sync::DropGuard;

pub use self::{
    export::{ExportFormat, ExportOptions, ExportRange, ExportState, export_name, file_size},
    files::{FileKind, FileTab, FilesState, RoomFiles, SharedFile},
};
use crate::{
    convert::{convert_content, one_line},
    engine::{Ctx, Task, room_id},
    problem::problem,
    vm::Content,
};

/// What the UI asks for.
#[derive(Debug)]
pub enum HistoryRequest {
    /// Browse the files shared in a room, starting with its newest media; answered with
    /// [`HistoryUpdate::Files`], and again whenever they change. Ends browsing another room.
    OpenFiles(Arc<str>),
    /// Look further back in the browsed room for more of this tab's files.
    MoreFiles(FileTab),
    /// Write a room's history to disk; answered with [`HistoryUpdate::Export`] until it ends.
    Export(ExportOptions),
    /// Stop the export and remove what it wrote.
    CancelExport,
}

/// What the engine answers.
#[derive(Debug)]
pub enum HistoryUpdate {
    Files(RoomFiles),
    Export(ExportState),
}

pub(crate) struct History {
    ctx: Arc<Ctx>,
    client: Client,
    /// The room whose files are browsed.
    files: Option<Browsing>,
    /// Cancels the running export when dropped.
    export: Option<DropGuard>,
}

struct Browsing {
    room: Arc<str>,
    more: mpsc::UnboundedSender<FileTab>,
    _task: Task,
}

impl History {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        Self { ctx, client, files: None, export: None }
    }

    pub fn handle(&mut self, request: HistoryRequest) {
        match request {
            HistoryRequest::OpenFiles(id) => {
                if self.files.as_ref().is_some_and(|files| files.room == id) {
                    return;
                }
                let Some(room) = self.client.get_room(&room_id(&id)) else {
                    return self.ctx.error(msg!("Couldn't load the files"), problem!(tr!("unknown room")));
                };
                let (more, requests) = mpsc::unbounded_channel();
                let task = self.ctx.tasks().task(files::browse(self.ctx.clone(), room, id.clone(), requests));
                self.files = Some(Browsing { room: id, more, _task: task });
            }
            HistoryRequest::MoreFiles(tab) => {
                if let Some(files) = &self.files {
                    files.more.send(tab).ok();
                }
            }
            HistoryRequest::Export(options) => {
                let Some(room) = self.client.get_room(&room_id(&options.room)) else {
                    return self.ctx.error(msg!("Couldn't export the chat"), problem!(tr!("unknown room")));
                };
                self.export = Some(export::start(self.ctx.clone(), room, options));
            }
            HistoryRequest::CancelExport => self.export = None,
        }
    }
}

/// How a room's members appear, looked up once each.
struct Names {
    room: Room,
    known: HashMap<OwnedUserId, Name>,
}

#[derive(Clone, Debug)]
struct Name {
    /// On one line, whatever the member put in it.
    display: Arc<str>,
    avatar: Option<OwnedMxcUri>,
}

impl Names {
    fn new(room: Room) -> Self {
        Self { room, known: HashMap::new() }
    }

    async fn get(&mut self, user: &OwnedUserId) -> Name {
        if let Some(name) = self.known.get(user) {
            return name.clone();
        }
        let member = self.room.get_member_no_sync(user).await.ok().flatten();
        let display = match member.as_ref().map(|m| (one_line(m.name()), m.name_ambiguous())) {
            Some((name, false)) if !name.is_empty() => name,
            Some((name, true)) if !name.is_empty() => tr!("{name} ({user})", name, user).into(),
            _ => Arc::from(user.localpart()),
        };
        let name = Name { display, avatar: member.and_then(|m| m.avatar_url().map(ToOwned::to_owned)) };
        self.known.insert(user.clone(), name.clone());
        name
    }
}

/// What an event shows, edits applied, as the timeline shows it.
async fn content(room: &Room, item: &fold::Item, sender_name: &str) -> Option<Content> {
    let content = TimelineItemContent::from_event(room, item.event()?).await?;
    let profile = Profile { display_name: Some(sender_name.to_owned()), ..Profile::default() };
    Some(convert_content(&content, &item.sender, &TimelineDetails::Ready(profile)))
}
