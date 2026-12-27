mod protocol;

use russh::{client, keys, ChannelMsg};
use std::{
    future::Future,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tauri::{Emitter, State, WebviewWindow};
use tokio::{sync::oneshot, time::timeout};
use zeroize::Zeroizing;

const NETWORK: &str = "Не удалось подключиться по SSH. Проверьте адрес, порт и фаервол VPS.";
const TIMEOUT: &str = "Время ожидания истекло. Проверьте сеть и состояние VPS.";
const INTERRUPTED: &str = "Соединение прервано. Проверьте состояние установки на VPS.";
const INVALID: &str = "Проверьте хост, порт (1–65535), имя пользователя и домен или IPv4 узла.";
const INSTALL: &str = include_str!("../../../../../install.sh");
const STDERR_LIMIT: usize = 4096;
const DETAIL_LIMIT: usize = 1200;

fn push_tail(buffer: &mut Vec<u8>, data: &[u8]) {
    if data.len() >= STDERR_LIMIT {
        buffer.clear();
        buffer.extend_from_slice(&data[data.len() - STDERR_LIMIT..]);
        return;
    }
    let excess = (buffer.len() + data.len()).saturating_sub(STDERR_LIMIT);
    if excess > 0 {
        buffer.drain(..excess);
    }
    buffer.extend_from_slice(data);
}

fn mask_secrets(text: &str) -> String {
    const SETUP: &str = "svyaz-node://setup?";
    const TOKEN: &str = "token=";
    let mut masked = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let setup = rest.find(SETUP);
        let token = rest.find(TOKEN);
        let (index, is_setup) = match (setup, token) {
            (Some(s), Some(t)) if t < s => (t, false),
            (Some(s), _) => (s, true),
            (None, Some(t)) => (t, false),
            (None, None) => {
                masked.push_str(rest);
                break;
            }
        };
        masked.push_str(&rest[..index]);
        if is_setup {
            masked.push_str("[setup-ссылка скрыта]");
            let after = &rest[index..];
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            rest = &after[end..];
        } else {
            masked.push_str("token=[скрыт]");
            let after = &rest[index + TOKEN.len()..];
            let end = after
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | ';'))
                .unwrap_or(after.len());
            rest = &after[end..];
        }
    }
    masked
}

fn sanitize_detail(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => clean.push('\n'),
            '\r' => {}
            '\t' => clean.push(' '),
            ch if ch.is_control() => {}
            ch => clean.push(ch),
        }
    }
    let masked = mask_secrets(&clean);
    let trimmed = masked.trim();
    let count = trimmed.chars().count();
    if count > DETAIL_LIMIT {
        let tail: String = trimmed.chars().skip(count - DETAIL_LIMIT).collect();
        format!("…{}", tail.trim_start())
    } else {
        trimmed.to_string()
    }
}

fn connect_error(error: &russh::Error) -> String {
    use russh::Error as E;
    use std::io::ErrorKind;
    let reason = match error {
        E::IO(err) => match err.kind() {
            ErrorKind::ConnectionRefused => {
                "порт закрыт или SSH-служба не запущена (connection refused)".to_string()
            }
            ErrorKind::TimedOut => "истекло время ожидания TCP-соединения".to_string(),
            ErrorKind::PermissionDenied => "соединение запрещено (permission denied)".to_string(),
            ErrorKind::NetworkUnreachable => "сеть недоступна (network unreachable)".to_string(),
            ErrorKind::HostUnreachable => "хост недоступен (host unreachable)".to_string(),
            ErrorKind::AddrNotAvailable => "адрес недоступен (address not available)".to_string(),
            _ => format!("сетевая ошибка: {err}"),
        },
        E::NoCommonAlgo { kind, .. } => format!("нет общего SSH-алгоритма ({kind:?})"),
        E::UnknownKey => "сервер прислал неизвестный ключ".to_string(),
        E::WrongServerSig => "неверная подпись ключа сервера".to_string(),
        E::ConnectionTimeout => "таймаут SSH-соединения".to_string(),
        E::HUP | E::Disconnect => "сервер закрыл SSH-соединение".to_string(),
        E::Keys(_) => "ошибка ключа или подписи SSH".to_string(),
        E::InvalidConfig(_) => "некорректная конфигурация SSH-клиента".to_string(),
        _ => format!("ошибка SSH: {error}"),
    };
    format!("{NETWORK} Причина: {}.", sanitize_detail(reason.as_bytes()))
}

