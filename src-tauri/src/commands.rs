use std::path::Path;

use tauri::{AppHandle, State};

use crate::{DesktopState, ServerInfo};

/// Return the embedded server address, admin token file path and app version.
#[tauri::command]
pub fn get_server_info(state: State<'_, DesktopState>) -> ServerInfo {
    state.info()
}

/// Read the admin token from `<data_dir>/admin-token.txt` for one-click login.
/// Only reachable over Tauri IPC; never exposed on the HTTP server.
#[tauri::command]
pub fn read_admin_token(state: State<'_, DesktopState>) -> Result<String, String> {
    let path = state.admin_token_path();
    let content = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read admin token file {}: {err}", path.display()))?;
    let token = content.trim().to_string();
    if token.is_empty() {
        return Err(format!("admin token file {} is empty", path.display()));
    }
    Ok(token)
}

/// Open the admin token file with the OS default handler.
#[tauri::command]
pub fn open_admin_token_file(state: State<'_, DesktopState>) -> Result<(), String> {
    let path = state.admin_token_path();
    if !path.exists() {
        return Err(format!("admin token file not found: {}", path.display()));
    }
    open_with_os(&path).map_err(|err| format!("failed to open {}: {err}", path.display()))
}

/// Trigger graceful core shutdown and exit the desktop process.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    crate::request_quit(&app);
}

fn open_with_os(path: &Path) -> std::io::Result<()> {
    use std::process::Command;

    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(path)
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}
