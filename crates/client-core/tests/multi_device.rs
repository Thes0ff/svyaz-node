//! Stage 7.1: one account on two devices.
//!
//! `alice` logs in from a PC and a phone. Each device publishes its own X25519
//! key, so a second login never breaks the first device. Messages and encrypted
//! media are wrapped for every active device, and a relay blob is only deleted
//! once *all* of them acknowledged it.

use messeger_client_core::{Engine, EngineConfig, EngineEvent, LoginOutcome, MessageView};
use messeger_server::api::default_test_config;
use messeger_server::spawn_test_server;
use messeger_shared::MediaKind;
use std::path::Path;

fn engine(dir: &Path, profile: &str, server_url: String) -> Engine {
    Engine::new(EngineConfig {
        profile: profile.to_string(),
        profile_dir: dir.to_path_buf(),
        server_url,
    })
    .expect("engine init")
}

fn find(list: Vec<MessageView>, id: &str) -> Option<MessageView> {
    list.into_iter().find(|m| m.id == id)
}

fn relay_files(server_dir: &Path) -> usize {
    std::fs::read_dir(server_dir.join("blobs"))
        .map(|it| it.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0)
}

#[tokio::test]
async fn alice_pc_and_phone_both_read_messages_and_media() {
    let server_dir = tempfile::tempdir().expect("server dir");
    let (addr, _handle) = spawn_test_server(default_test_config(server_dir.path()))
        .await
        .expect("spawn server");
    let url = format!("http://{addr}");

    let pc_dir = tempfile::tempdir().expect("pc dir");
    let phone_dir = tempfile::tempdir().expect("phone dir");
    let bob_dir = tempfile::tempdir().expect("bob dir");

    let pc = engine(pc_dir.path(), "alice_pc", url.clone());
    let phone = engine(phone_dir.path(), "alice_phone", url.clone());
    let bob = engine(bob_dir.path(), "bob", url.clone());

    let alice = pc
        .register("alice", "password-123", None, None)
        .await
        .expect("alice register");
    bob.register("bob", "password-123", None, None)
        .await
        .expect("bob register");
    let phone_alice = match phone
        .login("alice", "password-123")
        .await
        .expect("phone login")
    {
        LoginOutcome::Done(user) => user,
        LoginOutcome::TwoFactor { .. } => panic!("no 2fa expected"),
    };

    assert_eq!(alice.id, phone_alice.id, "same account");
    assert_ne!(
        pc.device_id(),
        phone.device_id(),
        "each installation keeps its own device id"
    );
    assert_ne!(
        pc.identity_public_key(),
        phone.identity_public_key(),
        "each device has its own X25519 key"
    );

    let chat = pc.create_chat("bob").await.expect("direct chat");
    bob.sync_all().await.expect("bob sync");
    phone.sync_all().await.expect("phone sync");

    // All devices go offline so every transfer is explicit.
    pc.stop_ws();
    phone.stop_ws();
    bob.stop_ws();

    // -- text from bob -> both alice devices ------------------------------
    let secret = "мультидевайс: читают оба";
    let sent = bob
        .send_text(&chat.id, secret, None)
        .await
        .expect("bob sends");
    pc.sync_all().await.expect("pc sync");
    phone.sync_all().await.expect("phone sync");

    for (who, eng) in [("pc", &pc), ("phone", &phone)] {
        let msg = find(eng.messages(&chat.id, 100).unwrap(), &sent.id)
            .unwrap_or_else(|| panic!("{who} did not receive the message"));
        assert_eq!(msg.body.as_deref(), Some(secret), "{who} decrypts");
    }

    // -- alice_pc -> alice_phone ------------------------------------------
    let from_pc = pc
        .send_text(&chat.id, "написано с ПК", None)
        .await
        .expect("pc sends");
    phone.sync_all().await.expect("phone sync own message");
    let on_phone = find(phone.messages(&chat.id, 100).unwrap(), &from_pc.id)
        .expect("phone received the PC message");
    assert_eq!(on_phone.body.as_deref(), Some("написано с ПК"));

    // The mirror must also arrive live over WS, not only on the next sync:
    // the sender's own other devices subscribe to the same chat.
    let mut phone_events = phone.subscribe();
    pc.start_ws();
    phone.start_ws();
    let online = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Ok(event) = phone_events.recv().await {
            if let EngineEvent::Connection { online: true } = event {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(online, "the phone reconnects its WS");
    let live = pc
        .send_text(&chat.id, "живое зеркало", None)
        .await
        .expect("pc sends live");
    let seen_live = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Ok(event) = phone_events.recv().await {
            if let EngineEvent::Message(msg) = event {
                if msg.id == live.id {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(seen_live, "the phone receives the PC message over WS");

    // Back offline so the media-ack gate below is explicit again.
    pc.stop_ws();
    phone.stop_ws();

    // -- media ack gate ----------------------------------------------------
    let payload = (0..4096u32).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    let media = bob
        .send_media(
            &chat.id,
            MediaKind::File,
            "multi.bin".into(),
            "application/octet-stream".into(),
            payload.clone(),
            None,
            None,
        )
        .await
        .expect("bob sends media");
    assert_eq!(
        relay_files(server_dir.path()),
        1,
        "blob waits in the permanent store"
    );

    pc.sync_all().await.expect("pc sync media");
    assert_eq!(
        relay_files(server_dir.path()),
        1,
        "blob stays while the phone has not acknowledged it"
    );

    phone.sync_all().await.expect("phone sync media");
    assert_eq!(
        relay_files(server_dir.path()),
        1,
        "blob stays in the permanent store after every ack"
    );

    for (who, eng) in [("pc", &pc), ("phone", &phone)] {
        let got = eng.media_payload(&media.id).expect("media payload");
        assert_eq!(got.status, "local", "{who} stored the file");
    }

    // -- revoking the phone frees a pending blob ---------------------------
    let pending_media = bob
        .send_media(
            &chat.id,
            MediaKind::File,
            "pending.bin".into(),
            "application/octet-stream".into(),
            payload,
            None,
            None,
        )
        .await
        .expect("bob sends another media");
    pc.sync_all().await.expect("pc acks");
    assert_eq!(relay_files(server_dir.path()), 2);

    // Session labels are human device names now (e.g. “Windows ПК”), never the
    // technical profile name; the phone is simply the non-current session.
    let phone_session = pc
        .list_sessions()
        .await
        .expect("list sessions")
        .into_iter()
        .find(|s| !s.is_current)
        .expect("phone session listed");
    assert!(
        !phone_session.device_name.is_empty() && phone_session.device_name != "default",
        "human device name: {}",
        phone_session.device_name
    );
    pc.revoke_session(&phone_session.id)
        .await
        .expect("revoke phone");

    assert_eq!(
        relay_files(server_dir.path()),
        2,
        "revoking a device drops its ack, retention keeps the blob"
    );
    // The message row survives even though the device that owed an ack is gone.
    assert!(pc.message(&pending_media.id).unwrap().is_some());
}
