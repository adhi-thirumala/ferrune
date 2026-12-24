//! Appearance: theme, font size, message layout, chat visibility, time format and fonts.

use ferrune_l10n::tr;
use rune::{Color, Cursor, El, ScrollSpec, TextEdit, Tx, col, el, row, text};

use super::{description, section, toggle, view_mut};
use crate::{
    app::State,
    desktop::{DEFAULT_FONT_SIZE, FONT_SIZES, MessageLayout, ThemeChoice, TimeFormatChoice},
    icons,
    theme::{Theme, font},
    ui::widgets::{field, icon_button},
};

pub(super) fn view(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let themes = row().gap(12.0).flex_wrap().children(ThemeChoice::ALL.into_iter().map(|(choice, key, label)| {
        let selected = prefs.theme == choice;
        let label = label.tr();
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
            .key(format!("settings-theme-{key}"))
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
    let font_size = section(t, tr!("Font size"))
        .child(description(t, tr!("Text and the rest of the interface scale together.")))
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(step("settings-font-smaller", &icons::MINUS, tr!("Smaller"), size.checked_sub(1)))
                .child(
                    text(if size == DEFAULT_FONT_SIZE { tr!("{size} (default)", size) } else { size.to_string() })
                        .key("settings-font-size")
                        .font(font::BODY_LG_SEMI)
                        .color(t.text_primary)
                        .min_w(96.0)
                        .align(rune::Align::Center),
                )
                .child(step("settings-font-larger", &icons::PLUS, tr!("Larger"), size.checked_add(1))),
        )
        .child(text(tr!("The quick brown fox jumps over the lazy dog.")).font(font::MESSAGE).color(t.text_primary).wrap().py(8.0));

    let layouts = row().gap(12.0).flex_wrap().children(MessageLayout::ALL.into_iter().map(|(layout, key, label)| {
        let selected = prefs.message_layout == layout;
        let label = label.tr();
        col()
            .key(format!("settings-layout-{key}"))
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .w(176.0)
            .gap(8.0)
            .child(
                layout_preview(t, layout)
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
            .on_press(move |s: &mut State, tx: &mut Tx| s.desktop.update(|p| p.message_layout = layout, tx))
    }));
    let mut layout_section = section(t, tr!("Message layout"))
        .child(description(t, tr!("Choose how messages appear in the timeline.")))
        .child(layouts);
    if prefs.message_layout == MessageLayout::Modern {
        layout_section = layout_section.child(toggle(
            t,
            "settings-compact-messages",
            tr!("Use compact text and messages"),
            Some(tr!("Fit more messages on screen with tighter spacing and smaller text.")),
            prefs.compact_messages,
            true,
            |s, on, tx| s.desktop.update(|p| p.compact_messages = on, tx),
        ));
    }

    let chat = section(t, tr!("Chat"))
        .child(toggle(
            t,
            "settings-show-avatars",
            tr!("Show avatars in chat"),
            Some(tr!("Show people's profile pictures next to their messages.")),
            prefs.show_avatars,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_avatars = on, tx),
        ))
        .child(toggle(
            t,
            "settings-show-read-receipts",
            tr!("Show read receipts sent by other users"),
            Some(tr!("See when other people have read your messages.")),
            prefs.show_read_receipts,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_read_receipts = on, tx),
        ))
        .child(toggle(
            t,
            "settings-show-typing",
            tr!("Show typing notifications"),
            Some(tr!("See when other people are typing.")),
            prefs.show_typing,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_typing = on, tx),
        ))
        .child(toggle(
            t,
            "settings-show-join-leave",
            tr!("Show join/leave messages"),
            Some(tr!("Show when people join, leave, are invited or are removed.")),
            prefs.show_join_leave,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_join_leave = on, tx),
        ))
        .child(toggle(
            t,
            "settings-show-avatar-changes",
            tr!("Show avatar changes"),
            Some(tr!("Show when someone changes their profile picture.")),
            prefs.show_avatar_changes,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_avatar_changes = on, tx),
        ))
        .child(toggle(
            t,
            "settings-show-name-changes",
            tr!("Show display name changes"),
            Some(tr!("Show when someone changes their display name.")),
            prefs.show_name_changes,
            true,
            |s, on, tx| s.desktop.update(|p| p.show_name_changes = on, tx),
        ))
        .child(toggle(
            t,
            "settings-always-timestamps",
            tr!("Always show timestamps"),
            Some(tr!("Show the time on every message, not only on hover.")),
            prefs.always_show_timestamps,
            true,
            |s, on, tx| s.desktop.update(|p| p.always_show_timestamps = on, tx),
        ));

    let time = row().gap(20.0).flex_wrap().children(TimeFormatChoice::ALL.into_iter().map(|(choice, key, label)| {
        let selected = prefs.time_format == choice;
        let label = label.tr();
        row()
            .key(format!("settings-time-{key}"))
            .role("radio")
            .label(label)
            .checked(selected)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .gap(8.0)
            .center_y()
            .py(6.0)
            .child(radio(t, selected))
            .child(text(label).font(font::BODY_MD).color(t.text_primary))
            .on_press(move |s: &mut State, tx: &mut Tx| s.desktop.update(|p| p.time_format = choice, tx))
    }));
    let time_section = section(t, tr!("Time format")).child(description(t, tr!("How times appear in the room list and timeline."))).child(time);

    let fonts = fonts_section(s, t);

    col()
        .child(section(t, tr!("Theme")).child(themes))
        .child(font_size)
        .child(fonts)
        .child(layout_section)
        .child(chat)
        .child(time_section)
}

