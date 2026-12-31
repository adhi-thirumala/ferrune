//! Following the app's language: view models hold text, so those the UI keeps are made again
//! when it changes ([`Command::LanguageChanged`](crate::Command::LanguageChanged)).

use eyeball_im::{Vector, VectorDiff};
use futures_util::{Stream, StreamExt, stream};
use tokio::sync::watch;

/// The view models `convert` makes of `items`, and their changes from then on. `language` signals
/// that the app's language has changed: they are then all made anew and reported as one reset.
pub(crate) fn converted<T: Clone + 'static, U: Clone + 'static>(
    items: Vector<T>,
    diffs: impl Stream<Item = Vec<VectorDiff<T>>> + Send + Unpin,
    language: watch::Receiver<()>,
    convert: impl Fn(T) -> U,
) -> (Vector<U>, impl Stream<Item = Vec<VectorDiff<U>>>) {
    let values = items.iter().cloned().map(&convert).collect();
    let state = (items, diffs, language, convert);
    let changes = stream::unfold(state, async |(mut items, mut diffs, mut language, convert)| {
        let changes = tokio::select! {
            batch = diffs.next() => {
                let batch = batch?;
                // Shares its nodes with the source's own vector, so this is cheap.
                batch.iter().for_each(|diff| diff.clone().apply(&mut items));
                batch.into_iter().map(|diff| diff.map(&convert)).collect()
            }
            Ok(()) = language.changed() => vec![VectorDiff::Reset { values: items.iter().cloned().map(&convert).collect() }],
        };
        Some((changes, (items, diffs, language, convert)))
    });
    (values, changes)
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use ferrune_l10n::{Language, isolate, set_language, tr};
    use matrix_sdk::{Client, config::SyncSettings};
    use serde_json::{Value, json};
    use tokio::sync::mpsc;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    use super::*;
    use crate::{
        Event,
        timeline::OpenRoom,
        vm::{Content, TimelineRow},
    };

    #[tokio::test]
    async fn a_new_language_makes_every_item_again() {
        let _language = isolate();
        let (diffs, mut inbox) = mpsc::unbounded_channel();
        let inbox = stream::poll_fn(move |cx| inbox.poll_recv(cx));
        let (changed, language) = watch::channel(());
        let left = |who: &str| tr!("{who} left the room", who);
        let (mut values, changes) = converted(Vector::from_iter(["Ann", "Bob"]), inbox, language, left);
        let mut changes = std::pin::pin!(changes);
        assert_eq!(values, Vector::from_iter(["Ann left the room", "Bob left the room"].map(str::to_owned)));

        diffs.send(vec![VectorDiff::Remove { index: 0 }, VectorDiff::PushBack { value: "Cleo" }]).expect("open");
        changes.next().await.expect("the diffs").into_iter().for_each(|diff| diff.apply(&mut values));

        set_language(Language::German);
        changed.send_replace(());
        changes.next().await.expect("a reset").into_iter().for_each(|diff| diff.apply(&mut values));
        assert_eq!(values, Vector::from_iter(["Bob hat den Raum verlassen", "Cleo hat den Raum verlassen"].map(str::to_owned)));

        diffs.send(vec![VectorDiff::PopFront]).expect("open");
        changes.next().await.expect("the diffs").into_iter().for_each(|diff| diff.apply(&mut values));
        assert_eq!(values.len(), 1, "later diffs apply to the new rows");
    }

    /// The state changes among `rows`, as the timeline words them.
    fn state_texts(rows: &Vector<Arc<TimelineRow>>) -> Vec<String> {
        let text = |row: &Arc<TimelineRow>| match &**row {
            TimelineRow::Event(event) => match &event.content {
                Content::State { text, .. } => Some(text.to_string()),
                _ => None,
            },
            _ => None,
        };
        rows.iter().filter_map(text).collect()
    }

    // One thread, so the engine's tasks share the test's language.
    #[tokio::test(flavor = "current_thread")]
    async fn the_open_rooms_events_follow_the_language() {
        let _language = isolate();
        let event = |id: &str, kind: &str, key: &str, sender: &str, content: Value| {
            json!({ "event_id": id, "type": kind, "state_key": key, "sender": sender, "origin_server_ts": 1, "content": content })
        };
        let (ann, bob) = ("@ann:localhost", "@bob:localhost");
        let member = |id: &str, user: &str, name: &str| {
            event(id, "m.room.member", user, user, json!({ "membership": "join", "displayname": name }))
        };
        let room = json!({
            "state": { "events": [
                event("$create", "m.room.create", "", ann, json!({ "creator": ann, "room_version": "10" })),
                member("$ann", ann, "Ann"),
            ] },
            "timeline": { "limited": false, "prev_batch": "p", "events": [
                member("$bob", bob, "Bob {n}"),
                event("$ann_left_call", "org.matrix.msc3401.call.member", "_@ann:localhost_DEVICE_m.call", ann, json!({})),
                event("$bob_left_call", "m.call.member", "_@bob:localhost_OTHER_m.call", bob, json!({})),
                event("$topic", "m.room.topic", "", ann, json!({ "topic": "{plans}" })),
            ] },
        });
        let server = MockServer::start().await;
        for (at, answer) in [
            ("versions", json!({ "versions": ["v1.11"] })),
            ("v3/login", json!({ "user_id": ann, "access_token": "token", "device_id": "DEVICE" })),
            ("v3/sync", json!({ "next_batch": "s", "rooms": { "join": { "!room:localhost": room } } })),
        ] {
            let answer = ResponseTemplate::new(200).set_body_json(answer);
            Mock::given(path(format!("/_matrix/client/{at}"))).respond_with(answer).mount(&server).await;
        }
        crate::init_tls();
        let client = Client::builder().homeserver_url(server.uri()).build().await.expect("client");
        client.matrix_auth().login_username("ann", "password").await.expect("login");
        client.sync_once(SyncSettings::default()).await.expect("sync");

        let (sink, mut events) = mpsc::unbounded_channel();
        let ctx = crate::engine::test_ctx(Arc::new(move |event| drop(sink.send(event))));
        let room = client.get_room("!room:localhost".try_into().expect("a room ID")).expect("the room");
        let _open = OpenRoom::open(ctx.clone(), room).await;
        let mut rows = Vector::new();
        let mut shown = async |expected: [&str; 2]| {
            while state_texts(&rows) != expected {
                match tokio::time::timeout(Duration::from_secs(10), events.recv()).await {
                    Ok(Some(Event::TimelineOpened { rows: opened, .. })) => rows = opened,
                    Ok(Some(Event::Timeline { diffs, .. })) => diffs.into_iter().for_each(|diff| diff.apply(&mut rows)),
                    Ok(Some(_)) => {}
                    _ => panic!("still {:?}", state_texts(&rows)),
                }
            }
        };
        shown(["Bob {n} joined the room", "Ann changed the topic to \"{plans}\""]).await;
        set_language(Language::Polish);
        ctx.language_changed();
        shown(["Użytkownik Bob {n} dołączył do pokoju", "Użytkownik Ann zmienił temat na „{plans}”"]).await;
        set_language(Language::English);
        ctx.language_changed();
        shown(["Bob {n} joined the room", "Ann changed the topic to \"{plans}\""]).await;
    }
}
