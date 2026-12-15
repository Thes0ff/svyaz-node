//! LAN/UPnP reachability diagnostics for the embedded desktop node (stage 1C).
//!
//! The desktop sidecar starts a node on a home PC and must honestly tell the
//! operator how that node can be reached:
//!
//! * [`REACHABILITY_LAN_ONLY`] — only phones in the same Wi-Fi/LAN can connect;
//! * [`REACHABILITY_PUBLIC_UPNP`] — the router accepted an UPnP port mapping and
//!   reports a public external address;
//! * [`REACHABILITY_CGNAT_OR_NO_UPNP`] — no router was found, the router refused
//!   the mapping, or the external address is carrier-grade NAT / private.
//!
//! UPnP runs in a background task with a short timeout, so a router that ignores
//! SSDP can never delay the HTTP listener. The latest answer is kept in
//! [`NetworkState`] and served at `GET /api/admin/node/network`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::ServerConfig;

pub const REACHABILITY_LAN_ONLY: &str = "lan_only";
pub const REACHABILITY_PUBLIC_UPNP: &str = "public_upnp";
pub const REACHABILITY_CGNAT_OR_NO_UPNP: &str = "cgnat_or_no_upnp";

/// How the router-provided address classifies from the internet's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    Public,
    Private,
    Cgnat,
    Loopback,
    LinkLocal,
}

/// Classify an IPv4 address the way a home router's WAN address must be read.
///
/// RFC 6598 carrier-grade NAT (`100.64.0.0/10`) is the important case: an ISP
/// can hand out an address that looks routable but is shared, so UPnP succeeds
/// while nobody outside can connect.
pub fn classify_ipv4(ip: Ipv4Addr) -> AddressClass {
    if ip.is_loopback() {
        return AddressClass::Loopback;
    }
    if ip.is_link_local() {
        return AddressClass::LinkLocal;
    }
    if is_cgnat(ip) {
        return AddressClass::Cgnat;
    }
    if ip.is_private() || ip.is_unspecified() {
        return AddressClass::Private;
    }
    AddressClass::Public
}

/// RFC 6598 `100.64.0.0/10`.
pub fn is_cgnat(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

/// Classify any IP (IPv6 hosts get the same public/private treatment).
pub fn classify_ip(ip: IpAddr) -> AddressClass {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                AddressClass::Loopback
            } else if v6.is_unspecified() {
                AddressClass::Private
            } else {
                AddressClass::Public
            }
        }
    }
}

/// Map a router external address to `(reachability, external_url, upnp_error)`.
///
/// Pure on purpose: the unit tests pin every branch without a real router.
pub fn classify_external(external: IpAddr, port: u16) -> (String, Option<String>, Option<String>) {
    match classify_ip(external) {
        AddressClass::Public => (
            REACHABILITY_PUBLIC_UPNP.to_string(),
            Some(public_url(external, port)),
            None,
        ),
        AddressClass::Cgnat => (
            REACHABILITY_CGNAT_OR_NO_UPNP.to_string(),
            None,
            Some(format!(
                "провайдер выдаёт серый адрес {external} (CGNAT): нужен белый IP, проброс порта или узел-мост"
            )),
        ),
        AddressClass::Private | AddressClass::LinkLocal => (
            REACHABILITY_CGNAT_OR_NO_UPNP.to_string(),
            None,
            Some(format!(
                "роутер сообщает локальный адрес {external}: доступ из интернета не настроен"
            )),
        ),
        AddressClass::Loopback => (
            REACHABILITY_CGNAT_OR_NO_UPNP.to_string(),
            None,
            Some("UPnP вернул loopback-адрес: доступ из интернета не настроен".to_string()),
        ),
    }
}

fn public_url(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v4) => format!("http://{v4}:{port}"),
        IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
    }
}

/// Answer of `GET /api/admin/node/network`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkStatus {
    /// Real LAN IPv4 addresses, ready to paste into a phone or QR code.
    pub lan_urls: Vec<String>,
    /// Public `http://…` address when UPnP mapped the port and the WAN IP is
    /// public. `None` in every other case (never a private address).
    pub external_url: Option<String>,
    /// [`REACHABILITY_LAN_ONLY`], [`REACHABILITY_PUBLIC_UPNP`] or
    /// [`REACHABILITY_CGNAT_OR_NO_UPNP`].
    pub reachability: String,
    /// Friendly reason when UPnP could not give internet access.
    pub upnp_error: Option<String>,
    pub upnp_enabled: bool,
    pub port: u16,
    /// Raw WAN address reported by the router (diagnostics only).
    pub external_ip: Option<String>,
    #[serde(default)]
    pub bridge_status: String,
    #[serde(default)]
    pub node_id: String,
    pub bridge_public_url: Option<String>,
    pub bridge_error: Option<String>,
}

