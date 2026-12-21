//! Opt-in mDNS advertisement for discovering a Svyaz node on the local network.

use crate::ServerConfig;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::IpAddr;
use std::time::Duration;
use tracing::{info, warn};

const SERVICE_TYPE: &str = "_svyaz._tcp.local.";

fn enabled_for_bind(enabled: bool, bind: &str) -> bool {
    enabled
        && bind
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| !address.to_canonical().is_loopback())
}

pub(super) struct LanMdns {
    daemon: ServiceDaemon,
    fullname: String,
}

impl LanMdns {
    pub(super) fn shutdown(self) {
        match self.daemon.unregister(&self.fullname) {
            Ok(receiver) => {
                if let Err(error) = receiver.recv_timeout(Duration::from_millis(500)) {
                    warn!("mDNS service unregister failed: {error}");
                }
            }
            Err(error) => warn!("mDNS service unregister failed: {error}"),
        }
        match self.daemon.shutdown() {
            Ok(receiver) => {
                if let Err(error) = receiver.recv_timeout(Duration::from_millis(500)) {
                    warn!("mDNS daemon shutdown failed: {error}");
                }
            }
            Err(error) => warn!("mDNS daemon shutdown request failed: {error}"),
        }
    }
}

pub(super) fn start(config: &ServerConfig, node_id: &str) -> Option<LanMdns> {
    let opted_in = std::env::var("SVYAZ_LAN_MDNS").as_deref() == Ok("1");
    if !enabled_for_bind(opted_in, &config.bind) {
        if opted_in {
            warn!("SVYAZ_LAN_MDNS=1 ignored: server bind address is loopback-only");
        }
        return None;
    }

    match advertise(config, node_id) {
        Ok(service) => Some(service),
        Err(error) => {
            warn!("LAN mDNS discovery unavailable: {error}");
            None
        }
    }
}

fn advertise(config: &ServerConfig, node_id: &str) -> mdns_sd::Result<LanMdns> {
    let daemon = ServiceDaemon::new()?;
    let service = service_info(node_id, &config.bind, config.port)?;
    let fullname = service.get_fullname().to_owned();
    daemon.register(service)?;
    info!("LAN mDNS discovery advertised as {fullname}");
    Ok(LanMdns { daemon, fullname })
}

fn service_info(node_id: &str, bind: &str, port: u16) -> mdns_sd::Result<ServiceInfo> {
    let protocol = messeger_shared::PROTOCOL_VERSION.to_string();
    let properties = [
        ("version", env!("CARGO_PKG_VERSION")),
        ("protocol", protocol.as_str()),
        ("node_id", node_id),
        ("ws_auth", messeger_shared::WS_AUTH_FIRST_FRAME),
    ];
    let host = format!("{}.local.", node_id.replace(['.', ' '], "-"));
    let auto_addresses = bind == "0.0.0.0" || bind == "::" || bind == "[::]";
    let addresses = if auto_addresses { "" } else { bind };
    let service = ServiceInfo::new(
        SERVICE_TYPE,
        node_id,
        &host,
        addresses,
        port,
        &properties[..],
    )?;
    Ok(if auto_addresses {
        service.enable_addr_auto()
    } else {
        service
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_uses_svyaz_tcp_and_advertises_discovery_metadata() {
        let service = service_info("node-test", "192.168.1.20", 8443).expect("valid mDNS service");

        assert_eq!(service.get_type(), SERVICE_TYPE);
        assert_eq!(service.get_port(), 8443);
        assert_eq!(
            service.get_property_val_str("version"),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(service.get_property_val_str("protocol"), Some("2"));
        assert_eq!(service.get_property_val_str("node_id"), Some("node-test"));
        assert_eq!(service.get_property_val_str("ws_auth"), Some("first_frame"));
        assert_eq!(service.get_fullname(), "node-test._svyaz._tcp.local.");
        assert!(!service.is_addr_auto());
    }

    #[test]
    fn wildcard_service_uses_automatic_addresses() {
        let service = service_info("node-test", "0.0.0.0", 8443).expect("valid mDNS service");
        assert!(service.is_addr_auto());
    }

    #[test]
    fn opt_in_is_required_and_loopback_bind_is_skipped() {
        assert!(!enabled_for_bind(false, "0.0.0.0"));
        assert!(!enabled_for_bind(true, "127.0.0.1"));
        assert!(!enabled_for_bind(true, "::1"));
        assert!(!enabled_for_bind(true, "[::1]"));
        assert!(!enabled_for_bind(true, "[::ffff:127.0.0.1]"));
        assert!(enabled_for_bind(true, "0.0.0.0"));
        assert!(enabled_for_bind(true, "192.168.1.20"));
    }
}
