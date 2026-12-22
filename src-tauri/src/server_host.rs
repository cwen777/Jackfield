use std::net::SocketAddr;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use relay_core::admin::AdminService;
use relay_core::secrets::{KeyringSecretBox, MemorySecretBox, SecretBox};
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::{DesktopState, DEFAULT_BIND};

/// Handle to the background desktop server task.
pub struct ServerHandle {
    pub shutdown: CancellationToken,
    pub join: JoinHandle<()>,
}

impl ServerHandle {
    /// Cancel the server task and wait for graceful shutdown.
    pub async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.join.await;
    }
}

fn choose_secret_box() -> Arc<dyn SecretBox> {
    if std::env::var("RELAY_MEMORY_SECRET").as_deref() == Ok("1") {
        Arc::new(MemorySecretBox::new())
    } else {
        Arc::new(KeyringSecretBox::new())
    }
}

fn parse_bind(raw: &str) -> Result<SocketAddr, String> {
    let candidate = if raw.trim().is_empty() {
        DEFAULT_BIND
    } else {
        raw
    };
    candidate
        .parse::<SocketAddr>()
        .map_err(|err| format!("invalid server bind address {candidate:?}: {err}"))
}

/// Spawn the embedded relay server. Binding or startup failures are recorded to
/// `<data_dir>/last-error.log` and the tray tooltip; they never panic.
pub fn start(app: AppHandle, data_dir: PathBuf, shutdown: CancellationToken) -> ServerHandle {
    let join = tauri::async_runtime::spawn(run_server(app, data_dir, shutdown.clone()));
    ServerHandle { shutdown, join }
}

async fn run_server(app: AppHandle, data_dir: PathBuf, shutdown: CancellationToken) {
    match run_inner(&app, &data_dir, &shutdown).await {
        Ok(()) => crate::tray::set_tooltip(&app, "Jackfield 已停止"),
        Err(err) => {
            crate::record_error(&app, "server", &err);
            crate::tray::set_tooltip(&app, "Jackfield 启动失败，详情见 last-error.log");
        }
    }
}

async fn run_inner(
    app: &AppHandle,
    data_dir: &Path,
    shutdown: &CancellationToken,
) -> Result<(), String> {
    std::fs::create_dir_all(data_dir).map_err(|err| {
        format!(
            "failed to create data directory {}: {err}",
            data_dir.display()
        )
    })?;
    let config = CoreConfig::new(data_dir, choose_secret_box());
    let core = Arc::new(
        RelayCore::open(config)
            .await
            .map_err(|err| format!("failed to open relay core: {err}"))?,
    );
    let result = serve_core(app, shutdown, core.clone()).await;
    if result.is_err() {
        core.shutdown().await;
    }
    let _ = app.state::<DesktopState>().take_core();
    result
}

async fn serve_core(
    app: &AppHandle,
    shutdown: &CancellationToken,
    core: Arc<RelayCore>,
) -> Result<(), String> {
    let admin = AdminService::new(core.clone());
    admin
        .ensure_admin_token()
        .await
        .map_err(|err| format!("failed to ensure admin token: {err}"))?;

    let bind = parse_bind(&core.config().settings.bind)?;
    if !bind.ip().is_loopback() {
        return Err(format!("refusing to bind non-loopback address {bind}"));
    }
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|err| format!("failed to bind {bind}: {err}"))?;
    let addr = listener
        .local_addr()
        .map_err(|err| format!("failed to read listener address: {err}"))?;
    let base_url = format!("http://{addr}");

    {
        let state = app.state::<DesktopState>();
        state.set_core(core.clone());
        state.set_base_url(&base_url);
    }
    crate::tray::set_tooltip(app, &format!("Jackfield 运行中 · {base_url}"));

    let router = build_router(core.clone(), HttpCfg::default());
    let mut serve_task = tokio::spawn(serve(listener, router, core.shutdown_token()));
    let mut serve_finished = false;
    tokio::select! {
        _ = shutdown.cancelled() => {}
        joined = &mut serve_task => {
            serve_finished = true;
            match joined {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(format!("http server error: {err}")),
                Err(err) => return Err(format!("http server task failed: {err}")),
            }
        }
    }

    core.shutdown().await;
    if !serve_finished {
        let _ = tokio::time::timeout(Duration::from_secs(3), &mut serve_task).await;
    }
    Ok(())
}
