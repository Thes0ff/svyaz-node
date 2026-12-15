use super::*;
use axum::{
    extract::{
        ws::{Message, WebSocket},
        ConnectInfo, Request,
    },
    http::{header, Method, Uri, Version},
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    time::{timeout, Instant},
};
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest, Message as Frame};
use tower::ServiceExt;

const IDLE: Duration = Duration::from_secs(60);
const BODY_LIMIT: usize = 512 * 1024 * 1024;

// The two directions must make progress independently even with a stalled
// reader. HTTP/2 supplies per-stream windows, flow control and cancellation.
async fn pump<S, M, E>(
    socket: S,
    io: DuplexStream,
    decode: fn(M) -> Option<Vec<u8>>,
    binary: fn(Vec<u8>) -> M,
    ping: fn() -> M,
    bytes: Arc<AtomicU64>,
) where
    S: Stream<Item = Result<M, E>> + Sink<M, Error = E> + Unpin,
{
    let (mut out, mut input) = socket.split();
    let (mut read, mut write) = tokio::io::split(io);
    let receive = async {
        while let Ok(Some(Ok(frame))) = timeout(IDLE, input.next()).await {
            if let Some(data) = decode(frame) {
                bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                if !matches!(timeout(IDLE, write.write_all(&data)).await, Ok(Ok(()))) {
                    break;
                }
            }
        }
    };
    let send = async {
        let mut buf = vec![0; 32768];
        let mut timer = tokio::time::interval(Duration::from_secs(15));
        loop {
            let frame = tokio::select! {
                _ = timer.tick() => ping(),
                result = read.read(&mut buf) => match result {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        bytes.fetch_add(n as u64,Ordering::Relaxed);
                        binary(buf[..n].to_vec())
                    }
                }
            };
            if !matches!(timeout(IDLE, out.send(frame)).await, Ok(Ok(()))) {
                break;
            }
        }
    };
    tokio::select! { _ = send => (), _ = receive => () }
}

pub(super) async fn host(s: Shared, id: String, socket: WebSocket) {
    let (pipe, io) = tokio::io::duplex(128 * 1024);
    let bytes = Arc::new(AtomicU64::new(0));
    let wire = pump(
        socket,
        pipe,
        |m| match m {
            Message::Binary(b) => Some(b.to_vec()),
            _ => None,
        },
        |v| Message::Binary(v.into()),
        || Message::Ping(Default::default()),
        bytes.clone(),
    );
    let Ok((tx, conn)) = hyper::client::conn::http2::Builder::new(TokioExecutor::new())
        .max_header_list_size(32768)
        .handshake(TokioIo::new(io))
        .await
    else {
        return;
    };
    let session = Arc::new(Session {
        tx,
        stop: CancellationToken::new(),
        slots: Arc::new(Semaphore::new(STREAMS)),
        since: now_ms(),
        requests: AtomicU64::new(0),
        bytes,
    });
    {
        let mut hosts = s.bridge.lock();
        if !hosts.permits(&s.bridge.settings.borrow(), &id)
            || (hosts.online.len() >= MAX_HOMES && !hosts.online.contains_key(&id))
        {
            return;
        }
        if let Some(old) = hosts.online.insert(id.clone(), session.clone()) {
            old.stop.cancel();
        }
    }
    tokio::select! {
        _ = conn => (),
        _ = session.stop.cancelled() => (),
        _ = s.bridge.shutdown.cancelled() => (),
        _ = wire => (),
    }
    let mut hosts = s.bridge.lock();
    if hosts
        .online
        .get(&id)
        .is_some_and(|v| Arc::ptr_eq(v, &session))
    {
        hosts.online.remove(&id);
    }
}

fn limited(body: Body, permit: Option<tokio::sync::OwnedSemaphorePermit>) -> Body {
    let state = (body.into_data_stream(), BODY_LIMIT, permit);
    Body::from_stream(futures_util::stream::try_unfold(
        state,
        |(mut stream, remaining, permit)| async move {
            let Some(chunk) = timeout(IDLE, stream.next())
                .await
                .map_err(std::io::Error::other)?
            else {
                return Ok::<_, std::io::Error>(None);
            };
            let chunk = chunk.map_err(std::io::Error::other)?;
            let remaining = remaining
                .checked_sub(chunk.len())
                .ok_or_else(|| std::io::Error::other("bridge body limit"))?;
            Ok(Some((chunk, (stream, remaining, permit))))
        },
    ))
}
fn socket_path(path: &str) -> bool {
    path == "/ws"
        || path.strip_prefix("/ws/guest/").is_some_and(|room| {
            !room.is_empty()
                && room
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        })
}

