//! Element's emoji picker: a popover with a search field, category tabs, recently used emoji
//! and a hover preview. It inserts into the composer or reacts to a message.

use std::{borrow::Cow, sync::Arc};

use emojis::{Emoji, Group};
use ferrune_core::{Command, vm::ItemKey};
use ferrune_l10n::{Msg, msg, tr, trn};
use rune::{Align, Color, Cursor, El, ScrollSpec, Side, TextEdit, Tx, col, el, icon, row, text, text_input};

use crate::{
    app::State,
    icons,
    theme::{Theme, font},
    ui::composer,
};

const COLUMNS: usize = 8;
const CELL: f32 = 40.0;
/// Two rows in the picker's recent tab, most recent first.
const RECENT: usize = 2 * COLUMNS;

const GROUPS: [(Group, &str, Msg); 9] = [
    (Group::SmileysAndEmotion, "😀", msg!(ctx: "emoji category", "Smileys & Emotion")),
    (Group::PeopleAndBody, "👋", msg!(ctx: "emoji category", "People & Body")),
    (Group::AnimalsAndNature, "🐱", msg!(ctx: "emoji category", "Animals & Nature")),
    (Group::FoodAndDrink, "🍎", msg!(ctx: "emoji category", "Food & Drink")),
    (Group::TravelAndPlaces, "✈️", msg!(ctx: "emoji category", "Travel & Places")),
    (Group::Activities, "⚽", msg!(ctx: "emoji category", "Activities")),
    (Group::Objects, "💡", msg!(ctx: "emoji category", "Objects")),
    (Group::Symbols, "🔣", msg!(ctx: "emoji category", "Symbols")),
    (Group::Flags, "🏁", msg!(ctx: "emoji category", "Flags")),
];

/// Where a picked emoji goes.
pub enum Target {
    /// Into the composer of this room, or of this thread.
    Composer { view: Arc<str>, thread: bool },
    React { item: ItemKey, row: Arc<str> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Recent,
    Group(Group),
}

pub struct Picker {
    pub target: Target,
    pub search: TextEdit,
    pub tab: Tab,
    /// The emoji the grid shows: the tab's, or the search results.
    shown: Vec<&'static Emoji>,
    version: u64,
    hovered: Option<&'static Emoji>,
}

#[derive(Default)]
pub struct EmojiState {
    pub picker: Option<Picker>,
    pub recent: Vec<&'static Emoji>,
}

impl EmojiState {
    /// Shows the picker for `target`, on the recently used tab when there are any.
    pub fn show(&mut self, target: Target) {
        let tab = if self.recent.is_empty() { Tab::Group(Group::SmileysAndEmotion) } else { Tab::Recent };
        self.picker = Some(Picker { target, search: TextEdit::default(), tab, shown: Vec::new(), version: 0, hovered: None });
        self.refresh();
    }

    pub fn restore(saved: &[String]) -> Self {
        let mut state = Self::default();
        for emoji in saved.iter().rev().filter_map(|glyph| emojis::get(glyph)) {
            state.promote(emoji);
        }
        state
    }

    fn promote(&mut self, emoji: &'static Emoji) {
        self.recent.retain(|e| *e != emoji);
        self.recent.truncate(RECENT - 1);
        self.recent.insert(0, emoji);
    }

