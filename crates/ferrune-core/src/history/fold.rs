//! What each event of a room's history is, and how later events change earlier ones.
//!
//! The walker goes back in time, so an edit, reaction, vote or redaction is met before the event
//! it is about. [`Fold`] keeps those until their target turns up.

use std::collections::HashMap;

use matrix_sdk::{
    deserialized_responses::TimelineEvent,
    ruma::{
        MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedUserId,
        events::{
            AnySyncTimelineEvent,
            poll::{PollResponseData, compile_unstable_poll_results, unstable_start::UnstablePollStartContentBlock},
        },
        room_version_rules::RoomVersionRules,
        serde::Raw,
    },
};
use matrix_sdk_ui::timeline::default_event_filter;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, value::to_raw_value};

const POLL_START: &str = "org.matrix.msc3381.poll.start";

/// An event that shows in the timeline, with what later events did to it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Item {
    pub id: OwnedEventId,
    pub sender: OwnedUserId,
    pub ts: i64,
    pub kind: String,
    /// The whole decrypted event. Its content is the latest edit's, and empty once redacted.
    json: Map<String, Value>,
    encrypted: bool,
    /// Why the event couldn't be decrypted, once known; `Some` from the start for such events.
    pub undecryptable: Option<String>,
    pub redacted: bool,
    /// When the shown edit was made.
    pub edited: Option<i64>,
    /// Users by reaction, in the order the keys were last used.
    pub reactions: Vec<(String, Vec<OwnedUserId>)>,
    /// Replies in the thread this event starts.
    pub thread_replies: u32,
    votes: Vec<Vote>,
    poll_ended: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Vote {
    sender: OwnedUserId,
    ts: i64,
    answers: Vec<String>,
}

/// A new version of an event's content.
#[derive(Clone, Debug)]
pub(super) struct Edit {
    id: OwnedEventId,
    sender: OwnedUserId,
    ts: i64,
    kind: String,
    encrypted: bool,
    content: Map<String, Value>,
}

/// A poll with its votes counted.
#[derive(Debug, PartialEq)]
pub(super) struct Poll {
    pub question: String,
    /// Answers with their votes; `None` while the poll hides them.
    pub answers: Vec<(String, Option<usize>)>,
    pub ended: bool,
}

/// What an event does to the timeline.
#[derive(Debug)]
pub(super) enum Effect {
    Show(Box<Item>),
    Edit { target: OwnedEventId, edit: Edit },
    Redact { target: OwnedEventId },
    React { id: OwnedEventId, target: OwnedEventId, key: String, sender: OwnedUserId },
    Vote { id: OwnedEventId, target: OwnedEventId, vote: Vote },
    EndPoll { id: OwnedEventId, target: OwnedEventId, sender: OwnedUserId, ts: i64 },
    /// Nothing people see: call signalling, verification, and the like.
    None,
}

