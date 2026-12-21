//! Composer keyboard behaviour from Element: `@` suggests room members and inserts them as
//! mention pills, `:` suggests emoji by shortcode, and Up in an empty composer edits your last
//! message.

use std::{fmt::Write, sync::Arc};

use emojis::Emoji;
use ferrune_core::{
    Command,
    vm::{Member, TimelineRow},
};
use rune::{Align, Color, Cursor, El, Key, KeyEvent, Side, TextEdit, Tx, col, el, row, text};

use crate::{
    app::{ComposerMode, RoomView, State},
    theme::{Theme, font},
    ui::widgets::avatar,
};

/// Emoji suggestions shown at once.
const EMOJI_LIMIT: usize = 8;
/// Characters after `:` before emoji suggestions appear, as in Element.
const EMOJI_MIN_QUERY: usize = 2;

pub enum Suggestions {
    Members(Box<[Member]>),
    Emoji(Vec<&'static Emoji>),
}

pub struct Autocomplete {
    /// Byte offset of the `@` or `:` that started the query.
    start: usize,
    query: String,
    pub suggestions: Suggestions,
    pub selected: usize,
}

impl Autocomplete {
    /// Suggestions for `query`, typed after the trigger at byte `start`, as a preview shows them.
    pub fn preview(start: usize, query: &str, suggestions: Suggestions) -> Self {
        Self { start, query: query.to_owned(), suggestions, selected: 0 }
    }

