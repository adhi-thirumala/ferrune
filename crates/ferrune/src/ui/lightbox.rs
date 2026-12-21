//! Element's image viewer: the original media over a dark scrim, fitted to the window, with
//! zoom, download and close (Escape or a click on the scrim).

use std::sync::Arc;

use ferrune_core::{
    Command,
    vm::{Content, Media, MediaSize},
};
use rune::{Color, Cursor, El, FileDialogOptions, SurfaceFit, Tx, col, el, icon, row, text};
use rune_kit::{ImageZoom, Preview};

use crate::{
    app::{State, event},
    icons,
    theme::{Theme, font},
    ui::{time, widgets::avatar},
};

pub struct Lightbox {
    pub media: Media,
    /// A video shows its poster frame; downloading saves the video itself.
    pub video: bool,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub ts: i64,
    /// The image's zoom and pan, fitted to the window when it opens.
    pub zoom: ImageZoom,
}

/// Shows the image, sticker or video of timeline row `row`.
pub fn open(s: &mut State, row: &str) {
    let Some(session) = s.session_mut() else { return };
    let Some(view) = &session.room else { return };
    let Some(event) = view.items.iter().rev().find_map(|item| event(item).filter(|e| *e.id == *row)) else { return };
    let (media, video) = match &event.content {
        Content::Image(media) | Content::Sticker(media) => (media, false),
        Content::Video(media) => (media, true),
        _ => return,
    };
    session.lightbox = Some(Lightbox {
        media: media.clone(),
        video,
        sender: event.sender.clone(),
        sender_name: event.sender_name.clone(),
        ts: event.ts,
        zoom: ImageZoom::new(),
    });
}

/// The open lightbox's zoom: its zoom buttons and image pane exist only while it is open.
fn zoom(s: &mut State) -> &mut ImageZoom {
    &mut s.session_mut().and_then(|s| s.lightbox.as_mut()).expect("the lightbox is open").zoom
}

fn close(s: &mut State) {
    if let Some(session) = s.session_mut() {
        session.lightbox = None;
    }
}

pub fn view(s: &State, t: &Theme, lightbox: &Lightbox) -> El {
    let media = &lightbox.media;
    let shown = if lightbox.video { media.thumbnail.as_ref().unwrap_or(&media.source) } else { &media.source };
    let pixels = s.images.pixels(s.engine.as_ref(), shown, MediaSize::Original);
    // The header and image sit on the near-black scrim in either theme, as Element's do.
    let (fg, muted) = (Color::WHITE, Color::WHITE.alpha(0.7));

    let button = |key: &str, glyph: &'static rune::Icon, label: &str| {
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .size(40.0, 40.0)
            .radius(20.0)
            .center()
            .hover_fill(Color::WHITE.alpha(0.12))
            .child(icon(glyph, 24.0).color(fg))
    };
    let source = media.source.clone();
    let name = media.name.clone();
    let header = row()
        .key("lightbox-header")
        .h(64.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .child(avatar(s, t, &lightbox.sender, &lightbox.sender_name, None, 32.0))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .child(text(lightbox.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(fg).truncate())
                .child(text(format!("{} · {}", time::divider(lightbox.ts), time::clock(lightbox.ts))).font(font::BODY_SM).color(muted)),
        )
        .child(button("lightbox-zoom-out", &icons::ZOOM_OUT, "Zoom out").on_press(|s: &mut State, tx: &mut Tx| zoom(s).zoom_out(tx)))
        .child(button("lightbox-zoom-in", &icons::ZOOM_IN, "Zoom in").on_press(|s: &mut State, tx: &mut Tx| zoom(s).zoom_in(tx)))
        .child(button("lightbox-download", &icons::DOWNLOAD, "Download").on_press(move |_: &mut State, tx: &mut Tx| {
            let source = source.clone();
            let options = FileDialogOptions { file_name: Some(name.to_string()), ..Default::default() };
            tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| {
                if let Ok(Some(path)) = answer {
                    s.send(Command::SaveMedia { media: source, path });
                }
            });
        }))
        .child(button("lightbox-close", &icons::CLOSE, "Close").on_press(|s: &mut State| close(s)));

    let stage = match &pixels {
        Some(pixels) => {
            let (w, h) = pixels.size();
            // The app has no poll hook to run Kit's zoom glides, so zoom steps land at once.
            Preview::pane(zoom, [w as f32, h as f32], el().pixels_fit(pixels, SurfaceFit::Fit))
                .key("lightbox-stage")
                .padding(24.0)
                .label(media.name.as_ref())
                .build_auto(&lightbox.zoom, &t.kit(), true)
        }
        None => {
            let failed = s.images.failed(shown, MediaSize::Original);
            col().key("lightbox-stage").grow(1.0).w_full().center().gap(12.0).child(if failed {
                text("Couldn't load this image").font(font::BODY_MD).color(muted)
            } else {
                text("Loading…").font(font::BODY_MD).color(muted)
            })
        }
    };
    let mut column = col()
        .key("lightbox")
        .role("dialog")
        .label(media.name.as_ref())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(Color::BLACK.alpha(0.9))
        .modal(false, close)
        .on_escape(|s: &mut State, _: &mut Tx| close(s))
        .child(header)
        .child(stage);
    if lightbox.video {
        column = column.child(
            row().h(48.0).center().gap(8.0).child(icon(&icons::DOWNLOAD, 16.0).color(muted)).child(
                text("Download the video to play it").font(font::BODY_SM).color(muted),
            ),
        );
    }
    column
}
