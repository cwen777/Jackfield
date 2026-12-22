use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle};

use crate::{window, TRAY_ID};

const OPEN_DASHBOARD_ID: &str = "open-dashboard";
const QUIT_ID: &str = "quit";

/// Create the tray icon and its menu (open dashboard / quit).
pub(crate) fn setup(app: &App) -> tauri::Result<()> {
    let open_item = MenuItem::with_id(app, OPEN_DASHBOARD_ID, "打开面板", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, QUIT_ID, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open_item, &quit_item])?;
    let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .tooltip("Jackfield 启动中")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            OPEN_DASHBOARD_ID => window::show_or_create(app),
            QUIT_ID => crate::request_quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::show_or_create(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Update the tray tooltip with the current server status.
pub(crate) fn set_tooltip(app: &AppHandle, text: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(text));
    }
}
