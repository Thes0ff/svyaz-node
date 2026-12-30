use super::{require_server_admin, require_user, ApiError};
use crate::{
    policies::{self, Branding, Legal, Policies, Rule},
    AppState,
};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Query, State},
    http::{header, HeaderMap},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rusqlite::{params, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

type Shared = Arc<AppState>;
type Reply = Result<Json<Value>, ApiError>;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/admin/policies",
            get(get_policies).patch(edit_policies),
        )
        .route(
            "/api/admin/branding",
            get(get_branding).patch(edit_branding),
        )
        .route("/api/admin/legal", get(get_legal).patch(edit_legal))
        .route("/api/admin/update-check", get(update_check))
        .route(
            "/api/admin/branding/logo",
            post(upload_logo).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/api/node/logo", get(get_logo))
        .route("/api/admin/pack/export", get(export))
        .route("/api/admin/pack/import", post(import))
        .route(
            "/api/admin/federation/rules",
            get(list_rules).post(put_rule).delete(delete_rule),
        )
        .route("/api/admin/audit-log", get(audit_log))
}

fn admin(s: &Shared, h: &HeaderMap) -> Result<String, ApiError> {
    let user = require_user(s, h)?;
    require_server_admin(&user)?;
    Ok(user.id)
}

// Every mutation and its audit row share the same transaction. The closure
// receives a connection so it never needs a second lock on Db.
fn change(
    s: &Shared,
    actor: &str,
    action: &str,
    target: &str,
    write: impl FnOnce(&Connection) -> Result<Value, ApiError>,
) -> Reply {
    let mut conn = s.db.conn();
    let tx = conn.transaction().map_err(crate::db::DbError::from)?;
    let result = write(&tx)?;
    policies::record(&tx, actor, action, target)?;
    tx.commit().map_err(crate::db::DbError::from)?;
    Ok(Json(result))
}

fn merge<T: Serialize + DeserializeOwned>(current: T, patch: Value) -> Result<T, ApiError> {
    let mut value = json!(current);
    let Value::Object(fields) = patch else {
        return Err(ApiError::bad_request("Ожидается объект"));
    };
    for (name, field) in fields {
        value[name] = field;
    }
    serde_json::from_value(value).map_err(|_| ApiError::bad_request("Некорректные поля профиля"))
}

