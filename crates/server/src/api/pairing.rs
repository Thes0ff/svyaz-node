//! Only the local CLI opens the database for operator actions. No admin HTTP routes.
use super::{lan, ClientIp};
use crate::{node::NodeIdentity, AppState};
use anyhow::{ensure, Result};
use axum::{extract::State, http::StatusCode as Code, Extension, Json};
use messeger_shared::{now_ms, pairing::*};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

fn digest(id: &str) -> String {
    blake3::hash(id.as_bytes()).to_hex().to_string()
}

pub fn operate(
    db: &mut Connection,
    node: &NodeIdentity,
    action: &str,
    value: &str,
) -> Result<Value> {
    use super::language::label;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let n = node.node_id();
    let result = match action {
        "create" => {
            ensure!(
                local_url(value),
                "{}",
                label(
                    "Укажите локальный http://IPv4:порт",
                    "Enter a local http://IPv4:port address"
                )
            );
            tx.execute(
                "DELETE FROM lan_pairs WHERE status!='approved' AND expires<=?",
                [now],
            )?;
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM lan_pairs WHERE status!='approved'",
                [],
                |r| r.get(0),
            )?;
            ensure!(
                count < 8,
                "{}",
                label(
                    "Слишком много приглашений, дождитесь истечения срока",
                    "Too many invitations. Wait for them to expire"
                )
            );
            let mut qr = Offer {
                v: 1,
                base_url: value.into(),
                node_id: n.clone(),
                node_public_key: node.public_key_b64(),
                offer_id: Uuid::new_v4().to_string(),
                expires_at: now + TTL_MS,
                signature: String::new(),
            };
            qr.signature = node.sign(&qr.payload());
            tx.execute(
                "INSERT INTO lan_pairs(id,node,digest,expires) VALUES(?,?,?,?)",
                params![
                    Uuid::new_v4().to_string(),
                    n,
                    digest(&qr.offer_id),
                    qr.expires_at
                ],
            )?;
            json!(qr)
        }
        "list" => {
            let mut stmt = tx.prepare(
                "SELECT id,user_id,pubkey,sas,status,expires FROM lan_pairs
                 WHERE node=? AND (status='approved' OR (status='pending' AND expires>?))
                 ORDER BY expires DESC",
            )?;
            let rows = stmt.query_map(params![n, now], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?,
                    "user_id":r.get::<_,String>(1)?,
                    "client_public_key":r.get::<_,String>(2)?,
                    "sas":r.get::<_,String>(3)?,
                    "status":r.get::<_,String>(4)?,
                    "expires_at":r.get::<_,i64>(5)?
                }))
            })?;
            Value::Array(rows.collect::<rusqlite::Result<_>>()?)
        }
        "approve" | "reject" => {
            let (user, key): (String, String) = tx.query_row(
                "SELECT user_id,pubkey FROM lan_pairs
                 WHERE node=? AND id=? AND status='pending' AND expires>?",
                params![n, value, now],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let status = if action == "approve" {
                ensure!(
                    lan::available(&user, &key),
                    "{}",
                    label(
                        "Конфликт со статическим списком",
                        "Conflict with static list"
                    )
                );
                Status::Approved
            } else {
                Status::Rejected
            };
            ensure!(
                tx.execute(
                    "UPDATE lan_pairs SET status=? WHERE id=? AND expires>?",
                    params![status.label(), value, now_ms()]
                )? == 1,
                "{}",
                label("Истекло", "Expired")
            );
            Value::Null
        }
        "revoke" => {
            ensure!(
                tx.execute(
                    "DELETE FROM lan_pairs WHERE node=? AND id=? AND status='approved'",
                    params![n, value]
                )? == 1,
                "{}",
                label("Привязка не найдена", "Pairing not found")
            );
            Value::Null
        }
        _ => anyhow::bail!(
            "{}",
            label("Неизвестная операция привязки", "Unknown pairing operation")
        ),
    };
    tx.commit()?;
    Ok(result)
}

