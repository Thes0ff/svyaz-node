//! Signed community news. Local node announcements remain independently managed.
use crate::{db::Db, policies, AppState, ServerConfig};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use messeger_shared::{now_ms, MessageKind, ServerEvent};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use zeroize::Zeroizing;

const COMMUNITY_NEWS_PUBKEY_B64: &str = "5usfgACASF2UCXTuXS6ZkMlrmcBE4UrlnJ30BQfIoVg=";
const URL: &str = "https://raw.githubusercontent.com/Thes0ff/svyaz-node/main/news.json";
const LIMIT: usize = 2 * 1024 * 1024;
pub(crate) const CHAT: &str = "svyaz:community-news";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    News,
    Release,
}

// Canonical schema 1: compact UTF-8, lexicographic keys, integer numbers,
// original array order. Keep the serialized fields in alphabetical order.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    body: String,
    id: String,
    kind: Kind,
    published_at: i64,
    revision: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "version"
    )]
    server_version: Option<String>,
    title: String,
}

fn version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Feed {
    posts: Vec<Post>,
    schema: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    signature: String,
    supporters: Vec<String>,
}

impl Feed {
    fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= LIMIT, "news.json too large");
        let feed: Self = serde_json::from_slice(bytes)?;
        ensure!(
            feed.schema == 1 && feed.supporters.iter().all(|name| !name.trim().is_empty()),
            "unsupported news schema"
        );
        let mut ids = HashSet::new();
        for p in &feed.posts {
            ensure!(
                !p.id.trim().is_empty()
                    && p.id.trim() == p.id
                    && ids.insert(&p.id)
                    && p.revision > 0
                    && p.published_at > 0
                    && !p.title.trim().is_empty()
                    && !p.body.trim().is_empty()
                    && !p
                        .server_version
                        .as_ref()
                        .is_some_and(|s| s.trim().is_empty()),
                "invalid or duplicate news post"
            );
        }
        Ok(feed)
    }

    fn payload(&mut self) -> Result<Vec<u8>> {
        self.signature.clear();
        Ok(serde_json::to_vec(self)?)
    }
}

fn verify(bytes: &[u8], public: &str) -> Result<(Vec<Post>, Vec<String>)> {
    let mut feed = Feed::parse(bytes)?;
    let signature = Signature::from_slice(&B64.decode(&feed.signature)?)?;
    let key = VerifyingKey::try_from(B64.decode(public)?.as_slice())?;
    key.verify_strict(&feed.payload()?, &signature)?;
    Ok((feed.posts, feed.supporters))
}

fn keygen(path: &Path) -> Result<String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let mut file = options.write(true).create_new(true).open(path)?;
    file.write_all(key.as_bytes())?;
    file.sync_all()?;
    Ok(B64.encode(key.verifying_key().as_bytes()))
}

fn sign(path: &Path, file: &Path) -> Result<()> {
    let mut seed = Zeroizing::new([0u8; 32]);
    let mut input = fs::File::open(path)?;
    ensure!(input.metadata()?.len() == 32, "invalid community key");
    input.read_exact(&mut *seed)?;
    let key = SigningKey::from_bytes(&seed);
    let mut feed = Feed::parse(&fs::read(file)?)?;
    feed.signature = B64.encode(key.sign(&feed.payload()?).to_bytes());
    let mut bytes = serde_json::to_vec_pretty(&feed)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= LIMIT, "signed news.json too large");
    let mut temp = tempfile::NamedTempFile::new_in(file.parent().unwrap_or(Path::new(".")))?;
    temp.write_all(&bytes)?;
    temp.persist(file)?;
    Ok(())
}

pub fn cli(mut args: impl Iterator<Item = String>) -> Result<bool> {
    let generate = match args.next().as_deref() {
        Some("community-keygen") => true,
        Some("community-sign") => false,
        _ => return Ok(false),
    };
    let mut key = None;
    let mut file = None;
    while let Some(flag) = args.next() {
        let path = PathBuf::from(args.next().context("missing path")?);
        match (generate, flag.as_str()) {
            (true, "--out") | (false, "--key") if key.is_none() => key = Some(path),
            (false, "--file") if file.is_none() => file = Some(path),
            _ => bail!(
                "expected community-keygen [--out PATH] or community-sign [--key PATH] --file PATH"
            ),
        }
    }
    let path = match key {
        Some(path) => path,
        None => {
            let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .context("home directory unknown; specify key path")?;
            PathBuf::from(home).join(".svyaz-keys/community.key")
        }
    };
    if generate {
        println!("{}", keygen(&path)?);
    } else {
        sign(&path, &file.context("missing --file")?)?;
    }
    Ok(true)
}

