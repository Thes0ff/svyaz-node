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
pub const REACHABILITY_PUBLIC_CONFIGURED: &str = "public_configured";
pub const REACHABILITY_CGNAT_OR_NO_UPNP: &str = "cgnat_or_no_upnp";

/// Virtual-LAN ranges that a home PC may expose next to its Wi-Fi/Ethernet
/// address: Radmin VPN (`26.0.0.0/8`), Hamachi (`25.0.0.0/8`) and
/// Tailscale/ZeroTier-style CGNAT VPNs (`100.64.0.0/10`). They are returned in
/// a separate `vpn_urls` list so the UI can offer one-click copy for remote
/// family/friends without mixing them into LAN addresses.
pub fn is_vpn_interface_ipv4(ip: Ipv4Addr) -> bool {
    let first = ip.octets()[0];
    first == 26 || first == 25 || is_cgnat(ip)
}

/// Split local interface addresses into ordinary LAN URLs and virtual network
/// URLs. Pure so unit tests can pin every range without a VPN adapter installed.
pub fn split_local_urls(addresses: &[Ipv4Addr], port: u16) -> (Vec<String>, Vec<String>) {
    let mut lan = Vec::new();
    let mut vpn = Vec::new();
    for ip in addresses {
        if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
            continue;
        }
        let url = format!("http://{ip}:{port}");
        if is_vpn_interface_ipv4(*ip) {
            if !vpn.contains(&url) {
                vpn.push(url);
            }
        } else if !lan.contains(&url) {
            lan.push(url);
        }
    }
    (lan, vpn)
}