fn install_error(status: Option<u32>, signal: Option<&str>, stderr: &str) -> String {
    let mut message = String::from(
        "Установка не завершена. Проверьте релиз на GitHub, DNS, порты 80/443 и выпуск HTTPS-сертификата.",
    );
    match status {
        Some(code) => message.push_str(&format!(" Код выхода: {code}.")),
        None => message.push_str(" Код выхода не получен."),
    }
    if let Some(signal) = signal.filter(|value| !value.is_empty()) {
        message.push_str(&format!(" Сигнал: {}.", sanitize_detail(signal.as_bytes())));
    }
    let stderr = sanitize_detail(stderr.as_bytes());
    if !stderr.is_empty() {
        message.push_str(&format!(" Ошибка установщика:\n{stderr}"));
    }
    message
}

#[derive(serde::Deserialize)]
pub struct Target {
    host: String,
    port: u16,
    user: String,
    mode: String,
    address: String,
    #[serde(default, rename = "externalTurn")]
    external_turn: String,
}

impl Target {
    fn validate(&self) -> Result<String, String> {
        if !protocol::valid_host(&self.host, self.port, &self.user) {
            return Err(INVALID.into());
        }
        let mut args =
            protocol::arguments(&self.mode, &self.address).ok_or_else(|| INVALID.to_string())?;
        let relay = self.external_turn.trim();
        if !relay.is_empty() {
            if relay.len() > 320
                || !relay
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".:-?=".contains(&b))
                || !(relay.starts_with("turn:") || relay.starts_with("turns:"))
            {
                return Err("Проверьте адрес TURN. Пароли в URL запрещены.".into());
            }
            args.push_str(&format!(" --external-turn \"{relay}\""));
        }
        Ok(args)
    }
}

struct HostKey {
    observed: Arc<OnceLock<String>>,
    expected: Option<String>,
}

impl client::Handler for HostKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key
            .public_key()
            .fingerprint(keys::HashAlg::Sha256)
            .to_string();
        // The probe always rejects the handshake. Re-check on every rekey, too.
        let accepted = self.expected.as_ref() == Some(&fingerprint);
        let _ = self.observed.set(fingerprint);
        Ok(accepted)
    }
}

#[derive(Default)]
pub struct Jobs(Mutex<Option<(String, oneshot::Sender<()>)>>);

#[tauri::command]
pub async fn ssh_cancel(jobs: State<'_, Jobs>, id: String) -> Result<(), String> {
    let mut slot = jobs.0.lock().map_err(|_| INTERRUPTED)?;
    if slot.as_ref().is_some_and(|(active, _)| active == &id) {
        if let Some((_, sender)) = slot.take() {
            let _ = sender.send(());
        }
    }
    Ok(())
}

async fn run(
    jobs: &Jobs,
    id: String,
    work: impl Future<Output = Result<String, String>> + Send + 'static,
) -> Result<String, String> {
    let (tx, rx) = oneshot::channel();
    {
        let mut slot = jobs.0.lock().map_err(|_| INTERRUPTED)?;
        if slot.is_some() {
            return Err("Установка уже выполняется".into());
        }
        *slot = Some((id.clone(), tx));
    }
    let result = super::blocking(move || tauri::async_runtime::block_on(async {
        tokio::select! {
            _ = rx => Err("Операция отменена. Уже выполненные изменения на VPS сохраняются.".into()),
            result = timeout(Duration::from_secs(900), work) => result.map_err(|_| TIMEOUT)?,
        }
    })).await;
    let mut slot = jobs.0.lock().map_err(|_| INTERRUPTED)?;
    if slot.as_ref().is_some_and(|(active, _)| active == &id) {
        *slot = None;
    }
    result
}

async fn connect(target: &Target, key: HostKey) -> Result<client::Handle<HostKey>, String> {
    let config = client::Config {
        keepalive_interval: Some(Duration::from_secs(15)),
        ..Default::default()
    };
    timeout(
        Duration::from_secs(20),
        client::connect(Arc::new(config), (target.host.as_str(), target.port), key),
    )
    .await
    .map_err(|_| TIMEOUT)?
    .map_err(|error| connect_error(&error))
}