    fn refresh(&mut self) {
        let Some(picker) = &mut self.picker else { return };
        picker.shown.clear();
        let query = picker.search.text.trim();
        if !query.is_empty() {
            let query = query.to_lowercase();
            picker.shown.extend(
                emojis::iter().filter(|e| e.name().contains(&query) || e.shortcodes().any(|code| code.contains(&query))),
            );
        } else {
            match picker.tab {
                Tab::Recent => picker.shown.extend_from_slice(&self.recent),
                Tab::Group(group) => picker.shown.extend(group.emojis()),
            }
        }
        picker.version += 1;
    }
}

/// Opens the picker for `target` with the search field focused. Reacting keeps the message's
/// action bar up, as its menu would.
pub fn open(s: &mut State, target: Target, tx: &mut Tx) {
    let Some(session) = s.session_mut() else { return };
    if let (Target::React { row, .. }, Some(view)) = (&target, session.room.as_mut()) {
        view.menu = Some(row.clone());
    }
    session.emoji.show(target);
    tx.focus("emoji-search", false);
}

fn close(s: &mut State) -> Option<Target> {
    let session = s.session_mut()?;
    let target = session.emoji.picker.take()?.target;
    if let Target::React { row, .. } = &target
        && let Some(view) = session.room.as_mut()
        && view.menu.as_ref() == Some(row)
    {
        view.menu = None;
    }
    Some(target)
}

/// Closes the picker without picking anything.
fn dismiss(s: &mut State, tx: &mut Tx) {
    if let Some(Target::Composer { view, .. }) = close(s) {
        composer::refocus(s, &view, tx);
    }
}

pub(super) fn remember(s: &mut State, emoji: &'static Emoji) {
    let Some(session) = s.session_mut() else { return };
    if session.emoji.recent.first() == Some(&emoji) {
        return;
    }
    session.emoji.promote(emoji);
    let recent = session.emoji.recent.iter().map(|e| e.as_str()).collect();
    s.send(Command::SaveRecentEmoji(recent));
}

/// Sends `emoji` where the picker points, remembers it as recently used and closes the picker.
pub fn pick(s: &mut State, emoji: &'static Emoji, tx: &mut Tx) {
    let Some(target) = close(s) else { return };
    remember(s, emoji);
    match target {
        Target::Composer { view, .. } => composer::insert(s, &view, emoji.as_str(), tx),
        Target::React { item, .. } => s.send(Command::React { item, key: emoji.as_str().to_owned() }),
    }
}

fn picker_mut(s: &mut State) -> Option<&mut Picker> {
    s.session_mut().and_then(|session| session.emoji.picker.as_mut())
}

pub fn view(t: &Theme, emoji: &EmojiState) -> El {
    let Some(picker) = &emoji.picker else { return el() };
    let rows = picker.shown.len().div_ceil(COLUMNS);
    let mut popover = col()
        .key("emoji-picker")
        .role("dialog")
        .label(tr!("Emoji picker"))
        .w(COLUMNS as f32 * CELL + 24.0)
        .h(440.0)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(t.bg_canvas_level1)
        .border(1.0, t.separator)
        .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }))
        .on_escape(dismiss);
    popover = match &picker.target {
        Target::Composer { thread, .. } => popover.anchored(composer::key(*thread, "emoji-button"), Side::Top, Align::End, 8.0),
        Target::React { row, .. } => popover.anchored(format!("{row}-react"), Side::Bottom, Align::End, 4.0),
    };

    let search = text_input(&picker.search, font::BODY_MD)
        .key("emoji-search")
        .single_line()
        .label(tr!("Search"))
        .placeholder(tr!("Search"), t.text_secondary)
        .color(t.text_primary)
        .grow(1.0)
        .shrink()
        .on_edit_opt(|s: &mut State| picker_mut(s).map(|p| &mut p.search))
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(session) = s.session_mut() {
                session.emoji.refresh();
            }
        })
        .on_submit(|s: &mut State, tx: &mut Tx| {
            if let Some(&first) = picker_mut(s).and_then(|p| p.shown.first()) {
                pick(s, first, tx);
            }
        });
    let search = row()
        .mx(12.0)
        .my(12.0)
        .h(36.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.bg_canvas)
        .border(1.0, t.border_interactive_primary)
        .child(icon(&icons::SEARCH, 18.0).color(t.icon_secondary))
        .child(search);

    let searching = !picker.search.text.trim().is_empty();
    let mut tabs = row().px(8.0).gap(2.0).pb(4.0).border_sides([0.0, 0.0, 1.0, 0.0], t.separator);
    if !emoji.recent.is_empty() {
        tabs = tabs.child(tab(t, picker, Tab::Recent, tr!("Frequently used"), searching, icon(&icons::HISTORY, 18.0).color(t.icon_secondary)));
    }
    for (group, glyph, name) in GROUPS {
        tabs = tabs.child(tab(t, picker, Tab::Group(group), name.tr(), searching, text(glyph).font(font::BODY_LG)));
    }

    let title = if searching {
        Cow::Owned(trn!("{n} result", "{n} results", picker.shown.len()))
    } else {
        Cow::Borrowed(match picker.tab {
            Tab::Recent => tr!("Frequently used"),
            Tab::Group(group) => GROUPS.iter().find(|(g, ..)| *g == group).map_or("", |(.., name)| name.tr()),
        })
    };
    let grid = col()
        .key("emoji-grid")
        .grow(1.0)
        .min_h(0.0)
        .px(12.0)
        .scroll(ScrollSpec::default())
        .child(text(title).font(font::BODY_SM_SEMI).color(t.text_secondary).py(8.0))
        .child(
            col()
                .key("emoji-rows")
                .w_full()
                .growth(rune::GrowthSpec::default())
                .virtual_rows(
                    rows,
                    CELL,
                    |_: &State, i| Cow::Owned(format!("emoji-row-{i}")),
                    |s: &State, i| {
                        let t = Theme::get(s.dark.get());
                        let shown = s.session().and_then(|s| s.emoji.picker.as_ref()).map_or(&[][..], |p| &p.shown);
                        let end = (i * COLUMNS + COLUMNS).min(shown.len());
                        row().children(shown.get(i * COLUMNS..end).unwrap_or_default().iter().map(|&e| cell(t, e)))
                    },
                )
                .virtual_rows_version((picker.version, t.dark)),
        );
    let grid = if picker.shown.is_empty() {
        col().grow(1.0).center().child(text(tr!("No emoji found")).font(font::BODY_MD).color(t.text_secondary))
    } else {
        grid
    };

    let preview = match picker.hovered {
        Some(e) => row()
            .gap(12.0)
            .center_y()
            .child(text(e.as_str()).font(font::HEADING_MD))
            .child(
                col()
                    .shrink()
                    .child(text(e.name()).font(font::BODY_MD_SEMI).color(t.text_primary).truncate())
                    .child(text(e.shortcode().map(|c| format!(":{c}:")).unwrap_or_default()).font(font::BODY_SM).color(t.text_secondary)),
            ),
        None => row().center_y().child(text(tr!("Pick an emoji")).font(font::BODY_MD).color(t.text_secondary)),
    };
    popover = popover
        .child(search)
        .child(tabs)
        .child(grid)
        .child(preview.h(56.0).px(16.0).border_sides([1.0, 0.0, 0.0, 0.0], t.separator));

    let backdrop = el().key("emoji-picker-backdrop").absolute(0.0, 0.0).w_full().h_full().on_press(dismiss);
    el().absolute(0.0, 0.0).w_full().h_full().child(backdrop).child(popover)
}

