//! Composer suggestions, as in Element: `@` suggests room members and inserts them as mention
//! pills, `:` suggests emoji by shortcode, and `/` at the start suggests commands.

use emojis::Emoji;
use ferrune_core::{Command, vm::Member};
use ferrune_l10n::tr;
use rune::{Align, Color, Cursor, El, Key, KeyEvent, ScrollSpec, Side, Tx, col, el, row, text};

use crate::{
    app::{RoomView, State},
    theme::{Theme, font},
    ui::{
        commands::{self, SlashCommand},
        composer, emoji_picker,
        widgets::avatar,
    },
};

const EMOJI_LIMIT: usize = 8;
/// Characters after `:` before emoji suggestions appear, as in Element.
const EMOJI_MIN_QUERY: usize = 2;

pub enum Suggestions {
    Members(Box<[Member]>),
    Emoji(Vec<&'static Emoji>),
    Commands(Vec<&'static SlashCommand>),
    /// The command whose arguments are being typed: a reminder of them, nothing to pick.
    Usage(&'static SlashCommand),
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
            Suggestions::Commands(commands) => commands.len(),
            Suggestions::Usage(_) => 0,
        }
    }
}

/// Re-reads the word before the caret and opens, updates or closes the suggestions. Runs
/// after every edit and caret move in view `id`'s composer.
pub fn refresh(s: &mut State, id: &str) {
    let perms = s.session().and_then(|s| s.room.as_ref()?.details.as_ref()).map(|details| details.perms).unwrap_or_default();
    let Some(view) = s.view_mut(id) else { return };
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
            if view.autocomplete.as_ref().is_some_and(|ac| ac.start == start && ac.query == query && matches!(ac.suggestions, Suggestions::Emoji(_))) {
                return;
            }
            let emoji = emoji_matches(&query.to_lowercase());
            view.autocomplete = (!emoji.is_empty())
                .then(|| Autocomplete { start, query: query.to_owned(), suggestions: Suggestions::Emoji(emoji), selected: 0 });
            None
        }
        _ => {
            let commands::Input::Command { name, args } = commands::parse(&edit.text) else {
                view.autocomplete = None;
                return;
            };
            let (query, in_name) = (name.to_lowercase(), edit.focus <= 1 + name.len());
            let suggestions = if in_name {
                Some(commands::suggest(&query, &perms)).filter(|found| !found.is_empty()).map(Suggestions::Commands)
            } else {
                commands::find(&query).filter(|command| edit.focus >= args && command.args.is_some()).map(Suggestions::Usage)
            };
            let selected = view.autocomplete.as_ref().filter(|ac| ac.query == query && matches!(ac.suggestions, Suggestions::Commands(_))).map_or(0, |ac| ac.selected);
            view.autocomplete = suggestions.map(|suggestions| Autocomplete { start: 0, query, suggestions, selected });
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
/// the emoji or command itself.
pub fn accept(s: &mut State, id: &str, index: usize, tx: &mut Tx) {
    let Some(view) = s.view_mut(id) else { return };
    let Some(ac) = view.autocomplete.take() else { return };
    let range = ac.start..view.composer.focus;
    let thread = view.is_thread;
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
            emoji_picker::remember(s, emoji);
        }
        Suggestions::Commands(commands) => {
            let Some(command) = commands.get(index) else { return };
            let commands::Input::Command { name, .. } = commands::parse(&view.composer.text) else { return };
            view.composer.set_selection(0, 1 + name.len());
            view.composer.insert(&format!("/{} ", command.name));
        }
        Suggestions::Usage(_) => return,
    }
    tx.focus(composer::key(thread, "composer"), false);
    composer::changed(s, id);
}

/// Keys that move through and accept the open suggestions of view `id`.
pub fn on_key(s: &mut State, id: &str, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(view) = s.view_mut(id) else { return false };
    let Some(ac) = &mut view.autocomplete else { return false };
    let plain = !(key.mods.shift || key.mods.cmd || key.mods.alt || key.mods.ctrl);
    let count = ac.len();
    match key.key {
        Key::Escape => {
            view.autocomplete = None;
            true
        }
        Key::Up | Key::Down if count > 0 && plain => {
            ac.selected = if key.key == Key::Up { (ac.selected + count - 1) % count } else { (ac.selected + 1) % count };
            tx.scroll_into_view(item_key(view.is_thread, ac.selected));
            true
        }
        // A command typed out in full runs rather than being completed to itself.
        Key::Enter if matches!(&ac.suggestions, Suggestions::Commands(found) if found.get(ac.selected).is_some_and(|command| command.matches(&ac.query))) => {
            view.autocomplete = None;
            false
        }
        Key::Tab | Key::Enter if count > 0 && plain => {
            let selected = ac.selected;
            accept(s, id, selected, tx);
            true
        }
        _ => false,
    }
}

