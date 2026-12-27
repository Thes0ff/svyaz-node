use super::{Engine, EngineError};
use crate::lan::{isolated_http, response_json, verify_trusted_node, TrustedNode};
use messeger_crypto::valid_node_frame;
use messeger_shared::{now_ms, pairing::*};
use std::sync::atomic::Ordering;
use uuid::Uuid;

#[derive(Clone, serde::Serialize)]
pub struct PairView {
    pub id: String,
    pub sas: String,
    pub status: Status,
    pub expires_at: i64,
    pub user_id: String,
}

#[derive(Clone)]
pub(super) struct Pending {
    view: PairView,
    claim: Claim,
    pin: TrustedNode,
    generation: u64,
}

fn signature_error() -> EngineError {
    EngineError::Other(crate::i18n::text("Подпись не совпала", "Signature does not match").into())
}
fn expired() -> EngineError {
    EngineError::Other(crate::i18n::text("Срок приглашения истёк", "Invitation has expired").into())
}
fn cancelled() -> EngineError {
    EngineError::Other(crate::i18n::text("Привязка отменена", "Pairing cancelled").into())
}

impl Pending {
    fn verify(&self, r: &Reply) -> Result<(), EngineError> {
        let p = &self.pin;
        if self.view.sas != r.sas
            || !valid_node_frame(
                &p.public_key,
                &self.claim.result(&p.node_id, &p.public_key, r.status),
                &r.signature,
            )
        {
            return Err(signature_error());
        }
        Ok(())
    }
    fn current(&self, e: &Engine) -> bool {
        e.generation.load(Ordering::SeqCst) == self.generation
            && e.identity_root_public_key() == self.pin.root
            && e.current_user().is_some_and(|u| u.id == self.claim.user_id)
    }
}

impl Engine {
    pub async fn lan_pair_start(&self, code: &str) -> Result<PairView, EngineError> {
        let now = now_ms();
        let q = Offer::parse(code, now).ok_or_else(|| {
            if code.len() <= 1024
                && serde_json::from_str::<Offer>(code).is_ok_and(|o| o.expires_at <= now)
            {
                expired()
            } else {
                EngineError::Other(
                    crate::i18n::text(
                        "Недействительный QR-код домашнего узла",
                        "Invalid home-node QR code",
                    )
                    .into(),
                )
            }
        })?;
        if !valid_node_frame(&q.node_public_key, &q.payload(), &q.signature) {
            return Err(signature_error());
        }
        let generation = self.generation.load(Ordering::SeqCst);
        let user_id = self.current_user().ok_or(EngineError::NotAuthenticated)?.id;
        let mut pin = TrustedNode {
            node_id: q.node_id,
            public_key: q.node_public_key,
            name: String::new(),
            base_url: q.base_url,
            enabled: true,
            root: self.identity_root_public_key(),
        };
        pin.name = verify_trusted_node(&pin.base_url, Some(&pin))
            .await?
            .node_name;
        let http = isolated_http()?;
        let url = format!("{}/api/lan/pair", pin.base_url);
        let hello = Challenge {
            offer_id: q.offer_id,
            client_nonce: Uuid::new_v4().to_string(),
        };
        let sig: String = response_json(http.post(format!("{url}/hello")).json(&hello)).await?;
        if !valid_node_frame(&pin.public_key, &hello.payload(&pin.node_id), &sig) {
            return Err(signature_error());
        }
        let claim = Claim {
            offer_id: hello.offer_id,
            client_nonce: hello.client_nonce,
            user_id: user_id.clone(),
            client_public_key: pin.root.clone(),
        };
        let view = PairView {
            id: Uuid::new_v4().to_string(),
            sas: claim.sas(&pin.node_id, &pin.public_key),
            status: Status::Pending,
            expires_at: q.expires_at,
            user_id,
        };
        let pending = Pending {
            view: view.clone(),
            claim,
            pin,
            generation,
        };
        let request = {
            let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
            if !pending.claim.valid() || !pending.current(self) {
                return Err(cancelled());
            }
            if now_ms() >= view.expires_at {
                return Err(expired());
            }
            let payload = pending
                .claim
                .payload(&pending.pin.node_id, &pending.pin.public_key);
            Request {
                claim: pending.claim.clone(),
                signature: self.identity_root().sign_bytes(payload.as_bytes()),
            }
        };
        let reply: Reply = response_json(http.post(format!("{url}/claim")).json(&request)).await?;
        pending.verify(&reply)?;
        if reply.status != Status::Pending || !pending.current(self) {
            return Err(cancelled());
        }
        *self.pairing.lock().unwrap_or_else(|p| p.into_inner()) = Some(pending);
        Ok(view)
    }

    pub fn lan_pair_cancel(&self, id: &str) {
        let mut slot = self.pairing.lock().unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().is_some_and(|p| p.view.id == id) {
            *slot = None;
        }
    }

    /// One bounded poll. Cancellation removes the session before a late reply can persist it.
    pub async fn lan_pair_poll(&self, id: &str) -> Result<PairView, EngineError> {
        let p = self
            .pairing
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .filter(|p| p.view.id == id)
            .cloned()
            .ok_or_else(cancelled)?;
        if !p.current(self) {
            return Err(cancelled());
        }
        let mut view = p.view.clone();
        if now_ms() < view.expires_at {
            let r: Reply = response_json(
                isolated_http()?
                    .post(format!("{}/api/lan/pair/status", p.pin.base_url))
                    .json(&p.claim),
            )
            .await?;
            p.verify(&r)?;
            view.status = r.status;
        }
        let _guard = self.transition.lock().unwrap_or_else(|p| p.into_inner());
        let mut slot = self.pairing.lock().unwrap_or_else(|p| p.into_inner());
        if !p.current(self) || !slot.as_ref().is_some_and(|s| s.view.id == id) {
            return Err(cancelled());
        }
        if now_ms() >= view.expires_at {
            view.status = Status::Expired;
        }
        if view.status == Status::Approved {
            let db = self.db();
            db.trust_lan(&p.pin)?;
            if !db.lan_nodes()?.contains(&p.pin) {
                return Err(signature_error());
            }
        }
        if view.status != Status::Pending {
            *slot = None;
        }
        Ok(view)
    }
}
