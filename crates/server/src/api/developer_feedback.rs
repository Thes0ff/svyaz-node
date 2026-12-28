//! Public write-only mailbox. Only the reader routes consult a session.
use super::*;
use axum::{extract::FromRequest, http::Method};
use messeger_crypto::developer_feedback::validate_envelope;
use messeger_shared::{
    DeveloperFeedbackEnvelope, DeveloperFeedbackRecord, DeveloperFeedbackStatus,
    DEVELOPER_FEEDBACK_MAX_BODY,
};

pub(super) fn origin(raw: &str) -> Option<String> {
    // reqwest re-exports url::Url. Reject CSP delimiters even in URL-valid hosts.
    let url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || !url
            .host_str()?
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b))
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

pub(super) fn public_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/developer-feedback", post(submit))
        .layer(DefaultBodyLimit::max(DEVELOPER_FEEDBACK_MAX_BODY))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods([Method::POST, Method::OPTIONS])
                .allow_headers([header::CONTENT_TYPE])
                .allow_credentials(false),
        )
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "mailbox_unavailable",
        "Mailbox unavailable",
    )
}

async fn submit(
    State(state): State<Arc<AppState>>,
    Extension(ClientIp(ip)): Extension<ClientIp>,
    request: Request<Body>,
) -> Result<impl IntoResponse, ApiError> {
    if !state.config.developer_feedback_receiver_enabled {
        return Err(ApiError::not_found("Not found"));
    }
    let allowed = &state.config.developer_feedback_allowed_key_ids;
    if allowed.is_empty() {
        return Err(unavailable());
    }
    if let Some(retry) = state.developer_feedback_rate.hit(&ip, now_ms()) {
        return Err(ApiError::rate_limited(retry));
    }
    // Apply the IP budget before buffering, and never echo a submitted value.
    let Json(envelope) = Json::<DeveloperFeedbackEnvelope>::from_request(request, &())
        .await
        .map_err(|e| {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::new(e.status(), "payload_too_large", "Envelope too large")
            } else {
                ApiError::bad_request("Invalid envelope")
            }
        })?;
    if !allowed.contains(&envelope.kid) || validate_envelope(&envelope).is_err() {
        return Err(ApiError::bad_request("Invalid envelope"));
    }
    let db = state.db.clone();
    let id = blocking(move || db.insert_developer_feedback(&envelope))
        .await?
        .ok_or_else(unavailable)?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({"id":id}))))
}

pub(super) fn reader_routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/admin/developer-feedback", get(list))
        .route(
            "/api/admin/developer-feedback/{id}",
            patch(update).delete(remove),
        )
        .route_layer(middleware::from_fn_with_state(state, authorize))
}

async fn authorize(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
    next: Next,
) -> Result<Response, ApiError> {
    let user = require_user(&state, req.headers())?;
    if !state
        .config
        .developer_feedback_reader_user_ids
        .contains(&user.id)
    {
        return Err(ApiError::forbidden("Reader access required"));
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
struct Page {
    limit: Option<usize>,
    offset: Option<usize>,
}

async fn list(
    State(state): State<Arc<AppState>>,
    Query(page): Query<Page>,
) -> Result<Json<Vec<DeveloperFeedbackRecord>>, ApiError> {
    let db = state.db.clone();
    blocking(move || {
        db.list_developer_feedback(
            page.limit.unwrap_or(100).clamp(1, 200),
            page.offset.unwrap_or_default(),
        )
    })
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    status: DeveloperFeedbackStatus,
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Update>,
) -> Result<(), ApiError> {
    let db = state.db.clone();
    changed(blocking(move || db.set_developer_feedback_status(&id, body.status)).await?)
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<(), ApiError> {
    let db = state.db.clone();
    changed(blocking(move || db.delete_developer_feedback(&id)).await?)
}

fn changed(found: bool) -> Result<(), ApiError> {
    found
        .then_some(())
        .ok_or_else(|| ApiError::not_found("Report not found"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn csp_accepts_only_concrete_http_origins() {
        assert_eq!(
            super::origin("https://example.org:9443/mail?q=1").as_deref(),
            Some("https://example.org:9443")
        );
        for raw in [
            "https:",
            "*",
            "https://*.example.org",
            "https://host;",
            "data:text/plain,abc",
            "https://user@host",
        ] {
            assert_eq!(super::origin(raw), None);
        }
    }
}
