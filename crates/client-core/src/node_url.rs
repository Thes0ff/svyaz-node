//! Node transport policy. Keep the host list in sync with nodeSetup.ts.
use crate::EngineError;
use reqwest::Url;
use std::net::Ipv4Addr;

pub fn is_local_or_private_host(host: &str) -> bool {
    if matches!(host, "::1" | "[::1]") || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return ip.is_loopback() || ip.is_private() || ip.is_link_local();
    }
    host.len() <= 253
        && host.to_ascii_lowercase().ends_with(".local")
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub fn node_base(raw: &str) -> Result<Url, EngineError> {
    let url = transport_url(raw, false)?;
    if url.query().is_some() {
        return Err(invalid());
    }
    Ok(url)
}

fn invalid() -> EngineError {
    EngineError::Other(
        crate::i18n::text(
            "Проверьте адрес узла. Для публичного узла требуется HTTPS.",
            "Check the node address. Public nodes require HTTPS.",
        )
        .into(),
    )
}

pub(crate) fn transport_url(raw: &str, socket: bool) -> Result<Url, EngineError> {
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if !matches!(
        (socket, url.scheme()),
        (false, "http" | "https") | (true, "ws" | "wss")
    ) || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(invalid());
    }
    // URL parsers canonicalise short, octal and integer IPv4 before host_str().
    let (scheme, rest) = raw.split_once("://").ok_or_else(invalid)?;
    if !scheme.eq_ignore_ascii_case(url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid());
    }
    let authority = rest.split(['/', '?']).next().ok_or_else(invalid)?;
    if authority.is_empty() || authority.contains(['@', '%']) || authority.ends_with(':') {
        return Err(invalid());
    }
    let host = url.host_str().ok_or_else(invalid)?;
    let original = if authority.ends_with(']') {
        authority
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    };
    let local = is_local_or_private_host(host);
    if local != is_local_or_private_host(original)
        || (!local && matches!(url.scheme(), "http" | "ws"))
    {
        return Err(invalid());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_only() {
        for host in [
            "127.1.2.3",
            "10.255.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.0.1",
            "localhost",
            "[::1]",
            "pc.home.LOCAL",
        ] {
            assert!(is_local_or_private_host(host));
            assert!(node_base(&format!("http://{host}:8088")).is_ok());
            assert!(transport_url(&format!("ws://{host}:8088/ws"), true).is_ok());
        }
        for host in [
            "172.15.0.1",
            "172.32.0.1",
            "192.168.0.1.evil.com",
            "169.255.0.1",
            "example.org",
            "8.8.8.8",
            "user@localhost",
            "localhost@example.org",
            "pc.local.test",
            ".local",
            "-pc.local",
            "a..local",
            "127.1",
            "0177.0.0.1",
            "2130706433",
            "10.256.0.1",
            "[fc00::1]",
            "[::ffff:127.0.0.1]",
        ] {
            assert!(!is_local_or_private_host(host));
            assert!(node_base(&format!("http://{host}")).is_err(), "{host}");
            assert!(transport_url(&format!("ws://{host}/ws"), true).is_err());
        }
        assert!(node_base("https://example.org").is_ok());
        assert!(transport_url("wss://example.org/ws", true).is_ok());
        assert!(node_base("https://user@localhost").is_err());
        assert!(node_base("http:user@localhost/path://localhost").is_err());
    }
}