impl Effect {
    pub fn of(event: &TimelineEvent, rules: &RoomVersionRules) -> Self {
        let Ok(json) = serde_json::from_str::<Map<String, Value>>(event.raw().json().get()) else { return Self::None };
        let text = |key: &str| json.get(key).and_then(Value::as_str);
        let (Some(id), Some(sender), Some(kind)) = (
            text("event_id").and_then(|id| OwnedEventId::try_from(id).ok()),
            text("sender").and_then(|id| OwnedUserId::try_from(id).ok()),
            text("type").map(str::to_owned),
        ) else {
            return Self::None;
        };
        let ts = event.timestamp().map_or(0, |ts| ts.0.into());
        let encrypted = event.encryption_info().is_some();
        let undecryptable = event.kind.is_utd();
        let content = json.get("content").and_then(Value::as_object);
        let field = |key: &str| content.and_then(|c| c.get(key));
        let relation = field("m.relates_to").and_then(Value::as_object);
        let related = |key: &str| {
            relation.and_then(|r| r.get(key)).and_then(Value::as_str).and_then(|id| OwnedEventId::try_from(id).ok())
        };
        let state = json.contains_key("state_key");

        if kind == "m.room.redaction" {
            // The target moved into the content with room version 11.
            let target = if rules.redaction.content_field_redacts { field("redacts").and_then(Value::as_str) } else { text("redacts") };
            return match target.and_then(|id| OwnedEventId::try_from(id).ok()) {
                Some(target) => Self::Redact { target },
                None => Self::None,
            };
        }
        let rel_type = relation.and_then(|r| r.get("rel_type")).and_then(Value::as_str);
        match (rel_type, related("event_id")) {
            (Some("m.replace"), Some(target)) if !state => {
                return match field("m.new_content").and_then(Value::as_object) {
                    Some(content) => {
                        Self::Edit { target, edit: Edit { id, sender, ts, encrypted, content: content.clone(), kind } }
                    }
                    // An edit we can't decrypt leaves the original as it was.
                    None => Self::None,
                };
            }
            (Some("m.annotation"), Some(target)) if kind == "m.reaction" => {
                return match relation.and_then(|r| r.get("key")).and_then(Value::as_str) {
                    Some(key) => Self::React { id, target, key: key.to_owned(), sender },
                    None => Self::None,
                };
            }
            (Some("m.reference"), Some(target)) if kind == "org.matrix.msc3381.poll.response" => {
                let answers = field("org.matrix.msc3381.poll.response").and_then(|r| r.get("answers")).and_then(Value::as_array);
                let answers = answers.into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
                return Self::Vote { id, target, vote: Vote { sender, ts, answers } };
            }
            (Some("m.reference"), Some(target)) if kind == "org.matrix.msc3381.poll.end" => {
                return Self::EndPoll { id, target, sender, ts };
            }
            _ => {}
        }
        // Who is in a call is state, but nothing anyone said or did in the chat.
        if matches!(kind.as_str(), "m.call.member" | "org.matrix.msc3401.call.member") {
            return Self::None;
        }
        // Every message shows, if only as one Ferrune can't read.
        let shows = kind == "m.room.message"
            || event.raw().deserialize().is_ok_and(|event: AnySyncTimelineEvent| default_event_filter(&event, rules));
        if !shows {
            return Self::None;
        }
        let redacted = json.get("unsigned").and_then(|u| u.get("redacted_because")).is_some();
        let mut item = Item {
            id,
            sender,
            ts,
            kind,
            json,
            encrypted,
            undecryptable: undecryptable.then(String::new),
            redacted: false,
            edited: None,
            reactions: Vec::new(),
            thread_replies: 0,
            votes: Vec::new(),
            poll_ended: None,
        };
        // Redacted state keeps saying what kind of change it was.
        if redacted && !state {
            item.redact();
        }
        Self::Show(Box::new(item))
    }
}

impl Item {
    pub fn content(&self) -> Option<&Map<String, Value>> {
        self.json.get("content").and_then(Value::as_object)
    }

    pub fn is_state(&self) -> bool {
        self.json.contains_key("state_key")
    }

    pub fn state_key(&self) -> Option<&str> {
        self.json.get("state_key").and_then(Value::as_str)
    }

    /// The event as the SDK reads it, edits applied.
    pub fn event(&self) -> Option<TimelineEvent> {
        let raw: Raw<AnySyncTimelineEvent> = Raw::from_json(to_raw_value(&self.json).ok()?);
        Some(TimelineEvent::from_plaintext(raw))
    }

    fn relation(&self) -> Option<&Map<String, Value>> {
        self.content()?.get("m.relates_to")?.as_object()
    }

    pub fn thread_root(&self) -> Option<OwnedEventId> {
        let relation = self.relation().filter(|r| r.get("rel_type").and_then(Value::as_str) == Some("m.thread"))?;
        relation.get("event_id")?.as_str()?.try_into().ok()
    }

    /// The event this one replies to. Threaded messages name the thread's latest for clients
    /// without threads; that isn't a reply.
    pub fn reply_to(&self) -> Option<OwnedEventId> {
        let relation = self.relation()?;
        if self.thread_root().is_some() && relation.get("is_falling_back").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        relation.get("m.in_reply_to")?.get("event_id")?.as_str()?.try_into().ok()
    }

