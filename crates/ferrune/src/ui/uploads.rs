//! Uploading files: the dialog that shows each one before it is sent, and the progress of
//! those being sent in the timeline.

use std::{collections::VecDeque, sync::Arc};

use ferrune_core::{
    AttachmentRequest, Command, MessageBody, StagedFile, Upload, UploadSource, file_size,
    vm::{Content, EventRow, MediaRef, MediaSize, SendState},
};
use ferrune_l10n::{tr, trn};
use rune::{El, SurfaceFit, TextEdit, Tx, col, el, icon, row, text, text_input};
use rune_kit::{Dialog, Progress};

use crate::{
    app::{ComposerMode, RoomView, State, event},
    icons,
    theme::{Theme, font},
    ui::{
        composer::{self, ComposerDialog},
        message::fit,
        widgets::{Kind, button, icon_button},
    },
};

/// Files waiting in the upload dialog, the first of them shown.
pub struct Uploads {
    /// The room or thread they go to.
    view: Arc<str>,
    files: VecDeque<Staged>,
    /// How many there were, counting those sent or removed since.
    total: usize,
    /// The largest file the server takes, in bytes.
    limit: Option<u64>,
    caption: TextEdit,
}

struct Staged {
    file: StagedFile,
    preview: Option<MediaRef>,
}

impl Uploads {
    fn too_large(&self, file: &StagedFile) -> Option<u64> {
        self.limit.filter(|limit| file.size > *limit)
    }
}

/// Asks the engine about `files`, to show them before sending them to view `id`.
pub fn stage(s: &mut State, id: &str, files: Vec<UploadSource>) {
    let Some(view) = s.view_mut(id).map(|view| view.id.clone()) else { return };
    s.send_in(id, Command::Attachment(AttachmentRequest::Stage { view, files }));
}

/// Shows files the engine has looked at, after any already waiting.
pub fn staged(s: &mut State, view: Arc<str>, files: Vec<StagedFile>, limit: Option<u64>) {
    if s.view_mut(&view).is_none() {
        return;
    }
    let mut added = VecDeque::with_capacity(files.len());
    for file in files {
        let preview = file.image.clone().and_then(|bytes| {
            let state = &mut s.session_mut()?.features.composer;
            state.previews += 1;
            let preview = MediaRef::preview(&format!("mxc://staged.localhost/{}", state.previews));
            s.images.loaded(preview.key().clone(), MediaSize::Original, Ok(bytes));
            Some(preview)
        });
        added.push_back(Staged { file, preview });
    }
    let Some(session) = s.session_mut() else { return };
    match &mut session.features.composer.dialog {
        Some(ComposerDialog::Upload(uploads)) if uploads.view == view => {
            uploads.limit = limit.or(uploads.limit);
            uploads.total += added.len();
            uploads.files.append(&mut added);
        }
        dialog => {
            *dialog = Some(ComposerDialog::Upload(Uploads { view, total: added.len(), files: added, limit, caption: TextEdit::default() }));
        }
    }
}

fn uploads_mut(s: &mut State) -> Option<&mut Uploads> {
    match &mut s.session_mut()?.features.composer.dialog {
        Some(ComposerDialog::Upload(uploads)) => Some(uploads),
        _ => None,
    }
}

/// Drops the shown file and moves on to the next.
fn skip(s: &mut State, tx: &mut Tx) {
    let Some(uploads) = uploads_mut(s) else { return };
    uploads.files.pop_front();
    advance(s, tx);
}

fn advance(s: &mut State, tx: &mut Tx) {
    let Some(uploads) = uploads_mut(s) else { return };
    uploads.caption.clear();
    if uploads.files.is_empty() {
        close(s, tx);
    } else {
        tx.focus("upload-caption", false);
    }
}

fn close(s: &mut State, tx: &mut Tx) {
    let Some(uploads) = uploads_mut(s) else { return };
    let view = uploads.view.clone();
    if let Some(session) = s.session_mut() {
        session.features.composer.dialog = None;
    }
    composer::refocus(s, &view, tx);
}

/// Sends the shown file with its caption; with `all`, every file after it too, except those
/// the server wouldn't take.
fn upload(s: &mut State, all: bool, tx: &mut Tx) {
    let Some(uploads) = uploads_mut(s) else { return };
    let count = if all { uploads.files.len() } else { 1 };
    let caption = uploads.caption.text.trim().to_owned();
    let limit = uploads.limit;
    let sent: Vec<Upload> = uploads
        .files
        .drain(..count.min(uploads.files.len()))
        .enumerate()
        .filter(|(_, staged)| limit.is_none_or(|limit| staged.file.size <= limit))
        .map(|(i, staged)| Upload {
            caption: (i == 0 && !caption.is_empty()).then(|| MessageBody::from(caption.as_str())),
            ..Upload::new(staged.file.source)
        })
        .collect();
    let id = uploads.view.clone();
    advance(s, tx);
    send(s, &id, sent, tx);
}