/// The fonts section: a system interface font and a custom monospace font, each with a
/// name field and the families Rune finds installed on this computer.
fn fonts_section(s: &State, t: &Theme) -> El {
    let prefs = &s.desktop.prefs;
    let mut section_el = section(t, tr!("Fonts"))
        .child(description(t, tr!("Fonts apply right away. Emoji keep their own colour font.")))
        .child(toggle(
            t,
            "settings-use-system-font",
            tr!("Use a system font"),
            Some(tr!("Write the interface in a font installed on this computer instead of the bundled Inter.")),
            prefs.use_system_font,
            true,
            |s, on, tx| s.desktop.update(|p| p.use_system_font = on, tx),
        ));
    let settings = s.session().and_then(|s| s.settings.as_deref());
    if prefs.use_system_font {
        if let Some(view) = settings {
            section_el = section_el.child(
                field(t, "settings-sans-font", &view.sans_font, tr!("Font name"), font::BODY_MD)
                    .on_edit_opt(|s: &mut State| view_mut(s).map(|v| &mut v.sans_font))
                    .on_submit(commit_fonts)
                    .on_focus_change(|s, focused, tx| {
                        if !focused {
                            commit_fonts(s, tx);
                        }
                    }),
            );
        }
        section_el = section_el
            .child(font_list(s, t, "settings-sans-font-list", false, &prefs.system_font, choose_sans))
            .child(description(t, tr!("Pick a family below or type its name. A name that isn't installed falls back to Inter.")));
    }
    section_el = section_el.child(toggle(
        t,
        "settings-custom-monospace",
        tr!("Custom monospace font"),
        Some(tr!("Use a different font for code blocks and monospace text.")),
        prefs.custom_monospace,
        true,
        |s, on, tx| s.desktop.update(|p| p.custom_monospace = on, tx),
    ));
    if prefs.custom_monospace {
        if let Some(view) = settings {
            section_el = section_el.child(
                field(t, "settings-mono-font", &view.mono_font, tr!("Font name"), font::BODY_MD)
                    .on_edit_opt(|s: &mut State| view_mut(s).map(|v| &mut v.mono_font))
                    .on_submit(commit_fonts)
                    .on_focus_change(|s, focused, tx| {
                        if !focused {
                            commit_fonts(s, tx);
                        }
                    }),
            );
        }
        section_el = section_el
            .child(font_list(s, t, "settings-mono-font-list", true, &prefs.monospace_font, choose_mono))
            .child(description(t, tr!("Pick a monospace family below or type its name. A name that isn't installed falls back to the default monospace font.")));
    }
    section_el
}

/// Applies the names typed into the font fields, which Rune falls back from when unknown.
fn commit_fonts(s: &mut State, tx: &mut Tx) {
    let (sans, mono) = match s.session().and_then(|s| s.settings.as_deref()) {
        Some(view) => (view.sans_font.text.trim().to_owned(), view.mono_font.text.trim().to_owned()),
        None => return,
    };
    s.desktop.update(
        |p| {
            p.system_font = sans;
            p.monospace_font = mono;
        },
        tx,
    );
}

fn choose_sans(s: &mut State, name: &str, tx: &mut Tx) {
    if let Some(view) = view_mut(s) {
        view.sans_font = TextEdit::new(name);
    }
    let name = name.to_owned();
    s.desktop.update(|p| p.system_font = name, tx);
}

fn choose_mono(s: &mut State, name: &str, tx: &mut Tx) {
    if let Some(view) = view_mut(s) {
        view.mono_font = TextEdit::new(name);
    }
    let name = name.to_owned();
    s.desktop.update(|p| p.monospace_font = name, tx);
}