/// Explicit `SVYAZ_PUBLIC_URL` that is useful outside this machine (loopback
/// and wildcard are ignored, matching the setup-link logic).
pub fn configured_public_url(config: &ServerConfig) -> Option<String> {
    let raw = config.public_url.trim().trim_end_matches('/');
    if raw.is_empty() {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    if host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if ip.is_loopback() || ip.is_unspecified() {
            return None;
        }
    }
    Some(raw.to_string())
}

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
    /// Virtual LAN addresses (Radmin VPN / Hamachi / Tailscale), separate from
    /// the home Wi-Fi list so the UI can offer them as remote-access options.
    #[serde(default)]
    pub vpn_urls: Vec<String>,
    /// Public `http://…` address when UPnP mapped the port and the WAN IP is
    /// public, or the explicit `SVYAZ_PUBLIC_URL` configured by the operator.
    pub external_url: Option<String>,
    /// Explicit `SVYAZ_PUBLIC_URL` (non-loopback) when configured.
    #[serde(default)]
    pub public_url: Option<String>,
    /// [`REACHABILITY_LAN_ONLY`], [`REACHABILITY_PUBLIC_UPNP`],
    /// [`REACHABILITY_PUBLIC_CONFIGURED`] or [`REACHABILITY_CGNAT_OR_NO_UPNP`].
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
        let (lan_urls, vpn_urls) = split_local_urls(&local_ipv4_addresses(), config.port);
        let public_url = configured_public_url(config);
        let reachability = if public_url.is_some() {
            REACHABILITY_PUBLIC_CONFIGURED
        } else {
            REACHABILITY_LAN_ONLY
        };
        Self {
            lan_urls,
            vpn_urls,
            external_url: public_url.clone(),
            public_url,
            reachability: reachability.to_string(),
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

fn local_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut out = crate::lan_ipv4_addresses();
    for ip in interface_ipv4_addresses() {
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

#[cfg(unix)]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut current = head;
        while !current.is_null() {
            let ifa = &*current;
            if !ifa.ifa_addr.is_null() {
                let addr = &*ifa.ifa_addr;
                if addr.sa_family as i32 == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
            current = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(windows)]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    let flags = GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_DNS_SERVER
        | GAA_FLAG_SKIP_FRIENDLY_NAME
        | GAA_FLAG_SKIP_MULTICAST;
    let mut size: u32 = 15 * 1024;
    let mut buffer: Vec<u64> = vec![0; (size as usize).div_ceil(8)];
    let result = loop {
        let rc = unsafe {
            GetAdaptersAddresses(
                AF_INET as u32,
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            buffer.resize((size as usize).div_ceil(8), 0);
            continue;
        }
        break rc;
    };
    if result != ERROR_SUCCESS {
        return Vec::new();
    }
    let mut out = Vec::new();
    unsafe {
        let mut current = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !current.is_null() {
            let adapter = &*current;
            let mut unicast = adapter.FirstUnicastAddress;
            while !unicast.is_null() {
                let entry = &*unicast;
                let sockaddr = entry.Address.lpSockaddr;
                if !sockaddr.is_null() && (*sockaddr).sa_family == AF_INET {
                    let sin = &*sockaddr.cast::<SOCKADDR_IN>();
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr));
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
                unicast = entry.Next;
            }
            current = adapter.Next;
        }
    }
    out
}

#[cfg(not(any(unix, windows)))]
fn interface_ipv4_addresses() -> Vec<Ipv4Addr> {
    Vec::new()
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
        if let Some(url) = result.public_url.clone() {
            result.external_url = Some(url);
            result.reachability = REACHABILITY_PUBLIC_CONFIGURED.into();
        } else if result.bridge_public_url.is_some() && result.external_url.is_none() {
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
        let (lan_urls, vpn_urls) = split_local_urls(&local_ipv4_addresses(), port);
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.lan_urls = lan_urls;
        guard.vpn_urls = vpn_urls;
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
    let (lan_urls, vpn_urls) = split_local_urls(&local_ipv4_addresses(), config.port);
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

    let (mut reachability, mut external_url, mut upnp_error) =
        classify_external(external, config.port);
    let public_url = configured_public_url(config);
    if public_url.is_some() {
        reachability = REACHABILITY_PUBLIC_CONFIGURED.to_string();
        external_url = public_url.clone();
    }
    if reachability != REACHABILITY_PUBLIC_UPNP {
        if let Some(reason) = last_error {
            upnp_error = upnp_error.or(Some(reason));
        }
    }
    Ok(NetworkStatus {
        lan_urls,
        vpn_urls,
        external_url,
        public_url,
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
        assert!(status.public_url.is_none());
        assert!(status.vpn_urls.is_empty());
        assert_eq!(status.port, config.port);
        assert!(!status.upnp_enabled);
    }

    #[test]
    fn vpn_interfaces_are_partitioned_into_vpn_urls() {
        let addresses = [
            Ipv4Addr::new(192, 168, 1, 20),
            Ipv4Addr::new(10, 0, 0, 7),
            Ipv4Addr::new(172, 16, 5, 4),
            Ipv4Addr::new(26, 123, 4, 5),    // Radmin VPN
            Ipv4Addr::new(25, 44, 1, 2),     // Hamachi
            Ipv4Addr::new(100, 64, 12, 34),  // Tailscale / CGNAT VPN
            Ipv4Addr::new(100, 127, 255, 1), // still 100.64/10
            Ipv4Addr::new(127, 0, 0, 1),     // loopback ignored
            Ipv4Addr::new(169, 254, 10, 11), // link-local ignored
        ];
        let (lan, vpn) = split_local_urls(&addresses, 8088);
        assert_eq!(
            lan,
            vec![
                "http://192.168.1.20:8088",
                "http://10.0.0.7:8088",
                "http://172.16.5.4:8088",
            ]
        );
        assert_eq!(
            vpn,
            vec![
                "http://26.123.4.5:8088",
                "http://25.44.1.2:8088",
                "http://100.64.12.34:8088",
                "http://100.127.255.1:8088",
            ]
        );
        assert!(!is_vpn_interface_ipv4(Ipv4Addr::new(100, 128, 0, 1)));
    }

    #[test]
    fn explicit_public_url_is_reported_and_wins_over_local_defaults() {
        let config = ServerConfig {
            public_url: "https://chat.example.org/".to_string(),
            ..ServerConfig::default()
        };
        let status = NetworkState::initial(&config).snapshot();
        assert_eq!(
            status.public_url.as_deref(),
            Some("https://chat.example.org")
        );
        assert_eq!(
            status.external_url.as_deref(),
            Some("https://chat.example.org")
        );
        assert_eq!(status.reachability, REACHABILITY_PUBLIC_CONFIGURED);

        // Loopback explicit URLs stay hidden, same as the setup-link logic.
        let loopback_config = ServerConfig {
            public_url: "http://127.0.0.1:8088".to_string(),
            ..ServerConfig::default()
        };
        let loopback = NetworkState::initial(&loopback_config).snapshot();
        assert!(loopback.public_url.is_none());
        assert_eq!(loopback.reachability, REACHABILITY_LAN_ONLY);
    }
}
