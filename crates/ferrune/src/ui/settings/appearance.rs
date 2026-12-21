//! Appearance: theme and font size, kept on this computer.

use rune::{Color, Cursor, El, Tx, col, el, row, text};

use super::{description, section};
use crate::{
    app::State,
    desktop::{DEFAULT_FONT_SIZE, FONT_SIZES, ThemeChoice},
    icons,
    theme::{Theme, font},
    ui::widgets::icon_button,
};

pub(super) fn view(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let themes = row().gap(12.0).flex_wrap().children(ThemeChoice::ALL.into_iter().map(|(choice, label)| {
        let selected = prefs.theme == choice;
        // A tiny window in the theme's own colours.
        let sample = |dark: bool| {
            let p = Theme::get(dark);
            col()
                .grow(1.0)
                .h_full()
                .padding(10.0)
                .gap(6.0)
                .fill(p.bg_canvas)
                .child(el().w(48.0).h(8.0).radius(4.0).fill(p.text_primary))
                .child(el().w(72.0).h(8.0).radius(4.0).fill(p.bg_subtle_primary))
                .child(el().w(40.0).h(16.0).radius(8.0).fill(p.bg_accent))
        };
        let preview = match choice {
            ThemeChoice::System => row().child(sample(false)).child(sample(true)),
            ThemeChoice::Light => row().child(sample(false)),
            ThemeChoice::Dark => row().child(sample(true)),
        };
        col()
            .key(format!("settings-theme-{choice:?}"))
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w(176.0)
            .gap(8.0)
            .child(
                preview
                    .w_full()
                    .h(96.0)
                    .radius(12.0)
                    .clip_rounded(12.0)
                    .border(if selected { 2.0 } else { 1.0 }, if selected { t.border_accent_subtle } else { t.separator }),
            )
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(radio(t, selected))
                    .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary)),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| s.desktop.update(|p| p.theme = choice, tx))
    }));

    let size = prefs.font_size;
    let step = |key: &str, glyph, label: &str, next: Option<u8>| {
        let button = icon_button(t, key, glyph, label, 36.0).border(1.0, t.border_interactive_secondary);
        match next.filter(|n| FONT_SIZES.contains(n)) {
            Some(next) => button.on_press(move |s: &mut State, tx: &mut Tx| s.desktop.update(|p| p.font_size = next, tx)),
            None => button.disabled(true).opacity(0.4),
        }
    };
    let font_size = section(t, "Font size")
        .child(description(t, "Text and the rest of the interface scale together."))
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(step("settings-font-smaller", &icons::MINUS, "Smaller", size.checked_sub(1)))
                .child(
                    text(if size == DEFAULT_FONT_SIZE { format!("{size} (default)") } else { size.to_string() })
                        .key("settings-font-size")
                        .font(font::BODY_LG_SEMI)
                        .color(t.text_primary)
                        .min_w(96.0)
                        .align(rune::Align::Center),
                )
                .child(step("settings-font-larger", &icons::PLUS, "Larger", size.checked_add(1))),
        )
        .child(text("The quick brown fox jumps over the lazy dog.").font(font::MESSAGE).color(t.text_primary).wrap().py(8.0));
    col().child(section(t, "Theme").child(themes)).child(font_size)
}

fn radio(t: &Theme, selected: bool) -> El {
    let ring = el().size(20.0, 20.0).radius(10.0).center().border(if selected { 6.0 } else { 1.0 }, if selected { t.bg_accent } else { t.border_interactive_primary });
    if selected { ring.fill(t.bg_canvas) } else { ring.fill(Color::TRANSPARENT) }
}
