use anyhow::Result;
use messeger_server::ServerConfig;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_target(false)
        .with_level(true)
        .with_ansi(true)
        .init();

    let config = ServerConfig::from_env();
    messeger_server::run(config).await
}