impl NetworkStatus {
    fn lan_only(config: &ServerConfig) -> Self {
        Self {
            lan_urls: lan_urls(config.port),
            external_url: None,
            reachability: REACHABILITY_LAN_ONLY.to_string(),
            upnp_error: None,
            upnp_enabled: config.upnp_enabled,
            port: config.port,
            external_ip: None,
            bridge_status: "disabled".into(),
            node_id: String::new(),
            bridge_public_url: None,
            bridge_error: None,
        }
    }
}

fn lan_urls(port: u16) -> Vec<String> {
    crate::lan_ipv4_addresses()
        .into_iter()
        .map(|ip| format!("http://{ip}:{port}"))
        .collect()
}

/// Shared, lock-guarded last answer. Cheap to clone; written by the UPnP task
/// and read by the admin endpoint.
#[derive(Clone)]
pub struct NetworkState(Arc<Mutex<NetworkStatus>>);

impl NetworkState {
    pub fn initial(config: &ServerConfig) -> Self {
        Self(Arc::new(Mutex::new(NetworkStatus::lan_only(config))))
    }

    pub fn snapshot(&self) -> NetworkStatus {
        let mut result = self
            .0
            .lock()
            .map(|status| status.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        if result.bridge_public_url.is_some() && result.external_url.is_none() {
            result.reachability = "public_bridge".into();
        }
        result
    }

    pub(crate) fn bridge(&self, status: &str, url: Option<String>, error: Option<String>) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.bridge_status = status.into();
        g.bridge_public_url = url;
        g.bridge_error = error;
    }

    fn set(&self, mut status: NetworkStatus) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        status.bridge_status.clone_from(&g.bridge_status);
        status.bridge_public_url.clone_from(&g.bridge_public_url);
        status.bridge_error.clone_from(&g.bridge_error);
        *g = status;
    }

    /// Refresh only the LAN list, keeping the UPnP verdict. Called when the
    /// admin asks for network status (Wi-Fi may have changed since startup).
    pub fn refresh_lan(&self, port: u16) {
        let next = lan_urls(port);
        self.0.lock().unwrap_or_else(|e| e.into_inner()).lan_urls = next;
    }
}

impl std::fmt::Debug for NetworkState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkState")
            .field("status", &self.snapshot())
            .finish()
    }
}

/// Start the non-blocking UPnP probe. Does nothing when the feature is off.
pub fn spawn(state: Arc<crate::AppState>) {
    if !state.config.upnp_enabled {
        return;
    }
    let config = state.config.clone();
    let network = state.network.clone();
    tokio::spawn(async move {
        let result = tokio::time::timeout(Duration::from_secs(5), probe(&config)).await;
        match result {
            Ok(Ok(status)) => {
                if status.reachability == REACHABILITY_PUBLIC_UPNP {
                    info!(
                        "UPnP: external address {}",
                        status.external_url.as_deref().unwrap_or("?")
                    );
                } else if let Some(reason) = status.upnp_error.as_deref() {
                    info!("UPnP: {reason}");
                }
                network.set(status);
            }
            Ok(Err(error)) => {
                warn!("UPnP: {error}");
                let mut status = NetworkStatus::lan_only(&config);
                status.upnp_error = Some(error);
                network.set(status);
            }
            Err(_) => {
                let mut status = NetworkStatus::lan_only(&config);
                status.upnp_error = Some("роутер не ответил на UPnP за 5 секунд".to_string());
                network.set(status);
            }
        }
    });
}