async fn get_policies(State(s): State<Shared>, h: HeaderMap) -> Reply {
    admin(&s, &h)?;
    Ok(Json(json!(policies::load(&s.db, &s.config)?)))
}
async fn edit_policies(State(s): State<Shared>, h: HeaderMap, Json(data): Json<Value>) -> Reply {
    let actor = admin(&s, &h)?;
    policies::validate_patch(&data).map_err(ApiError::bad_request)?;
    change(&s, &actor, "policies.update", "node", |conn| {
        // The first settings save replaces legacy trust checks with explicit
        // rules, even if the administrator is just switching federation off.
        // Transfer approvals once. Never resurrect a subsequently removed rule.
        if policies::read::<policies::Policies>(conn, "policies")?.is_none() {
            conn.execute(
                "INSERT OR IGNORE INTO federation_rules(target, rule_type, created_at)
                 SELECT node_id, 'allow', ?1 FROM federation_peers
                 WHERE trust_state = 'allowed' AND NOT EXISTS (
                     SELECT 1 FROM federation_rules WHERE target = node_id COLLATE NOCASE
                 )",
                [messeger_shared::now_ms()],
            )
            .map_err(crate::db::DbError::from)?;
        }
        let p = merge(policies::current(conn, &s.config)?, data)?;
        policies::save(conn, "policies", &p)?;
        Ok(json!(p))
    })
}
async fn get_branding(State(s): State<Shared>, h: HeaderMap) -> Reply {
    admin(&s, &h)?;
    Ok(Json(json!(policies::branding(&s.db)?)))
}
async fn edit_branding(State(s): State<Shared>, h: HeaderMap, Json(data): Json<Value>) -> Reply {
    let actor = admin(&s, &h)?;
    change(&s, &actor, "branding.update", "node", |conn| {
        let b = merge(
            policies::read::<Branding>(conn, "branding")?.unwrap_or_default(),
            data,
        )?;
        if !b.valid() {
            return Err(ApiError::bad_request("Некорректное оформление узла"));
        }
        policies::save(conn, "branding", &b)?;
        Ok(json!(b))
    })
}
async fn upload_logo(State(s): State<Shared>, h: HeaderMap, bytes: Bytes) -> Reply {
    use messeger_media_sanitize::{detect_image_mime, sanitize_avatar};
    let actor = admin(&s, &h)?;
    let mime = h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok());
    if !matches!(mime, Some("image/png" | "image/jpeg" | "image/webp"))
        || detect_image_mime(&bytes) != mime
    {
        return Err(ApiError::bad_request("Допустимы только PNG, JPEG и WebP"));
    }
    let logo = tokio::task::spawn_blocking(move || sanitize_avatar(&bytes))
        .await
        .map_err(|_| ApiError::internal("Обработка изображения"))?
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    change(&s, &actor, "branding.logo", "node", |conn| {
        let mut b = policies::read::<Branding>(conn, "branding")?.unwrap_or_default();
        b.logo_url = "/api/node/logo".into();
        policies::save(conn, "branding_logo", &STANDARD.encode(logo.bytes))?;
        policies::save(conn, "branding", &b)?;
        Ok(json!(b))
    })
}
async fn get_logo(
    State(s): State<Shared>,
) -> Result<([(header::HeaderName, &'static str); 1], Vec<u8>), ApiError> {
    let logo = policies::read::<String>(&s.db.conn(), "branding_logo")?
        .ok_or_else(|| ApiError::not_found("Нет логотипа"))?;
    Ok((
        [(header::CONTENT_TYPE, "image/jpeg")],
        STANDARD
            .decode(logo)
            .map_err(|_| ApiError::internal("Ошибка логотипа"))?,
    ))
}

async fn get_legal(State(s): State<Shared>, h: HeaderMap) -> Reply {
    admin(&s, &h)?;
    Ok(Json(json!(policies::legal(&s.db)?)))
}
async fn edit_legal(State(s): State<Shared>, h: HeaderMap, Json(data): Json<Value>) -> Reply {
    let actor = admin(&s, &h)?;
    change(&s, &actor, "legal.update", "node", |conn| {
        let current = policies::current_legal(conn)?;
        let mut incoming = merge(current.clone(), data)?;
        if !incoming.valid() {
            return Err(ApiError::bad_request(
                "Некорректные правовые документы узла",
            ));
        }
        // The version is owned by the server: any client value is ignored and
        // only a change to the terms/privacy bodies bumps it.
        incoming.version = current.version;
        incoming.version = policies::next_legal_version(&current, &incoming, current.version);
        policies::save_legal(conn, &incoming)?;
        Ok(json!(incoming.public_view()))
    })
}
async fn update_check(State(s): State<Shared>, h: HeaderMap) -> Reply {
    admin(&s, &h)?;
    let result = update_check_inner(&s).await?;
    Ok(Json(json!(result)))
}

async fn update_check_inner(s: &Shared) -> Result<messeger_shared::UpdateCheckResponse, ApiError> {
    use messeger_shared::UpdateCheckResponse;
    let feed = s
        .config
        .update_feed_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("Источник обновлений не настроен"))?;
    let allow_private = s.config.update_allow_private_net;
    let mut current_url = parse_update_url(feed, allow_private)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ApiError::internal("HTTP-клиент"))?;
    let mut body = None;
    for _ in 0..6 {
        if !allow_private {
            crate::federation::ensure_public_address(&current_url, false)
                .await
                .map_err(|_| ApiError::bad_request("Адрес обновлений отклонён"))?;
        }
        let response = client.get(current_url.clone()).send().await.map_err(|_| {
            ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "update_check_failed",
                "Не удалось загрузить манифест обновлений",
            )
        })?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| ApiError::bad_request("Некорректный редирект манифеста"))?;
            let next = current_url
                .join(location)
                .map_err(|_| ApiError::bad_request("Некорректный редирект манифеста"))?;
            current_url = parse_update_url(next.as_str(), allow_private)?;
            continue;
        }
        if !response.status().is_success() {
            return Err(ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                "update_check_failed",
                "Сервер обновлений ответил ошибкой",
            ));
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| ApiError::bad_request("Не удалось прочитать манифест обновлений"))?;
        body = Some(bytes);
        break;
    }
    let bytes = body.ok_or_else(|| ApiError::bad_request("Слишком много редиректов манифеста"))?;
    if bytes.len() > 512 * 1024 {
        return Err(ApiError::bad_request("Манифест обновлений слишком большой"));
    }
    let manifest: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::bad_request("Некорректный манифест обновлений"))?;
    let section = manifest
        .get("server")
        .filter(|value| value.is_object())
        .unwrap_or(&manifest);
    let latest_text = section
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("В манифесте нет версии обновления"))?;
    if !is_semver_like(latest_text) {
        return Err(ApiError::bad_request(
            "Некорректная версия в манифесте обновлений",
        ));
    }
    let notes = section
        .get("notes")
        .and_then(Value::as_str)
        .or_else(|| manifest.get("notes").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let release_url = section
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| manifest.get("url").and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .map(|value| -> Result<String, ApiError> {
            let parsed = parse_update_url(value, allow_private)?;
            Ok(parsed.to_string())
        })
        .transpose()?;
    let sha256 = section
        .get("sha256")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|value| -> Result<String, ApiError> {
            let clean = value.trim().to_ascii_lowercase();
            if clean.len() != 64 || !clean.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(ApiError::bad_request(
                    "Некорректная контрольная сумма в манифесте",
                ));
            }
            Ok(clean)
        })
        .transpose()?;
    let latest = latest_text.trim_start_matches(['v', 'V']).to_string();
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let update_available = semver_newer(&latest, &current_version);
    Ok(UpdateCheckResponse {
        current_version,
        latest_version: latest,
        update_available,
        release_url,
        notes,
        sha256,
    })
}