struct Changes {
    initial: bool,
    messages: Vec<(String, bool)>, // message id, edited
}

fn import(
    db: &Db,
    config: &ServerConfig,
    mut posts: Vec<Post>,
    supporters: Vec<String>,
) -> Result<Option<Changes>> {
    posts.sort_by_key(|p| p.published_at);
    let mut conn = db.conn();
    let tx = conn.transaction()?;
    // The operator may have disabled downloads while the request was in flight.
    if !policies::current(&tx, config)?.official_news_enabled {
        return Ok(None);
    }
    tx.execute(
        "INSERT INTO node_settings(key,value,updated_at) VALUES ('community_supporters',?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
        params![serde_json::to_string(&supporters)?, now_ms()],
    )?;
    let initial: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM community_posts)",
        [],
        |r| r.get(0),
    )?;
    let skip = if initial {
        posts.len().saturating_sub(3)
    } else {
        0
    };
    let now = now_ms();
    if initial && !posts.is_empty() {
        // Reserved non-local sender: no credentials, membership or local user quota.
        tx.execute(
            "INSERT INTO users(id,username,display_name,created_at,last_seen_at,remote_node_id)
             VALUES ('system:community','system:community','Связь',?1,0,'system:community')",
            [now],
        )?;
        tx.execute(
            "INSERT INTO chats(id,kind,title,created_at,last_message_at,is_channel,comments_enabled,is_official)
             VALUES (?1,'group','Новости Связи',?2,?2,1,0,2)",
            params![CHAT, now],
        )?;
    }
    let mut messages = Vec::new();
    for (index, post) in posts.into_iter().enumerate() {
        let existing: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT external_revision,message_id FROM community_posts WHERE external_id=?1",
                [&post.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let body = format!("**{}**\n{}", post.title, post.body);
        if let Some((revision, message)) = existing {
            if post.revision <= revision {
                continue;
            }
            if let Some(id) = message {
                tx.execute(
                    "UPDATE messages SET body=?1,edited_at=?2 WHERE id=?3 AND chat_id=?4",
                    params![body, now, id, CHAT],
                )?;
                messages.push((id, true));
            }
            tx.execute(
                "UPDATE community_posts SET external_revision=?1 WHERE external_id=?2",
                params![post.revision, post.id],
            )?;
        } else {
            let id = (index >= skip).then(|| uuid::Uuid::new_v4().to_string());
            if let Some(id) = &id {
                Db::insert_thread_message_tx(
                    &tx,
                    id,
                    CHAT,
                    "system:community",
                    MessageKind::Text,
                    Some(&body),
                    None,
                    None,
                    post.published_at,
                    None,
                    None,
                )?;
                messages.push((id.clone(), false));
            }
            tx.execute(
                "INSERT INTO community_posts(external_id,external_revision,message_id)
                 VALUES (?1,?2,?3)",
                params![post.id, post.revision, id],
            )?;
        }
    }
    if initial && !messages.is_empty() {
        tx.execute(
            "INSERT INTO chat_members(chat_id,user_id,joined_at,role,last_read_seq)
             SELECT ?1,id,?2,'member',?3 FROM users WHERE remote_node_id IS NULL",
            params![CHAT, now, messages.len() as i64],
        )?;
    }
    tx.commit()?;
    Ok(Some(Changes { initial, messages }))
}

fn notify(state: &AppState, changes: Changes) -> Result<()> {
    if changes.messages.is_empty() {
        return Ok(());
    }
    let members = state.db.chat_member_ids(CHAT)?;
    let online = members
        .iter()
        .filter(|id| state.hub.is_online(id))
        .collect::<Vec<_>>();
    if changes.initial {
        for member in online {
            if let Some(chat) = crate::api::chat_snapshot_for(state, CHAT, member) {
                state.hub.send(member, &ServerEvent::ChatCreated { chat });
            }
        }
        return Ok(());
    }
    for (id, edited) in changes.messages {
        let Some(message) = state.db.message_by_id(&id)? else {
            continue;
        };
        let event = if edited {
            ServerEvent::MessageEdited { message }
        } else {
            ServerEvent::NewMessage {
                message,
                chat: None,
            }
        };
        for member in &online {
            state.hub.send(member, &event);
        }
    }
    Ok(())
}

