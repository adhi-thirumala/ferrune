//! Element's media viewer: the original over a dark scrim, fitted to the window, with download
//! and close (Escape). Images zoom; videos play, with a seek bar, volume and full screen.

use std::sync::Arc;

use ferrune_core::{
    Command,
    vm::{Content, Media, MediaSize},
};
use ferrune_l10n::tr;
use rune::{Color, Cursor, El, FileDialogOptions, Key, KeyEvent, SurfaceFit, Tx, col, el, icon, row, text};
use rune_kit::{ImageZoom, Preview, Spinner};

use crate::{
    app::{State, event},
    icons,
    theme::{Theme, font},
    ui::{
        player::{self, Kind, Place, Track},
        time,
        widgets::avatar,
    },
};

pub struct Lightbox {
    pub media: Media,
    /// Set for a video, which plays in [`Place::Lightbox`].
    pub video: Option<Track>,
    /// The video fills the screen, without the header.
    pub full_screen: bool,
    pub sender: Arc<str>,
    pub sender_name: Arc<str>,
    pub ts: i64,
    /// The image's zoom and pan, fitted to the window when it opens.
    pub zoom: ImageZoom,
}

/// Shows the image, sticker or video of timeline row `row`.
pub fn open(s: &mut State, row: &str) {
    let Some(view) = s.session().and_then(|s| s.room.as_ref()) else { return };
    let Some(event) = view.items.iter().rev().find_map(|item| event(item).filter(|e| *e.id == *row)) else { return };
    let (media, video) = match &event.content {
        Content::Image(media) | Content::Sticker(media) => (media.clone(), false),
        Content::Video(media) => (media.clone(), true),
        _ => return,
    };
    let (sender, name, ts) = (event.sender.clone(), event.sender_name.clone(), event.ts);
    show(s, media, video, sender, name, ts);
}

/// Shows an image, or plays a `video`, that `sender` sent at `ts`.
pub fn show(s: &mut State, media: Media, video: bool, sender: Arc<str>, sender_name: Arc<str>, ts: i64) {
    let Some(session) = s.session_mut() else { return };
    let video = video.then(|| Track::remote(&media, Kind::Video));
    let zoom = ImageZoom::new();
    session.lightbox = Some(Lightbox { media, video: video.clone(), full_screen: false, sender, sender_name, ts, zoom });
    if let Some(video) = video {
        player::toggle(s, &video, Place::Lightbox);
    }
}

/// The open lightbox's zoom: its zoom buttons and image pane exist only while it is open.
fn zoom(s: &mut State) -> &mut ImageZoom {
    &mut s.session_mut().and_then(|s| s.lightbox.as_mut()).expect("the lightbox is open").zoom
}

/// Closes the viewer; the player notices that its controls are gone.
fn close(s: &mut State, tx: &mut Tx) {
    if s.session_mut().and_then(|s| s.lightbox.take()).is_some_and(|lightbox| lightbox.full_screen) {
        tx.set_full_screen(false);
    }
}

/// Escape leaves full screen first.
fn escape(s: &mut State, tx: &mut Tx) {
    match s.session().and_then(|s| s.lightbox.as_ref()) {
        Some(lightbox) if lightbox.full_screen => toggle_full_screen(s, tx),
        _ => close(s, tx),
    }
}

fn toggle_full_screen(s: &mut State, tx: &mut Tx) {
    if let Some(lightbox) = s.session_mut().and_then(|s| s.lightbox.as_mut()) {
        lightbox.full_screen = !lightbox.full_screen;
        tx.set_full_screen(lightbox.full_screen);
    }
}

fn toggle_muted(s: &mut State) {
    if let Some(player) = s.session().map(|s| &s.features.player) {
        let (volume, muted) = (player.volume, !player.muted);
        player::set_volume(s, volume, muted);
    }
}

