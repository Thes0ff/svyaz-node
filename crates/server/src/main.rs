//! `svyaz-server` — the Svyaz node binary.
//!
//! Zero-config start: on an empty node the server creates its permanent
//! `Ed25519` identity, issues a one-time administrator token and prints the
//! `svyaz-node://setup?...` link with a QR code straight into the terminal.
//!
//! ```text
//! svyaz-server                       start the node (default)
//! svyaz-server --print-setup         reprint / rotate the setup link
//! svyaz-server --data-dir <PATH>     use another data directory
//! ```

use anyhow::{bail, Context, Result};
use messeger_server::db::Db;
use messeger_server::node::NodeIdentity;
use messeger_server::{setup, ServerConfig};
use messeger_shared::SERVER_VERSION;
use std::path::PathBuf;

/// Parsed command line.
#[derive(Debug, Default)]
struct Cli {
    bridge_upstream_url: Option<String>,
    data_dir: Option<PathBuf>,
    bind_host: Option<String>,
    port: Option<u16>,
    setup_info_file: Option<PathBuf>,
    print_setup: bool,
    setup_stdin: bool,
    pair: Option<(String, String, bool)>,
}

mod release;

fn main() -> Result<()> {
    if std::env::args().skip(1).eq(["developer-feedback-keygen"]) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        eprintln!(
            "{}",
            local(
                "Не публикуйте приватный ключ и не добавляйте его в Git!",
                "Keep the private key secret. Never commit it!"
            )
        );
        let (secret, public) =
            messeger_crypto::developer_feedback::generate_developer_feedback_keypair();
        let private = zeroize::Zeroizing::new(STANDARD.encode(secret.as_slice()));
        println!("public_key_b64={}", STANDARD.encode(public));
        println!("private_key_b64={}", private.as_str());
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("diagnose-ports") {
        return diagnose_ports();
    }
    if let Some(output) = messeger_server::perk::cli(std::env::args().skip(1))? {
        println!("{output}");
        return Ok(());
    }
    if release::cli(std::env::args().skip(1))? {
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_target(false)
        .with_level(true)
        .with_ansi(true)
        .init();

    if messeger_server::community::cli(std::env::args().skip(1))? {
        return Ok(());
    }
    let Some(cli) = parse_args()? else {
        return Ok(());
    };
    let mut config = ServerConfig::from_env().map_err(|error| anyhow::anyhow!(error))?;
    config.setup_stdin = cli.setup_stdin;
    if let Some(url) = cli.bridge_upstream_url {
        config.bridge.bridge_upstream_url = Some(url);
        config.bridge.bridge_client_enabled = true;
    }
    if let Some(dir) = cli.data_dir {
        config.data_dir = dir;
    }
    if let Some(bind) = cli.bind_host {
        config.bind = bind;
    }
    if let Some(port) = cli.port {
        config.port = port;
    }
    if let Some(path) = cli.setup_info_file {
        config.setup_info_file = Some(path);
    }
    if let Some((action, value, machine)) = cli.pair {
        let mut db = rusqlite::Connection::open_with_flags(
            config.data_dir.join("server.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        anyhow::ensure!(
            config.data_dir.join("node_identity.key").is_file(),
            "{}",
            local("Нет ключа узла", "Missing node key")
        );
        let node = NodeIdentity::load_or_create(&config.data_dir)?;
        let output = messeger_server::api::pairing::operate(&mut db, &node, &action, &value)?;
        if !machine && action == "create" {
            if let Some(qr) = messeger_server::node::render_qr_terminal(&output.to_string()) {
                println!("{qr}")
            }
        }
        if !machine && action == "list" {
            println!("{}", serde_json::to_string_pretty(&output)?)
        } else {
            println!("{output}")
        }
        return Ok(());
    }
    if cli.print_setup {
        // Reprint (and rotate) the first-run link, then exit: a running service
        // already owns the ports, and the rotated token in SQLite is the one the
        // client must use.
        return print_setup(&config);
    }
    let runtime = tokio::runtime::Runtime::new().context("start tokio runtime")?;
    runtime.block_on(messeger_server::run(config))
}

/// `None` when `--help`/`--version` already answered and the process is done.
fn parse_args() -> Result<Option<Cli>> {
    let mut cli = Cli::default();
    let mut args = std::env::args().skip(1).collect::<Vec<_>>().into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lan-pair" | "--lan-pair-json" => {
                let action = args
                    .next()
                    .context(local("Укажите действие", "Specify an action"))?;
                let value = if action == "list" {
                    String::new()
                } else {
                    args.next()
                        .context(local("Укажите URL или ID", "Specify a URL or ID"))?
                };
                cli.pair = Some((action, value, arg == "--lan-pair-json"));
            }
            "--data-dir" => {
                let value = args
                    .next()
                    .context("--data-dir requires a path: --data-dir <PATH>")?;
                cli.data_dir = Some(PathBuf::from(value));
            }
            "--bind-host" | "--bind" => {
                let value = args
                    .next()
                    .context("--bind-host requires an address: --bind-host 0.0.0.0")?;
                cli.bind_host = Some(value);
            }
            "--bridge-upstream-url" => {
                cli.bridge_upstream_url = Some(
                    args.next()
                        .context("--bridge-upstream-url requires a URL")?,
                );
            }
            "--port" => {
                let value = args
                    .next()
                    .context("--port requires a number: --port 8088")?;
                cli.port = Some(parse_port(&value)?);
            }
            "--setup-info-file" => {
                let value = args
                    .next()
                    .context("--setup-info-file requires a path: --setup-info-file <PATH>")?;
                cli.setup_info_file = Some(PathBuf::from(value));
            }
            "--print-setup" => cli.print_setup = true,
            "--setup-stdin" => cli.setup_stdin = true,
            "--help" | "-h" => {
                print_help();
                return Ok(None);
            }
            "--version" | "-V" => {
                println!("svyaz-server {SERVER_VERSION}");
                return Ok(None);
            }
            other => {
                if let Some(value) = other.strip_prefix("--data-dir=") {
                    if !value.is_empty() {
                        cli.data_dir = Some(PathBuf::from(value));
                        continue;
                    }
                }
                if let Some(value) = other
                    .strip_prefix("--bind-host=")
                    .or_else(|| other.strip_prefix("--bind="))
                {
                    if !value.is_empty() {
                        cli.bind_host = Some(value.to_string());
                        continue;
                    }
                }
                if let Some(value) = other.strip_prefix("--port=") {
                    cli.port = Some(parse_port(value)?);
                    continue;
                }
                if let Some(value) = other.strip_prefix("--setup-info-file=") {
                    if !value.is_empty() {
                        cli.setup_info_file = Some(PathBuf::from(value));
                        continue;
                    }
                }
                bail!(
                    "{} `{other}` — svyaz-server --help",
                    local("неизвестный аргумент", "unknown argument")
                );
            }
        }
    }
    Ok(Some(cli))
}