fn allowed(path: &str) -> bool {
    socket_path(path)
        || (path.starts_with("/api/")
            && !path.starts_with("/api/bridge/")
            && path != "/api/node/local-network")
}
fn filter(headers: &mut HeaderMap) {
    for name in [
        "host",
        "connection",
        "upgrade",
        "transfer-encoding",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "cookie",
        "forwarded",
        "x-real-ip",
        "x-forwarded-for",
        "x-bridge-ip",
        "sec-websocket-key",
        "sec-websocket-extensions",
    ] {
        headers.remove(name);
    }
}
pub(super) async fn proxy(State(s): State<Shared>, mut req: Request) -> Response {
    let raw = req.uri().path_and_query().map_or("/", |v| v.as_str());
    let Some(rest) = raw.strip_prefix("/bridge/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = rest.split(['/', '?']).next().unwrap_or_default();
    let Some(session) = s.bridge.lock().online.get(id).cloned() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "bridge_target_offline").into_response();
    };
    let suffix = &rest[id.len()..];
    if !suffix.starts_with('/') {
        return axum::response::Redirect::temporary(&format!("/bridge/{id}/{suffix}"))
            .into_response();
    }
    let Ok(uri) = suffix.parse::<Uri>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = uri.path();
    if let Some(code) = path.strip_prefix("/invite/") {
        if code
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return axum::response::Redirect::temporary(&format!("/bridge/{id}/?invite={code}"))
                .into_response();
        }
    }
    // Never serve scripts, HTML or service workers supplied by another tenant.
    if !allowed(path) {
        return crate::api::serve_web(State(s), req.method().clone(), uri).await;
    }
    let Ok(permit) = session.slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Ok(target) = format!("https://home.invalid{suffix}").parse::<Uri>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let upgrade = if socket_path(path) {
        if req.method() != Method::GET
            || !req
                .headers()
                .get(header::UPGRADE)
                .is_some_and(|h| h.as_bytes().eq_ignore_ascii_case(b"websocket"))
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let Some(key) = req.headers().get(header::SEC_WEBSOCKET_KEY) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        Some((hyper::upgrade::on(&mut req), accept))
    } else if req.method() == Method::CONNECT {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    } else {
        None
    };
    let (mut parts, body) = req.into_parts();
    if parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > BODY_LIMIT as u64)
    {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    filter(&mut parts.headers);
    if let Some(ip) = parts
        .extensions
        .get::<crate::api::ClientIp>()
        .and_then(|v| v.0.parse().ok())
    {
        parts.headers.insert("x-bridge-ip", ip);
    }
    parts.extensions.clear();
    parts.uri = target;
    parts.version = Version::HTTP_2;
    let body = if upgrade.is_some() {
        parts.method = Method::CONNECT;
        parts
            .extensions
            .insert(hyper::ext::Protocol::from_static("websocket"));
        Body::empty()
    } else {
        limited(body, None)
    };
    session.requests.fetch_add(1, Ordering::Relaxed);
    let mut tx = session.tx.clone();
    let Ok(Ok(mut reply)) = timeout(IDLE, tx.send_request(Request::from_parts(parts, body))).await
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    if let Some((client, accept)) = upgrade {
        if reply.status() == StatusCode::OK {
            let home = hyper::upgrade::on(&mut reply);
            tokio::spawn(async move {
                let _permit = permit;
                if let Ok(Ok((a, b))) =
                    timeout(IDLE, async { tokio::try_join!(client, home) }).await
                {
                    let _ =
                        tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b))
                            .await;
                }
            });
            return (
                StatusCode::SWITCHING_PROTOCOLS,
                [
                    (header::CONNECTION, "Upgrade"),
                    (header::UPGRADE, "websocket"),
                    (header::SEC_WEBSOCKET_ACCEPT, &accept),
                ],
            )
                .into_response();
        }
    }
    let (parts, body) = reply.into_parts();
    let mut result = Response::new(limited(Body::new(body), Some(permit)));
    *result.status_mut() = parts.status;
    for (name, value) in &parts.headers {
        if matches!(
            name.as_str(),
            "content-length"
                | "content-range"
                | "accept-ranges"
                | "etag"
                | "retry-after"
                | "cache-control"
                | "content-disposition"
                | "x-media-blake3"
        ) {
            result.headers_mut().insert(name, value.clone());
        }
    }
    let mime = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let safe = match mime.split(';').next().unwrap_or_default() {
        "application/json" | "image/jpeg" | "image/png" | "image/webp" | "text/plain" => mime,
        _ => "application/octet-stream",
    };
    if let Ok(v) = safe.parse() {
        result.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    result
}