    fn redact(&mut self) {
        self.redacted = true;
        self.edited = None;
        self.undecryptable = None;
        self.reactions.clear();
        self.json.insert("content".into(), Value::Object(Map::new()));
    }

    /// Shows `edit` instead, if it is a valid and newer version of this event; whether it was.
    pub fn edit(&mut self, edit: &Edit) -> bool {
        let valid = edit.sender == self.sender
            && edit.kind == self.kind
            // A server could forge an unencrypted edit of an encrypted message.
            && (edit.encrypted || !self.encrypted)
            && !self.redacted
            && self.undecryptable.is_none()
            && !self.is_state()
            && self.edited.is_none_or(|ts| edit.ts >= ts);
        if !valid {
            return false;
        }
        let mut content = edit.content.clone();
        // An edit can't change what the message replies to or which thread it is in.
        content.remove("m.relates_to");
        if let Some(relation) = self.content().and_then(|c| c.get("m.relates_to")) {
            content.insert("m.relates_to".into(), relation.clone());
        }
        self.json.insert("content".into(), Value::Object(content));
        self.edited = Some(edit.ts);
        true
    }

    /// The poll this event starts, counted.
    pub fn poll(&self) -> Option<Poll> {
        if self.kind != POLL_START || self.redacted {
            return None;
        }
        let block = self.content()?.get(POLL_START)?;
        let poll: UnstablePollStartContentBlock = serde_json::from_value(block.clone()).ok()?;
        let ended = self.poll_ended;
        let at = |ts: i64| u64::try_from(ts).ok().and_then(|ts| ts.try_into().ok()).map(MilliSecondsSinceUnixEpoch);
        let votes = self.votes.iter().filter_map(|vote| {
            Some(PollResponseData { sender: &vote.sender, origin_server_ts: at(vote.ts)?, selections: &vote.answers })
        });
        let results = compile_unstable_poll_results(&poll, votes, ended.and_then(at));
        let disclosed = ended.is_some() || block.get("kind").and_then(Value::as_str) == Some("org.matrix.msc3381.poll.disclosed");
        Some(Poll {
            question: poll.question.text.clone(),
            answers: poll
                .answers
                .iter()
                .map(|a| (a.text.clone(), disclosed.then(|| results.get(a.id.as_str()).map_or(0, |votes| votes.len()))))
                .collect(),
            ended: ended.is_some(),
        })
    }
}

/// What later events said about one not met yet.
#[derive(Default)]
struct Pending {
    redacted: bool,
    /// The newest edit per sender and encryption; which one counts depends on the original.
    edits: Vec<Edit>,
    reactions: Vec<(String, Vec<OwnedUserId>)>,
    thread_replies: u32,
    votes: Vec<Vote>,
    ends: Vec<(OwnedUserId, i64)>,
}

/// Applies later events to earlier ones, walking back in time.
#[derive(Default)]
pub(super) struct Fold {
    pending: HashMap<OwnedEventId, Pending>,
}