fn send(s: &mut State, id: &str, mut uploads: Vec<Upload>, tx: &mut Tx) {
    let (Some(view), Some(first)) = (s.view_mut(id), uploads.first_mut()) else { return };
    // The first file is the reply, as in Element.
    let replies = if let ComposerMode::Reply(row) = &view.mode {
        first.reply_to = event(row).and_then(|e| e.event_id.clone());
        true
    } else {
        false
    };
    tx.scroll_to_bottom(composer::key(view.is_thread, "timeline"));
    s.send_in(id, Command::Attachment(AttachmentRequest::Send(uploads)));
    if replies {
        composer::cancel_mode(s, id);
    }
}

/// The upload dialog, on its first file.
pub fn dialog(s: &State, t: &Theme, uploads: &Uploads, layer: &mut Vec<El>) {
    let Some(staged) = uploads.files.front() else { return };
    let file = &staged.file;
    let title = match uploads.total {
        1 => tr!("Upload files").to_owned(),
        total => trn!("Upload files ({number} of {n})", "Upload files ({number} of {n})", total, number = total - uploads.files.len() + 1),
    };
    let too_large = uploads.too_large(file);
    let several = uploads.files.len() > 1;

    let mut body = col().w_full().gap(16.0).child(preview(s, t, staged)).child(
        row()
            .w_full()
            .gap(12.0)
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .child(text(file.name.as_ref()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
                    .child(text(file_size(file.size)).font(font::BODY_SM).color(t.text_secondary)),
            )
            .child(icon_button(t, "upload-remove", &icons::DELETE, tr!("Remove this file"), 32.0).on_press(skip)),
    );
    body = match too_large {
        Some(limit) => body.child(
            row()
                .key("upload-too-large")
                .role("alert")
                .w_full()
                .gap(8.0)
                .child(icon(&icons::ERROR_SOLID, 16.0).color(t.icon_critical))
                .child(
                    text(tr!(
                        "This file is too large to upload. The file size limit is {limit} but this file is {size}.",
                        limit = file_size(limit),
                        size = file_size(file.size)
                    ))
                    .font(font::BODY_MD)
                    .color(t.text_critical)
                    .wrap()
                    .grow(1.0)
                    .shrink(),
                ),
        ),
        None => body.child(
            text_input(&uploads.caption, font::BODY_MD)
                .key("upload-caption")
                .label(tr!("Caption"))
                .placeholder(tr!("Add a caption…"), t.text_secondary)
                .color(t.text_primary)
                .w_full()
                .max_h(120.0)
                .px(12.0)
                .py(9.0)
                .radius(8.0)
                .fill(t.bg_canvas)
                .border(1.0, t.border_interactive_primary)
                .focus_within_ring(2.0, 0.0, t.border_focused)
                .spellcheck(s.desktop.prefs.spellcheck)
                .on_edit_opt(|s: &mut State| uploads_mut(s).map(|uploads| &mut uploads.caption))
                .on_submit(|s: &mut State, tx: &mut Tx| upload(s, false, tx)),
        ),
    };
    let mut footer = row().w_full().gap(8.0).justify_end();
    if several || too_large.is_none() {
        footer = footer.child(
            button(t, "upload-cancel", if several { tr!("Cancel all") } else { tr!("Cancel") }, Kind::Tertiary, false).on_press(close),
        );
    }
    if several {
        footer = footer.child(button(t, "upload-all", tr!("Upload all"), Kind::Secondary, false).on_press(|s: &mut State, tx: &mut Tx| upload(s, true, tx)));
    }
    footer = footer.child(match too_large {
        Some(_) if several => button(t, "upload-skip", tr!("Skip this file"), Kind::Primary, false).on_press(skip),
        Some(_) => button(t, "upload-skip", tr!("Close"), Kind::Primary, false).on_press(skip),
        None => button(t, "upload-confirm", tr!("Upload"), Kind::Primary, false).on_press(|s: &mut State, tx: &mut Tx| upload(s, false, tx)),
    });
    Dialog::new("upload", title).open(true).body_padded(true).width(480.0).fit().on_close_tx(close).child(body).footer(footer).build(&t.kit(), layer);
}

fn preview(s: &State, t: &Theme, staged: &Staged) -> El {
    let frame = el().w_full().h(240.0).radius(12.0).clip_rounded(12.0).fill(t.bg_subtle_secondary).center();
    let pixels = staged.preview.as_ref().and_then(|preview| s.images.pixels(None, preview, MediaSize::Original));
    // Nothing to measure until it has been decoded.
    if let Some(pixels) = pixels.filter(|pixels| pixels.size().0 > 0) {
        let (w, h) = fit(pixels.size().0, pixels.size().1, 432.0, 240.0);
        return frame.child(el().key("upload-preview").role("img").label(tr!("Preview")).size(w, h).pixels_fit(&pixels, SurfaceFit::Fill));
    }
    let glyph = if staged.file.mime.starts_with("image/") { &icons::IMAGE } else { &icons::FILES };
    frame.child(icon(glyph, 48.0).color(t.icon_tertiary))
}

/// Whether [`progress`] tells how sending `event` is going.
pub fn is_upload(event: &EventRow) -> bool {
    matches!(event.content, Content::Image(_) | Content::Video(_) | Content::Audio(_) | Content::File(_))
}

/// How sending a file is going, below it in the timeline.
pub fn progress(t: &Theme, view: &RoomView, event: &EventRow) -> Option<El> {
    if !is_upload(event) {
        return None;
    }
    let line = row().key(format!("{}-upload", event.id)).min_w(310.0).max_w(420.0).gap(8.0).center_y();
    let (item, id) = (event.item.clone(), view.id.clone());
    let cancel = move |s: &mut State| s.send_in(&id, Command::CancelSend(item.clone()));
    let sent = match event.send {
        SendState::Sending => 0.0,
        SendState::Uploading { sent, total } => sent as f32 / total.max(1) as f32,
        SendState::Failed { .. } => {
            let (item, id) = (event.item.clone(), view.id.clone());
            return Some(
                line.child(icon(&icons::ERROR, 16.0).color(t.icon_critical))
                    .child(text(tr!("Upload failed")).font(font::BODY_SM).color(t.text_critical).grow(1.0))
                    .child(button(t, &format!("{}-upload-retry", event.id), tr!("Retry"), Kind::Secondary, false).on_press(move |s: &mut State| {
                        s.send_in(&id, Command::RetrySend(item.clone()));
                    }))
                    .child(button(t, &format!("{}-upload-delete", event.id), tr!("Delete"), Kind::Tertiary, false).on_press(cancel)),
            );
        }
        SendState::Remote | SendState::Sent => return None,
    };
    let percent = (sent * 100.0).round();
    Some(
        line.child(Progress::new(Some(sent.clamp(0.0, 1.0))).label(tr!("Uploading")).color(t.bg_accent).track_color(t.bg_subtle_primary).height(4.0).build(&t.kit()).grow(1.0))
            .child(text(tr!("{percent}%", percent)).font(font::BODY_SM).color(t.text_secondary))
            .child(icon_button(t, &format!("{}-upload-cancel", event.id), &icons::CLOSE, tr!("Cancel upload"), 24.0).on_press(cancel)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::scenes::SCENES;

    fn shown(s: &mut State) -> Option<(usize, Arc<str>)> {
        let uploads = uploads_mut(s)?;
        Some((uploads.files.len(), uploads.files.front()?.file.name.clone()))
    }

    #[test]
    fn files_are_gone_through_one_by_one() {
        let mut s = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        SCENES.iter().find(|(name, _)| *name == "home").expect("home").1(&mut s);
        let id = "!design:example.org";
        let row = s.view_mut(id).expect("room").items[3].clone();
        s.view_mut(id).expect("room").mode = ComposerMode::Reply(row);
        let file = |name: &str, size| StagedFile {
            source: UploadSource::Data { bytes: Arc::from([]), name: name.into() },
            name: name.into(),
            mime: "text/plain".into(),
            size,
            image: None,
        };
        staged(&mut s, "!elsewhere:example.org".into(), vec![file("x", 1)], None);
        assert_eq!(shown(&mut s), None, "the room was left meanwhile");

        let mut tx = Tx::default();
        staged(&mut s, id.into(), vec![file("a", 1), file("huge", 100), file("c", 1)], None);
        staged(&mut s, id.into(), vec![file("d", 1)], Some(10));
        let uploads = uploads_mut(&mut s).unwrap();
        assert_eq!(uploads.too_large(&uploads.files[1].file), Some(10));
        uploads_mut(&mut s).expect("dialog").caption = TextEdit::new("for a only");
        upload(&mut s, false, &mut tx);
        assert_eq!(shown(&mut s), Some((3, "huge".into())));
        assert_eq!(uploads_mut(&mut s).expect("dialog").caption.text, "");
        assert!(matches!(s.view_mut(id).expect("room").mode, ComposerMode::Normal), "the first file was the reply");
        skip(&mut s, &mut tx);
        assert_eq!(shown(&mut s), Some((2, "c".into())));
        upload(&mut s, true, &mut tx);
        assert_eq!(shown(&mut s), None);
    }
}
