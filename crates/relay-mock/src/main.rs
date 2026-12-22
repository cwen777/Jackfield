use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use relay_mock::{MockServer, Script};

/// Scriptable mock upstream for API Relay.
#[derive(Debug, Parser)]
#[command(
    name = "relay-mock",
    version,
    about = "Scriptable mock upstream for API Relay"
)]
struct Args {
    /// Port to bind on 127.0.0.1 (0 picks a free port).
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Path to a JSON script file; omitted means an empty action queue.
    #[arg(long)]
    script: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let script = match &args.script {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("failed to read script {}", path.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("failed to parse script {}", path.display()))?
        }
        None => Script::default(),
    };
    let server = MockServer::start_on(args.port, script);
    println!("relay-mock listening on {}", server.base_url);
    std::future::pending::<()>().await;
    Ok(())
}
