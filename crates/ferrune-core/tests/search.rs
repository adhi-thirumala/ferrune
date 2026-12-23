//! End-to-end tests of message search against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test search -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use ferrune_core::{
    Command, NewRoom, SearchHit, SearchQuery, SearchRequest, SyncStatus, Zeroizing,
    vm::{DeviceTrust, Recovery},
};
use support::{text_of, Device, SearchResults, User};

fn create_room(device: &mut Device, name: &str, encrypted: bool, invite: &[&User]) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(Command::CreateRoom(NewRoom {
        name: name.into(),
        topic: String::new(),
        public: false,
        encrypted,
        space: false,
        parent: None,
        invite: invite.iter().map(|user| user.id.as_str().into()).collect(),
    }));
    let room = device.wait("navigation", |m| m.navigations.get(seen).cloned());
    device.wait("room in the list", |m| m.summary(&room).filter(|r| &*r.name == name).map(drop));
    room
}

fn open(device: &mut Device, room: &Arc<str>) {
    device.send(Command::OpenRoom(room.clone()));
    device.wait("open room", |m| m.timelines.get(room).map(drop));
}

fn join(device: &mut Device, room: &Arc<str>) {
    device.wait("invite", |m| m.summary(room).filter(|r| r.is_invite).map(drop));
    device.send(Command::JoinRoom(room.clone()));
    device.wait("joined", |m| m.summary(room).filter(|r| !r.is_invite).map(drop));
}

/// Sends `body` to the open room and returns its event ID.
fn say(device: &mut Device, room: &str, body: &str) -> Arc<str> {
    device.send(Command::Send { body: body.into(), reply_to: None, mentions: Box::new([]) });
    device.wait("message sent", |m| m.message(room, body).and_then(|e| e.event_id.clone()))
}

fn query(room: Option<&Arc<str>>, text: &str) -> SearchQuery {
    SearchQuery { room: room.cloned(), text: text.into() }
}

/// Runs the search until its first page satisfies `check`: messages are indexed moments after
/// they arrive.
fn search<T>(device: &mut Device, query: SearchQuery, mut check: impl FnMut(&SearchResults) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        device.model.search = None;
        device.send(Command::Search(SearchRequest::Start(query.clone())));
        let done = device.wait("search results", |m| {
            m.search.as_ref().filter(|search| search.query == query).map(|search| check(search))
        });
        if let Some(value) = done {
            return value;
        }
        let found: Vec<_> = device.model.search.iter().flat_map(|search| &search.hits).map(|hit| &hit.text.text).collect();
        assert!(Instant::now() < deadline, "{query:?} never gave the expected results, last {found:?}");
        device.settle(Duration::from_millis(200));
    }
}

/// Waits until exactly these messages are found, in this order.
fn expect(device: &mut Device, query: SearchQuery, events: &[&Arc<str>]) -> Vec<SearchHit> {
    search(device, query, |results| {
        assert!(results.server_error.is_none(), "{:?}", results.server_error);
        results.hits.iter().map(|hit| &hit.event).eq(events.iter().copied()).then(|| results.hits.clone())
    })
}

fn restore(device: &mut Device) {
    device.send(Command::Restore);
    device.wait("restored", |m| (m.account.is_some() && m.sync == Some(SyncStatus::Running)).then_some(()));
}

/// Every file below `dir`, with its bytes.
fn files(dir: &Path) -> Vec<Vec<u8>> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() { files(&path) } else { std::fs::read(path).into_iter().collect() }
        })
        .collect()
}

fn index_files(device: &Device) -> Vec<Vec<u8>> {
    let stores = device.data_dir().join("stores");
    let accounts = std::fs::read_dir(stores).into_iter().flatten().map(|account| account.unwrap().path().join("search"));
    accounts.flat_map(|index| files(&index)).collect()
}

