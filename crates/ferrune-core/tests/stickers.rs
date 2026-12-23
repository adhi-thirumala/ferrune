//! End-to-end tests of sticker packs and sending stickers against the local homeserver.
//!
//! ```sh
//! cargo test -p ferrune-core --test stickers -- --ignored
//! ```

#[allow(dead_code)]
mod support;

use std::{path::PathBuf, sync::Arc};

use ferrune_core::{
    Command, NewRoom, StickerRequest, StickerUsage,
    vm::{Content, TimelineRow},
};
use matrix_sdk::ruma::{
    RoomId,
    events::GlobalAccountDataEventType,
    serde::Raw,
};
use serde_json::json;
use support::{Device, User};

fn new_room(name: &str, encrypted: bool, space: bool, parent: Option<Arc<str>>, invite: &[&User]) -> NewRoom {
    NewRoom {
        name: name.into(),
        topic: String::new(),
        join_rule: ferrune_core::JoinRule::Invite,
        encrypted,
        space,
        parent,
        invite: invite.iter().map(|user| Arc::from(user.id.as_str())).collect(),
    }
}

fn navigate(device: &mut Device, command: Command) -> Arc<str> {
    let seen = device.model.navigations.len();
    device.send(command);
    device.wait("navigation", |m| m.navigations.get(seen).cloned())
}

fn join(device: &mut Device, room: &Arc<str>) {
    device.wait("invite", |m| m.summary(room).filter(|summary| summary.is_invite).map(drop));
    device.send(Command::JoinRoom(room.clone()));
    device.wait("joined", |m| m.summary(room).filter(|summary| !summary.is_invite).map(drop));
}

async fn send_room_pack(client: &matrix_sdk::Client, room: &RoomId, state_key: &str, content: serde_json::Value) {
    let body = serde_json::value::to_raw_value(&content).expect("pack json");
    let request = ruma::api::client::state::send_state_event::v3::Request::new_raw(
        room.to_owned(),
        ruma::events::StateEventType::from("im.ponies.room_emotes".to_owned()),
        state_key.to_owned(),
        Raw::from_json(body),
    );
    client.send(request).await.expect("room pack state event");
}

fn join_space(device: &mut Device, space: &Arc<str>) {
    device.wait("space invite", |m| m.summary(space).filter(|summary| summary.is_invite).map(drop));
    device.send(Command::JoinRoom(space.clone()));
    device.wait("joined space", |m| m.spaces.iter().find(|summary| summary.id == *space).map(drop));
}