/// Keys for the open video: Space plays and pauses, the arrows skip and set the volume, M mutes
/// and F fills the screen.
pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(session) = s.session() else { return false };
    let Some(video) = session.lightbox.as_ref().and_then(|l| l.video.clone()) else { return false };
    let volume = session.features.player.volume;
    match &key.key {
        Key::Text(text) if text == " " => player::toggle(s, &video, Place::Lightbox),
        Key::Text(text) if text.eq_ignore_ascii_case("m") => toggle_muted(s),
        Key::Text(text) if text.eq_ignore_ascii_case("f") => toggle_full_screen(s, tx),
        Key::Left => player::skip(s, -player::SKIP),
        Key::Right => player::skip(s, player::SKIP),
        Key::Up => player::set_volume(s, (volume + 0.1).min(1.0), false),
        Key::Down => player::set_volume(s, (volume - 0.1).max(0.0), false),
        _ => return false,
    }
    true
}

/// The header and controls sit on the near-black scrim in either theme, as Element's do.
const INK: Color = Color::WHITE;

fn muted_ink() -> Color {
    INK.alpha(0.7)
}

fn round_button(key: &str, glyph: &'static rune::Icon, label: &str) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .help(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(40.0, 40.0)
        .radius(20.0)
        .center()
        .hover_fill(INK.alpha(0.12))
        .child(icon(glyph, 24.0).color(INK))
}

fn download_button(media: &Media) -> El {
    let source = media.source.clone();
    let name = media.name.clone();
    round_button("lightbox-download", &icons::DOWNLOAD, tr!("Download")).on_press(move |_: &mut State, tx: &mut Tx| {
        let source = source.clone();
        let options = FileDialogOptions { file_name: Some(name.to_string()), ..Default::default() };
        tx.save_file(options, move |s: &mut State, answer, _: &mut Tx| {
            if let Ok(Some(path)) = answer {
                s.send(Command::SaveMedia { media: source, path });
            }
        });
    })
}

pub fn view(s: &State, t: &Theme, lightbox: &Lightbox) -> El {
    let mut viewer = col()
        .key("lightbox")
        .role("dialog")
        .label(lightbox.media.name.as_ref())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(Color::BLACK.alpha(if lightbox.full_screen { 1.0 } else { 0.9 }))
        .modal_tx(false, escape)
        .on_escape(escape);
    if !lightbox.full_screen {
        viewer = viewer.child(header(s, t, lightbox));
    }
    match &lightbox.video {
        Some(video) => viewer.children(video_stage(s, lightbox, video)),
        None => viewer.child(image_stage(s, t, lightbox)),
    }
}

fn header(s: &State, t: &Theme, lightbox: &Lightbox) -> El {
    let mut header = row()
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
                .child(text(lightbox.sender_name.as_ref()).font(font::BODY_MD_SEMI).color(INK).truncate())
                .child(
                    text(tr!("{date} · {time}", date = time::divider(lightbox.ts), time = time::clock(lightbox.ts)))
                        .font(font::BODY_SM)
                        .color(muted_ink()),
                ),
        );
    if lightbox.video.is_none() {
        header = header
            .child(round_button("lightbox-zoom-out", &icons::ZOOM_OUT, tr!("Zoom out")).on_press(|s: &mut State, tx: &mut Tx| zoom(s).zoom_out(tx)))
            .child(round_button("lightbox-zoom-in", &icons::ZOOM_IN, tr!("Zoom in")).on_press(|s: &mut State, tx: &mut Tx| zoom(s).zoom_in(tx)));
    }
    header.child(download_button(&lightbox.media)).child(round_button("lightbox-close", &icons::CLOSE, tr!("Close")).on_press(close))
}

fn image_stage(s: &State, t: &Theme, lightbox: &Lightbox) -> El {
    let media = &lightbox.media;
    match s.images.pixels(s.engine.as_ref(), &media.source, MediaSize::Original) {
        Some(pixels) => {
            let (w, h) = pixels.size();
            // Kit's zoom glides aren't stepped, so zoom steps land at once.
            Preview::pane(zoom, [w as f32, h as f32], el().pixels_fit(&pixels, SurfaceFit::Fit))
                .key("lightbox-stage")
                .padding(24.0)
                .label(media.name.as_ref())
                .build_auto(&lightbox.zoom, &t.kit(), true)
        }
        None => {
            let failed = s.images.failed(&media.source, MediaSize::Original);
            col().key("lightbox-stage").grow(1.0).w_full().center().gap(12.0).child(if failed {
                text(tr!("Couldn't load this image")).font(font::BODY_MD).color(muted_ink())
            } else {
                text(tr!("Loading…")).font(font::BODY_MD).color(muted_ink())
            })
        }
    }
}

