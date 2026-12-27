//! Isolated LAN discovery and account-scoped storage. No primary HTTP client or bearer.
use crate::db::ClientDbResult;
use crate::{ClientDb, EngineError};
use messeger_shared::{
    now_ms, CompatibilityStatus, NodeInfoResponse, ServerInfoResponse, PROTOCOL_VERSION,
};
use rusqlite::params;
use std::{net::IpAddr, time::Duration};

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct TrustedNode {
    pub node_id: String,
    pub public_key: String,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub root: String,
}

impl ClientDb {
    pub fn trust_lan(&self, n: &TrustedNode) -> ClientDbResult<()> {
        self.conn().execute(
            "INSERT INTO trusted_fallback_nodes(node_id,public_key,name,base_url,enabled,root)
             VALUES(?,?,?,?,?,?) ON CONFLICT(node_id) DO UPDATE SET name=excluded.name,
             base_url=excluded.base_url,enabled=excluded.enabled,root=excluded.root
             WHERE public_key=excluded.public_key",
            params![
                n.node_id,
                n.public_key,
                n.name,
                n.base_url,
                n.enabled,
                n.root
            ],
        )?;
        Ok(())
    }
    pub fn update_lan(&self, id: &str, enabled: Option<bool>) -> ClientDbResult<()> {
        if let Some(flag) = enabled {
            self.conn().execute(
                "UPDATE trusted_fallback_nodes SET enabled=? WHERE node_id=?",
                params![flag, id],
            )?;
        } else {
            self.conn()
                .execute("DELETE FROM trusted_fallback_nodes WHERE node_id=?", [id])?;
        }
        Ok(())
    }
    pub fn lan_nodes(&self) -> ClientDbResult<Vec<TrustedNode>> {
        let db = self.conn();
        let mut stmt=db.prepare("SELECT node_id,public_key,name,base_url,enabled,root FROM trusted_fallback_nodes ORDER BY rowid")?;
        let nodes = stmt.query_map([], |r| {
            Ok(TrustedNode {
                node_id: r.get(0)?,
                public_key: r.get(1)?,
                name: r.get(2)?,
                base_url: r.get(3)?,
                enabled: r.get(4)?,
                root: r.get(5)?,
            })
        })?;
        Ok(nodes.collect::<Result<_, _>>()?)
    }
    pub fn lan_queue(&self, root: &str) -> ClientDbResult<Vec<(String, String)>> {
        let db = self.conn();
        let mut stmt=db.prepare("SELECT message_id,request FROM lan_outbox JOIN messages ON messages.id=message_id WHERE root=? ORDER BY lan_outbox.rowid")?;
        let rows = stmt.query_map([root], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
    pub fn lan_ack(&self, id: &str) -> ClientDbResult<()> {
        self.conn()
            .execute("DELETE FROM lan_outbox WHERE message_id=?", [id])?;
        Ok(())
    }
}

pub trait LanDiscovery {
    fn candidates(&self, node: &TrustedNode) -> Vec<String>;
}
pub struct SavedAddress;
impl LanDiscovery for SavedAddress {
    fn candidates(&self, node: &TrustedNode) -> Vec<String> {
        vec![node.base_url.clone()]
    }
}

pub struct Multicast;
impl LanDiscovery for Multicast {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    fn candidates(&self, _: &TrustedNode) -> Vec<String> {
        Vec::new()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn candidates(&self, node: &TrustedNode) -> Vec<String> {
        use mdns_sd::{ServiceDaemon, ServiceEvent};
        let mut result = Vec::new();
        let Ok(url) = reqwest::Url::parse(&node.base_url) else {
            return result;
        };
        if url
            .host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback())
        {
            return result;
        }
        let Ok(daemon) = ServiceDaemon::new() else {
            return result;
        };
        if let Ok(rx) = daemon.browse("_svyaz._tcp.local.") {
            let until = std::time::Instant::now() + Duration::from_millis(1500);
            while std::time::Instant::now() < until && result.len() < 4 {
                let Ok(event) =
                    rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now()))
                else {
                    break;
                };
                if let ServiceEvent::ServiceResolved(info) = event {
                    if info.get_property_val_str("node_id") != Some(node.node_id.as_str()) {
                        continue;
                    }
                    for ip in info.get_addresses() {
                        if let IpAddr::V4(v) = ip {
                            if v.is_private() && result.len() < 4 {
                                let base = format!("{}://{}:{}", url.scheme(), v, info.get_port());
                                if base != node.base_url && !result.contains(&base) {
                                    result.push(base)
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = daemon.shutdown();
        result
    }
}

fn invalid() -> EngineError {
    EngineError::Other(
        crate::i18n::text(
            "Домашний узел не прошёл проверку адреса, подписи или совместимости",
            "The home node failed address, signature, or compatibility verification",
        )
        .into(),
    )
}
fn origin(raw: &str) -> Result<String, EngineError> {
    let url = crate::node_url::node_base(raw)?;
    let ip = url
        .host_str()
        .ok_or_else(invalid)?
        .trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .map_err(|_| invalid())?;
    let local = match ip {
        IpAddr::V4(v) => v.is_private() || v.is_loopback(),
        IpAddr::V6(v) => v.is_unique_local() || v.is_loopback(),
    };
    if !local
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

async fn get<T: serde::de::DeserializeOwned>(
    http: &reqwest::Client,
    url: String,
) -> Result<T, EngineError> {
    response_json(http.get(url)).await
}

pub(crate) async fn response_json<T: serde::de::DeserializeOwned>(
    request: reqwest::RequestBuilder,
) -> Result<T, EngineError> {
    let mut response = request.send().await.map_err(|_| {
        EngineError::Other(
            crate::i18n::text("Домашний узел недоступен", "Home node is unavailable").into(),
        )
    })?;
    if !response.status().is_success() {
        return Err(EngineError::Other(
            crate::i18n::text("Домашний узел отклонил запрос. Проверьте срок и повторное использование кода", "The home node rejected the request. Check whether the code expired or was already used").into(),
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if bytes.len() + chunk.len() > 512 * 1024 {
            return Err(invalid());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

pub(crate) fn isolated_http() -> Result<reqwest::Client, EngineError> {
    Ok(reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()?)
}

pub async fn verify_trusted_node(
    candidate: &str,
    pin: Option<&TrustedNode>,
) -> Result<NodeInfoResponse, EngineError> {
    let base = origin(candidate)?;
    let http = isolated_http()?;
    let info: NodeInfoResponse = get(&http, format!("{base}/api/node/info")).await?;
    if pin
        .is_some_and(|p| !p.enabled || p.node_id != info.node_id || p.public_key != info.public_key)
        || now_ms().abs_diff(info.timestamp) > 600_000
        || !messeger_crypto::valid_node_info(&info)
    {
        return Err(invalid());
    }
    let server: ServerInfoResponse = get(&http, format!("{base}/api/server-info")).await?;
    if server.version != info.version
        || server.ws_compatibility(PROTOCOL_VERSION, env!("CARGO_PKG_VERSION"))
            != CompatibilityStatus::Compatible
    {
        return Err(invalid());
    }
    Ok(info)
}

impl crate::Engine {
    /// Re-probe the exact public key shown at confirmation time, even if the
    /// address or DHCP lease changed while the dialog was open.
    pub async fn add_lan(&self, url: &str, confirmed_key: &str) -> Result<(), EngineError> {
        let db = self.db();
        if self.current_user().is_none() {
            return Err(EngineError::NotAuthenticated);
        }
        let base_url = origin(url)?;
        let info = verify_trusted_node(&base_url, None).await?;
        if confirmed_key != info.public_key || !std::sync::Arc::ptr_eq(&db, &self.db()) {
            return Err(invalid());
        }
        db.trust_lan(&TrustedNode {
            node_id: info.node_id,
            public_key: info.public_key,
            name: info.node_name,
            base_url,
            enabled: true,
            root: self.identity_root_public_key(),
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_addresses_are_local_origins_only() {
        for bad in [
            "http://user@192.168.1.1",
            "https://example.invalid",
            "http://8.8.8.8",
            "http://10.1.2.3/?x",
            "http://10.0.0.1/api",
            "file:///x",
        ] {
            assert!(origin(bad).is_err());
        }
        assert_eq!(
            origin("http://192.168.1.3:8088/").unwrap(),
            "http://192.168.1.3:8088"
        );
    }

    #[test]
    fn lan_registry_persists_and_is_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("client.db");
        let node = TrustedNode {
            node_id: "id".into(),
            public_key: "key".into(),
            name: "Дом".into(),
            base_url: "http://10.0.0.1".into(),
            enabled: true,
            root: "root".into(),
        };
        ClientDb::open(&path).unwrap().trust_lan(&node).unwrap();
        let db = ClientDb::open(path).unwrap();
        assert_eq!(db.lan_nodes().unwrap(), vec![node]);
        db.update_lan("id", Some(false)).unwrap();
        assert!(!db.lan_nodes().unwrap()[0].enabled);
        db.update_lan("id", None).unwrap();
        assert!(db.lan_nodes().unwrap().is_empty());
    }
}