fn parse_port(raw: &str) -> Result<u16> {
    raw.trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .with_context(|| {
            format!(
                "{} `{raw}` (1–65535)",
                local("некорректный порт", "invalid port")
            )
        })
}

fn local(ru: &'static str, en: &'static str) -> &'static str {
    if setup::language_is_russian() {
        ru
    } else {
        en
    }
}

fn print_help() {
    if !setup::language_is_russian() {
        println!(
            "svyaz-server {SERVER_VERSION} — Svyaz node

Usage: svyaz-server [options]
  --lan-pair create http://IP:PORT | list | approve ID | reject ID | revoke ID
  --print-setup                 Print or regenerate the setup link and QR code
  --data-dir <PATH>             Data directory (default ./svyaz-data)
  --bind-host <ADDR>            Listen address (default 0.0.0.0)
  --port <PORT>                 HTTP/API port (default 8088)
  --bridge-upstream-url <URL>   Bridge HTTPS address
  --setup-info-file <PATH>      Write first-run state as JSON
  --setup-stdin                 Read 32 random bytes as hex from stdin
  --version                     Print server version
  --help                        Show help
  perk-keygen --out PATH
  perk-issue --key PATH --tier spark|beacon|architect [--subject USER_ID] [--days N] [--id ID]
  release-keygen --out PATH
  release-sign (--key-env NAME | --key PATH) --file PATH --out PATH
  release-verify --file PATH --sig PATH
  diagnose-ports                List local listeners (Linux) as JSON
  developer-feedback-keygen     Print a new X25519 key pair (contains a secret)

Environment: SVYAZ_LANG=en|ru, SVYAZ_DATA_DIR, SVYAZ_BIND, SVYAZ_BIND_ADDR, SVYAZ_PORT,
  SVYAZ_PUBLIC_URL, SVYAZ_NODE_NAME, SVYAZ_REGISTRATION_MODE=invite_only|open,
  SVYAZ_ANNOUNCEMENTS_ENABLED=0|1, SVYAZ_FEDERATION_MODE=off|allowlist|open,
  SVYAZ_UPNP_ENABLED=0|1

On first start the server creates a node key and prints a svyaz-node://setup?… link and QR code."
        );
        return;
    }
    println!(
        "svyaz-server {SERVER_VERSION} — узел «Связь»\n\
         \n\
         Использование:\n\
         \x20 svyaz-server --lan-pair create http://IP:порт | list | approve ID | reject ID | revoke ID\n\
         \x20 svyaz-server                     запустить узел\n\
         \x20 svyaz-server --print-setup       вывести (или перегенерировать) ссылку\n\
         \x20                               настройки и QR-код\n\
         \x20 svyaz-server --data-dir <PATH>   каталог данных (по умолчанию ./svyaz-data)\n\
         \x20 svyaz-server --bind-host <ADDR>  адрес прослушивания (по умолчанию 0.0.0.0)\n\
         \x20 svyaz-server --port <PORT>       порт HTTP/API (по умолчанию 8088)\n\
         \x20 svyaz-server --bridge-upstream-url <URL>  HTTPS-адрес моста\n\
         \x20 svyaz-server --setup-info-file <PATH>\n\
         \x20                               писать состояние первого запуска в JSON\n\
         \x20 svyaz-server perk-keygen --out PATH\n\
         \x20 svyaz-server perk-issue --key PATH --tier spark|beacon|architect [--subject USER_ID] [--days N] [--id ID]\n\
         \x20 svyaz-server release-keygen --out PATH\n\
         \x20 svyaz-server release-sign (--key-env NAME | --key PATH) --file PATH --out PATH\n\
         \x20 svyaz-server diagnose-ports        локальные слушатели (Linux), JSON\n\
         \x20 svyaz-server developer-feedback-keygen  вывести пару X25519 (содержит секрет)\n\
         \x20 --setup-stdin                     32 случайных байта в hex через stdin\n\
         \x20 svyaz-server release-verify --file PATH --sig PATH\n\
         \x20 svyaz-server --version           версия сервера\n\
         \x20 svyaz-server --help              эта справка\n\
         \n\
         Переменные окружения (основные):\n\
         \x20 SVYAZ_DATA_DIR, SVYAZ_BIND, SVYAZ_BIND_ADDR, SVYAZ_PORT,\n\
         \x20 SVYAZ_PUBLIC_URL, SVYAZ_NODE_NAME,\n\
         \x20 SVYAZ_REGISTRATION_MODE=invite_only|open,\n\
         \x20 SVYAZ_ANNOUNCEMENTS_ENABLED=0|1,\n\
         \x20 SVYAZ_FEDERATION_MODE=off|allowlist|open,\n\
         \x20 SVYAZ_UPNP_ENABLED=0|1\n\
         \n\
         Первый запуск создаёт ключ узла, печатает ссылку настройки\n\
         svyaz-node://setup?… и QR-код для приложения «Связь»."
    );
}