async fn dispatch(
    app: Router,
    mut req: Request<hyper::body::Incoming>,
) -> Result<Response, std::convert::Infallible> {
    if !allowed(req.uri().path())
        || (req.method() == Method::CONNECT && !socket_path(req.uri().path()))
    {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let ip = req
        .headers_mut()
        .remove("x-bridge-ip")
        .and_then(|h| h.to_str().ok()?.parse::<std::net::IpAddr>().ok())
        .filter(|ip| !ip.is_loopback())
        .unwrap_or_else(|| std::net::Ipv4Addr::UNSPECIFIED.into());
    req.extensions_mut()
        .insert(ConnectInfo(std::net::SocketAddr::new(ip, 0)));
    let ws = req.method() == Method::CONNECT;
    app.oneshot(req.map(|body| {
        if ws {
            Body::empty()
        } else {
            limited(Body::new(body), None)
        }
    }))
    .await
}
async fn dial(
    s: &Shared,
    base: &str,
) -> anyhow::Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    federation::ensure_public_address(
        &reqwest::Url::parse(base)?,
        s.config.federation_allow_private_net,
    )
    .await?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut response = client
        .get(format!("{base}/api/node/info"))
        .send()
        .await?
        .error_for_status()?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(data.len() + chunk.len() <= 65536);
        data.extend_from_slice(&chunk);
    }
    let info: messeger_shared::NodeInfoResponse = serde_json::from_slice(&data)?;
    federation::verify_node_info(&info)?;
    let id = s.node.node_id();
    anyhow::ensure!(id != info.node_id);
    let mut req = format!("{}{CONNECT}", base.replacen("http", "ws", 1)).into_client_request()?;
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let ts = now_ms() / 1000;
    let sig = s.node.sign(&payload(&id, &info.node_id, ts, &nonce));
    for (k, v) in [
        ("x-svyaz-node-id", id),
        ("x-svyaz-public-key", s.node.public_key_b64()),
        ("x-svyaz-timestamp", ts.to_string()),
        ("x-svyaz-nonce", nonce),
        ("x-svyaz-signature", sig),
    ] {
        req.headers_mut().insert(k, v.parse()?);
    }
    let cfg = tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(65536),
        max_frame_size: Some(65536),
        ..Default::default()
    };
    Ok(
        tokio_tungstenite::connect_async_with_config(req, Some(cfg), true)
            .await?
            .0,
    )
}
async fn maintain(s: &Shared, app: &Router, base: &str) {
    let mut delay = 1;
    loop {
        s.network.bridge("connecting", None, None);
        match timeout(Duration::from_secs(15), dial(s, base)).await {
            Ok(Ok(socket)) => {
                let start = Instant::now();
                let (pipe, io) = tokio::io::duplex(128 * 1024);
                let wire = pump(
                    socket,
                    pipe,
                    |m| match m {
                        Frame::Binary(data) => Some(data),
                        _ => None,
                    },
                    Frame::Binary,
                    || Frame::Ping(vec![]),
                    Default::default(),
                );
                let mut builder = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                builder
                    .enable_connect_protocol()
                    .max_concurrent_streams(STREAMS as u32)
                    .max_header_list_size(32768);
                let service = hyper::service::service_fn(|req| dispatch(app.clone(), req));
                s.network.bridge(
                    "connected",
                    Some(format!("{base}/bridge/{}", s.node.node_id())),
                    None,
                );
                tokio::select! {
                    _ = wire => (),
                    _ = builder.serve_connection(TokioIo::new(io),service) => (),
                }
                if start.elapsed() > IDLE {
                    delay = 1;
                }
                s.network
                    .bridge("error", None, Some("Соединение прервано".into()));
            }
            Ok(Err(e)) if matches!(e.downcast_ref::<tungstenite::Error>(),Some(tungstenite::Error::Http(r)) if r.status()==StatusCode::FORBIDDEN) => {
                s.network
                    .bridge("rejected", None, Some("Мост отклонил подключение".into()))
            }
            _ => s.network.bridge(
                "error",
                None,
                Some("Не удалось подключиться к мосту".into()),
            ),
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}
pub(crate) async fn manage(s: Shared, app: Router) {
    let mut changes = s.bridge.settings.subscribe();
    loop {
        let cfg = changes.borrow_and_update().clone();
        let run = async {
            if let Some(base) = cfg
                .bridge_upstream_url
                .filter(|_| cfg.bridge_client_enabled)
            {
                maintain(&s, &app, &base).await;
            } else {
                s.network.bridge("disabled", None, None);
                std::future::pending::<()>().await;
            }
        };
        tokio::select! { _ = run => (), _ = changes.changed() => () }
    }
}