fn parse_update_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, ApiError> {
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|_| ApiError::bad_request("Некорректный адрес обновлений"))?;
    let https = url.scheme() == "https";
    if !https && !(allow_private && url.scheme() == "http") {
        return Err(ApiError::bad_request(
            "Обновления загружаются только по HTTPS",
        ));
    }
    if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
        return Err(ApiError::bad_request("Некорректный адрес обновлений"));
    }
    let _ = allow_private;
    Ok(url)
}

fn is_semver_like(value: &str) -> bool {
    let clean = value.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    (1..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn semver_parts(value: &str) -> Vec<u64> {
    let clean = value.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next().unwrap_or_default();
    core.split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

fn semver_newer(candidate: &str, current: &str) -> bool {
    let left = semver_parts(candidate);
    let right = semver_parts(current);
    let length = left.len().max(right.len());
    for index in 0..length {
        let x = left.get(index).copied().unwrap_or(0);
        let y = right.get(index).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    policies: Policies,
    branding: Branding,
    /// Absent in a stage-5 export: such a pack keeps the node's current
    /// documents instead of overwriting them with the default templates.
    #[serde(default)]
    legal: Option<Legal>,
    federation_rules: Vec<Rule>,
}
async fn export(State(s): State<Shared>, h: HeaderMap) -> Result<Json<Pack>, ApiError> {
    admin(&s, &h)?;
    let conn = s.db.conn();
    Ok(Json(Pack {
        policies: policies::current(&conn, &s.config)?,
        branding: policies::read(&conn, "branding")?.unwrap_or_default(),
        legal: Some(policies::current_legal(&conn)?),
        federation_rules: policies::rules(&conn)?,
    }))
}
async fn import(State(s): State<Shared>, h: HeaderMap, Json(data): Json<Value>) -> Reply {
    let actor = admin(&s, &h)?;
    policies::validate_patch(&data["policies"]).map_err(ApiError::bad_request)?;
    let mut pack: Pack = serde_json::from_value(data)
        .map_err(|_| ApiError::bad_request("Некорректный профиль узла"))?;
    let mut targets = std::collections::HashSet::new();
    if !pack.branding.valid()
        || pack.legal.as_ref().is_some_and(|legal| !legal.valid())
        || pack
            .federation_rules
            .iter_mut()
            .any(|r| !r.normalize() || !targets.insert(r.target.clone()))
    {
        return Err(ApiError::bad_request("Некорректный профиль узла"));
    }
    change(&s, &actor, "pack.import", "node", |conn| {
        policies::save(conn, "policies", &pack.policies)?;
        policies::save(conn, "branding", &pack.branding)?;
        if let Some(incoming) = pack.legal.clone() {
            let current = policies::current_legal(conn)?;
            let mut legal = incoming.clone();
            legal.version = policies::next_legal_version(&current, &incoming, incoming.version);
            policies::save_legal(conn, &legal)?;
        }
        conn.execute("DELETE FROM federation_rules", [])
            .map_err(crate::db::DbError::from)?;
        for rule in &pack.federation_rules {
            rule.save(conn)?;
        }
        Ok(json!({"ok":true}))
    })
}
async fn list_rules(State(s): State<Shared>, h: HeaderMap) -> Reply {
    admin(&s, &h)?;
    Ok(Json(json!(policies::rules(&s.db.conn())?)))
}
async fn put_rule(State(s): State<Shared>, h: HeaderMap, Json(mut rule): Json<Rule>) -> Reply {
    let actor = admin(&s, &h)?;
    if !rule.normalize() {
        return Err(ApiError::bad_request("Некорректное правило"));
    }
    rule.created_at = messeger_shared::now_ms();
    change(&s, &actor, "federation.rule.save", &rule.target, |conn| {
        rule.save(conn)?;
        Ok(json!(rule))
    })
}
#[derive(Deserialize)]
struct Target {
    target: String,
}
async fn delete_rule(State(s): State<Shared>, h: HeaderMap, Json(rule): Json<Target>) -> Reply {
    let actor = admin(&s, &h)?;
    change(&s, &actor, "federation.rule.delete", &rule.target, |conn| {
        if conn
            .execute(
                "DELETE FROM federation_rules WHERE target=?1 COLLATE NOCASE",
                [&rule.target],
            )
            .map_err(crate::db::DbError::from)?
            == 0
        {
            return Err(ApiError::not_found("Нет правила"));
        }
        Ok(json!({"ok":true}))
    })
}
#[derive(Deserialize)]
struct Page {
    limit: Option<u32>,
    before: Option<i64>,
}
async fn audit_log(State(s): State<Shared>, h: HeaderMap, Query(page): Query<Page>) -> Reply {
    admin(&s, &h)?;
    let db = s.db.clone();
    super::blocking(move||{
        let conn=db.conn();
        let mut stmt=conn.prepare("SELECT id,actor_user_id,action,target,details_json,created_at FROM admin_audit_log WHERE id < ?1 ORDER BY id DESC LIMIT ?2")?;
        let rows=stmt.query_map(params![page.before.unwrap_or(i64::MAX),page.limit.unwrap_or(50).clamp(1,200)],|r|Ok(json!({
            "id":r.get::<_,i64>(0)?,"actor_user_id":r.get::<_,String>(1)?,"action":r.get::<_,String>(2)?,"target":r.get::<_,String>(3)?,"details_json":r.get::<_,String>(4)?,"created_at":r.get::<_,i64>(5)?
        })))?;
        Ok(Json(Value::Array(rows.collect::<Result<_,_>>()?)))
    }).await
}