#[tauri::command]
pub async fn ssh_probe(
    jobs: State<'_, Jobs>,
    id: String,
    target: Target,
) -> Result<String, String> {
    target.validate()?;
    run(&jobs, id, async move {
        let observed = Arc::new(OnceLock::new());
        let result = connect(
            &target,
            HostKey {
                observed: observed.clone(),
                expected: None,
            },
        )
        .await;
        observed
            .get()
            .cloned()
            .ok_or_else(|| result.err().unwrap_or_else(|| NETWORK.into()))
    })
    .await
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallCredentials {
    private_key: bool,
    secret: String,
    setup_token: String,
}

#[tauri::command]
pub async fn ssh_install(
    window: WebviewWindow,
    jobs: State<'_, Jobs>,
    id: String,
    target: Target,
    fingerprint: String,
    credentials: InstallCredentials,
) -> Result<String, String> {
    let private_key = credentials.private_key;
    let secret = Zeroizing::new(credentials.secret);
    let setup_token = Zeroizing::new(credentials.setup_token);
    let args = target.validate()?;
    if secret.is_empty() || secret.len() > 65536 {
        return Err("Введите пароль или ключ до 64 КиБ".into());
    }
    if setup_token.len() != 64 || !setup_token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    let report = {
        let id = id.clone();
        move |stage: &'static str| {
            let _ = window.emit("ssh-progress", (&id, stage));
        }
    };
    run(&jobs, id, async move {
        let observed = Arc::new(OnceLock::new());
        let key = HostKey {
            observed: observed.clone(),
            expected: Some(fingerprint.clone()),
        };
        let mut session = connect(&target, key).await.map_err(|e| {
            if observed.get().is_some_and(|v| v != &fingerprint) {
                "Ключ SSH изменился! Проверьте VPS и получите отпечаток заново.".into()
            } else {
                e
            }
        })?;
        report("Вход по SSH");
        timeout(
            Duration::from_secs(30),
            authenticate(&mut session, &target.user, private_key, secret),
        )
        .await
        .map_err(|_| TIMEOUT)??;
        report("Проверка ОС, прав, curl, места и доступа к GitHub");
        let sudo = timeout(Duration::from_secs(35), preflight(&session))
            .await
            .map_err(|_| TIMEOUT)??;
        report("Запуск install.sh");
        install(
            &session,
            sudo,
            &args,
            &target.address,
            &target.mode,
            &setup_token,
            report,
        )
        .await
    })
    .await
}

async fn preflight(session: &client::Handle<HostKey>) -> Result<&'static str, String> {
    let mut check = session
        .channel_open_session()
        .await
        .map_err(|_| INTERRUPTED)?;
    check.exec(true, PREFLIGHT).await.map_err(|_| INTERRUPTED)?;
    while let Some(msg) = check.wait().await {
        if let ChannelMsg::ExitStatus { exit_status } = msg {
            return match exit_status {
                0 => Ok(""),
                10 => Ok("sudo -n "),
                11 => Err("Нужен Ubuntu или Debian с systemd".into()),
                12 => Err("Нужен root или sudo без запроса пароля".into()),
                13 => Err("На VPS нет curl. Установите пакет curl.".into()),
                14 => Err("Нужно не менее 1 ГБ свободного места в /var".into()),
                15 => Err("VPS не может подключиться к github.com".into()),
                _ => Err(INTERRUPTED.into()),
            };
        }
    }
    Err(INTERRUPTED.into())
}

async fn install(
    session: &client::Handle<HostKey>,
    sudo: &str,
    args: &str,
    address: &str,
    mode: &str,
    setup_token: &str,
    report: impl Fn(&'static str),
) -> Result<String, String> {
    let mut channel = session
        .channel_open_session()
        .await
        .map_err(|_| INTERRUPTED)?;
    let script = INSTALL.replace("\r\n", "\n");
    // Keep stdin open as a cancellation signal. On EOF terminate the whole
    // installer process group, including an active curl/apt subprocess.
    let command = format!(
        r#"{sudo}bash -c '
LC_ALL=C IFS= read -r -N {} script || exit 1
IFS= read -r setup_token || exit 1
SVYAZ_SSH_INSTALL=1 setsid timeout 900 bash /dev/fd/3 {args} --setup-stdin --auto-update 3<<<"$script" <<<"$setup_token" &
pid=$!
while kill -0 "$pid" 2>/dev/null; do
  read -r -t 1 || {{ [ $? -gt 128 ] && continue; kill -TERM -- "-$pid"; break; }}
done
wait "$pid"'"#,
        script.len()
    );
    channel.exec(true, command).await.map_err(|_| INTERRUPTED)?;
    channel
        .data(script.as_bytes())
        .await
        .map_err(|_| INTERRUPTED)?;
    channel
        .data(format!("{setup_token}\n").as_bytes())
        .await
        .map_err(|_| INTERRUPTED)?;
    let mut output = protocol::Output::new(address, mode, setup_token);
    let mut stderr = Vec::new();
    let mut status = None;
    let mut signal = None;
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => output.push(&data, &report),
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                push_tail(&mut stderr, &data);
            }
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::ExitSignal {
                signal_name,
                error_message,
                ..
            } => {
                let name = format!("{signal_name:?}");
                let detail = sanitize_detail(error_message.as_bytes());
                signal = Some(if detail.is_empty() {
                    name
                } else {
                    format!("{name}: {detail}")
                });
            }
            _ => (),
        }
    }
    let stderr = sanitize_detail(&stderr).replace(setup_token, "[скрыт]");
    if status != Some(0) || signal.is_some() {
        for (marker, hint) in [
            (
                "TCP 443 занят",
                "Порт 443 занят. Выберите proxy-only на VPS и подключите существующий прокси.",
            ),
            (
                "UDP 357",
                "Освободите UDP 3578/3579 на VPS и разрешите их в сетевом экране хостера.",
            ),
            ("Мало места", "Освободите место в /var на VPS."),
            (
                "Недоступен подписанный релиз",
                "Проверьте доступ VPS к GitHub Releases и наличие подписанного релиза.",
            ),
        ] {
            if stderr.contains(marker) {
                return Err(hint.into());
            }
        }
        return Err(install_error(status, signal.as_deref(), &stderr));
    }
    output.link.ok_or_else(|| "Нет ссылки для этого адреса. Проверьте узел и выполните svyaz-server --print-setup на VPS.".into())
}

