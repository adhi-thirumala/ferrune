//! Compound components: buttons, icon buttons, text fields, avatars and badges.

use ferrune_core::vm::{MediaRef, MediaSize};
use rune::{Color, El, Icon, SurfaceFit, TextEdit, TextStyle, el, icon, text, text_input};
use rune_kit::{Badge, Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant};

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
    kit_button(t, label, kind, large).build(&t.kit()).key(key)
}

/// A disabled-looking button that ignores presses.
pub fn button_disabled(t: &Theme, key: &str, label: &str, large: bool) -> El {
    kit_button(t, label, Kind::Primary, large).disabled(true).build(&t.kit()).key(key)
}

/// The Kit button both [`button`] and [`button_disabled`] build, in Compound's skin.
fn kit_button(t: &Theme, label: &str, kind: Kind, large: bool) -> Button {
    let (font, size) =
        if large { (font::BODY_LG_SEMI, ControlSize::Large) } else { (font::BODY_MD_SEMI, ControlSize::Regular) };
    let label_text = label.to_owned();
    let b = Button::new(label.to_owned())
        .control_size(size)
        .label_with(move |_, ink| text(label_text.as_str()).font(font).color(ink));
    match kind {
        // Compound's solid dark pill: Kit's contrast surface, without its sheen and shadow.
        Kind::Primary => b.variant(ButtonVariant::Contrast).skin_with(|s| s.sheen(None).shadows(Vec::new())),
        Kind::Secondary => {
            let (fill, border) = (t.bg_canvas, t.border_interactive_secondary);
            b.variant(ButtonVariant::Outline).skin_with(move |s| s.fill(fill).ring(Some((1.0, border))))
        }
        Kind::Tertiary => b.variant(ButtonVariant::Ghost),
        Kind::Destructive => {
            let (fill, hover, ink) = (t.bg_critical, t.bg_critical.mix(t.bg_canvas, 0.15), t.text_on_solid);
            b.variant(ButtonVariant::Contrast).skin_with(move |s| {
                s.fill(fill).hover(hover).pressed(hover).ink(ink).icon(ink).sheen(None).shadows(Vec::new())
            })
        }
    }
}

/// A round, borderless icon button with a hover disc, as in Element's headers and toolbars.
pub fn icon_button(t: &Theme, key: &str, glyph: &'static Icon, label: &str, size: f32) -> El {
    // The size tier sets the corner radius; `side` keeps the exact box callers ask for.
    let size_tier = match size {
        s if s <= 20.0 => ControlSize::Small,
        s if s <= 24.0 => ControlSize::Regular,
        s if s <= 28.0 => ControlSize::Large,
        _ => ControlSize::ExtraLarge,
    };
    IconButton::from_el_with(move |ink| icon(glyph, (size * 0.6).round()).color(ink))
        .variant(IconButtonVariant::GhostMuted)
        .control_size(size_tier)
        .side(size)
        .help(label)
        .build(&t.kit())
        .key(key)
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
    // Compound's 20pt pill, whatever the Kit badge metrics.
    Badge::new(label)
        .colors(fill, color, None)
        .font(font::BODY_SM_SEMI)
        .build(&t.kit())
        .h(20.0)
        .min_w(20.0)
        .px(6.0)
        .radius(10.0)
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