impl Fold {
    /// Takes the next older event's effect; hands back the finished item if it shows one.
    pub fn apply(&mut self, effect: Effect) -> Option<Item> {
        match effect {
            Effect::Show(item) => return Some(self.finish(*item)),
            Effect::Edit { target, edit } => {
                if self.take_redaction(&edit.id) {
                    return None;
                }
                let edits = &mut self.pending.entry(target).or_default().edits;
                match edits.iter_mut().find(|e| e.sender == edit.sender && e.encrypted == edit.encrypted) {
                    Some(known) if (known.ts, &known.id) >= (edit.ts, &edit.id) => {}
                    Some(known) => *known = edit,
                    None => edits.push(edit),
                }
            }
            Effect::Redact { target } => self.pending.entry(target).or_default().redacted = true,
            Effect::React { id, target, key, sender } => {
                if self.take_redaction(&id) {
                    return None;
                }
                let reactions = &mut self.pending.entry(target).or_default().reactions;
                match reactions.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, senders)) if senders.contains(&sender) => {}
                    Some((_, senders)) => senders.push(sender),
                    None => reactions.push((key, vec![sender])),
                }
            }
            Effect::Vote { id, target, vote } => {
                if !self.take_redaction(&id) {
                    self.pending.entry(target).or_default().votes.push(vote);
                }
            }
            Effect::EndPoll { id, target, sender, ts } => {
                if !self.take_redaction(&id) {
                    self.pending.entry(target).or_default().ends.push((sender, ts));
                }
            }
            Effect::None => {}
        }
        None
    }

    /// Whether a later event redacted `id`, which nothing else can be pending for.
    fn take_redaction(&mut self, id: &OwnedEventId) -> bool {
        self.pending.remove(id).is_some_and(|p| p.redacted)
    }

    fn finish(&mut self, mut item: Item) -> Item {
        if let Some(pending) = self.pending.remove(&item.id) {
            for edit in &pending.edits {
                item.edit(edit);
            }
            item.reactions = pending.reactions;
            item.thread_replies = pending.thread_replies;
            item.votes = pending.votes;
            item.poll_ended = pending.ends.iter().filter(|(who, _)| *who == item.sender).map(|(_, ts)| *ts).min();
            if pending.redacted {
                item.redact();
            }
        }
        if !item.redacted && let Some(root) = item.thread_root() {
            self.pending.entry(root).or_default().thread_replies += 1;
        }
        item
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(json: Value) -> TimelineEvent {
        TimelineEvent::from_plaintext(Raw::from_json(to_raw_value(&json).expect("json")))
    }

    fn message(id: &str, sender: &str, ts: i64, content: Value) -> TimelineEvent {
        event(json!({
            "event_id": id, "sender": sender, "origin_server_ts": ts, "type": "m.room.message", "content": content,
        }))
    }

    fn text(body: &str) -> Value {
        json!({ "msgtype": "m.text", "body": body })
    }

    fn edit(body: &str, target: &str) -> Value {
        json!({
            "msgtype": "m.text", "body": format!("* {body}"), "m.new_content": text(body),
            "m.relates_to": { "rel_type": "m.replace", "event_id": target },
        })
    }

    /// Folds events given newest first and returns what shows, newest first.
    fn walk(events: Vec<TimelineEvent>) -> Vec<Item> {
        let mut fold = Fold::default();
        events.iter().filter_map(|event| fold.apply(Effect::of(event, &RoomVersionRules::V11))).collect()
    }

    fn body(item: &Item) -> Option<&str> {
        item.content()?.get("body")?.as_str()
    }

    #[test]
    fn the_authors_latest_edit_wins_and_keeps_the_reply() {
        let mut original = text("first");
        original["m.relates_to"] = json!({ "m.in_reply_to": { "event_id": "$q" } });
        let items = walk(vec![
            message("$forged", "@eve:x", 40, edit("I owe Eve money", "$a")),
            message("$e2", "@alice:x", 30, edit("third", "$a")),
            message("$e1", "@alice:x", 20, edit("second", "$a")),
            message("$a", "@alice:x", 10, original),
        ]);
        assert_eq!(items.len(), 1);
        assert_eq!(body(&items[0]), Some("third"));
        assert_eq!(items[0].edited, Some(30));
        assert_eq!(items[0].reply_to().as_deref().map(|id| id.as_str()), Some("$q"));
    }

    #[test]
    fn redactions_remove_content_reactions_and_edits() {
        let redact = |id: &str, target: &str| {
            event(json!({
                "event_id": id, "sender": "@alice:x", "origin_server_ts": 90, "type": "m.room.redaction",
                "content": { "redacts": target },
            }))
        };
        let react = |id: &str, sender: &str| {
            event(json!({
                "event_id": id, "sender": sender, "origin_server_ts": 50, "type": "m.reaction",
                "content": { "m.relates_to": { "rel_type": "m.annotation", "event_id": "$a", "key": "👍" } },
            }))
        };
        let items = walk(vec![
            redact("$x1", "$b"),
            redact("$x2", "$r1"),
            redact("$x3", "$e"),
            react("$r2", "@bob:x"),
            react("$r1", "@alice:x"),
            message("$e", "@alice:x", 30, edit("typo", "$a")),
            message("$b", "@bob:x", 20, text("secret")),
            message("$a", "@alice:x", 10, text("kept")),
        ]);
        assert!(items[0].redacted && body(&items[0]).is_none(), "nothing of a redacted message remains");
        assert_eq!((body(&items[1]), items[1].edited), (Some("kept"), None), "a redacted edit doesn't count");
        assert_eq!(items[1].reactions, [("👍".to_owned(), vec!["@bob:x".try_into().expect("user")])]);
    }

    #[test]
    fn threads_count_replies_and_tell_fallbacks_from_replies() {
        let threaded = |falling_back: bool| {
            let mut content = text("in thread");
            content["m.relates_to"] = json!({
                "rel_type": "m.thread", "event_id": "$root", "is_falling_back": falling_back,
                "m.in_reply_to": { "event_id": "$t1" },
            });
            content
        };
        let items = walk(vec![
            message("$t2", "@alice:x", 30, threaded(false)),
            message("$t1", "@bob:x", 20, threaded(true)),
            message("$root", "@alice:x", 10, text("root")),
        ]);
        assert!(items[0].reply_to().is_some(), "a real reply within the thread");
        assert!(items[1].reply_to().is_none(), "the fallback for clients without threads");
        assert_eq!(items[2].thread_replies, 2);
    }

    #[test]
    fn polls_count_each_persons_last_vote_before_the_author_ended_it() {
        let vote = |id: &str, sender: &str, ts: i64, answer: &str| {
            event(json!({
                "event_id": id, "sender": sender, "origin_server_ts": ts, "type": "org.matrix.msc3381.poll.response",
                "content": {
                    "org.matrix.msc3381.poll.response": { "answers": [answer] },
                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$p" },
                },
            }))
        };
        let end = |id: &str, sender: &str, ts: i64| {
            event(json!({
                "event_id": id, "sender": sender, "origin_server_ts": ts, "type": "org.matrix.msc3381.poll.end",
                "content": {
                    "org.matrix.msc1767.text": "ended", "org.matrix.msc3381.poll.end": {},
                    "m.relates_to": { "rel_type": "m.reference", "event_id": "$p" },
                },
            }))
        };
        let start = event(json!({
            "event_id": "$p", "sender": "@alice:x", "origin_server_ts": 10, "type": POLL_START,
            "content": {
                "org.matrix.msc1767.text": "Lunch?",
                POLL_START: {
                    "kind": "org.matrix.msc3381.poll.undisclosed", "max_selections": 1,
                    "question": { "org.matrix.msc1767.text": "Lunch?" },
                    "answers": [
                        { "id": "a", "org.matrix.msc1767.text": "Soup" }, { "id": "b", "org.matrix.msc1767.text": "Salad" },
                    ],
                },
            },
        }));
        let items = walk(vec![
            vote("$v4", "@carol:x", 60, "b"),
            end("$end", "@alice:x", 50),
            vote("$v3", "@bob:x", 40, "a"),
            vote("$v2", "@dave:x", 30, "a"),
            end("$fake", "@eve:x", 25),
            vote("$v1", "@bob:x", 20, "b"),
            start.clone(),
        ]);
        let poll = items[0].poll().expect("a poll");
        assert_eq!(poll.answers, [("Soup".to_owned(), Some(2)), ("Salad".to_owned(), Some(0))]);
        assert!(poll.ended);
        let running = walk(vec![
            event(json!({"event_id":"$r", "sender":"@alice:x", "origin_server_ts":90,
                "type":"m.room.redaction", "content":{"redacts":"$end"}})),
            vote("$late", "@bob:x", 60, "b"),
            end("$end", "@alice:x", 50),
            start,
        ]);
        assert!(!running[0].poll().unwrap().ended);
        assert_eq!(running[0].poll().expect("a poll").answers[1].1, None, "a running undisclosed poll hides its votes");
    }
}
