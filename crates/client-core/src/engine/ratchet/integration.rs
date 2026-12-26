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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires dev:web on 5198 and Python Playwright"]
async fn ratchet_browser_interop() -> Result<()> {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir()?;
    let mut cfg = messeger_server::api::default_test_config(dir.path());
    cfg.e2ee_ratchet_enabled = true;
    let (addr, _handle, state) = messeger_server::spawn_test_server_with_state(cfg).await?;
    let url = format!("http://{addr}");
    let engine = Engine::new(EngineConfig {
        profile: "native".into(),
        profile_dir: dir.path().join("client"),
        server_url: url.clone(),
    })?;
    engine
        .register("nativepeer", "password-123", None, None)
        .await?;
    let v = Vault::unlock(
        &engine.db(),
        "native",
        DeviceAddress {
            node_id: state.node.node_id(),
            identity_id: engine.identity_root_id(),
            device_id: engine.device_id(),
            generation: 1,
        },
        b"local passphrase",
    )?;
    v.publish(&engine).await?;
    let mut child = Command::new("python")
        .arg("../../apps/client/tests/ratchet_live.py")
        .env("SVYAZ_MIXED_TEST_NODE", url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut input = child.stdin.take().unwrap();
    ensure!(
        output.next().transpose()?.as_deref() == Some("ready"),
        "browser registration failed"
    );
    let chat = engine.create_chat("browserpeer").await?.id;
    engine.sync_all().await?;
    let preview = v.vote(&engine, &chat, None).await?;
    v.vote(&engine, &chat, preview["challenge"].as_str())
        .await?;
    writeln!(input, "{chat}")?;
    ensure!(
        output.next().transpose()?.as_deref() == Some("sent"),
        "browser send failed"
    );
    engine.sync_all().await?;
    assert!(engine.protected_chat(&chat));
    v.sync(&engine, &chat).await?;
    assert_eq!(v.view(&engine, &chat)?["rows"][0]["body"], "from browser");
    v.send_body(&engine, &chat, "from native").await?;
    writeln!(input, "sent")?;
    let peer = output
        .next()
        .transpose()?
        .context("browser identity missing")?;
    let group = state.db.create_group_chat("mixed")?;
    state.db.add_chat_member(&group, &engine.require_me()?.id)?;
    state.db.add_chat_member(&group, &peer)?;
    engine.sync_all().await?;
    let preview = v.vote(&engine, &group, None).await?;
    v.vote(&engine, &group, preview["challenge"].as_str())
        .await?;
    writeln!(input, "{group}")?;
    ensure!(
        output.next().transpose()?.as_deref() == Some("group"),
        "browser group send failed"
    );
    v.sync(&engine, &group).await?;
    assert_eq!(v.view(&engine, &group)?["rows"][0]["body"], "browser group");
    v.send_body(&engine, &group, "native group").await?;
    writeln!(input, "sent")?;
    ensure!(child.wait()?.success(), "browser receive failed");
    Ok(())
}

#[tokio::test]
async fn ratchet_federated_round_trip() -> Result<()> {
    use messeger_server::{
        db::FederationPeer,
        federation::{self, FederationMode},
    };
    let dir = tempfile::tempdir()?;
    let mut nodes = Vec::new();
    let mut roster = Vec::new();
    for name in ["alicefed", "bobfed"] {
        let mut cfg = messeger_server::api::default_test_config(dir.path().join(name));
        cfg.port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        cfg.public_url = format!("http://127.0.0.1:{}", cfg.port);
        cfg.e2ee_ratchet_enabled = true;
        cfg.federation_mode = FederationMode::Allowlist;
        cfg.federation_allow_private_net = true;
        let (addr, handle, state) = messeger_server::spawn_test_server_with_state(cfg).await?;
        let engine = Engine::new(EngineConfig {
            profile: name.into(),
            profile_dir: dir.path().join(format!("client-{name}")),
            server_url: format!("http://{addr}"),
        })?;
        engine.register(name, "password-123", None, None).await?;
        let address = DeviceAddress {
            node_id: state.node.node_id(),
            identity_id: engine.identity_root_id(),
            device_id: engine.device_id(),
            generation: 1,
        };
        let vault = Vault::unlock(&engine.db(), name, address, b"test secret")?;
        roster.push((vault.publish(&engine).await?, "member".to_string()));
        nodes.push((engine, vault, state, handle));
    }
    let chat = federation::federated_chat_id(
        &format!("alicefed@{}", nodes[0].2.node.node_id()),
        &format!("bobfed@{}", nodes[1].2.node.node_id()),
    );
    let proposal = Proposal::new(&chat, 1, 0, None, roster);
    let mut approvals = Vec::new();
    for (i, (client, _, state, _)) in nodes.iter().enumerate() {
        let (peer, _, other, _) = &nodes[1 - i];
        let node = other.node.node_id();
        let url = peer.server_url();
        let time = now() as i64;
        state.db.upsert_federation_peer(&FederationPeer {
            node_id: node.clone(),
            public_key: other.node.public_key_b64(),
            fingerprint: other.node.fingerprint(),
            base_url: url.clone(),
            node_name: "peer".into(),
            trust_state: federation::TRUST_ALLOWED.into(),
            created_at: time,
            updated_at: time,
            last_seen_at: Some(time),
            last_error: None,
        })?;
        let shadow = state.db.ensure_remote_user_with_identity(
            &node,
            &peer.require_me()?.username,
            "remote",
            None,
            "peer",
            &url,
            time,
            Some(&peer.identity_root_public_key()),
            0,
        )?;
        state.db.upsert_remote_device(
            &shadow.id,
            &node,
            &peer.device_id(),
            "phone",
            &peer.identity_public_key(),
        )?;
        state
            .db
            .get_or_create_direct_chat_with_id(&chat, &client.require_me()?.id, &shadow.id)?;
    }
    for (i, (client, v, _, _)) in nodes.iter().enumerate() {
        client.sync_all().await?;
        let other = &nodes[1 - i].2;
        v.refresh_peer(client, &other.node.node_id(), &other.node.public_key_b64())
            .await?;
        for ((peer, _, _, _), (cert, _)) in nodes.iter().zip(&proposal.roster) {
            let root = peer.identity_root_public_key();
            directory::accept_first_use(
                v,
                &client.db(),
                &root,
                &KeyBundle {
                    cert: cert.clone(),
                    keys: vec![],
                },
                &messeger_crypto::fingerprint(&root),
                now(),
            )?;
        }
        approvals.push(v.approve(&client.db(), &proposal)?);
    }
    for (client, v, _, _) in &nodes {
        v.commit(client, &proposal, &approvals)
            .await
            .context("federated commit")?;
    }
    for (i, (client, v, _, _)) in nodes.iter().enumerate() {
        let id = v
            .queue(client, &chat, &text("fed ciphertext"))
            .await
            .context("remote claim")?;
        v.flush(client, &chat).await.context("federated submit")?;
        let (peer, b, _, _) = &nodes[1 - i];
        tokio::time::timeout(std::time::Duration::from_secs(12), async {
            loop {
                b.sync(peer, &chat).await?;
                if let Some(value) = b.content(&peer.db(), &id)? {
                    assert_eq!(value, "fed ciphertext");
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await??;
    }
    let (client, v, _, _) = &nodes[0];
    let peer = &nodes[1].2.node;
    let key = peer.public_key_b64();
    let mut caps = directory::fetch_capabilities(
        &client.http,
        &nodes[1].0.server_url(),
        &peer.node_id(),
        &key,
    )
    .await?;
    caps.flags.retain(|flag| flag != "fed3");
    caps.signature = peer.sign_bytes(&caps.signing_payload());
    v.remember_node(&client.db(), &key, &caps)?;
    assert!(v.queue(client, &chat, &text("downgrade")).await.is_err());
    assert!(client.send_text(&chat, "legacy", None).await.is_err());
    Ok(())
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
            let (primary, _): &(Engine, std::sync::Arc<Vault>) = &clients[i - 1];
            engine.login(user, "password-123").await?;
            engine.install_identity_root(primary.identity_root())?;
        }
        let address = DeviceAddress {
            node_id: state.node.node_id(),
            identity_id: engine.identity_root_id(),
            device_id: engine.device_id(),
            generation: 1,
        };
        let vault = std::sync::Arc::new(Vault::unlock(
            &engine.db(),
            "test",
            address,
            b"local passphrase",
        )?);
        let cert = vault.publish(&engine).await?;
        roster.push((cert, "member".to_string()));
        clients.push((engine, vault));
    }
    let chat = clients[0].0.create_chat("bob").await?.id;
    let p = Proposal::new(&chat, 1, 0, None, roster);
    for (engine, vault) in &clients {
        engine.sync_all().await?;
        let preview = vault.vote(engine, &chat, None).await?;
        assert_eq!(preview["devices"], 4);
        assert!(vault
            .vote(engine, &chat, Some("substituted"))
            .await
            .is_err());
        vault
            .vote(engine, &chat, preview["challenge"].as_str())
            .await?;
    }
    let mut broken: serde_json::Value =
        serde_json::from_str(&p_test_blob(&clients[0].0, &chat).await?)?;
    broken["cutover"] = 1.into();
    assert!(
        messeger_crypto::ratchet::verify_transition(&chat, &broken.to_string(), &p.roster)
            .is_none()
    );
    for (engine, vault) in &clients {
        assert!(vault.discover(engine).await?.contains(&chat));
        vault.refresh_chain(engine, &chat).await?;
    }
    let (alice, v) = &clients[0];
    assert!(alice.send_text(&chat, "legacy", None).await.is_err());
    assert!(alice
        .send_ble(
            &chat,
            "legacy",
            alice.generation.load(std::sync::atomic::Ordering::SeqCst)
        )
        .is_err());
    *alice.db().ratchet.lock().unwrap() = std::sync::Arc::downgrade(v);
    let id = v.queue(alice, &chat, &text("secret hello")).await?;
    // Interrupt encryption after advancing all working sessions, before outbox insert.
    let revision = || {
        alice.db().conn().query_row(
            "SELECT sum(revision) FROM crypto_state WHERE kind='olm'",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    let old = revision()?;
    alice.db().conn().execute_batch("CREATE TEMP TRIGGER fail_queue BEFORE INSERT ON crypto_outbox BEGIN SELECT RAISE(ABORT,'power loss'); END;")?;
    assert!(v.queue(alice, &chat, &text("interrupted")).await.is_err());
    alice.db().conn().execute_batch("DROP TRIGGER fail_queue")?;
    assert_eq!(revision()?, old);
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
    let exported = alice
        .export_account_snapshot("local-only-test-pass")
        .await?;
    let imported = messeger_crypto::decrypt_account_snapshot(&exported, "local-only-test-pass")?;
    let trust = imported.ratchet_trust.as_ref().unwrap();
    assert_eq!(trust.boundaries[0].0, chat);
    let restored = Db::profile(&dir.path().join("restore.sqlite"))?;
    restored.retire_ratchet(&imported.device_id, Some(trust))?;
    assert!(restored.ensure_legacy(&chat).is_err());
    assert!(Vault::unlock(&restored, "test", v.address.clone(), b"local passphrase").is_err());
    let mut next = v.address.clone();
    next.generation += 1;
    let replacement = Vault::unlock(&restored, "test", next, b"local passphrase")?;
    replacement.import_trust(&restored, trust)?;
    assert_eq!(
        directory::load_pins(&replacement, &restored)?.devices.len(),
        3
    );
    assert!(directory::load_account(&replacement, &restored).is_err());
    assert!(replacement.event(&restored, &id)?.is_none());
    let snapshot = serde_json::to_value(imported)?;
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
    let (bob, b) = &clients[2];
    // Both endpoints have sent a PreKey before either has opened the other's.
    let simultaneous = b.queue(bob, &chat, &text("simultaneous")).await?;
    b.flush(bob, &chat).await?;
    let remaining = || directory::load_account(b, &bob.db()).map(|a| a.stored_one_time_key_count());
    let otk = remaining()?;
    bob.db().conn().execute_batch("CREATE TEMP TRIGGER fail_open BEFORE UPDATE OF status ON crypto_inbox WHEN NEW.status='done' BEGIN SELECT RAISE(ABORT,'power loss'); END;")?;
    assert!(b.sync(bob, &chat).await.is_err());
    assert_eq!(remaining()?, otk);
    assert!(b.event(&bob.db(), &id)?.is_none());
    bob.db().conn().execute_batch("DROP TRIGGER fail_open")?;
    let reopened = Db::profile(&bob.history().dir.join("client.db"))?;
    b.retry_inbox(&reopened, &chat)?;
    assert_eq!(remaining()?, otk - 1);
    for (engine, vault) in &clients {
        vault.sync(engine, &chat).await?;
        vault.sync(engine, &chat).await?;
        assert_eq!(
            vault.event(&engine.db(), &id)?.unwrap().data,
            "secret hello"
        );
    }
    assert_eq!(b.event(&reopened, &id)?.unwrap().data, "secret hello");
    assert_eq!(
        v.content(&alice.db(), &simultaneous)?.unwrap(),
        "simultaneous"
    );
    let reply = b.queue(bob, &chat, &text("reply")).await?;
    b.flush(bob, &chat).await?;
    v.sync(alice, &chat).await?;
    assert_eq!(v.event(&alice.db(), &reply)?.unwrap().data, "reply");
    let first = v.queue(alice, &chat, &text("out of order one")).await?;
    let second = v.queue(alice, &chat, &text("out of order two")).await?;
    let mut packets = v.pending(&alice.db(), &chat)?;
    let mut damaged: serde_json::Value = serde_json::from_slice(&packets[0])?;
    let mut inner: serde_json::Value = serde_json::from_str(damaged["packet"].as_str().unwrap())?;
    let part = inner["payload"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["to"]["device_id"] == bob.device_id())
        .unwrap();
    part["ciphertext"] = "AA".into();
    damaged["packet"] = serde_json::to_string(&inner)?.into();
    assert!(b
        .write(&bob.db(), |s| s.receive(
            &chat,
            3,
            &serde_json::from_value(damaged)?
        ))
        .is_err());
    packets.reverse();
    for raw in packets {
        let response = alice
            .authed(
                alice
                    .http
                    .post(alice.url(&format!("/api/chats/{chat}/crypto-events"))),
            )?
            .header("content-type", "application/json")
            .body(raw)
            .send()
            .await?;
        assert!(response.status().is_success());
    }
    v.flush(alice, &chat).await?;
    b.sync(bob, &chat).await?;
    assert_eq!(b.content(&bob.db(), &first)?.unwrap(), "out of order one");
    assert_eq!(b.content(&bob.db(), &second)?.unwrap(), "out of order two");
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
        previous = Some(v.commit(alice, &proposal, &approvals).await?);
        let id = v.queue(alice, &group, &text("group secret")).await?;
        v.flush(alice, &group).await?;
        cursor += 2;
        for (engine, vault) in &clients[..n] {
            vault.sync(engine, &group).await?;
            assert_eq!(vault.content(&engine.db(), &id)?.unwrap(), "group secret");
        }
        if epoch == 2 {
            let head = previous.as_deref().unwrap();
            let (receiver, peer) = &clients[2];
            let event = serde_json::json!({"hash":"call-test","offer":"memory-only"});
            let sealed = v
                .call_seal(alice, &group, head, &receiver.device_id(), event.clone())
                .await?;
            assert!(!sealed.contains("memory-only"));
            assert!(peer.call_open(receiver, &group, "wrong", &sealed).is_err());
            assert!(clients[1]
                .1
                .call_open(&clients[1].0, &group, head, &sealed)
                .is_err());
            assert_eq!(peer.call_open(receiver, &group, head, &sealed)?, event);
            assert!(peer.call_open(receiver, &group, head, &sealed).is_err());
            bob.db().conn().execute(
                "DELETE FROM crypto_state WHERE kind='receiving-group' AND instr(id,?)>0",
                [&group],
            )?;
            let missing = v.queue(alice, &group, &text("after key loss")).await?;
            v.flush(alice, &group).await?;
            for _ in 0..2 {
                assert!(b.sync(bob, &group).await.is_err());
            }
            let count:i64=bob.db().conn().query_row("SELECT count(*) FROM crypto_outbox WHERE chat=? AND json_extract(CAST(packet AS TEXT),'$.class')='key-control'",[&group],|r|r.get(0))?;
            assert_eq!(count, 1);
            v.sync(alice, &group).await?;
            b.sync(bob, &group).await?;
            assert_eq!(b.content(&bob.db(), &missing)?.unwrap(), "after key loss");
            cursor += 3;
        }
        if epoch == 3 {
            assert!(b.sync(bob, &group).await.is_err());
            assert!(b.content(&bob.db(), &id)?.is_none());
            let raw: Vec<u8> = alice.db().conn().query_row(
                "SELECT packet FROM crypto_outbox WHERE event_id=?",
                [&id],
                |r| r.get(0),
            )?;
            assert!(b
                .write(&bob.db(), |s| s.receive(
                    &group,
                    cursor as i64,
                    &serde_json::from_slice(&raw)?
                ))
                .is_err());
            for _ in 1..100 {
                v.queue(alice, &group, &text("limit")).await?;
            }
            v.flush(alice, &group).await?;
            v.queue(alice, &group, &text("rotated")).await?;
            let keys:i64=alice.db().conn().query_row("SELECT count(*) FROM crypto_outbox WHERE chat=? AND epoch=3 AND json_extract(CAST(packet AS TEXT),'$.class')='room-key'",[&group],|r|r.get(0))?;
            assert_eq!(keys, 2);
        }
    }
    let mut address = v.address.clone();
    address.generation += 1;
    let fresh = Vault::unlock(&alice.db(), "test", address, b"local passphrase")?;
    let cert = fresh.publish(alice).await?;
    assert_ne!(cert.curve25519, p.roster[0].0.curve25519);
    assert_eq!(
        directory::load_account(&fresh, &alice.db())?.stored_one_time_key_count(),
        50
    );
    assert!(v.pending(&alice.db(), &chat).is_err());
    assert!(b.queue(bob, &chat, &text("old roster")).await.is_ok());
    assert!(b.flush(bob, &chat).await.is_err());
    Ok(())
}

async fn p_test_blob(engine: &Engine, chat: &str) -> Result<String> {
    let resp = engine
        .authed(
            engine
                .http
                .get(engine.url(&format!("/api/chats/{chat}/crypto-commit"))),
        )?
        .send()
        .await?;
    let page: serde_json::Value = directory::require_success(resp).await?;
    Ok(page["links"][0]["blob"].as_str().unwrap().into())
}
