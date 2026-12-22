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

#[derive(serde::Deserialize)]
pub struct Target {
    host: String,
    port: u16,
    user: String,
    mode: String,
    address: String,
}

impl Target {
    fn validate(&self) -> Result<String, String> {
        if !protocol::valid_host(&self.host, self.port, &self.user) {
            return Err(INVALID.into());
        }
        protocol::arguments(&self.mode, &self.address).ok_or_else(|| INVALID.into())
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
    .map_err(|_| NETWORK.into())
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

#[tauri::command]
pub async fn ssh_install(
    window: WebviewWindow,
    jobs: State<'_, Jobs>,
    id: String,
    target: Target,
    fingerprint: String,
    private_key: bool,
    secret: String,
) -> Result<String, String> {
    let secret = Zeroizing::new(secret);
    let args = target.validate()?;
    if secret.is_empty() || secret.len() > 65536 {
        return Err("Введите пароль или ключ до 64 КиБ".into());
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
        install(&session, sudo, &args, &target.address, report).await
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
SVYAZ_SSH_INSTALL=1 setsid timeout 900 bash -s -- {args} <<<"$script" &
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
    let mut output = protocol::Output::default();
    let mut status = None;
    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => output.push(&data, address, &report),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            _ => (),
        }
    }
    if status != Some(0) {
        return Err("Установка не завершена. Проверьте релиз на GitHub, DNS, порты 80/443 и выпуск HTTPS-сертификата.".into());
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
}