#[test]
#[ignore = "needs local homeserver"]
fn finds_edits_and_forgets_messages_in_both_kinds_of_room() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    let vault = create_room(&mut a, "Vault", true, &[&bob]);
    let lobby = create_room(&mut a, "Lobby", false, &[&bob]);
    join(&mut b, &vault);
    join(&mut b, &lobby);

    open(&mut a, &vault);
    let heron = say(&mut a, &vault, "The heron landed by the canal");
    say(&mut a, &vault, "Nothing to see here");
    open(&mut b, &lobby);
    let greeting = say(&mut b, &lobby, "Good morning, Heron watchers");
    open(&mut a, &lobby);
    a.wait("Bob's message", |m| m.message(&lobby, "Good morning, Heron watchers").map(drop));

    // Each room alone, then both, newest first.
    let hits = expect(&mut a, query(Some(&vault), "heron"), &[&heron]);
    assert_eq!((&*hits[0].room, &*hits[0].sender), (&*vault, &*alice.id));
    let matched = &hits[0].text.matches[0];
    assert_eq!(&hits[0].text.text[matched.start as usize..matched.end as usize], "heron");
    expect(&mut a, query(Some(&lobby), "heron"), &[&greeting]);
    let hits = expect(&mut a, query(None, "heron"), &[&greeting, &heron]);
    assert_eq!(hits.iter().map(|hit| &*hit.room_name).collect::<Vec<_>>(), ["Lobby", "Vault"]);
    // Every word has to match; the last may be unfinished; syntax is text.
    expect(&mut a, query(Some(&vault), "canal hero"), &[&heron]);
    expect(&mut a, query(Some(&vault), "heron morning"), &[]);
    expect(&mut a, query(Some(&vault), "(heron: +canal"), &[&heron]);
    expect(&mut b, query(None, "heron canal"), &[&heron]);

    // An edit is found by its new text only, as the message it edits.
    open(&mut a, &vault);
    let item = a.wait("own message", |m| m.by_event_id(&vault, &heron).map(|e| e.item.clone()));
    expect(&mut b, query(Some(&vault), "heron"), &[&heron]);
    a.send(Command::Edit { item, body: "The egret landed by the canal".into() });
    b.wait("the shown result follows the edit", |m| {
        m.search.as_ref()?.hits.iter().find(|hit| hit.text.text.contains("egret")).map(drop)
    });
    for device in [&mut a, &mut b] {
        let hits = expect(device, query(Some(&vault), "egret"), &[&heron]);
        assert_eq!(&*hits[0].text.text, "The egret landed by the canal");
        expect(device, query(Some(&vault), "heron"), &[]);
    }

    // Deleted messages leave the shown results and aren't found again.
    expect(&mut b, query(None, "landed"), &[&heron]);
    let item = a.wait("edited message", |m| m.by_event_id(&vault, &heron).map(|e| e.item.clone()));
    a.send(Command::Redact { item, reason: None });
    b.wait("result removed", |m| m.search.as_ref().filter(|search| search.hits.is_empty()).map(drop));
    open(&mut b, &lobby);
    let item = b.wait("own message", |m| m.by_event_id(&lobby, &greeting).map(|e| e.item.clone()));
    b.send(Command::Redact { item, reason: None });
    for device in [&mut a, &mut b] {
        expect(device, query(None, "landed"), &[]);
        expect(device, query(None, "watchers"), &[]);
    }
}