fn tab(t: &Theme, picker: &Picker, which: Tab, name: &str, searching: bool, glyph: El) -> El {
    let selected = !searching && picker.tab == which;
    el().key(match which {
        Tab::Recent => Cow::Borrowed("emoji-tab-recent"),
        Tab::Group(group) => Cow::Owned(format!("emoji-tab-{group:?}")),
    })
    .role("tab")
    .label(name)
    .help(name)
    .a11y_selected(selected)
    .focusable(true)
    .cursor(Cursor::Pointer)
    .size(32.0, 36.0)
    .center()
    .radius(6.0)
    .border_sides([0.0, 0.0, 2.0, 0.0], if selected { t.border_accent_subtle } else { Color::TRANSPARENT })
    .fill(if selected { t.bg_subtle_secondary } else { Color::TRANSPARENT })
    .hover_fill(t.bg_tertiary_hovered)
    .child(glyph)
    .on_press(move |s: &mut State| {
        if let Some(session) = s.session_mut()
            && let Some(picker) = &mut session.emoji.picker
        {
            picker.tab = which;
            picker.search.replace_text("");
            session.emoji.refresh();
        }
    })
}

fn cell(t: &Theme, emoji: &'static Emoji) -> El {
    el().key(format!("emoji-{}", emoji.as_str()))
        .role("button")
        .label(emoji.name())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .size(CELL, CELL)
        .radius(8.0)
        .center()
        .hover_fill(t.bg_tertiary_hovered)
        .child(text(emoji.as_str()).font(font::HEADING_SM))
        .on_hover_change(move |s: &mut State, inside: bool, _: &mut Tx| {
            if let Some(picker) = picker_mut(s) {
                if inside {
                    picker.hovered = Some(emoji);
                } else if picker.hovered == Some(emoji) {
                    picker.hovered = None;
                }
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| pick(s, emoji, tx))
}