async fn probe(config: &ServerConfig) -> Result<NetworkStatus, String> {
    use igd_next::aio::tokio::search_gateway;
    use igd_next::{PortMappingProtocol, SearchOptions};

    let options = SearchOptions {
        timeout: Some(Duration::from_secs(3)),
        single_search_timeout: Some(Duration::from_secs(2)),
        ..Default::default()
    };
    let gateway = search_gateway(options)
        .await
        .map_err(|error| format!("роутер не найден ({error})"))?;
    let external = gateway
        .get_external_ip()
        .await
        .map_err(|error| format!("роутер не сообщает внешний адрес ({error})"))?;

    let lan = crate::lan_ipv4_addresses();
    let local: IpAddr = lan.first().copied().unwrap_or(Ipv4Addr::UNSPECIFIED).into();
    // Best effort: a router that maps the HTTP port but refuses the SFU one
    // still gives a usable chat node, so one failure must not discard the rest.
    let mut mappings: Vec<(PortMappingProtocol, u16, &str)> =
        vec![(PortMappingProtocol::TCP, config.port, "Svyaz HTTP")];
    if config.turn_enabled || !config.turn_urls.is_empty() {
        mappings.push((
            PortMappingProtocol::UDP,
            messeger_shared::DEFAULT_TURN_PORT,
            "Svyaz TURN",
        ));
    }
    if config.sfu_bind_addr.is_some() {
        mappings.push((
            PortMappingProtocol::UDP,
            messeger_shared::DEFAULT_SFU_PORT,
            "Svyaz SFU",
        ));
    }
    let mut last_error = None;
    for (protocol, port, label) in mappings {
        let target = SocketAddr::new(local, port);
        if let Err(error) = gateway.add_port(protocol, port, target, 3600, label).await {
            warn!("UPnP: cannot map {protocol} {port}: {error}");
            last_error = Some(format!("не удалось пробросить порт {port} ({error})"));
        }
    }

    let (reachability, external_url, mut upnp_error) = classify_external(external, config.port);
    if reachability != REACHABILITY_PUBLIC_UPNP {
        if let Some(reason) = last_error {
            upnp_error = upnp_error.or(Some(reason));
        }
    }
    Ok(NetworkStatus {
        lan_urls: lan
            .iter()
            .map(|ip| format!("http://{ip}:{}", config.port))
            .collect(),
        external_url,
        reachability,
        upnp_error,
        upnp_enabled: true,
        port: config.port,
        external_ip: Some(external.to_string()),
        bridge_status: "disabled".into(),
        node_id: String::new(),
        bridge_public_url: None,
        bridge_error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgnat_range_is_recognised() {
        assert!(is_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_cgnat(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_cgnat(Ipv4Addr::new(100, 63, 0, 1)));
        assert!(!is_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(100, 64, 12, 3)),
            AddressClass::Cgnat
        );
    }

    #[test]
    fn private_ranges_and_public_addresses_are_classified() {
        for private in [
            Ipv4Addr::new(10, 0, 0, 5),
            Ipv4Addr::new(172, 16, 9, 9),
            Ipv4Addr::new(192, 168, 1, 20),
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 1, 1),
        ] {
            assert_ne!(
                classify_ipv4(private),
                AddressClass::Public,
                "{private} must not be public"
            );
        }
        assert_eq!(
            classify_ipv4(Ipv4Addr::new(8, 8, 8, 8)),
            AddressClass::Public
        );
    }

    #[test]
    fn external_verdict_drives_reachability() {
        let (public, url, error) = classify_external("203.0.113.7".parse().unwrap(), 8088);
        assert_eq!(public, REACHABILITY_PUBLIC_UPNP);
        assert_eq!(url.as_deref(), Some("http://203.0.113.7:8088"));
        assert!(error.is_none());

        let (cgnat, url, error) = classify_external("100.64.1.2".parse().unwrap(), 8088);
        assert_eq!(cgnat, REACHABILITY_CGNAT_OR_NO_UPNP);
        assert!(url.is_none());
        assert!(error.unwrap().contains("CGNAT"));

        let (private, url, error) = classify_external("192.168.0.10".parse().unwrap(), 8088);
        assert_eq!(private, REACHABILITY_CGNAT_OR_NO_UPNP);
        assert!(url.is_none());
        assert!(error.unwrap().contains("локальный"));
    }

    #[test]
    fn network_state_starts_lan_only() {
        let config = ServerConfig::default();
        let status = NetworkState::initial(&config).snapshot();
        assert_eq!(status.reachability, REACHABILITY_LAN_ONLY);
        assert!(status.external_url.is_none());
        assert_eq!(status.port, config.port);
        assert!(!status.upnp_enabled);
    }
}
