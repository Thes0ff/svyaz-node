use super::{require_server_admin, require_user, ApiError};
use crate::{
    policies::{self, Branding, Policies, Rule},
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
    change(&s, &actor, "policies.update", "node", |conn| {
        let p = merge(policies::current(conn, &s.config)?, data)?;
        if !p.valid() {
            return Err(ApiError::bad_request("Некорректные политики узла"));
        }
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pack {
    policies: Policies,
    branding: Branding,
    federation_rules: Vec<Rule>,
}
async fn export(State(s): State<Shared>, h: HeaderMap) -> Result<Json<Pack>, ApiError> {
    admin(&s, &h)?;
    let conn = s.db.conn();
    Ok(Json(Pack {
        policies: policies::current(&conn, &s.config)?,
        branding: policies::read(&conn, "branding")?.unwrap_or_default(),
        federation_rules: policies::rules(&conn)?,
    }))
}
async fn import(State(s): State<Shared>, h: HeaderMap, Json(mut pack): Json<Pack>) -> Reply {
    let actor = admin(&s, &h)?;
    let mut targets = std::collections::HashSet::new();
    if !pack.policies.valid()
        || !pack.branding.valid()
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
