use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};
use relay_core::admin::AdminService;
use relay_core::secrets::{KeyringSecretBox, MemorySecretBox, SecretBox};
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use tokio::net::TcpListener;

/// Jackfield headless API relay server.
#[derive(Debug, Parser)]
#[command(name = "relay", version, about = "Jackfield headless API relay server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the relay server.
    Serve(ServeArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Directory for the SQLite database and runtime data.
    #[arg(long)]
    data_dir: PathBuf,
    /// Address to bind the HTTP server to (overrides settings.server.bind).
    #[arg(long)]
    bind: Option<SocketAddr>,
    /// File containing the admin token (defaults to <data-dir>/admin-token.txt).
    #[arg(long)]
    admin_token_file: Option<PathBuf>,
}

fn choose_secret_box() -> Arc<dyn SecretBox> {
    if std::env::var("RELAY_MEMORY_SECRET").as_deref() == Ok("1") {
        Arc::new(MemorySecretBox::new())
    } else {
        Arc::new(KeyringSecretBox::new())
    }
}

async fn run_serve(args: ServeArgs) -> Result<(), String> {
    let mut cfg = CoreConfig::new(&args.data_dir, choose_secret_box());
    if let Some(path) = args.admin_token_file {
        cfg = cfg.with_admin_token_file(path);
    }
    let core = Arc::new(
        RelayCore::open(cfg)
            .await
            .map_err(|err| format!("failed to open core: {err}"))?,
    );
    let admin = AdminService::new(core.clone());
    admin
        .ensure_admin_token()
        .await
        .map_err(|err| format!("failed to ensure admin token: {err}"))?;

    let bind = match args.bind {
        Some(bind) => bind,
        None => core
            .config()
            .settings
            .bind
            .parse::<SocketAddr>()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 8402))),
    };
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| format!("failed to bind {bind}: {err}"))?;
    let addr = listener
        .local_addr()
        .map_err(|err| format!("failed to read listener address: {err}"))?;
    let router = build_router(core.clone(), HttpCfg::default());
    println!("listening on http://{addr}");
    println!("admin token file: {}", core.admin_token_file().display());
    let _ = std::io::stdout().flush();

    let shutdown = core.shutdown_token();
    let mut serve_task = tokio::spawn(async move { serve(listener, router, shutdown).await });

    tokio::select! {
        joined = &mut serve_task => {
            let result = joined
                .map_err(|err| format!("server task failed: {err}"))
                .and_then(|res| res.map_err(|err| format!("server error: {err}")));
            core.shutdown().await;
            result
        }
        ctrl = tokio::signal::ctrl_c() => {
            if let Err(err) = ctrl {
                eprintln!("failed to listen for ctrl-c: {err}");
            }
            core.shutdown_token().cancel();
            let _ = tokio::time::timeout(Duration::from_secs(3), &mut serve_task).await;
            core.shutdown().await;
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => match run_serve(args).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("relay serve failed: {err}");
                ExitCode::FAILURE
            }
        },
    }
}
