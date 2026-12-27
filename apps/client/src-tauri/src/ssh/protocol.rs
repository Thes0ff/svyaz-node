use std::net::{IpAddr, Ipv4Addr};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct Output {
    line: Zeroizing<Vec<u8>>,
    pub link: Option<String>,
    address: String,
    mode: String,
    token: Zeroizing<String>,
}

impl Output {
    // SSH frames can split anywhere, even in the middle of a UTF-8 character.
    pub fn new(address: &str, mode: &str, token: &str) -> Self {
        Self {
            address: address.to_owned(),
            mode: mode.to_owned(),
            token: Zeroizing::new(token.to_owned()),
            ..Self::default()
        }
    }

    pub fn push(&mut self, data: &[u8], mut report: impl FnMut(&'static str)) {
        for &byte in data {
            if byte == b'\n' {
                if let Ok(text) = std::str::from_utf8(&self.line) {
                    if let Some(stage) = progress(text) {
                        report(stage);
                    }
                    if let Some(result) = result(text) {
                        if let Some(link) =
                            setup_result(result, &self.address, &self.mode, &self.token)
                        {
                            self.link = Some(link);
                        }
                    }
                }
                self.line.zeroize();
            } else if self.line.len() < 4096 {
                self.line.push(byte);
            }
        }
    }
}

fn domain(value: &str) -> bool {
    value.len() <= 253
        && value.contains('.')
        && value
            .rsplit('.')
            .next()
            .is_some_and(|s| s.bytes().any(|b| b.is_ascii_alphabetic()))
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub(super) fn valid_host(host: &str, port: u16, user: &str) -> bool {
    port != 0
        && (domain(host) || host.parse::<IpAddr>().is_ok())
        && (1..=64).contains(&user.len())
        && !user.starts_with('-')
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

pub(super) fn arguments(mode: &str, value: &str) -> Option<String> {
    match mode {
        "domain" if domain(value) => Some(format!("--tls domain --domain {value}")),
        "ip" => Some(format!("--tls ip --ip {}", value.parse::<Ipv4Addr>().ok()?)),
        "sslip" => Some(format!(
            "--tls sslip --ip {}",
            value.parse::<Ipv4Addr>().ok()?
        )),
        _ => None,
    }
}

#[derive(serde::Deserialize)]
struct InstallResult {
    url: String,
    tls: String,
    version: String,
    node_id: String,
    ports: serde_json::Value,
    setup_required: bool,
}

fn result(line: &str) -> Option<InstallResult> {
    serde_json::from_str(line.strip_prefix("SVYAZ_RESULT=")?).ok()
}

fn setup_result(result: InstallResult, address: &str, mode: &str, token: &str) -> Option<String> {
    let url = result.url.strip_suffix('/').unwrap_or(&result.url);
    let host = url.strip_prefix("https://")?;
    let expected = match mode {
        "domain" | "ip" => address.to_owned(),
        "sslip" => format!("{address}.sslip.io"),
        _ => return None,
    };
    if host != expected
        || result.tls != mode
        || result.version.is_empty()
        || result.ports.is_null()
        || !result.setup_required
        || token.len() != 64
        || !token.bytes().all(|b| b.is_ascii_hexdigit())
        || !result.node_id.starts_with("svyaz1")
        || result.node_id.len() != 32
        || !result
            .node_id
            .bytes()
            .skip(6)
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
    {
        return None;
    }
    Some(format!(
        "svyaz-node://setup?url={url}&node_id={}&token={token}",
        result.node_id
    ))
}

// Only constants can reach the WebView progress stream, including for split secrets.
pub(super) fn progress(line: &str) -> Option<&'static str> {
    if line.starts_with("SVYAZ_STAGE=check") {
        Some(crate::language::text("Checking node"))
    } else if line.starts_with("SVYAZ_STAGE=download") {
        Some(crate::language::text("Downloading server"))
    } else if line.starts_with("SVYAZ_STAGE=https") {
        Some(crate::language::text("Configuring HTTPS"))
    } else if line.starts_with("SVYAZ_STAGE=service") {
        Some(crate::language::text("Configuring service and ports"))
    } else if line.starts_with("SVYAZ_STAGE=connect:running:") {
        Some(crate::language::text("Checking node readiness"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_arguments() {
        assert!(valid_host("::1", 22, "root"));
        assert!(valid_host("vps.example.org", 65535, "my-user"));
        assert!(!valid_host("vps.example.org", 0, "root"));
        assert!(!valid_host("192.0.2.1", 22, "user;id"));
        for bad in [
            "-x.org",
            "a..b",
            "x.org;id",
            "a.org\nwhoami",
            "$(id).org",
            "a.org'",
            "1.2.3.999",
            "x.org --ip 1",
        ] {
            assert!(!valid_host(bad, 22, "root"));
            assert!(arguments("domain", bad).is_none());
            assert!(arguments("ip", bad).is_none());
        }
        assert_eq!(
            arguments("domain", "a.example").unwrap(),
            "--tls domain --domain a.example"
        );
        assert_eq!(
            arguments("ip", "192.0.2.1").unwrap(),
            "--tls ip --ip 192.0.2.1"
        );
        assert!(arguments("ip;id", "192.0.2.1").is_none());
        assert!(arguments("domain", "192.0.2.1").is_none());
    }

    #[test]
    fn split_progress_never_forwards_server_text() {
        let mut output = Output::new("192.0.2.1", "ip", &"a".repeat(64));
        let mut stages = Vec::new();
        let payload = r#"SVYAZ_RESULT={"url":"https://192.0.2.1","tls":"ip","version":"1.0.1","node_id":"svyaz1abcdefghijklmnopqrstuvwxyz","ports":{"https":443},"setup_required":true}"#;
        for part in format!("SVYAZ_STAGE=download:password=secret123\n{payload}\r\n")
            .as_bytes()
            .chunks(3)
        {
            output.push(part, |s| stages.push(s));
        }
        let expected = format!("svyaz-node://setup?url=https://192.0.2.1&node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token={}", "a".repeat(64));
        assert_eq!(output.link.as_deref(), Some(expected.as_str()));
        assert_eq!(stages, ["Загрузка сервера"]);
    }

    #[test]
    fn ssh_output() {
        for raw in [
            "password=secret123",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "SVYAZ_STAGE=download:password=secret123",
        ] {
            assert!(!progress(raw).unwrap_or_default().contains("secret123"));
            assert_ne!(progress(raw), Some(raw));
        }
        assert_eq!(
            arguments("sslip", "192.0.2.1").as_deref(),
            Some("--tls sslip --ip 192.0.2.1")
        );
        assert!(arguments("sslip", "192.0.2.999").is_none());
        assert_eq!(
            progress("SVYAZ_STAGE=https:secret"),
            Some("Настройка HTTPS")
        );
    }

    #[test]
    fn install_result_is_bound_to_the_requested_tls_address_and_setup_token() {
        let valid = InstallResult {
            url: "https://192.0.2.1.sslip.io".into(),
            tls: "sslip".into(),
            version: "1.0.1".into(),
            node_id: "svyaz1abcdefghijklmnopqrstuvwxyz".into(),
            ports: serde_json::json!({"https": 443}),
            setup_required: true,
        };
        let token = "a".repeat(64);
        let link = setup_result(valid, "192.0.2.1", "sslip", &token).unwrap();
        assert!(link.starts_with("svyaz-node://setup?url=https://192.0.2.1.sslip.io&node_id="));
        assert!(link.ends_with(&format!("&token={token}")));

        let wrong_host = InstallResult {
            url: "https://attacker.example".into(),
            tls: "sslip".into(),
            version: "1.0.1".into(),
            node_id: "svyaz1abcdefghijklmnopqrstuvwxyz".into(),
            ports: serde_json::json!({"https": 443}),
            setup_required: true,
        };
        assert!(setup_result(wrong_host, "192.0.2.1", "sslip", &token).is_none());
    }
}
