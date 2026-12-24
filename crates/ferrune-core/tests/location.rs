//! End-to-end tests of shared places and live locations against the local homeserver.
//!
//! Like `live.rs` they need Tuwunel at http://localhost:6167 and register fresh accounts:
//!
//! ```sh
//! cargo test -p ferrune-core --test location -- --ignored
//! ```

// Shared with live.rs, which uses the rest of it.
#[allow(dead_code)]
mod support;

use std::{sync::Arc, time::Duration};

use ferrune_core::{
    Command, JoinRule, LiveLocationRequest, LocationRequest, LocationUpdate, NewRoom, Sharing,
    geo::Place,
    vm::{Content, EventRow, LiveLocation, Location, TimelineRow},
};
use support::{Device, Model, User};

const HOUR: Duration = Duration::from_secs(3600);

fn place(latitude: f64, longitude: f64) -> Place {
    Place::new(latitude, longitude).expect("on Earth")
}

/// An encrypted room of Alice's that Bob has joined, open on both devices.
fn shared_room(a: &mut Device, b: &mut Device, bob: &User) -> Arc<str> {
    let seen = a.model.navigations.len();
    a.send(Command::CreateRoom(NewRoom {
        name: "Meeting point".into(),
        topic: String::new(),
        join_rule: JoinRule::Invite,
        encrypted: true,
        space: false,
        parent: None,
        invite: Box::new([bob.id.as_str().into()]),
    }));
    let room = a.wait("the new room", |m| m.navigations.get(seen).cloned());
    b.wait("invite", |m| m.summary(&room).filter(|r| r.is_invite).map(drop));
    b.send(Command::JoinRoom(room.clone()));
    b.wait("joined", |m| m.summary(&room).filter(|r| !r.is_invite).map(drop));
    for device in [&*a, &*b] {
        device.send(Command::OpenRoom(room.clone()));
    }
    a.wait("Bob in the room", |m| m.room.as_ref().filter(|d| d.id == room && d.joined_members == 2).map(drop));
    room
}

fn sent_location(event: &EventRow) -> Option<(&Location, Arc<str>)> {
    match &event.content {
        Content::Location(location) => Some((location, event.event_id.clone()?)),
        _ => None,
    }
}

fn live_location(model: &Model, room: &str) -> Option<LiveLocation> {
    model.events(room).find_map(|event| match &event.content {
        Content::LiveLocation(live) => Some(live.clone()),
        _ => None,
    })
}

fn sharing(model: &Model) -> Option<Arc<[Sharing]>> {
    model.locations.iter().rev().find_map(|update| match update {
        LocationUpdate::Sharing(sharing) => Some(sharing.clone()),
        _ => None,
    })
}

#[test]
#[ignore = "needs local homeserver"]
fn pins_reach_the_room_a_reply_and_a_thread() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let (mut a, mut b) = (Device::login("alice", &alice), Device::login("bob", &bob));
    let room = shared_room(&mut a, &mut b, &bob);

    let tower = place(48.8584, 2.2945);
    a.send(Command::Location(LocationRequest::Send { place: tower, own: false, reply_to: None }));
    let (pin, root) = b.wait("the pin", |m| m.events(&room).find_map(|e| sent_location(e).map(|(l, id)| (l.clone(), id))));
    assert_eq!(pin.place, Some(tower));
    assert!(!pin.own, "a dropped pin isn't where Alice is");
    assert!(pin.ts.is_some());
    assert!(pin.body.contains("geo:48.8584,2.2945"), "clients without maps show {:?}", pin.body);

    let here = place(-33.8568, 151.2153);
    b.send(Command::Location(LocationRequest::Send { place: here, own: true, reply_to: Some(root.clone()) }));
    let (answer, replied) = a.wait("Bob's reply", |m| {
        m.events(&room).find_map(|e| {
            let (location, _) = sent_location(e)?;
            Some((location.clone(), e.reply.as_ref()?.event_id.clone()))
        })
    });
    assert_eq!((answer.place, answer.own, replied), (Some(here), true, root.clone()));

    a.send(Command::OpenThread(root.clone()));
    a.wait("the thread", |m| m.thread_timelines.get(&root).map(drop));
    let cafe = place(0.0, 180.0);
    a.send(Command::Thread(Box::new(Command::Location(LocationRequest::Send { place: cafe, own: false, reply_to: None }))));
    b.send(Command::OpenThread(root.clone()));
    b.wait("the pin in the thread", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(event) => sent_location(event).filter(|(l, _)| l.place == Some(cafe)).map(drop),
            _ => None,
        })
    });
    assert!(
        b.model.events(&room).filter_map(sent_location).all(|(l, _)| l.place != Some(cafe)),
        "the thread's pin stays out of the room"
    );
}

