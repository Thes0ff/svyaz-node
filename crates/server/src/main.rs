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
use messeger_shared::{now_ms, SERVER_VERSION};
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
    pair: Option<(String, String, bool)>,
}

mod release;

fn main() -> Result<()> {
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
            "Нет ключа узла"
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
                let action = args.next().context("Укажите действие")?;
                let value = if action == "list" {
                    String::new()
                } else {
                    args.next().context("Укажите URL или ID")?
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
                bail!("неизвестный аргумент `{other}` — см. `svyaz-server --help`");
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
        .with_context(|| format!("некорректный порт `{raw}` (ожидается 1–65535)"))
}

fn print_help() {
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
    println!("Сервер «Связь» {SERVER_VERSION}");
    println!("  каталог данных: {}", config.data_dir.display());
    println!("  Node ID       : {}", node.node_id());
    println!("  Отпечаток     : {}", node.fingerprint());
    match setup::issue_token(&db, now_ms()) {
        Ok(Some(token)) => {
            let base_url = setup::resolve_base_url(config);
            let link = setup::setup_link(&base_url, &node.node_id(), &token);
            if let Err(error) = setup::refresh_setup_info_file(config, &node, Some(token.as_str()))
            {
                eprintln!("Не удалось записать --setup-info-file: {error}");
            }
            let hint = setup::banner_hint(config, &base_url);
            setup::print_banner(&config.node_name, &node, &base_url, &link, hint);
        }
        Ok(None) => {
            if let Err(error) = setup::refresh_setup_info_file(config, &node, None) {
                eprintln!("Не удалось записать --setup-info-file: {error}");
            }
            println!("{}", setup::already_setup_message());
        }
        Err(error) => println!("{}", setup::token_error_message(&error)),
    }
    Ok(())
}