async fn sync(
    state: &AppState,
    url: &str,
    public: &str,
    etag: &mut Option<reqwest::header::HeaderValue>,
) -> Result<()> {
    use reqwest::header::{ETAG, IF_NONE_MATCH};
    if !policies::load(&state.db, &state.config)?.official_news_enabled {
        return Ok(());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut request = client.get(url);
    if let Some(tag) = etag.as_ref() {
        request = request.header(IF_NONE_MATCH, tag);
    }
    let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(());
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "HTTP {}",
        response.status()
    );
    let tag = response.headers().get(ETAG).cloned();
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(bytes.len() + chunk.len() <= LIMIT, "news.json too large");
        bytes.extend_from_slice(&chunk);
    }
    let (posts, supporters) = verify(&bytes, public)?;
    if let Some(changes) = import(&state.db, &state.config, posts, supporters)? {
        *etag = tag;
        notify(state, changes)?;
    }
    Ok(())
}

pub(crate) async fn run(state: Arc<AppState>) {
    let public =
        std::env::var("SVYAZ_NEWS_PUBKEY_B64").unwrap_or_else(|_| COMMUNITY_NEWS_PUBKEY_B64.into());
    if public.trim().is_empty() {
        tracing::warn!("community news skipped: no Ed25519 public key configured");
        return;
    }
    let url = std::env::var("SVYAZ_NEWS_URL").unwrap_or_else(|_| URL.into());
    let mut etag = None;
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        if let Err(error) = sync(&state, &url, &public, &mut etag).await {
            tracing::warn!("community news sync failed: {error}");
        }
        tokio::time::sleep(Duration::from_secs(7200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posts(n: i64) -> Vec<Post> {
        (1..=n)
            .rev()
            .map(|i| Post {
                body: format!("body{i}"),
                id: i.to_string(),
                kind: Kind::News,
                published_at: i,
                revision: 1,
                server_version: None,
                title: "title".into(),
            })
            .collect()
    }

    #[test]
    fn bootstrap_is_silent_and_stays_limited() {
        let db = Db::open_in_memory().unwrap();
        let config = ServerConfig::default();
        let user = db.get_or_create_user("alice").unwrap();
        let local = db.ensure_official_channel().unwrap();
        import(&db, &config, posts(5), vec![]).unwrap();
        import(&db, &config, posts(5), vec![]).unwrap();
        assert_eq!(db.count_chat_messages(CHAT).unwrap(), 3);
        assert_eq!(db.official_channel_id().unwrap(), Some(local));
        let chat = db
            .chats_for_user(&user.id)
            .unwrap()
            .into_iter()
            .find(|c| c.id == CHAT)
            .unwrap();
        assert_eq!(chat.last_read_seq, 3);
        assert!(
            chat.is_official && chat.is_channel && !chat.comments_enabled && !chat.role.is_admin()
        );
        assert_eq!(chat.last_message.as_deref(), Some("**title**\nbody5"));
        let late = db.get_or_create_user("bob").unwrap();
        assert_eq!(db.chats_for_user(&late.id).unwrap()[0].last_read_seq, 3);
    }

    #[test]
    fn new_post_and_higher_revision_only() {
        let db = Db::open_in_memory().unwrap();
        let config = ServerConfig::default();
        import(&db, &config, posts(1), vec![]).unwrap();
        let changes = import(&db, &config, posts(2), vec![]).unwrap().unwrap();
        let id = &changes.messages[0].0;
        let mut updated = posts(2);
        updated[0].revision = 2;
        updated[0].body = "new".into();
        import(&db, &config, updated, vec![]).unwrap();
        import(&db, &config, posts(2), vec![]).unwrap();
        assert_eq!(db.count_chat_messages(CHAT).unwrap(), 2);
        let message = db.message_by_id(id).unwrap().unwrap();
        assert_eq!(message.body.as_deref(), Some("**title**\nnew"));
        assert_eq!(message.seq, 2);
    }

    #[test]
    fn disabled_policy_blocks_import() {
        let db = Db::open_in_memory().unwrap();
        let config = ServerConfig::default();
        let mut policy = policies::load(&db, &config).unwrap();
        assert!(policy.official_news_enabled);
        policy.official_news_enabled = false;
        policies::save(&db.conn(), "policies", &policy).unwrap();
        assert!(import(&db, &config, posts(1), vec!["Valid".into()])
            .unwrap()
            .is_none());
        assert!(db.chat_channel_flags(CHAT).unwrap().is_none());
    }

    #[tokio::test]
    async fn http_sync_keeps_verified_etag_and_respects_opt_out() {
        use axum::{http::HeaderMap, routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let state = crate::build_state(&ServerConfig {
            data_dir: dir.path().into(),
            releases_dir: dir.path().join("releases"),
            ..Default::default()
        })
        .unwrap();
        let signing = SigningKey::generate(&mut rand::rngs::OsRng);
        let public = B64.encode(signing.verifying_key().as_bytes());
        let mut feed = Feed {
            schema: 1,
            posts: posts(1),
            supporters: vec!["A supporter".into()],
            signature: String::new(),
        };
        feed.signature = B64.encode(signing.sign(&feed.payload().unwrap()).to_bytes());
        let supporters_feed = feed.supporters.clone();
        let signed = serde_json::to_string(&feed).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let requests = count.clone();
        let app = Router::new().route(
            "/",
            get(move |headers: HeaderMap| {
                let i = requests.fetch_add(1, Ordering::SeqCst);
                let signed = signed.clone();
                async move {
                    use reqwest::StatusCode;
                    match i {
                        0 => (StatusCode::OK, [("etag", "\"1\"")], signed),
                        1 => (
                            StatusCode::OK,
                            [("etag", "\"2\"")],
                            signed.replace("body1", "fake"),
                        ),
                        _ => {
                            assert_eq!(headers["if-none-match"], "\"1\"");
                            (StatusCode::NOT_MODIFIED, [("etag", "\"1\"")], String::new())
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut tag = None;
        sync(&state, &url, &public, &mut tag).await.unwrap();
        assert_eq!(
            state
                .db
                .node_setting("community_supporters")
                .unwrap()
                .unwrap(),
            serde_json::to_string(&supporters_feed).unwrap()
        );
        assert!(sync(&state, &url, &public, &mut tag).await.is_err());
        sync(&state, &url, &public, &mut tag).await.unwrap();
        assert_eq!(state.db.count_chat_messages(CHAT).unwrap(), 1);
        let mut policy = policies::load(&state.db, &state.config).unwrap();
        policy.official_news_enabled = false;
        policies::save(&state.db.conn(), "policies", &policy).unwrap();
        sync(&state, &url, &public, &mut tag).await.unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
        task.abort();
    }

    #[test]
    fn signing_roundtrip_and_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("community.key");
        let file = dir.path().join("news.json");
        let public = keygen(&key).unwrap();
        assert!(keygen(&key).is_err());
        let draft = r#"{"schema":1,"supporters":[],"posts":[{"id":"a","kind":"news",
            "revision":1,"published_at":123,"title":"Связь","body":"hello"}]}"#;
        std::fs::write(&file, draft).unwrap();
        sign(&key, &file).unwrap();
        let signed = std::fs::read_to_string(&file).unwrap();
        assert!(verify(signed.as_bytes(), &public).is_ok());
        assert!(verify(signed.replace("hello", "fake").as_bytes(), &public).is_err());
        std::fs::write(&file, draft.replace("news", "bad")).unwrap();
        assert!(sign(&key, &file).is_err());
    }

    #[test]
    fn feed_supporters_are_strings_and_are_signature_protected() {
        let signing = SigningKey::generate(&mut rand::rngs::OsRng);
        let public = B64.encode(signing.verifying_key().as_bytes());
        let mut feed = Feed {
            schema: 1,
            posts: posts(1),
            supporters: vec!["Alice".into()],
            signature: String::new(),
        };
        feed.signature = B64.encode(signing.sign(&feed.payload().unwrap()).to_bytes());
        assert_eq!(
            verify(&serde_json::to_vec(&feed).unwrap(), &public)
                .unwrap()
                .1,
            vec!["Alice"]
        );
        feed.supporters.clear();
        assert!(verify(&serde_json::to_vec(&feed).unwrap(), &public).is_err());
        let invalid =
            serde_json::to_vec(&serde_json::json!({"schema":1,"posts":[],"supporters":[" "]}))
                .unwrap();
        assert!(Feed::parse(&invalid).is_err());
        let invalid_type = br#"{"schema":1,"posts":[],"supporters":[1]}"#;
        assert!(Feed::parse(invalid_type).is_err());
    }
}