#[test]
#[ignore = "needs local homeserver"]
fn a_live_location_starts_moves_survives_a_restart_and_stops() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let (mut a, mut b) = (Device::login("alice", &alice), Device::login("bob", &bob));
    let room = shared_room(&mut a, &mut b, &bob);

    // Alice made the room; Bob has no power to send its state.
    for (device, may) in [(&mut a, true), (&mut b, false)] {
        device.send(Command::LiveLocation(LiveLocationRequest::Check(room.clone())));
        let allowed = device.wait("the permission", |m| {
            m.locations.iter().find_map(|update| match update {
                LocationUpdate::LiveAllowed { room: r, allowed } if *r == room => Some(*allowed),
                _ => None,
            })
        });
        assert_eq!(allowed, may);
    }

    let (first, second, third) = (place(51.5008, -0.1247), place(51.501, -0.125), place(51.502, -0.126));
    a.send(Command::LiveLocation(LiveLocationRequest::Position(first)));
    a.send(Command::LiveLocation(LiveLocationRequest::Start { room: room.clone(), duration: HOUR }));
    let shares = a.wait("Alice sharing", |m| sharing(m).filter(|s| !s.is_empty()));
    assert_eq!((&*shares[0].room, &*shares[0].name), (&*room, "Meeting point"));
    let seen = b.wait("the first position", |m| live_location(m, &room).filter(|l| l.place == Some(first)));
    assert!(seen.is_live(shares[0].until - 1000) && !seen.is_live(shares[0].until + 1000));
    assert!((seen.until - shares[0].until).abs() < 60_000);

    a.send(Command::LiveLocation(LiveLocationRequest::Position(second)));
    let moved = b.wait("the second position", |m| live_location(m, &room).filter(|l| l.place == Some(second)));
    assert!(moved.updated > seen.updated);

    a.restart();
    a.send(Command::Restore);
    a.wait("the share carried on", |m| sharing(m).filter(|s| s.iter().any(|s| s.room == room)).map(drop));
    a.send(Command::LiveLocation(LiveLocationRequest::Position(third)));
    b.wait("a position after the restart", |m| live_location(m, &room).filter(|l| l.place == Some(third)).map(drop));

    a.send(Command::LiveLocation(LiveLocationRequest::Stop(room.clone())));
    b.wait("the end", |m| live_location(m, &room).filter(|l| !l.live).map(drop));
    a.wait("no shares left", |m| sharing(m).filter(|s| s.is_empty()).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn signing_out_ends_a_live_location() {
    let (alice, bob) = (User::register("alice"), User::register("bob"));
    let (mut a, mut b) = (Device::login("alice", &alice), Device::login("bob", &bob));
    let room = shared_room(&mut a, &mut b, &bob);
    a.send(Command::LiveLocation(LiveLocationRequest::Position(place(1.0, 2.0))));
    a.send(Command::LiveLocation(LiveLocationRequest::Start { room: room.clone(), duration: HOUR }));
    b.wait("a live location", |m| live_location(m, &room).filter(|l| l.live && l.place.is_some()).map(drop));
    a.send(Command::Logout);
    b.wait("the end", |m| live_location(m, &room).filter(|l| !l.live).map(drop));
}
