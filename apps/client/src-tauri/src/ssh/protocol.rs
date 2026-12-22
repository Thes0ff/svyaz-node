use std::net::{IpAddr, Ipv4Addr};
use zeroize::{Zeroize, Zeroizing};

#[derive(Default)]
pub(super) struct Output {
    line: Zeroizing<Vec<u8>>,
    pub link: Option<String>,
}

impl Output {
    // SSH frames can split anywhere, even in the middle of a UTF-8 character.
    pub fn push(&mut self, data: &[u8], address: &str, mut report: impl FnMut(&'static str)) {
        for &byte in data {
            if byte == b'\n' {
                if let Ok(text) = std::str::from_utf8(&self.line) {
                    if let Some(stage) = progress(text) {
                        report(stage);
                    }
                    if let Some(link) = setup(text, address) {
                        self.link = Some(link.to_owned());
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
        "domain" if domain(value) => Some(format!("--domain {value}")),
        "ip" => Some(format!("--ip {}", value.parse::<Ipv4Addr>().ok()?)),
        _ => None,
    }
}

// Match the exact setup_link format emitted by svyaz-server. Never follow a
// different origin supplied by an SSH banner or by installer output.
pub(super) fn setup<'a>(line: &'a str, address: &str) -> Option<&'a str> {
    let link = line
        .split_whitespace()
        .find(|s| s.starts_with("svyaz-node://setup?"))?;
    let rest = link.strip_prefix(&format!(
        "svyaz-node://setup?url=https%3A%2F%2F{address}&node_id=svyaz1"
    ))?;
    let (id, token) = rest.split_once("&token=")?;
    (id.len() == 26
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        && (8..=256).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b)))
    .then_some(link)
}

// Only constants can reach the WebView progress stream, including for split secrets.
pub(super) fn progress(line: &str) -> Option<&'static str> {
    if line.starts_with("Скачиваю svyaz-server") {
        Some("Загрузка сервера")
    } else if line.starts_with("Внешний IP для SFU/TURN") {
        Some("Настройка службы и портов")
    } else if line.starts_with("Ручное обновление:") {
        Some("Настройка HTTPS")
    } else if line.starts_with("Выпускаю сертификат") {
        Some("Выпуск сертификата Let's Encrypt")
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
            "--domain a.example"
        );
        assert_eq!(arguments("ip", "192.0.2.1").unwrap(), "--ip 192.0.2.1");
        assert!(arguments("ip;id", "192.0.2.1").is_none());
        assert!(arguments("domain", "192.0.2.1").is_none());
    }

    #[test]
    fn split_progress_never_forwards_server_text() {
        let link = "svyaz-node://setup?url=https%3A%2F%2F192.0.2.1&node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token=secret123";
        let mut output = Output::default();
        let mut stages = Vec::new();
        for part in format!("Скачиваю svyaz-server secret123\n Ссылка   : {link}\r\n")
            .as_bytes()
            .chunks(3)
        {
            output.push(part, "192.0.2.1", |s| stages.push(s));
        }
        assert_eq!(output.link.as_deref(), Some(link));
        assert_eq!(stages, ["Загрузка сервера"]);
    }

    #[test]
    fn ssh_output() {
        let link = "svyaz-node://setup?url=https%3A%2F%2Fnode.example&node_id=svyaz1abcdefghijklmnopqrstuvwxyz&token=secret123";
        assert_eq!(
            setup(&format!(" Ссылка   : {link}\r\n"), "node.example"),
            Some(link)
        );
        assert_eq!(setup(link, "other.example"), None);
        assert_eq!(
            setup(
                "svyaz-node://setup?url=https://node.example",
                "node.example"
            ),
            None
        );
        for raw in [
            link,
            "password=secret123",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "Скачиваю svyaz-server secret123",
        ] {
            assert!(!progress(raw).unwrap_or_default().contains("secret123"));
            assert_ne!(progress(raw), Some(raw));
        }
    }
}