fn item_key(is_thread: bool, index: usize) -> String {
    composer::key(is_thread, &format!("autocomplete-{index}"))
}

/// The suggestion list above `view`'s composer.
pub fn popup(s: &State, t: &Theme, view: &RoomView, ac: &Autocomplete) -> El {
    let title = match &ac.suggestions {
        Suggestions::Members(_) => tr!("Members"),
        Suggestions::Emoji(_) => tr!("Emoji"),
        Suggestions::Commands(_) | Suggestions::Usage(_) => tr!("Commands"),
    };
    let item = |i: usize, lead: Option<El>, label: &str, detail: &str| {
        let selected = i == ac.selected;
        row()
            .key(item_key(view.is_thread, i))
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
            .children(lead)
            .child(text(label).font(font::BODY_MD_MEDIUM).color(t.text_primary).shrink().truncate())
            .child(text(detail).font(font::BODY_SM).color(t.text_secondary).shrink().truncate())
            .on_press({
                let id = view.id.clone();
                move |s: &mut State, tx: &mut Tx| accept(s, &id, i, tx)
            })
    };
    let rows: Vec<El> = match &ac.suggestions {
        Suggestions::Members(members) => members
            .iter()
            .enumerate()
            .map(|(i, m)| item(i, Some(avatar(s, t, &m.user_id, &m.name, m.avatar.as_ref(), 24.0)), &m.name, &m.user_id))
            .collect(),
        Suggestions::Emoji(emoji) => emoji
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let code = e.shortcode().map(|c| format!(":{c}:")).unwrap_or_default();
                item(i, Some(text(e.as_str()).font(font::BODY_LG).w(24.0)), &code, e.name())
            })
            .collect(),
        Suggestions::Commands(commands) => {
            commands.iter().enumerate().map(|(i, command)| item(i, None, &command.usage(), command.description.tr())).collect()
        }
        Suggestions::Usage(command) => vec![
            col()
                .role("status")
                .px(12.0)
                .py(6.0)
                .gap(2.0)
                .child(text(command.usage()).font(font::BODY_MD_MEDIUM).color(t.text_primary))
                .child(text(command.description.tr()).font(font::BODY_SM).color(t.text_secondary).wrap()),
        ],
    };
    let mut list = col()
        .key(composer::key(view.is_thread, "autocomplete"))
        .role("listbox")
        .label(title)
        .anchored(composer::key(view.is_thread, "composer-box"), Side::Top, Align::Start, 8.0)
        .min_w(if view.is_thread { 300.0 } else { 360.0 })
        .max_w(if view.is_thread { 336.0 } else { 640.0 })
        .max_h(336.0)
        .scroll(ScrollSpec::default())
        .padding(8.0)
        .gap(2.0)
        .radius(12.0)
        .fill(t.bg_canvas_level1)
        .border(1.0, t.separator)
        .shadow(4.0, 24.0, Color::BLACK.alpha(if t.dark { 0.5 } else { 0.15 }));
    if rows.is_empty() {
        list = list.child(el().h(40.0).px(12.0).center_y().child(text(tr!("No matching members")).font(font::BODY_MD).color(t.text_secondary)));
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
    use crate::ui::{self, format, scenes::SCENES};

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
    fn completing_at_home_replaces_the_whole_command() {
        let mut rt = room();
        type_text(&mut rt, "/he");
        press(&mut rt, Key::Home);
        press(&mut rt, Key::Tab);
        assert_eq!(view(&rt).composer.text, "/help ");
    }

    #[test]
    fn replacing_a_command_by_an_emoji_query_changes_the_suggestions() {
        let mut rt = room();
        type_text(&mut rt, "/he");
        let id = view(&rt).id.clone();
        rt.update(|s, _| {
            s.view_mut(&id).unwrap().composer.replace_text(":he");
            refresh(s, &id);
        });
        press(&mut rt, Key::Tab);
        let result = &view(&rt).composer.text;
        assert!(emojis::get(result).is_some(), "{result}");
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
        assert!(rt.accessibility_action("emoji-button", Action::Click, None));
        rt.frame(0.0);
        assert!(rt.accessibility_action("emoji-🎉", Action::Click, None));
        rt.frame(0.0);
        assert_eq!(view(&rt).composer.text, "party 🎉🎉");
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
        assert_eq!(format::markdown(composer), "hi [Cassie](https://matrix.to/#/@cassie:example.org) ");
        assert_eq!(format::compose(composer).1.first().map(|user| &**user), Some("@cassie:example.org"));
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