    fn len(&self) -> usize {
        match &self.suggestions {
            Suggestions::Members(members) => members.len(),
            Suggestions::Emoji(emoji) => emoji.len(),
        }
    }
}

/// Re-reads the word before the caret and opens, updates or closes the suggestions. Runs
/// after every edit and caret move in the composer.
pub fn refresh(s: &mut State, _: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    let edit = &view.composer;
    let token = (edit.anchor == edit.focus)
        .then(|| {
            let before = edit.text.get(..edit.focus)?;
            let start = before.rfind(char::is_whitespace).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
            let in_pill = edit.pills().any(|(range, _)| range.start < edit.focus && edit.focus <= range.end);
            (!in_pill).then_some((start, &before[start..]))
        })
        .flatten();
    let search = match token {
        Some((start, word)) if word.starts_with('@') => {
            let query = &word[1..];
            let unchanged = view.autocomplete.as_ref().is_some_and(|ac| {
                ac.start == start && ac.query == query && matches!(ac.suggestions, Suggestions::Members(_))
            });
            if unchanged {
                return;
            }
            let members = match view.autocomplete.take() {
                Some(Autocomplete { suggestions: Suggestions::Members(members), .. }) => members,
                _ => Box::default(),
            };
            view.autocomplete = Some(Autocomplete { start, query: query.to_owned(), suggestions: Suggestions::Members(members), selected: 0 });
            Some(query.to_owned())
        }
        Some((start, word)) if word.starts_with(':') && word[1..].chars().count() >= EMOJI_MIN_QUERY && !word[1..].contains(':') => {
            let query = &word[1..];
            if view.autocomplete.as_ref().is_some_and(|ac| ac.start == start && ac.query == query) {
                return;
            }
            let emoji = emoji_matches(&query.to_lowercase());
            view.autocomplete = (!emoji.is_empty())
                .then(|| Autocomplete { start, query: query.to_owned(), suggestions: Suggestions::Emoji(emoji), selected: 0 });
            None
        }
        _ => {
            view.autocomplete = None;
            None
        }
    };
    if let Some(query) = search {
        s.send(Command::SearchMembers(query));
    }
}

/// Emoji whose shortcodes match `query`: exact first, then prefixes, then the rest.
fn emoji_matches(query: &str) -> Vec<&'static Emoji> {
    let mut found: Vec<(u8, &'static Emoji)> = emojis::iter()
        .filter_map(|e| {
            e.shortcodes()
                .filter_map(|code| match code {
                    _ if code == query => Some(0),
                    _ if code.starts_with(query) => Some(1),
                    _ if code.contains(query) => Some(2),
                    _ => None,
                })
                .min()
                .map(|rank| (rank, e))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().take(EMOJI_LIMIT).map(|(_, e)| e).collect()
}

/// Takes the engine's answer to a member query, if it still matches what the user typed.
pub fn members(view: &mut RoomView, query: &str, found: Box<[Member]>) {
    if let Some(ac) = &mut view.autocomplete
        && ac.query == query
        && matches!(ac.suggestions, Suggestions::Members(_))
    {
        ac.suggestions = Suggestions::Members(found);
        ac.selected = 0;
    }
}

/// Replaces the typed query with suggestion `index`: a mention pill followed by a space, or
/// the emoji itself.
pub fn accept(s: &mut State, index: usize, tx: &mut Tx) {
    let Some(view) = s.room_mut() else { return };
    let Some(ac) = view.autocomplete.take() else { return };
    let range = ac.start..view.composer.focus;
    match &ac.suggestions {
        Suggestions::Members(members) => {
            let Some(member) = members.get(index) else { return };
            view.composer.replace_with_pill(range, member.user_id.as_ref(), &member.name);
            view.composer.insert(" ");
        }
        Suggestions::Emoji(emoji) => {
            let Some(emoji) = emoji.get(index) else { return };
            view.composer.set_selection(range.start, range.end);
            view.composer.insert(emoji.as_str());
        }
    }
    tx.focus("composer", false);
}

/// Composer keys that come before the text field's own: moving through and accepting
/// suggestions, and Up to edit the last message.
pub fn on_key(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(view) = s.room_mut() else { return false };
    if !view.composer.focused {
        return false;
    }
    let plain = !(key.mods.shift || key.mods.cmd || key.mods.alt || key.mods.ctrl);
    if let Some(ac) = &mut view.autocomplete {
        let count = ac.len();
        match key.key {
            Key::Escape => {
                view.autocomplete = None;
                return true;
            }
            Key::Up | Key::Down if count > 0 && plain => {
                ac.selected = if key.key == Key::Up { (ac.selected + count - 1) % count } else { (ac.selected + 1) % count };
                return true;
            }
            Key::Tab | Key::Enter if count > 0 && plain => {
                let selected = ac.selected;
                accept(s, selected, tx);
                return true;
            }
            _ => return false,
        }
    }
    if key.key == Key::Up && plain && view.composer.text.is_empty() && matches!(view.mode, ComposerMode::Normal) {
        let last = view.items.iter().rev().find(|row| matches!(&***row, TimelineRow::Event(e) if e.own && e.editable && e.is_message()));
        if let Some(row) = last.cloned()
            && let TimelineRow::Event(event) = &*row
        {
            view.composer.replace_text(event.content.summary().to_string());
            view.mode = ComposerMode::Edit { item: event.item.clone(), row: row.clone() };
            return true;
        }
    }
    false
}

/// The composer's Markdown body, with each mention pill as a matrix.to link to the user, and
/// the user IDs it mentions.
pub fn compose(edit: &TextEdit) -> (String, Box<[Arc<str>]>) {
    let mut body = String::with_capacity(edit.text.len());
    let mut mentions: Vec<Arc<str>> = Vec::new();
    let mut at = 0;
    for (range, user) in edit.pills() {
        body.push_str(&edit.text[at..range.start]);
        let Ok(id) = <&ruma::UserId>::try_from(user) else {
            body.push_str(&edit.text[range.clone()]);
            at = range.end;
            continue;
        };
        body.push('[');
        for c in edit.text[range.clone()].chars() {
            if matches!(c, '[' | ']' | '\\' | '*' | '_' | '`') {
                body.push('\\');
            }
            body.push(c);
        }
        write!(body, "]({})", id.matrix_to_uri()).expect("writing to a String");
        if !mentions.iter().any(|m| **m == *user) {
            mentions.push(Arc::from(user));
        }
        at = range.end;
    }
    body.push_str(&edit.text[at..]);
    (body, mentions.into())
}

/// The suggestion list above the composer.
pub fn popup(s: &State, t: &Theme, ac: &Autocomplete) -> El {
    let title = match &ac.suggestions {
        Suggestions::Members(_) => "Members",
        Suggestions::Emoji(_) => "Emoji",
    };
    let item = |i: usize, lead: El, label: &str, detail: &str| {
        let selected = i == ac.selected;
        row()
            .key(format!("autocomplete-{i}"))
            .role("option")
            .a11y_selected(selected)
            .cursor(Cursor::Pointer)
            .h(40.0)
            .px(12.0)
            .gap(12.0)
            .center_y()
            .radius(8.0)
            .fill(if selected { t.bg_tertiary_selected } else { Color::TRANSPARENT })
            .hover_fill(t.bg_tertiary_hovered)
            .child(lead)
            .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary).shrink().truncate())
            .child(text(detail).font(font::BODY_SM).color(t.text_secondary).shrink().truncate())
            .on_press(move |s: &mut State, tx: &mut Tx| accept(s, i, tx))
    };
    let rows: Vec<El> = match &ac.suggestions {
        Suggestions::Members(members) => members
            .iter()
            .enumerate()
            .map(|(i, m)| item(i, avatar(s, t, &m.user_id, &m.name, m.avatar.as_ref(), 24.0), &m.name, &m.user_id))
            .collect(),
        Suggestions::Emoji(emoji) => emoji
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let code = e.shortcode().map(|c| format!(":{c}:")).unwrap_or_default();
                item(i, text(e.as_str()).font(font::BODY_LG).w(24.0), &code, e.name())
            })
            .collect(),
    };
    let mut list = col()
        .key("autocomplete")
        .role("listbox")
        .label(title)
        .anchored("composer-box", Side::Top, Align::Start, 8.0)
        .min_w(360.0)
        .padding(8.0)
        .gap(2.0)
        .radius(12.0)
        .fill(t.bg_canvas_level1)
        .border(1.0, t.separator)
        .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }));
    if rows.is_empty() {
        list = list.child(el().h(40.0).px(12.0).center_y().child(text("No matching members").font(font::BODY_MD).color(t.text_secondary)));
    }
    list.children(rows)
}

