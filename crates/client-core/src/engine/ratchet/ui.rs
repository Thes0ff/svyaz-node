use super::super::Engine;
use super::*;
use messeger_shared::ratchet::EventV1;
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::Arc};

impl Engine {
    pub async fn unlock_ratchet(self: &Arc<Self>, password: &str) -> Result<Arc<Vault>> {
        ensure!(password.chars().count() >= 8, "password");
        let (_, _, h) = self.session_parts()?;
        let node = self.node_identity_info().await?;
        ensure!(
            node.public_key == self.verified_key().await?,
            "node changed"
        );
        let device_id = self.device_id();
        let minimum: i64 = h.db.conn().query_row(
            "SELECT COALESCE(MAX(minimum),1) FROM crypto_generation WHERE device=?",
            [&device_id],
            |r| r.get(0),
        )?;
        let address = DeviceAddress {
            node_id: node.node_id,
            device_id,
            identity_id: self.identity_root_id(),
            generation: minimum as u64,
        };
        let v = Arc::new(Vault::unlock(
            &h.db,
            &self.profile_info().profile,
            address,
            password.as_bytes(),
        )?);
        v.activate(self).await?;
        Ok(v)
    }
    pub fn lock_ratchet(&self) -> Result<()> {
        self.db().invalidate_ratchet()?;
        Ok(())
    }
    pub fn protected_chat(&self, chat: &str) -> bool {
        self.db().ensure_legacy(chat).is_err()
    }
}

#[derive(serde::Deserialize)]
struct Candidate {
    #[serde(flatten)]
    proposal: Proposal,
    roster_hash: String,
    roots: BTreeMap<String, String>,
}

impl Vault {
    pub async fn vote(
        &self,
        engine: &Engine,
        chat: &str,
        confirmed: Option<&str>,
    ) -> Result<Value> {
        let (base, token, h) = engine.session_parts()?;
        let url = format!("{base}/api/chats/{chat}/crypto-proposal");
        let raw = engine.http.get(&url).bearer_auth(&token).send().await?;
        let candidate: Candidate = directory::require_success(raw).await?;
        let p = candidate.proposal;
        let hash = p.hash();
        ensure!(
            hash == candidate.roster_hash && p.chat_id == chat && p.previous_commit_hash.is_none(),
            "proposal changed"
        );
        let pins = directory::load_pins(self, &h.db)?;
        let mut fingerprints = Vec::new();
        for (c, _) in &p.roster {
            let root = candidate
                .roots
                .get(&c.address.identity_id)
                .context("missing root")?;
            directory::inspect_certificate(
                &pins,
                root,
                &KeyBundle {
                    cert: c.clone(),
                    keys: vec![],
                },
                now(),
            )?;
            fingerprints.push(messeger_crypto::fingerprint(root));
        }
        fingerprints.sort();
        fingerprints.dedup();
        let challenge = format!("{hash}:{}:{}", p.epoch, p.cutover);
        let Some(expected) = confirmed else {
            return Ok(
                json!({"challenge":challenge,"fingerprints":fingerprints,"devices":p.roster.len()}),
            );
        };
        ensure!(expected == challenge, "proposal changed");
        for (c, _) in &p.roster {
            let root = &candidate.roots[&c.address.identity_id];
            directory::accept_first_use(
                self,
                &h.db,
                root,
                &KeyBundle {
                    cert: c.clone(),
                    keys: vec![],
                },
                &messeger_crypto::fingerprint(root),
                now(),
            )?;
        }
        let approval = self.approve(&h.db, &p)?;
        self.write(&h.db, |s| {
            s.tx.execute(
                "UPDATE chats SET crypto_mode='pending' WHERE id=? AND crypto_mode='legacy'",
                [chat],
            )?;
            s.put("vote", chat, &challenge)
        })?;
        let raw = engine
            .http
            .post(url)
            .bearer_auth(token)
            .json(&approval)
            .send()
            .await?;
        let ack: Value = directory::require_success(raw).await?;
        if ack["pending"] != true {
            self.refresh_chain(engine, chat).await?;
        }
        Ok(ack)
    }

    pub async fn send_body(&self, engine: &Engine, chat: &str, body: &str) -> Result<()> {
        ensure!(
            !body.trim().is_empty() && body.len() <= 32768,
            "invalid text"
        );
        self.queue(
            engine,
            chat,
            &EventV1 {
                kind: "text".into(),
                data: body.into(),
                revision: None,
                target: None,
                expires_at: None,
            },
        )
        .await?;
        self.flush(engine, chat).await?;
        self.sync(engine, chat).await
    }

    pub fn view(&self, engine: &Engine, chat: &str) -> Result<Value> {
        self.write(&engine.db(),|s|{
            if s.load("commit",chat)?.is_none(){
                let protected:bool=s.tx.query_row("SELECT EXISTS(SELECT 1 FROM crypto_floor WHERE chat=?1 UNION ALL SELECT 1 FROM chats WHERE id=?1 AND crypto_mode='ratchet3')",[chat],|r|r.get(0))?;
                let status=if protected{"trust"}else if s.load("vote",chat)?.is_some(){"pending"}else{"available"};
                return Ok(json!({"status":status}));
            }
            let p=s.current(chat)?;
            let mut rows=Vec::new();
            let mut stmt=s.tx.prepare("SELECT event_id,seq,packet,status FROM crypto_inbox WHERE scope=? AND chat=? ORDER BY seq DESC LIMIT 200")?;
            let mut cursor=stmt.query(params![s.scope,chat])?;
            let mut waiting=false;
            while let Some(row)=cursor.next()?{
                let id:String=row.get(0)?;
                if row.get::<_,String>(3)?!="done"{waiting=true;continue;}
                let Some(Value::String(body))=s.get::<Value>("content",&id)? else{continue};
                if s.load("tombstone",&id)?.is_some(){continue;}
                let packet:Value=serde_json::from_slice(&row.get::<_,Vec<u8>>(2)?)?;
                let e:messeger_shared::ratchet::RatchetEnvelope=serde_json::from_str(packet["packet"].as_str().context("missing packet")?)?;
                let mine=p.roster.iter().any(|(c,_)|c.address.device_id==e.sender_device && c.address.identity_id==s.address.identity_id);
                rows.push(json!({"id":id,"seq":row.get::<_,i64>(1)?,"body":body,"mine":mine,"sender":e.sender_device}));
            }
            rows.reverse();
            Ok(json!({"status":if waiting{"waiting"}else{"active"},"rows":rows}))
        })
    }
}