/// The video, or its poster until it is loaded, and the controls below it.
fn video_stage(s: &State, lightbox: &Lightbox, video: &Track) -> [El; 2] {
    let state = &s.session().expect("the lightbox belongs to a session").features.player;
    let status = state.status(video);
    // Kit's dark controls, whatever the theme.
    let dark = Theme::get(true);
    let kit = dark.kit();

    let mut picture = el().w_full().h_full().center();
    match status.player {
        Some(player) => picture = picture.video(player, SurfaceFit::Fit),
        None => {
            let poster = lightbox.media.thumbnail.as_ref().and_then(|p| s.images.pixels(s.engine.as_ref(), p, MediaSize::Original));
            if let Some(poster) = poster {
                picture = picture.pixels_fit(&poster, SurfaceFit::Fit).opacity(0.5);
            }
        }
    }
    let toggle = {
        let video = video.clone();
        move |s: &mut State| player::toggle(s, &video, Place::Lightbox)
    };
    let name = &lightbox.media.name;
    let (glyph, label, stage_label) = if status.playing {
        (&icons::PAUSE_SOLID, tr!("Pause"), tr!("Pause {name}", name))
    } else {
        (&icons::PLAY_SOLID, tr!("Play"), tr!("Play {name}", name))
    };
    let mut stage = el()
        .key("lightbox-stage")
        .role("button")
        .label(stage_label)
        .busy(status.loading)
        .focusable(true)
        .autofocus()
        .grow(1.0)
        .min_h(0.0)
        .w_full()
        .px(if lightbox.full_screen { 0.0 } else { 24.0 })
        .center()
        .child(picture)
        .on_press(toggle.clone());
    if let Some((message, detail)) = status.failure {
        stage = stage.child(
            col()
                .role("alert")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .center()
                .gap(12.0)
                .child(icon(&icons::ERROR, 32.0).color(INK))
                .child(text(message.tr()).font(font::BODY_LG_SEMI).color(INK))
                .child(text(detail).font(font::BODY_SM).color(muted_ink()).max_w(560.0).wrap().align(rune::Align::Center)),
        );
    } else if status.loading {
        stage = stage.child(
            el().absolute(0.0, 0.0).w_full().h_full().center().child(Spinner::new().size(40.0).color(INK).build(&kit)),
        );
    }

    let silent = state.muted || state.volume == 0.0;
    let (volume_glyph, volume_label) = if silent { (&icons::VOLUME_OFF_SOLID, tr!(ctx: "sound", "Unmute")) } else { (&icons::VOLUME_ON_SOLID, tr!(ctx: "sound", "Mute")) };
    let (screen_glyph, screen_label) =
        if lightbox.full_screen { (&icons::EXIT_FULL_SCREEN, tr!("Exit full screen")) } else { (&icons::FULL_SCREEN, tr!("Full screen")) };
    let controls = row()
        .key("lightbox-controls")
        .role("toolbar")
        .label(tr!("Video controls"))
        .h(64.0)
        .px(16.0)
        .gap(12.0)
        .center_y()
        .child(round_button("lightbox-play", glyph, label).on_press(toggle))
        .child(
            text(player::clock_text(&status))
                .font(font::BODY_SM)
                .font_features([(*b"tnum", 1)])
                .color(INK),
        )
        .child(el().grow(1.0).shrink().child(player::seek_bar(&kit, "lightbox", video, &status)))
        .child(round_button("lightbox-mute", volume_glyph, volume_label).on_press(toggle_muted))
        .child(
            rune_kit::Slider::new("lightbox-volume", if silent { 0.0 } else { state.volume })
                .label(tr!("Volume"))
                .hide_label()
                .control_size(rune_kit::ControlSize::Mini)
                .width(96.0)
                .on_change(|s: &mut State, volume, _| player::set_volume(s, volume, false))
                .build(&kit),
        )
        .child(round_button("lightbox-full-screen", screen_glyph, screen_label).on_press(toggle_full_screen));
    [stage, controls]
}