#[cfg(test)]
mod tests {
    use rune::{
        Env, Key, KeyEvent, Mods, Runtime,
        a11y::{Action, ActionData},
    };

    use super::*;
    use crate::ui::{self, scenes::SCENES};

    fn room() -> Runtime<State> {
        let mut state = State::new(None, crate::desktop::Desktop::new(rune::prefs::Prefs::memory(), "logs".into()));
        let home = SCENES.iter().find(|(name, _)| *name == "home").expect("home scene").1;
        home(&mut state);
        let mut rt = Runtime::new(state, ui::view, (1280.0, 820.0), Env { system_dark: false, scale: 1.0 });
        rt.frame(0.0);
        assert!(rt.accessibility_action("composer", Action::Focus, None));
        rt.frame(0.0);
        rt
    }

    fn type_text(rt: &mut Runtime<State>, typed: &str) {
        for c in typed.chars() {
            rt.key(KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() });
            rt.frame(0.0);
        }
    }

    fn press(rt: &mut Runtime<State>, key: Key) {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(0.0);
    }

    fn view(rt: &Runtime<State>) -> &RoomView {
        rt.state.session().and_then(|s| s.room.as_ref()).expect("home opens a room")
    }

    #[test]
    fn emoji_shortcode_is_replaced_on_tab() {
        let mut rt = room();
        type_text(&mut rt, "party :tada");
        let ac = view(&rt).autocomplete.as_ref().expect("emoji suggestions open");
        assert!(matches!(&ac.suggestions, Suggestions::Emoji(found) if found[0].as_str() == "🎉"));
        press(&mut rt, Key::Tab);
        assert_eq!(view(&rt).composer.text, "party 🎉");
        assert!(view(&rt).autocomplete.is_none());
    }

    #[test]
    fn mention_is_accepted_as_pill_and_sent_as_link() {
        let mut rt = room();
        type_text(&mut rt, "hi @ca");
        let room = rt.state.session_mut().and_then(|s| s.room.as_mut()).expect("room");
        let found = Box::new([
            Member { user_id: "@carol:example.org".into(), name: "Carol".into(), avatar: None },
            Member { user_id: "@cassie:example.org".into(), name: "Cassie".into(), avatar: None },
        ]);
        members(room, "ca", found);
        rt.frame(0.0);
        press(&mut rt, Key::Down);
        press(&mut rt, Key::Enter);
        let composer = &view(&rt).composer;
        assert_eq!(composer.pills().count(), 1);
        let (body, mentions) = compose(composer);
        assert_eq!(body, "hi [Cassie](https://matrix.to/#/@cassie:example.org) ");
        assert_eq!(&*mentions, [Arc::<str>::from("@cassie:example.org")]);
    }

    #[test]
    fn emoji_picker_inserts_into_composer() {
        let mut rt = room();
        type_text(&mut rt, "nice ");
        assert!(rt.accessibility_action("emoji-button", Action::Click, None));
        rt.frame(0.0);
        assert!(rt.state.session().is_some_and(|s| s.emoji.picker.is_some()));
        assert!(rt.accessibility_action("emoji-search", Action::SetValue, Some(ActionData::Value("thumbs up".into()))));
        rt.frame(0.0);
        assert!(rt.accessibility_action("emoji-👍", Action::Click, None));
        rt.frame(0.0);
        let session = rt.state.session().expect("session");
        assert!(session.emoji.picker.is_none());
        assert_eq!(session.emoji.recent.first().map(|e| e.as_str()), Some("👍"));
        assert_eq!(view(&rt).composer.text, "nice 👍");
    }
}
