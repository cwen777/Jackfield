//! Tauri desktop shell for API Relay: tray-only startup, on-demand dashboard
//! window, single-instance plugin and embedded relay HTTP server.

mod commands;
mod server_host;
mod tray;
mod window;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use relay_core::RelayCore;
use serde::Serialize;
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;

pub(crate) const DASHBOARD_LABEL: &str = "dashboard";
pub(crate) const TRAY_ID: &str = "relay-tray";
pub(crate) const DEFAULT_BIND: &str = "127.0.0.1:8402";

/// Information exposed to the dashboard via the `get_server_info` command.
#[derive(Debug, Clone, Serialize)]
pub struct ServerInfo {
    pub base_url: String,
    pub admin_token_file: String,
    pub version: String,
}

/// State managed by Tauri and shared between commands, tray and the server task.
pub struct DesktopState {
    pub data_dir: PathBuf,
    pub shutdown: CancellationToken,
    info: Mutex<ServerInfo>,
    core: Mutex<Option<Arc<RelayCore>>>,
    server: Mutex<Option<server_host::ServerHandle>>,
    quitting: AtomicBool,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl DesktopState {
    fn new(data_dir: PathBuf) -> Self {
        let admin_token_file = data_dir.join("admin-token.txt");
        Self {
            data_dir,
            shutdown: CancellationToken::new(),
            info: Mutex::new(ServerInfo {
                base_url: format!("http://{DEFAULT_BIND}"),
                admin_token_file: admin_token_file.to_string_lossy().into_owned(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            }),
            core: Mutex::new(None),
            server: Mutex::new(None),
            quitting: AtomicBool::new(false),
        }
    }

    pub(crate) fn admin_token_path(&self) -> PathBuf {
        self.data_dir.join("admin-token.txt")
    }

    pub(crate) fn info(&self) -> ServerInfo {
        lock(&self.info).clone()
    }

    pub(crate) fn set_base_url(&self, base_url: &str) {
        lock(&self.info).base_url = base_url.to_string();
    }

    pub(crate) fn set_core(&self, core: Arc<RelayCore>) {
        *lock(&self.core) = Some(core);
    }

    pub(crate) fn take_core(&self) -> Option<Arc<RelayCore>> {
        lock(&self.core).take()
    }

    pub(crate) fn set_server(&self, handle: server_host::ServerHandle) {
        *lock(&self.server) = Some(handle);
    }

    pub(crate) fn take_server(&self) -> Option<server_host::ServerHandle> {
        lock(&self.server).take()
    }
}

fn resolve_data_dir(app: &tauri::App) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Ok(dir) = std::env::var("RELAY_DATA_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }
    let base = app.path().app_data_dir()?;
    Ok(base.join("relay"))
}

/// Record an error to stderr and to `<data_dir>/last-error.log`.
pub(crate) fn record_error(app: &AppHandle, context: &str, message: &str) {
    eprintln!("relay-desktop error [{context}]: {message}");
    let data_dir = app
        .try_state::<DesktopState>()
        .map(|state| state.data_dir.clone())
        .or_else(|| {
            std::env::var("RELAY_DATA_DIR")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(PathBuf::from)
                .or_else(|| app.path().app_data_dir().ok().map(|dir| dir.join("relay")))
        });
    let Some(data_dir) = data_dir else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(&data_dir) {
        eprintln!(
            "relay-desktop failed to create data directory {}: {err}",
            data_dir.display()
        );
        return;
    }
    let path = data_dir.join("last-error.log");
    let line = format!("[{}] {context}: {message}\n", relay_core::now_ms());
    if let Err(err) = std::fs::write(&path, line) {
        eprintln!(
            "relay-desktop failed to write error log {}: {err}",
            path.display()
        );
    }
}

/// Cancel the server task, wait for graceful shutdown, then exit the app.
pub(crate) fn request_quit(app: &AppHandle) {
    let state = app.state::<DesktopState>();
    if state.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    state.shutdown.cancel();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handle = {
            let state = app.state::<DesktopState>();
            state.take_server()
        };
        if let Some(handle) = handle {
            handle.stop().await;
        }
        app.exit(0);
    });
}

/// Entry point of the desktop shell.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            window::show_or_create(app);
        }))
        .invoke_handler(tauri::generate_handler![
            commands::get_server_info,
            commands::read_admin_token,
            commands::open_admin_token_file,
            commands::quit_app,
        ])
        .setup(|app| {
            let data_dir = resolve_data_dir(app)?;
            std::fs::create_dir_all(&data_dir)?;
            app.manage(DesktopState::new(data_dir.clone()));
            tray::setup(app)?;

            let state = app.state::<DesktopState>();
            let shutdown = state.shutdown.clone();
            let handle = server_host::start(app.handle().clone(), data_dir, shutdown);
            state.set_server(handle);
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building desktop application")
        .run(|_app_handle, event| {
            if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
                if code.is_none() {
                    api.prevent_exit();
                }
            }
        });
}