/// `--print-setup`: open the data directory directly (no listeners, no
/// background tasks) and print a fresh setup link.
fn print_setup(config: &ServerConfig) -> Result<()> {
    std::fs::create_dir_all(&config.data_dir)
        .with_context(|| format!("create data dir {}", config.data_dir.display()))?;
    let db = Db::open(config.data_dir.join("server.db")).context("open server sqlite database")?;
    let node = NodeIdentity::load_or_create(&config.data_dir).context("load node identity")?;
    let ru = setup::language_is_russian();
    if ru {
        println!("Сервер «Связь» {SERVER_VERSION}");
        println!("  каталог данных: {}", config.data_dir.display());
        println!("  Отпечаток     : {}", node.fingerprint());
    } else {
        println!("Svyaz server {SERVER_VERSION}");
        println!("  Data directory: {}", config.data_dir.display());
        println!("  Fingerprint   : {}", node.fingerprint());
    }
    println!("  Node ID       : {}", node.node_id());
    match setup::issue_configured(&db, config) {
        Ok(Some(token)) => {
            if config.setup_stdin || std::env::var_os("SVYAZ_SETUP_TOKEN_FILE").is_some() {
                return Ok(());
            }
            let base_url = setup::resolve_base_url(config);
            let link = setup::setup_link(&base_url, &node.node_id(), &token);
            if let Err(error) = setup::refresh_setup_info_file(config, &node, Some(token.as_str()))
            {
                if ru {
                    eprintln!("Не удалось записать --setup-info-file: {error}");
                } else {
                    eprintln!("Could not write --setup-info-file: {error}");
                }
            }
            let hint = setup::banner_hint(config, &base_url);
            setup::print_banner(&config.node_name, &node, &base_url, &link, hint);
        }
        Ok(None) => {
            if let Err(error) = setup::refresh_setup_info_file(config, &node, None) {
                if ru {
                    eprintln!("Не удалось записать --setup-info-file: {error}");
                } else {
                    eprintln!("Could not write --setup-info-file: {error}");
                }
            }
            println!("{}", setup::already_setup_message());
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn diagnose_ports() -> Result<()> {
    let mut ports = Vec::new();
    for (transport, port) in [("tcp", 80), ("tcp", 443), ("udp", 3578), ("udp", 3579)] {
        #[cfg(not(target_os = "linux"))]
        let local = "unknown";
        #[cfg(target_os = "linux")]
        let mut local = "unknown";
        #[cfg(target_os = "linux")]
        if let Ok(out) = std::process::Command::new("ss")
            .args([
                if transport == "tcp" { "-Hltn" } else { "-Hlun" },
                &format!("sport = :{port}"),
            ])
            .output()
        {
            if out.status.success() {
                local = if out.stdout.is_empty() {
                    "absent"
                } else {
                    "listening"
                };
            }
        }
        ports.push(serde_json::json!({"transport":transport,"port":port,"local":local,"external":"unknown"}));
    }
    println!("{}", serde_json::json!({"schema":1,"ports":ports}));
    Ok(())
}