/// Installed font families as a scrollable list; choosing one applies it at once.
fn font_list(
    s: &State,
    t: &Theme,
    key: &'static str,
    mono_only: bool,
    current: &str,
    choose: fn(&mut State, &str, &mut Tx),
) -> El {
    let names: std::sync::Arc<[String]> = text::installed_families()
        .iter()
        .filter(|family| !mono_only || family.monospace())
        .map(|family| family.name().to_owned())
        .collect::<Vec<_>>()
        .into();
    let key_closure = key;
    let key_names = names.clone();
    let row_names = names.clone();
    let selected = current.to_owned();
    let rows = col()
        .w_full()
        .growth(rune::GrowthSpec::default())
        .virtual_rows(
            names.len(),
            32.0,
            move |_: &State, i| match key_names.get(i) {
                Some(name) => std::borrow::Cow::Owned(format!("{key_closure}-{name}")),
                None => std::borrow::Cow::Borrowed("missing"),
            },
            move |s: &State, i| {
                let Some(name) = row_names.get(i) else { return el().h(32.0) };
                let t = Theme::get(s.dark.get());
                let is_current = name.eq_ignore_ascii_case(selected.trim());
                let chosen = name.clone();
                row()
                    .key(format!("{key}-{name}"))
                    .role("option")
                    .label(tr!("Use {name}", name))
                    .a11y_selected(is_current)
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .h(32.0)
                    .px(10.0)
                    .gap(8.0)
                    .center_y()
                    .fill(if is_current { t.bg_tertiary_selected } else { Color::TRANSPARENT })
                    .hover_fill(t.bg_tertiary_hovered)
                    .child(text(name.as_str()).font(font::BODY_MD).color(t.text_primary).truncate())
                    .on_press(move |s: &mut State, tx: &mut Tx| choose(s, &chosen, tx))
            },
        )
        .virtual_rows_version((s.desktop.revision, t.dark));
    let body = if names.is_empty() {
        col().padding(12.0).child(text(tr!("No installed fonts found. Type a name above.")).font(font::BODY_SM).color(t.text_secondary))
    } else {
        rows
    };
    col()
        .w_full()
        .gap(6.0)
        .child(text(tr!("Installed fonts")).font(font::BODY_SM_SEMI).color(t.text_secondary))
        .child(
            col()
                .key(key)
                .role("listbox")
                .label(tr!("Installed fonts"))
                .w_full()
                .h(160.0)
                .radius(8.0)
                .border(1.0, t.separator)
                .scroll(ScrollSpec::default())
                .child(body),
        )
}

/// A small mock of each timeline layout, in the theme's own colours.
fn layout_preview(t: &Theme, layout: MessageLayout) -> El {
    let bar = |color: Color, w: f32, h: f32| el().w(w).h(h).radius(h / 2.0).fill(color);
    let frame = col().w_full().h_full().padding(10.0).gap(6.0).fill(t.bg_canvas);
    match layout {
        MessageLayout::Modern => frame.child(
            row().gap(6.0).items_start()
                .child(el().size(14.0, 14.0).radius(7.0).fill(t.bg_decorative[1]))
                .child(
                    col().grow(1.0).shrink().gap(4.0)
                        .child(row().gap(4.0).center_y().child(bar(t.text_primary, 30.0, 5.0)).child(bar(t.text_secondary, 16.0, 4.0)))
                        .child(bar(t.bg_subtle_primary, 88.0, 5.0))
                        .child(bar(t.bg_subtle_primary, 64.0, 5.0)),
                ),
        ),
        MessageLayout::Irc => frame.children((0..3).map(|i| {
            let widths = [26.0, 34.0, 20.0];
            row().gap(6.0).center_y()
                .child(bar(t.text_secondary, 16.0, 4.0))
                .child(row().w(34.0).justify_end().child(bar(t.text_decorative[i % 6], 30.0, 5.0)))
                .child(bar(t.bg_subtle_primary, widths[i], 5.0))
        })),
        MessageLayout::Bubbles => frame
            .child(row().justify_start().child(col().padding(5.0).radius(8.0).fill(t.bg_subtle_secondary).child(bar(t.text_primary, 62.0, 5.0))))
            .child(row().justify_end().child(col().padding(5.0).radius(8.0).fill(t.bg_accent).child(bar(t.text_on_solid, 74.0, 5.0))))
            .child(row().justify_start().child(col().padding(5.0).radius(8.0).fill(t.bg_subtle_secondary).child(bar(t.text_primary, 44.0, 5.0)))),
    }
}

fn radio(t: &Theme, selected: bool) -> El {
    let ring = el().size(20.0, 20.0).radius(10.0).center().border(if selected { 6.0 } else { 1.0 }, if selected { t.bg_accent } else { t.border_interactive_primary });
    if selected { ring.fill(t.bg_canvas) } else { ring.fill(Color::TRANSPARENT) }
}