type Api<T> = Result<Json<T>, Code>;
const DENY: Code = Code::FORBIDDEN;
const ERROR: Code = Code::INTERNAL_SERVER_ERROR;

pub(super) async fn hello(
    State(s): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(c): Json<Challenge>,
) -> Api<String> {
    let now = now_ms();
    if s.rate.hit(&format!("lan:hello:{ip}"), now).is_some() {
        return Err(Code::TOO_MANY_REQUESTS);
    }
    let n = s.node.node_id();
    if !random_id(&c.offer_id) || !random_id(&c.client_nonce) {
        return Err(DENY);
    }
    let changed =
        s.db.conn()
            .execute(
                "UPDATE lan_pairs SET nonce=? WHERE node=? AND digest=?
         AND status='open' AND nonce IS NULL AND expires>?",
                params![c.client_nonce, n, digest(&c.offer_id), now_ms()],
            )
            .map_err(|_| ERROR)?;
    if changed != 1 {
        return Err(DENY);
    }
    Ok(Json(s.node.sign(&c.payload(&n))))
}

pub(super) async fn claim(
    State(s): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    Json(r): Json<Request>,
) -> Api<Reply> {
    let now = now_ms();
    if s.rate.hit(&format!("lan:claim:{ip}"), now).is_some() {
        return Err(Code::TOO_MANY_REQUESTS);
    }
    let c = &r.claim;
    let n = s.node.node_id();
    let k = s.node.public_key_b64();
    if !c.valid()
        || !lan::available(&c.user_id, &c.client_public_key)
        || !lan::verify(
            &lan::public_key(&c.client_public_key).ok_or(DENY)?,
            &c.payload(&n, &k),
            &r.signature,
        )
    {
        return Err(DENY);
    }
    let changed =
        s.db.conn()
            .execute(
                "UPDATE lan_pairs SET status='pending',user_id=?,pubkey=?,sas=?
         WHERE node=? AND digest=? AND nonce=? AND status='open' AND expires>?",
                params![
                    c.user_id,
                    c.client_public_key,
                    c.sas(&n, &k),
                    n,
                    digest(&c.offer_id),
                    c.client_nonce,
                    now_ms()
                ],
            )
            .map_err(|_| ERROR)?;
    if changed != 1 {
        return Err(DENY);
    }
    tracing::info!("LAN pairing pending");
    reply(&s, c, Status::Pending)
}

pub(super) async fn status(State(s): State<Arc<AppState>>, Json(c): Json<Claim>) -> Api<Reply> {
    if !c.valid() {
        return Err(DENY);
    }
    let now = now_ms();
    let result: String =
        s.db.conn()
            .query_row(
                "UPDATE lan_pairs SET last_poll=?1 WHERE node=?2 AND digest=?3 AND nonce=?4
         AND user_id=?5 AND pubkey=?6 AND last_poll<=?1-1000 AND expires>?1-10000
         RETURNING CASE WHEN expires<=?1 THEN 'expired' ELSE status END",
                params![
                    now,
                    s.node.node_id(),
                    digest(&c.offer_id),
                    c.client_nonce,
                    c.user_id,
                    c.client_public_key
                ],
                |r| r.get(0),
            )
            .map_err(|_| DENY)?;
    let status = match result.as_str() {
        "pending" => Status::Pending,
        "approved" => Status::Approved,
        "rejected" => Status::Rejected,
        "expired" => Status::Expired,
        _ => return Err(DENY),
    };
    reply(&s, &c, status)
}

fn reply(s: &AppState, c: &Claim, status: Status) -> Api<Reply> {
    let n = s.node.node_id();
    let k = s.node.public_key_b64();
    Ok(Json(Reply {
        status,
        sas: c.sas(&n, &k),
        signature: s.node.sign(&c.result(&n, &k, status)),
    }))
}