const PREFLIGHT: &str = r#"
test -r /etc/os-release && test -d /run/systemd/system || exit 11
. /etc/os-release
case "$ID" in debian|ubuntu) ;; *) exit 11;; esac
status=0
if [ "$(id -u)" != 0 ]; then sudo -n true || exit 12; status=10; fi
command -v curl >/dev/null || exit 13
[ "$(df -Pk /var | awk 'END {print $4}')" -ge 1048576 ] || exit 14
curl -fsSL --max-time 15 -o /dev/null https://github.com/ || exit 15
exit "$status""#;

async fn authenticate(
    session: &mut client::Handle<HostKey>,
    user: &str,
    private_key: bool,
    secret: Zeroizing<String>,
) -> Result<(), String> {
    let auth = if private_key {
        let key = keys::decode_secret_key(&secret, None)
            .map_err(|_| "Нужен корректный приватный ключ без парольной фразы")?;
        let hash = session
            .best_supported_rsa_hash()
            .await
            .map_err(|_| INTERRUPTED)?
            .flatten();
        session
            .authenticate_publickey(user, keys::PrivateKeyWithHashAlg::new(Arc::new(key), hash))
            .await
    } else {
        session.authenticate_password(user, secret.as_str()).await
    };
    if !auth.is_ok_and(|r| r.success()) {
        return Err("Вход отклонён. Проверьте пользователя, пароль или ключ SSH.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use client::Handler;

    #[tokio::test]
    async fn probe_rejects_unknown_key_and_only_confirmed_key_is_accepted() {
        let key = |n| {
            keys::PublicKeyOrCertificate::from(keys::PublicKey::new(
                keys::ssh_key::public::Ed25519PublicKey([n; 32]).into(),
                "",
            ))
        };
        let mut handler = HostKey {
            observed: Arc::default(),
            expected: None,
        };
        assert!(!handler.check_server_key(&key(1)).await.unwrap());
        let observed = handler.observed.get().unwrap();
        assert!(observed.starts_with("SHA256:"));
        handler.expected = Some(observed.clone());
        assert!(handler.check_server_key(&key(1)).await.unwrap());
        assert!(!handler.check_server_key(&key(2)).await.unwrap());
    }

    #[test]
    fn stderr_tail_is_bounded_and_secrets_are_masked() {
        let mut tail = Vec::new();
        push_tail(&mut tail, &vec![b'a'; STDERR_LIMIT + 10]);
        assert_eq!(tail.len(), STDERR_LIMIT);
        assert!(tail.iter().all(|byte| *byte == b'a'));
        push_tail(&mut tail, b"tail");
        assert_eq!(tail.len(), STDERR_LIMIT);
        assert!(tail.ends_with(b"tail"));

        let raw = "\x1b[31mboom\x07\r\n token=secret123 &x=1\nСсылка: svyaz-node://setup?url=https%3A%2F%2Fnode.example&node_id=svyaz1abc&token=secret456\nlast\n";
        let clean = sanitize_detail(raw.as_bytes());
        assert!(!clean.contains("secret123"));
        assert!(!clean.contains("secret456"));
        assert!(!clean.contains('\x1b'));
        assert!(!clean.contains('\x07'));
        assert!(clean.contains("boom"));
        assert!(clean.contains("token=[скрыт]"));
        assert!(clean.contains("[setup-ссылка скрыта]"));
        assert!(clean.contains("last"));
    }

    #[test]
    fn install_error_reports_status_signal_and_sanitized_stderr() {
        let message = install_error(Some(1), Some("SIGTERM"), "token=secret\nline");
        assert!(message.contains("Код выхода: 1"));
        assert!(message.contains("Сигнал: SIGTERM"));
        assert!(message.contains("line"));
        assert!(!message.contains("secret"));
        assert!(install_error(Some(0), None, "warning").contains("Код выхода: 0"));
    }

    #[test]
    fn connect_error_is_brief_and_never_a_bare_network_message() {
        let refused = russh::Error::IO(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "connection refused",
        ));
        let message = connect_error(&refused);
        assert!(message.starts_with(NETWORK));
        assert!(message.contains("connection refused"));
        assert!(!message.contains("password"));
    }
}
