use super::*;
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    routing::{get, post, put},
    Json, Router,
};
use messeger_shared::ratchet::{ClaimRequest, E2eeCapabilities, KeyBundle, SignedPreKey};

const MAX_OTK_BATCH: usize = 50;
const MAX_BUNDLE_BYTES: usize = 64 * 1024;
const CAPABILITIES_TTL_MS: u64 = 5 * 60 * 1000;
const MAX_CERT_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;
const MAX_OTK_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
static CLAIM_LIMITER: std::sync::OnceLock<crate::auth::RateLimiter> = std::sync::OnceLock::new();

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/e2ee/capabilities", get(capabilities))
        .route("/api/e2ee/capabilities/{node_id}", get(peer_capabilities))
        .route(
            "/api/e2ee/bundle",
            put(put_bundle).layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
        .route(
            "/api/e2ee/bundle/{identity_id}/{device_id}/{generation}",
            get(get_bundle),
        )
        .route(
            "/api/e2ee/claim",
            post(claim).layer(DefaultBodyLimit::max(4096)),
        )
}

async fn peer_capabilities(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> Result<Json<E2eeCapabilities>, ApiError> {
    let (user, _, _) = require_auth_device(&state, &headers)?;
    let peer = state
        .db
        .federation_peer_by_node_id(&node_id)?
        .ok_or_else(|| ApiError::not_found("unknown_peer"))?;
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    if let Some(retry) = limiter.hit(&format!("e2ee-peer:{}", user.id), now_ms()) {
        return Err(ApiError::rate_limited(retry));
    }
    federation::fetch_e2ee_capabilities(&state, &peer)
        .await
        .map(Json)
        .map_err(federation_api_error)
}

async fn capabilities(
    State(state): State<Arc<AppState>>,
) -> Result<Json<E2eeCapabilities>, ApiError> {
    let issued_at = messeger_shared::now_ms().max(0) as u64;
    let mut caps = E2eeCapabilities {
        node_id: state.node.node_id(),
        versions: vec![1, 2],
        flags: vec!["prekeys1".into()],
        issued_at,
        expires_at: issued_at.saturating_add(CAPABILITIES_TTL_MS),
        signature: String::new(),
    };
    caps.signature = state.node.sign_bytes(&caps.signing_payload());
    Ok(Json(caps))
}

async fn put_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(ip): Extension<ClientIp>,
    Json(bundle): Json<KeyBundle>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (user, session_id, device_id) = require_auth_device(&state, &headers)?;
    let now = messeger_shared::now_ms().max(0) as u64;
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    for key in [
        format!("e2ee-put-ip:{}", ip.0),
        format!("e2ee-put-user:{}", user.id),
    ] {
        if let Some(retry) = limiter.hit(&key, now as i64) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    let address = &bundle.cert.address;
    if !address.valid()
        || address.node_id != state.node.node_id()
        || address.device_id != device_id
        || address.generation == 0
    {
        return Err(ApiError::forbidden("device_certificate_address_mismatch"));
    }
    if bundle.keys.len() > MAX_OTK_BATCH {
        return Err(ApiError::bad_request("too_many_one_time_keys"));
    }
    let encoded =
        serde_json::to_vec(&bundle).map_err(|_| ApiError::bad_request("invalid_bundle"))?;
    if encoded.len() > MAX_BUNDLE_BYTES {
        return Err(ApiError::bad_request("bundle_too_large"));
    }
    let expires = bundle.cert.expires_at;
    if expires <= now || expires.saturating_sub(now) > MAX_CERT_TTL_MS {
        return Err(ApiError::bad_request("invalid_certificate_expiry"));
    }
    if bundle.keys.iter().any(|k| {
        k.expires_at <= now
            || k.expires_at > expires
            || k.expires_at.saturating_sub(now) > MAX_OTK_TTL_MS
    }) {
        return Err(ApiError::bad_request("invalid_one_time_key_expiry"));
    }
    let root = state
        .db
        .user_identity(&user.id)?
        .and_then(|identity| identity.identity_pubkey)
        .ok_or_else(|| ApiError::forbidden("identity_root_not_bound"))?;
    let identity_id = messeger_crypto::identity_id_for_public(&root)
        .ok_or_else(|| ApiError::forbidden("identity_root_invalid"))?;
    if address.identity_id != identity_id {
        return Err(ApiError::forbidden("device_certificate_identity_mismatch"));
    }
    messeger_crypto::ratchet::verify_bundle(&root, &bundle, now)
        .map_err(|_| ApiError::bad_request("invalid_device_bundle_signature"))?;
    let cert =
        serde_json::to_string(&bundle.cert).map_err(|_| ApiError::bad_request("invalid_bundle"))?;
    let keys = bundle
        .keys
        .iter()
        .map(|k| {
            (
                k.key_id.clone(),
                k.public.clone(),
                k.signature.clone(),
                k.expires_at,
            )
        })
        .collect::<Vec<_>>();
    state
        .db
        .put_ratchet_bundle(
            crate::db::RatchetUpload {
                user_id: &user.id,
                device_id: &device_id,
                session_id: &session_id,
                root_pubkey: &root,
                generation: address.generation,
                cert: &cert,
                cert_expires_at: expires,
                keys: &keys,
            },
            now,
        )
        .map_err(map_catalog_error)?;
    Ok(Json(
        serde_json::json!({"stored": true, "key_count": keys.len(),"public_keys":bundle.keys.iter().map(|k|&k.public).collect::<Vec<_>>()}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundlePath {
    identity_id: String,
    device_id: String,
    generation: u64,
}

async fn get_bundle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(path): Path<BundlePath>,
) -> Result<Json<KeyBundle>, ApiError> {
    let (caller, _, caller_device) = require_auth_device(&state, &headers)?;
    if !state.db.device_belongs_to(&caller.id, &caller_device)? {
        return Err(ApiError::unauthorized("active_device_required"));
    }
    let now = messeger_shared::now_ms().max(0) as u64;
    let (owner_id, cert) = state
        .db
        .ratchet_bundle_owner(&path.identity_id, &path.device_id, path.generation, now)?
        .ok_or_else(|| ApiError::not_found("device_bundle_not_found"))?;
    ensure_catalog_access(&state, &caller.id, &owner_id)?;
    let cert = serde_json::from_str(&cert)
        .map_err(|_| ApiError::internal("stored device certificate is invalid"))?;
    // OTKs are never exposed by catalog reads; they are issued only through claim.
    Ok(Json(KeyBundle {
        cert,
        keys: Vec::new(),
    }))
}

async fn claim(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(ip): Extension<ClientIp>,
    Json(request): Json<ClaimRequest>,
) -> Result<Json<SignedPreKey>, ApiError> {
    let (user, _session_id, caller_device) = require_auth_device(&state, &headers)?;
    if !state.db.device_belongs_to(&user.id, &caller_device)? {
        return Err(ApiError::unauthorized("active_device_required"));
    }
    let now = messeger_shared::now_ms().max(0) as u64;
    if !request.target.valid()
        || request.target.node_id != state.node.node_id()
        || request.target.identity_id.trim().is_empty()
        || request.request_id.trim().is_empty()
        || request.request_id.len() > 128
    {
        return Err(ApiError::bad_request("invalid_claim"));
    }
    let (owner_id, _) = state
        .db
        .ratchet_bundle_owner(
            &request.target.identity_id,
            &request.target.device_id,
            request.target.generation,
            now,
        )?
        .ok_or_else(|| ApiError::not_found("device_bundle_not_found"))?;
    ensure_catalog_access(&state, &user.id, &owner_id)?;
    let claimant = format!("{}/{}", user.id, caller_device);
    let limiter = CLAIM_LIMITER.get_or_init(|| crate::auth::RateLimiter::new(60, 60));
    for key in [
        format!("e2ee-claim-ip:{}", ip.0),
        format!("e2ee-claim-user:{}", user.id),
    ] {
        if let Some(retry) = limiter.hit(&key, now as i64) {
            return Err(ApiError::rate_limited(retry));
        }
    }
    let key = state
        .db
        .claim_ratchet_key(
            &owner_id,
            &request.target.device_id,
            request.target.generation,
            &claimant,
            &request.request_id,
            now,
        )
        .map_err(map_catalog_error)?;
    let Some((key_id, public, signature, expires_at)) = key else {
        return Err(ApiError::not_found("one_time_key_unavailable"));
    };
    Ok(Json(SignedPreKey {
        key_id,
        public,
        expires_at,
        signature,
    }))
}

fn ensure_catalog_access(
    state: &AppState,
    caller_id: &str,
    target_user_id: &str,
) -> Result<(), ApiError> {
    if caller_id == target_user_id
        || state
            .db
            .has_accepted_common_chat(caller_id, target_user_id)?
    {
        Ok(())
    } else {
        Err(ApiError::not_found("device_bundle_not_found"))
    }
}

fn map_catalog_error(error: crate::db::DbError) -> ApiError {
    match error {
        crate::db::DbError::Invalid(ref reason) if reason == "ratchet_claim_limit" => {
            ApiError::rate_limited(60)
        }
        crate::db::DbError::Invalid(ref reason)
            if reason == "ratchet_session_or_identity_changed" =>
        {
            ApiError::unauthorized("session_or_identity_changed")
        }
        crate::db::DbError::Invalid(ref reason) if reason == "ratchet_generation_revoked" => {
            ApiError::forbidden("device_generation_revoked")
        }
        crate::db::DbError::Invalid(reason) => ApiError::conflict(reason),
        other => ApiError::from(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use messeger_shared::ratchet::{DeviceAddress, DeviceCertificate, SignedPreKey};

    #[test]
    fn legacy_ingress_is_still_v2_only() {
        let mut envelope = E2eEnvelope {
            e2e_version: 2,
            ephemeral_public: "p".into(),
            ciphertext: "c".into(),
            nonce: "n".into(),
            wrapped_keys: vec![messeger_shared::WrappedKey {
                user_id: "u".into(),
                device_id: Some("d".into()),
                wrapped_key: "w".into(),
                key_nonce: "n".into(),
            }],
        };
        assert!(crate::db::validate_e2e_envelope(&envelope).is_ok());
        for version in [1, 3] {
            envelope.e2e_version = version;
            assert!(crate::db::validate_e2e_envelope(&envelope).is_err());
        }
    }

    #[test]
    fn published_capability_contract_is_narrow_and_short_lived() {
        let now = 1_000_000;
        let mut caps = E2eeCapabilities {
            node_id: "svyaz1test".into(),
            versions: vec![1, 2],
            flags: vec!["prekeys1".into()],
            issued_at: now,
            expires_at: now + CAPABILITIES_TTL_MS,
            signature: String::new(),
        };
        assert!(caps.fresh_for("svyaz1test", now));
        caps.flags.push("ratchet3".into());
        assert!(caps.fresh_for("svyaz1test", now));
        caps.expires_at = now + CAPABILITIES_TTL_MS + 1;
        assert!(!caps.fresh_for("svyaz1test", now));
    }

    #[tokio::test]
    async fn real_api_put_get_claim_replay_and_strict_escrow_guard() {
        use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
        let dir = tempfile::tempdir().unwrap();
        let config = crate::api::default_test_config(dir.path());
        let (addr, server, state) = crate::spawn_test_server_with_state(config).await.unwrap();
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let response = client
            .post(format!("{base}/api/auth/register"))
            .json(&serde_json::json!({
                "username":"ratchetapi", "password":"test-password-123",
                "device_id":"ratchet-device", "device_name":"test"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let login: serde_json::Value = response.json().await.unwrap();
        let token = login["token"].as_str().unwrap();
        let user_id = login["user"]["id"].as_str().unwrap();
        let device_id = login["device_id"].as_str().unwrap();

        let root = SigningKey::from_bytes(&[0x11; 32]);
        let root_public = STANDARD.encode(root.verifying_key().to_bytes());
        state.db.bind_user_identity(user_id, &root_public).unwrap();
        let device = SigningKey::from_bytes(&[0x22; 32]);
        let node_id = state.node.node_id();
        let identity_id = messeger_crypto::identity_id_for_public(&root_public).unwrap();
        let now = messeger_shared::now_ms().max(0) as u64;
        let mut cert = DeviceCertificate {
            address: DeviceAddress {
                node_id,
                identity_id: identity_id.clone(),
                device_id: device_id.into(),
                generation: 1,
            },
            curve25519: STANDARD_NO_PAD.encode([0x33; 32]),
            ed25519: STANDARD_NO_PAD.encode(device.verifying_key().to_bytes()),
            capabilities: vec!["prekeys1".into()],
            expires_at: now + 60 * 60 * 1000,
            signature: String::new(),
        };
        cert.signature = STANDARD.encode(root.sign(&cert.signing_payload()).to_bytes());
        let mut prekey = SignedPreKey {
            key_id: "otk-api-1".into(),
            public: STANDARD_NO_PAD.encode([0x44; 32]),
            expires_at: now + 60 * 60 * 1000,
            signature: String::new(),
        };
        prekey.signature =
            STANDARD_NO_PAD.encode(device.sign(&prekey.signing_payload(&cert)).to_bytes());
        let bundle = KeyBundle {
            cert,
            keys: vec![prekey],
        };
        let auth = format!("Bearer {token}");
        let unknown_peer = client
            .get(format!("{base}/api/e2ee/capabilities/unknown"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap();
        assert_eq!(unknown_peer.status(), reqwest::StatusCode::NOT_FOUND);

        let caps: E2eeCapabilities = client
            .get(format!("{base}/api/e2ee/capabilities"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(caps.versions, vec![1, 2]);
        assert_eq!(caps.flags, vec!["prekeys1"]);
        assert!(messeger_crypto::ratchet::verify_capabilities(
            &state.node.public_key_b64(),
            &state.node.node_id(),
            &caps,
            messeger_shared::now_ms().max(0) as u64,
        ));

        let put = || async {
            client
                .put(format!("{base}/api/e2ee/bundle"))
                .header(reqwest::header::AUTHORIZATION, &auth)
                .json(&bundle)
                .send()
                .await
                .unwrap()
        };
        assert_eq!(put().await.status(), reqwest::StatusCode::OK);
        assert_eq!(put().await.status(), reqwest::StatusCode::OK);
        let get: KeyBundle = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(get.keys.is_empty(), "GET must never expose one-time keys");
        let unauthenticated = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), reqwest::StatusCode::UNAUTHORIZED);

        let outsider_response = client
            .post(format!("{base}/api/auth/register"))
            .json(&serde_json::json!({
                "username":"ratchetoutsider", "password":"test-password-123",
                "device_id":"outsider-device", "device_name":"test"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(outsider_response.status(), reqwest::StatusCode::OK);
        let outsider: serde_json::Value = outsider_response.json().await.unwrap();
        let outsider_auth = format!("Bearer {}", outsider["token"].as_str().unwrap());
        let hidden_bundle = client
            .get(format!(
                "{base}/api/e2ee/bundle/{identity_id}/{device_id}/1"
            ))
            .header(reqwest::header::AUTHORIZATION, &outsider_auth)
            .send()
            .await
            .unwrap();
        assert_eq!(hidden_bundle.status(), reqwest::StatusCode::NOT_FOUND);

        let claim_request = ClaimRequest {
            target: bundle.cert.address.clone(),
            request_id: "request-api-1".into(),
        };
        let claim = || async {
            client
                .post(format!("{base}/api/e2ee/claim"))
                .header(reqwest::header::AUTHORIZATION, &auth)
                .json(&claim_request)
                .send()
                .await
                .unwrap()
        };
        let first: SignedPreKey = claim()
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let replay: SignedPreKey = claim()
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(first, replay);
        assert_eq!(first.key_id, "otk-api-1");
        let empty = client
            .post(format!("{base}/api/e2ee/claim"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .json(&ClaimRequest {
                request_id: "request-api-2".into(),
                ..claim_request
            })
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), reqwest::StatusCode::NOT_FOUND);
        let hidden_claim = client
            .post(format!("{base}/api/e2ee/claim"))
            .header(reqwest::header::AUTHORIZATION, &outsider_auth)
            .json(&ClaimRequest {
                target: bundle.cert.address.clone(),
                request_id: "outsider".into(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(hidden_claim.status(), reqwest::StatusCode::NOT_FOUND);

        state
            .db
            .set_backup_mode(user_id, RecoveryMode::Strict)
            .unwrap();
        let escrow = client
            .put(format!("{base}/api/account/identity-backup"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .json(&serde_json::json!({"device_id":"legacy", "identity_secret":STANDARD.encode([1u8;32])}))
            .send().await.unwrap();
        assert_eq!(escrow.status(), reqwest::StatusCode::FORBIDDEN);
        let hidden_escrow: serde_json::Value = client
            .get(format!("{base}/api/account/identity-backup"))
            .header(reqwest::header::AUTHORIZATION, &auth)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(hidden_escrow.is_null());
        server.abort();
    }
}
