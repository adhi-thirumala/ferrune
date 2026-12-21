//! Compound components: buttons, icon buttons, text fields, avatars and badges.

use ferrune_core::vm::{MediaRef, MediaSize};
use rune::{Color, Cursor, El, Icon, SurfaceFit, TextEdit, TextStyle, el, icon, row, text, text_input};

use crate::{
    app::State,
    theme::{Theme, font},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Secondary,
    Tertiary,
    Destructive,
}

/// A Compound button: 40pt (`large`) or 32pt tall, pill-shaped.
pub fn button(t: &Theme, key: &str, label: &str, kind: Kind, large: bool) -> El {
    let (fill, hover, color, border) = match kind {
        Kind::Primary => (t.bg_action_primary, t.bg_action_primary_hovered, t.text_on_solid, None),
        Kind::Secondary => (t.bg_canvas, t.bg_action_secondary_hovered, t.text_primary, Some(t.border_interactive_secondary)),
        Kind::Tertiary => (Color::TRANSPARENT, t.bg_tertiary_hovered, t.text_primary, None),
        Kind::Destructive => (t.bg_critical, t.bg_critical.mix(t.bg_canvas, 0.15), t.text_on_solid, None),
    };
    let height = if large { 40.0 } else { 32.0 };
    let mut b = row()
        .key(key)
        .role("button")
        .focusable(true)
        .h(height)
        .px(if large { 24.0 } else { 16.0 })
        .radius(height / 2.0)
        .center()
        .fill(fill)
        .hover_fill(hover)
        .cursor(Cursor::Pointer)
        .child(text(label).font(if large { font::BODY_LG_SEMI } else { font::BODY_MD_SEMI }).color(color));
    if let Some(border) = border {
        b = b.border(1.0, border);
    }
    b
}

/// A disabled-looking button that ignores presses.
pub fn button_disabled(t: &Theme, key: &str, label: &str, large: bool) -> El {
    let height = if large { 40.0 } else { 32.0 };
    row()
        .key(key)
        .role("button")
        .disabled(true)
        .h(height)
        .px(if large { 24.0 } else { 16.0 })
        .radius(height / 2.0)
        .center()
        .fill(t.bg_action_primary_disabled)
        .child(text(label).font(if large { font::BODY_LG_SEMI } else { font::BODY_MD_SEMI }).color(t.text_on_solid))
}

/// A round, borderless icon button with a hover disc, as in Element's headers and toolbars.
pub fn icon_button(t: &Theme, key: &str, glyph: &'static Icon, label: &str, size: f32) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .help(label)
        .focusable(true)
        .size(size, size)
        .radius(size / 2.0)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .cursor(Cursor::Pointer)
        .child(icon(glyph, (size * 0.6).round()).color(t.icon_secondary))
}

/// A Compound text field: 1pt border, 8pt radius, focus ring in the focus colour.
pub fn field(t: &Theme, key: &str, edit: &TextEdit, placeholder: &str, style: TextStyle) -> El {
    text_input(edit, style)
        .key(key)
        .single_line()
        .label(placeholder)
        .placeholder(placeholder, t.text_secondary)
        .color(t.text_primary)
        .w_full()
        .px(12.0)
        // 40pt tall like Compound's inputs, the 1pt border included.
        .py((38.0 - if style.line_height > 0.0 { style.line_height } else { style.size * 1.25 }) / 2.0)
        .radius(8.0)
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_primary)
        .hover_border(t.border_interactive_hovered)
        .focus_within_ring(2.0, 0.0, t.border_focused)
}

/// A count or dot badge for unread state.
pub fn badge(t: &Theme, count: u64, highlight: bool) -> El {
    let (fill, color) = if highlight { (t.bg_accent, t.text_on_solid) } else { (t.bg_subtle_primary, t.text_primary) };
    let label = if count > 99 { "99+".to_owned() } else { count.to_string() };
    row()
        .h(20.0)
        .min_w(20.0)
        .px(6.0)
        .radius(10.0)
        .center()
        .fill(fill)
        .child(text(label).font(font::BODY_SM_SEMI).color(color))
}

pub fn dot(color: Color) -> El {
    el().size(8.0, 8.0).radius(4.0).fill(color)
}

/// An avatar: the image when it has loaded, else Element's coloured initial.
pub fn avatar(s: &State, t: &Theme, id: &str, name: &str, media: Option<&MediaRef>, size: f32) -> El {
    let px = (size * 2.0).ceil() as u32;
    let pixels = media.and_then(|m| s.images.pixels(s.engine.as_ref(), m, MediaSize::Thumbnail(px.max(64))));
    let disc = el().size(size, size).radius(size / 2.0).clip_rounded(size / 2.0).a11y_hidden();
    match pixels {
        Some(pixels) => disc.pixels_fit(&pixels, SurfaceFit::Fill),
        None => {
            let (fg, bg) = t.id_color(id);
            let initial: String = name
                .trim_start_matches(['@', '#', '!'])
                .chars()
                .find(|c| c.is_alphanumeric())
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_else(|| "?".into());
            disc.fill(bg).center().child(
                text(initial).font(TextStyle::new((size * 0.55).round(), 600.0).lh(size)).color(fg),
            )
        }
    }
}
