use super::super::{Engine, EngineConfig};
use super::*;
use messeger_shared::ratchet::EventV1;

fn text(s: &str) -> EventV1 {
    EventV1 {
        kind: "text".into(),
        target: None,
        revision: None,
        data: s.into(),
        expires_at: None,
    }
}

#[tokio::test]
async fn ratchet_end_to_end() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut cfg = messeger_server::api::default_test_config(dir.path());
    cfg.e2ee_ratchet_enabled = true;
    let (addr, _handle, state) = messeger_server::spawn_test_server_with_state(cfg).await?;
    let mut clients = Vec::new();
    let mut roster = Vec::new();
    for (i, user) in ["alice", "alice", "bob", "bob"].iter().enumerate() {
        let engine = Engine::new(EngineConfig {
            profile: i.to_string(),
            profile_dir: dir.path().join(i.to_string()),
            server_url: format!("http://{addr}"),
        })?;
        if i % 2 == 0 {
            engine.register(user, "password-123", None, None).await?;
        } else {
            let (primary, _): &(Engine, Vault) = &clients[i - 1];
            engine.login(user, "password-123").await?;
            engine.install_identity_root(primary.identity_root())?;
        }
        let address = DeviceAddress {
            node_id: state.node.node_id(),
            identity_id: engine.identity_root_id(),
            device_id: engine.device_id(),
            generation: 1,
        };
        let vault = Vault::unlock(&engine.db(), "test", address, b"local passphrase")?;
        let cert = vault.publish(&engine).await?;
        roster.push((cert, "member".to_string()));
        clients.push((engine, vault));
    }
    let chat = clients[0].0.create_chat("bob").await?.id;
    let p = Proposal::new(&chat, 1, 0, None, roster);
    let mut approvals = Vec::new();
    for (engine, vault) in &clients {
        engine.sync_all().await?;
        for ((peer, _), (cert, _)) in clients.iter().zip(&p.roster) {
            let root = peer.identity_root_public_key();
            let bundle = KeyBundle {
                cert: cert.clone(),
                keys: vec![],
            };
            directory::accept_first_use(
                vault,
                &engine.db(),
                &root,
                &bundle,
                &messeger_crypto::fingerprint(&root),
                now(),
            )?;
        }
        approvals.push(vault.approve(&engine.db(), &p)?);
    }
    for (engine, vault) in &clients {
        vault.commit(engine, &p, &approvals).await?;
    }
    let (alice, v) = &clients[0];
    assert!(alice.send_text(&chat, "legacy", None).await.is_err());
    let id = v.queue(alice, &chat, &text("secret hello")).await?;
    let backup = alice
        .authed(alice.http.get(alice.url("/api/account/identity-backup")))?
        .send()
        .await?;
    let escrow: serde_json::Value = directory::require_success(backup).await?;
    assert_eq!(escrow.as_object().unwrap().len(), 2);
    assert!(
        escrow["device_id"] == alice.device_id()
            && escrow["identity_secret"] == alice.identity().secret_b64()
    );
    let snapshot = serde_json::to_value(alice.build_account_snapshot().await?)?;
    for field in ["pickle", "crypto_state", "otk", "olm", "megolm", "outbox"] {
        assert!(snapshot.get(field).is_none());
    }
    let path = alice.history().dir.join("client.db");
    let reopened = Db::profile(&path)?;
    assert_eq!(v.pending(&reopened, &chat)?, v.pending(&alice.db(), &chat)?);
    drop(reopened);
    let before = v.pending(&alice.db(), &chat)?;
    assert_eq!(before.len(), 1);
    assert!(!String::from_utf8_lossy(&before[0]).contains("secret hello"));
    v.flush(alice, &chat).await?;
    alice.db().conn().execute(
        "UPDATE crypto_outbox SET status='pending' WHERE event_id=?",
        [&id],
    )?;
    assert_eq!(before, v.pending(&alice.db(), &chat)?);
    v.flush(alice, &chat).await?;
    for (engine, vault) in &clients {
        vault.sync(engine, &chat).await?;
        vault.sync(engine, &chat).await?;
        assert_eq!(
            vault.event(&engine.db(), &id)?.unwrap().data,
            "secret hello"
        );
    }
    let (bob, b) = &clients[2];
    let reopened = Db::profile(&bob.history().dir.join("client.db"))?;
    assert_eq!(b.event(&reopened, &id)?.unwrap().data, "secret hello");
    let reply = b.queue(bob, &chat, &text("reply")).await?;
    b.flush(bob, &chat).await?;
    v.sync(alice, &chat).await?;
    assert_eq!(v.event(&alice.db(), &reply)?.unwrap().data, "reply");
    let packet = v.typing_packet(alice, &chat, true).await?;
    b.sync(bob, &chat).await?;
    assert!(!packet.contains("typing"));
    assert_eq!(b.open_typing(&bob.db(), &packet)?, (chat.clone(), true));
    assert!(b.open_typing(&bob.db(), &packet).is_err());
    for (revision, (kind, data)) in [
        ("edit", "replacement"),
        ("reaction.set", "🔥"),
        ("read", ""),
        ("delete", ""),
        ("edit", "too late"),
    ]
    .into_iter()
    .enumerate()
    {
        let event = EventV1 {
            kind: kind.into(),
            target: Some(id.clone()),
            revision: Some(revision as u64),
            data: if kind == "read" {
                2.into()
            } else {
                data.into()
            },
            expires_at: None,
        };
        v.queue(alice, &chat, &event).await?;
        let pending = v.pending(&alice.db(), &chat)?;
        let wire = String::from_utf8_lossy(&pending[0]);
        assert!(!wire.contains("replacement") && !wire.contains("🔥") && !wire.contains(&id));
        v.flush(alice, &chat).await?;
        b.sync(bob, &chat).await?;
        match kind {
            "edit" if revision == 0 => assert_eq!(b.content(&bob.db(), &id)?.unwrap(), data),
            "reaction.set" => {
                assert!(b.reaction(&bob.db(), &id, &alice.identity_root_id(), data)?)
            }
            "read" => assert_eq!(
                b.read_cursor(&bob.db(), &chat, &alice.identity_root_id())?,
                2
            ),
            _ => assert!(b.content(&bob.db(), &id)?.is_none()),
        }
    }
    let group = state.db.create_group_chat("test group")?;
    let uid = alice.require_me()?.id;
    let bid = bob.require_me()?.id;
    state.db.add_chat_member(&group, &uid)?;
    let mut previous = None;
    let mut cursor = 0;
    for epoch in 1..=3 {
        if epoch == 2 {
            state.db.add_chat_member(&group, &bid)?;
            for (engine, vault) in &clients[2..] {
                vault.trust_join_checkpoint(
                    &engine.db(),
                    &group,
                    1,
                    previous.as_deref().unwrap(),
                    cursor,
                )?;
            }
        }
        if epoch == 3 {
            state.db.remove_chat_member(&group, &bid)?;
            v.queue(alice, &group, &text("stale")).await?;
            assert!(v.flush(alice, &group).await.is_err());
        }
        let n = if epoch == 2 { 4 } else { 2 };
        let proposal = Proposal::new(
            &group,
            epoch,
            cursor,
            previous.clone(),
            p.roster[..n].to_vec(),
        );
        let mut approvals = Vec::new();
        for (engine, vault) in &clients[..n] {
            engine.sync_all().await?;
            approvals.push(vault.approve(&engine.db(), &proposal)?);
        }
        for (engine, vault) in &clients[..n] {
            previous = Some(vault.commit(engine, &proposal, &approvals).await?);
        }
        let id = v.queue(alice, &group, &text("group secret")).await?;
        v.flush(alice, &group).await?;
        cursor += 2;
        for (engine, vault) in &clients[..n] {
            vault.sync(engine, &group).await?;
            assert_eq!(vault.content(&engine.db(), &id)?.unwrap(), "group secret");
        }
        if epoch == 3 {
            assert!(b.sync(bob, &group).await.is_err());
            assert!(b.content(&bob.db(), &id)?.is_none());
            for _ in 1..100 {
                v.queue(alice, &group, &text("limit")).await?;
            }
            v.flush(alice, &group).await?;
            v.queue(alice, &group, &text("rotated")).await?;
            let keys:i64=alice.db().conn().query_row("SELECT count(*) FROM crypto_outbox WHERE chat=? AND epoch=3 AND json_extract(CAST(packet AS TEXT),'$.class')='room-key'",[&group],|r|r.get(0))?;
            assert_eq!(keys, 2);
        }
    }
    Ok(())
}