#[test]
#[ignore = "needs local homeserver"]
fn own_pack_sends_in_rooms_replies_and_threads() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let encrypted = navigate(&mut a, Command::CreateRoom(new_room("Sticker room", true, false, None, &[&bob])));
    join(&mut b, &encrypted);
    a.send(Command::OpenRoom(encrypted.clone()));
    b.send(Command::OpenRoom(encrypted.clone()));
    let plain = navigate(&mut a, Command::CreateRoom(new_room("Plain stickers", false, false, None, &[&bob])));
    join(&mut b, &plain);

    // The user's pack starts empty and is reported for the open room.
    a.wait("own pack loaded", |m| m.sticker_packs.as_ref().and_then(|packs| packs.iter().find(|pack| pack.own).map(|pack| pack.stickers.len())));

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/app-icon/ferrune-16.png");
    a.send(Command::Sticker(StickerRequest::AddOwn { path, shortcode: "ferrune".into(), body: "Ferrune logo".into() }));
    let sticker = a.wait("own sticker uploaded", |m| {
        m.sticker_packs
            .as_ref()?
            .iter()
            .find(|pack| pack.own)?
            .stickers
            .iter()
            .find(|sticker| sticker.shortcode.as_ref() == "ferrune")
            .cloned()
    });
    assert_eq!((sticker.width, sticker.height), (Some(16), Some(16)));
    assert_eq!(sticker.mimetype.as_deref(), Some("image/png"));
    assert!(sticker.size.unwrap_or(0) > 0);
    assert!(sticker.url.starts_with("mxc://"));

    // In an encrypted room, Bob decrypts the event and sees the sticker's dimensions.
    a.send(Command::Sticker(StickerRequest::Send { sticker: sticker.clone(), reply_to: None, thread_root: None }));
    a.wait("own sticker in timeline", |m| {
        m.events(&encrypted)
            .find(|event| matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo" && media.width == Some(16)))
            .map(drop)
    });
    let received = b.wait("Bob sees the encrypted sticker", |m| {
        m.events(&encrypted)
            .find(|event| {
                matches!(&event.content, Content::Sticker(media)
                    if &*media.name == "Ferrune logo" && media.width == Some(16) && media.height == Some(16))
            })
            .cloned()
    });
    let Content::Sticker(media) = &received.content else { panic!("expected a sticker") };
    assert_eq!(media.size, sticker.size);
    assert_eq!(media.mime.as_deref(), Some("image/png"));

    // In an unencrypted room too.
    a.send(Command::OpenRoom(plain.clone()));
    a.wait("plain room open", |m| m.room.as_ref().filter(|details| details.id == plain).map(drop));
    b.send(Command::OpenRoom(plain.clone()));
    b.wait("Bob in plain room", |m| m.room.as_ref().filter(|details| details.id == plain).map(drop));
    a.send(Command::Sticker(StickerRequest::Send { sticker: sticker.clone(), reply_to: None, thread_root: None }));
    b.wait("Bob sees the plain sticker", |m| {
        m.events(&plain)
            .find(|event| matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo"))
            .map(drop)
    });

    // Bob adds the received sticker to his own pack.
    b.send(Command::Sticker(StickerRequest::AddFromSticker {
        shortcode: "ferrune".into(),
        body: "Ferrune logo".into(),
        url: sticker.url.to_string(),
        width: sticker.width,
        height: sticker.height,
        size: sticker.size,
        mimetype: sticker.mimetype.as_ref().map(|mime| mime.to_string()),
    }));
    let bob_sticker = b.wait("Bob's own pack has the sticker", |m| {
        m.sticker_packs
            .as_ref()?
            .iter()
            .find(|pack| pack.own)?
            .stickers
            .iter()
            .find(|sticker| sticker.shortcode.as_ref() == "ferrune")
            .cloned()
    });
    assert_eq!(bob_sticker.url, sticker.url);
    assert_eq!((bob_sticker.width, bob_sticker.height), (Some(16), Some(16)));

    // Back in the encrypted room: a sticker as a reply to a message.
    a.send(Command::OpenRoom(encrypted.clone()));
    a.wait("back in encrypted room", |m| m.room.as_ref().filter(|details| details.id == encrypted).map(drop));
    b.send(Command::OpenRoom(encrypted.clone()));
    b.wait("Bob back", |m| m.room.as_ref().filter(|details| details.id == encrypted).map(drop));
    a.send(Command::Send { body: "Which sticker?".into(), reply_to: None, mentions: Box::new([]) });
    let question = a.wait("question sent", |m| m.message(&encrypted, "Which sticker?").and_then(|event| event.event_id.clone()));
    a.send(Command::Sticker(StickerRequest::Send { sticker: sticker.clone(), reply_to: Some(question.clone()), thread_root: None }));
    a.wait("sticker reply", |m| {
        m.events(&encrypted)
            .find(|event| {
                matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo")
                    && event.reply.as_ref().is_some_and(|reply| reply.event_id == question)
            })
            .map(drop)
    });
    b.wait("Bob sees the sticker reply", |m| {
        m.events(&encrypted)
            .find(|event| {
                matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo")
                    && event.reply.as_ref().is_some_and(|reply| reply.event_id == question)
            })
            .map(drop)
    });

    // In a thread, both as a plain thread message and as a reply inside the thread.
    a.send(Command::Send { body: "Thread root".into(), reply_to: None, mentions: Box::new([]) });
    let root = a.wait("thread root", |m| m.message(&encrypted, "Thread root").and_then(|event| event.event_id.clone()));
    a.send(Command::OpenThread(root.clone()));
    a.wait("thread timeline", |m| m.thread_timelines.get(&root).map(drop));
    a.send(Command::Thread(Box::new(Command::Sticker(StickerRequest::Send {
        sticker: sticker.clone(),
        reply_to: None,
        thread_root: Some(root.clone()),
    }))));
    a.wait("sticker in thread", |m| {
        m.thread_timelines
            .get(&root)?
            .iter()
            .find(|row| matches!(&***row, TimelineRow::Event(event) if matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo")))
            .map(drop)
    });
    let thread_sticker = a.wait("thread sticker id", |m| {
        m.thread_timelines.get(&root)?.iter().find_map(|row| match &**row {
            TimelineRow::Event(event)
                if matches!(&event.content, Content::Sticker(media) if &*media.name == "Ferrune logo") =>
            {
                event.event_id.clone()
            }
            _ => None,
        })
    });
    a.send(Command::Thread(Box::new(Command::Sticker(StickerRequest::Send {
        sticker,
        reply_to: Some(thread_sticker.clone()),
        thread_root: Some(root.clone()),
    }))));
    let rows = a.wait("second sticker in thread", |m| {
        let rows: Vec<_> = m
            .thread_timelines
            .get(&root)?
            .iter()
            .filter_map(|row| match &**row {
                TimelineRow::Event(event) if matches!(&event.content, Content::Sticker(_)) => {
                    Some((event.event_id.clone(), event.reply.as_ref().map(|reply| reply.event_id.clone())))
                }
                _ => None,
            })
            .collect();
        (rows.len() >= 2 && rows.iter().all(|(id, _)| id.is_some())).then_some(rows)
    });
    assert!(rows.iter().any(|(_, reply)| reply.as_deref() == Some(thread_sticker.as_ref())));
}

#[test]
#[ignore = "needs local homeserver"]
fn room_and_space_packs_enable_disable_and_malformed() {
    let alice = User::register("alice");
    let bob = User::register("bob");
    let mut a = Device::login("alice", &alice);
    let mut b = Device::login("bob", &bob);

    let space = navigate(&mut a, Command::CreateRoom(new_room("Sticker space", false, true, None, &[&bob])));
    join_space(&mut b, &space);
    let room = navigate(&mut a, Command::CreateRoom(new_room("Packed", true, false, Some(space.clone()), &[&bob])));
    join(&mut b, &room);
    a.send(Command::OpenRoom(room.clone()));
    b.send(Command::OpenRoom(room.clone()));
    a.wait("Alice's packs loaded", |m| m.sticker_packs.as_ref().map(drop));
    b.wait("Bob's packs loaded", |m| m.sticker_packs.as_ref().map(drop));

    let room_id = RoomId::parse(&room).expect("room id");
    let space_id = RoomId::parse(&space).expect("space id");
    alice.with_client(async |client| {
        send_room_pack(
            client,
            &room_id,
            "",
            json!({
                "images": {
                    "wave": {"url": "mxc://localhost/wave", "body": "Wave", "info": {"w": 64, "h": 48, "size": 1234, "mimetype": "image/png"}},
                    "bad": {"url": 42},
                    "web": {"url": "https://example.org/x.png"}
                },
                "pack": {"display_name": "Room stickers", "usage": ["sticker"]}
            }),
        )
        .await;
        send_room_pack(client, &room_id, "broken", json!({"images": ["nope"], "pack": {"usage": 7}})).await;
        send_room_pack(
            client,
            &room_id,
            "emotes",
            json!({
                "images": {"smile": {"url": "mxc://localhost/smile", "body": "Smile"}},
                "pack": {"display_name": "Emotes", "usage": ["emoticon"]}
            }),
        )
        .await;
        send_room_pack(
            client,
            &space_id,
            "brand",
            json!({
                "images": {"star": {"url": "mxc://localhost/star", "body": "Star"}},
                "pack": {"display_name": "Space brand", "usage": ["sticker"]}
            }),
        )
        .await;
    });

    let (room_pack, space_pack, emote_pack) = b.wait("room and space packs reach Bob", |m| {
        let packs = m.sticker_packs.as_ref()?;
        let room_pack = packs.iter().find(|pack| pack.name.as_ref() == "Room stickers")?;
        let space_pack = packs.iter().find(|pack| pack.name.as_ref() == "Space brand")?;
        let emote_pack = packs.iter().find(|pack| pack.name.as_ref() == "Emotes")?;
        Some((room_pack.clone(), space_pack.clone(), emote_pack.clone()))
    });
    assert_eq!(room_pack.room.as_deref(), Some(room.as_ref()));
    assert_eq!(room_pack.state_key.as_deref(), Some(""));
    assert_eq!(room_pack.stickers.len(), 1, "only the well-formed image is kept");
    let wave = &room_pack.stickers[0];
    assert_eq!((&*wave.shortcode, &*wave.body), ("wave", "Wave"));
    assert_eq!((wave.width, wave.height, wave.size), (Some(64), Some(48), Some(1234)));
    assert_eq!(room_pack.usage, StickerUsage { sticker: true, emoticon: false });
    assert!(!room_pack.enabled);
    assert_eq!(space_pack.room.as_deref(), Some(space.as_ref()));
    assert_eq!(space_pack.stickers.len(), 1);
    assert_eq!(emote_pack.usage, StickerUsage { sticker: false, emoticon: true });
    assert!(b.model.sticker_packs.as_ref().expect("packs").iter().all(|pack| pack.name.as_ref() != "broken"));

    // Enabling the room pack writes im.ponies.emote_rooms and offers it in other rooms.
    b.send(Command::Sticker(StickerRequest::SetRoomPackEnabled { room: room.clone(), state_key: "".into(), enabled: true }));
    b.wait("room pack enabled", |m| {
        m.sticker_packs.as_ref()?.iter().find(|pack| pack.name.as_ref() == "Room stickers" && pack.enabled).map(drop)
    });
    let enabled = bob.with_client(async |client| {
        let raw = client
            .account()
            .fetch_account_data(GlobalAccountDataEventType::from("im.ponies.emote_rooms".to_owned()))
            .await
            .expect("account data")
            .expect("enabled rooms");
        serde_json::from_str::<serde_json::Value>(raw.json().get()).expect("json")
    });
    assert!(enabled["rooms"][room.as_ref()][""].is_object());

    let other = navigate(&mut a, Command::CreateRoom(new_room("Elsewhere", true, false, None, &[&bob])));
    join(&mut b, &other);
    b.send(Command::OpenRoom(other.clone()));
    b.wait("enabled pack in another room", |m| {
        m.sticker_packs
            .as_ref()?
            .iter()
            .find(|pack| pack.name.as_ref() == "Room stickers" && pack.enabled && pack.room.as_deref() == Some(room.as_ref()))
            .map(drop)
    });
    b.send(Command::Sticker(StickerRequest::SetRoomPackEnabled { room: room.clone(), state_key: "".into(), enabled: false }));
    b.wait("disabled pack gone from another room", |m| {
        m.sticker_packs.as_ref().filter(|packs| packs.iter().all(|pack| pack.name.as_ref() != "Room stickers")).map(drop)
    });

    // Malformed account data is ignored without breaking the rest.
    bob.with_client(async |client| {
        let own = serde_json::value::to_raw_value(&json!({
            "images": {
                "ok": {"url": "mxc://localhost/ok", "body": "OK"},
                "bad": {"url": 5}
            },
            "pack": {"usage": ["sticker"]}
        }))
        .expect("own pack json");
        client
            .account()
            .set_account_data_raw(GlobalAccountDataEventType::from("im.ponies.user_emotes".to_owned()), Raw::from_json(own))
            .await
            .expect("set own pack");
        let rooms = serde_json::value::to_raw_value(&json!({"rooms": {"not-a-room": {"": {}}}})).expect("rooms json");
        client
            .account()
            .set_account_data_raw(GlobalAccountDataEventType::from("im.ponies.emote_rooms".to_owned()), Raw::from_json(rooms))
            .await
            .expect("set enabled rooms");
    });
    b.wait("malformed own pack keeps the valid image", |m| {
        let own = m.sticker_packs.as_ref()?.iter().find(|pack| pack.own)?;
        (own.stickers.len() == 1 && own.stickers[0].shortcode.as_ref() == "ok").then_some(())
    });
}