#[test]
#[ignore = "needs local homeserver"]
fn pages_through_results_and_keeps_them_across_restarts() {
    const MESSAGES: usize = 50;
    let alice = User::register("alice");
    let mut a = Device::login("alice", &alice);
    let rooms = [create_room(&mut a, "Vault", true, &[]), create_room(&mut a, "Lobby", false, &[])];
    for room in &rooms {
        open(&mut a, room);
        for i in 1..MESSAGES {
            a.send(Command::Send { body: format!("otter number {i}"), reply_to: None, mentions: Box::new([]) });
        }
        say(&mut a, room, &format!("otter number {MESSAGES}"));
    }

    // Pages through fresh searches until one has every message, which are indexed as they come.
    let check = |a: &mut Device, room: Option<&Arc<str>>, count: usize| {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let first = search(a, query(room, "otter"), |results| results.more.then_some(results.hits.len()));
            assert!(first < count, "{first} results on the first page");
            while a.model.search.as_ref().unwrap().more {
                let had = a.model.search.as_ref().unwrap().hits.len();
                a.send(Command::Search(SearchRequest::More));
                a.wait("next page", |m| m.search.as_ref().filter(|s| s.hits.len() > had || !s.more).map(drop));
            }
            let hits = &a.model.search.as_ref().unwrap().hits;
            let mut events: Vec<_> = hits.iter().map(|hit| &hit.event).collect();
            events.sort_unstable();
            events.dedup();
            assert_eq!(hits.len(), events.len(), "a message was found twice");
            if hits.len() == count {
                assert!(hits.is_sorted_by_key(|hit| std::cmp::Reverse(hit.ts / 1000)), "newest first");
                return;
            }
            if Instant::now() > deadline {
                let mut have: Vec<String> = hits.iter().map(|h| format!("{} {}", &h.room_name, h.text.text.rsplit(' ').next().unwrap())).collect();
                have.sort();
                for name in ["Vault", "Lobby"] { for i in 1..=MESSAGES { let w = format!("{name} {i}"); if !have.contains(&w) { eprintln!("DIAG missing {w}"); } } }
                for r in a.model.rooms.iter() { eprintln!("DIAG room {} {}", r.id, r.name); }
                for e in a.model.events(&rooms[0]).chain(a.model.events(&rooms[1])) { eprintln!("DIAG ev {:?} {:?}", e.event_id, text_of(e)); }
            }
            assert!(Instant::now() < deadline, "only {} of {count} messages are ever found", hits.len());
            a.settle(Duration::from_millis(500));
        }
    };
    check(&mut a, Some(&rooms[0]), MESSAGES);
    check(&mut a, Some(&rooms[1]), MESSAGES);
    check(&mut a, None, 2 * MESSAGES);

    let index = index_files(&a);
    assert!(!index.is_empty(), "the index is in the account's store folder");
    assert!(!index.iter().any(|file| file.windows(5).any(|bytes| bytes == b"otter")), "the index is encrypted");

    a.restart();
    restore(&mut a);
    a.wait("rooms", |m| rooms.iter().all(|room| m.summary(room).is_some()).then_some(()));
    check(&mut a, None, 2 * MESSAGES);

    a.send(Command::Logout);
    a.wait("logged out", |m| m.logged_out.as_ref().map(drop));
    assert!(index_files(&a).is_empty(), "logging out deletes the index");
}

#[test]
#[ignore = "needs local homeserver"]
fn indexes_history_never_opened_here() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);
    a.wait("cross-signing bootstrapped", |m| (m.security.trust == DeviceTrust::Verified).then_some(()));
    a.send(Command::EnableRecovery);
    let key = a.wait("recovery key", |m| m.recovery_keys.first().cloned());
    a.wait("recovery enabled", |m| (m.security.recovery == Recovery::Enabled && m.security.backup_enabled).then_some(()));

    let room = create_room(&mut a, "Archive", true, &[&bob]);
    join(&mut b, &room);
    open(&mut a, &room);
    open(&mut b, &room);
    let old = say(&mut a, &room, "The badger dug first");
    for i in 0..120 {
        a.send(Command::Send { body: format!("filler {i}"), reply_to: None, mentions: Box::new([]) });
    }
    say(&mut a, &room, "end of filler");
    b.wait("Bob has it all", |m| m.message(&room, "end of filler").map(drop));

    // A new device reads the room's whole history without opening it, but only once the key
    // backup is open can it make anything of it.
    let mut a2 = Device::login("alice 2", &alice);
    let indexed = |m: &support::Model| m.indexing.as_ref().filter(|i| i.total > 0 && i.rooms.is_empty()).map(drop);
    a2.wait("room indexed", indexed);
    a2.send(Command::Recover(Zeroizing::new(key.to_string())));
    a2.wait("recovered", |m| (m.security.recovery == Recovery::Enabled).then_some(()));
    expect(&mut a2, query(Some(&room), "badger"), &[&old]);

    // More arrives while it's closed than sync sends on return.
    a2.restart();
    let missed = say(&mut b, &room, "A badger came back");
    for i in 0..120 {
        b.send(Command::Send { body: format!("more filler {i}"), reply_to: None, mentions: Box::new([]) });
    }
    say(&mut b, &room, "end of more filler");
    restore(&mut a2);
    // A search made meanwhile gets what is indexed after it.
    search(&mut a2, query(Some(&room), "badger"), |results| (!results.hits.is_empty()).then_some(()));
    a2.wait("result from the gap", |m| m.search.as_ref()?.hits.iter().find(|hit| hit.event == missed).map(drop));
    expect(&mut a2, query(None, "badger"), &[&missed, &old]);
}
