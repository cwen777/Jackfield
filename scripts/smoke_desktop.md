# Desktop shell manual smoke checklist (M4-T2)

Prerequisites:

- Windows 10/11 with WebView2 runtime and a desktop session (tray icon visible).
- Frontend already built at `apps/desktop-ui/dist` (`npm run build`).
- Run commands from the repository root in bash with `cargo` on PATH (rustup toolchain per
  `rust-toolchain.toml`, including the `rustfmt`/`clippy` components).
- Built binaries (standard Cargo layout):
  - debug: `target/debug/relay-desktop.exe`
  - release: `target/release/relay-desktop.exe`
- Silent launch: `src-tauri/src/main.rs` sets `#![windows_subsystem = "windows"]` unconditionally,
  so neither debug nor release builds open a console window. Verify the PE optional-header
  Subsystem field is `2` (Windows GUI) for both binaries, e.g.:
  ```powershell
  $b = [IO.File]::ReadAllBytes('target/release/relay-desktop.exe')
  $pe = [BitConverter]::ToInt32($b, 0x3C)
  [BitConverter]::ToUInt16($b, $pe + 0x5C)   # 2 = IMAGE_SUBSYSTEM_WINDOWS_GUI
  ```

Optional isolated smoke environment (recommended for testing):

```bash
export RELAY_DATA_DIR="$TEMP/relay-desktop-smoke"
export RELAY_MEMORY_SECRET=1   # skip Windows Credential Manager for smoke runs
```

Without `RELAY_DATA_DIR`, data lives in `%APPDATA%\local.relay.desktop\relay`
(`admin-token.txt`, `relay.db`, `last-error.log`).

## 1. Start and verify tray-only startup

1. Start the app: `cargo run -p relay-desktop` (or run `target/debug/relay-desktop.exe`, or the release exe at `target/release/relay-desktop.exe`).
2. Confirm **no console window** and **no dashboard window** appear at startup (tray-only).
3. Confirm the Jackfield tray icon appears in the notification area; hovering shows
   `Jackfield 运行中 · http://127.0.0.1:8402` (or the configured `server.bind`).
4. Verify the embedded server:
   ```bash
   curl -i http://127.0.0.1:8402/api/health
   ```
   Expected: `200 OK` with `{"ok":true,"version":"0.1.0"}`.
5. Confirm `<data_dir>/admin-token.txt` exists and contains a 64-char hex token
   (do not print it into shared logs).

## 2. Open the dashboard

6. Left-click the tray icon (or right-click -> 「打开面板」).
7. Expected: a window titled `Jackfield` opens (1200x800, min 900x600) and loads the
   dashboard from the bundled `apps/desktop-ui/dist`.
8. On the login page use 「从本机读取」 (`read_admin_token`) or paste the token,
   then log in successfully.

## 3. Close window, keep server running (close to tray)

9. Close the dashboard window with the title-bar X.
10. Expected: `window.rs` handles `CloseRequested` with `prevent_close()` followed by
    `hide()`; the window is hidden to the system tray (not destroyed), the process stays
    in Task Manager, the tray icon + embedded server stay alive, and `curl /api/health`
    still returns 200. `lib.rs` installs a `RunEvent::ExitRequested` handler that calls
    `api.prevent_exit()` whenever `code` is `None`, so the event loop keeps running with
    no visible window. Only tray 「退出」 (or the `quit_app` command) calls `app.exit(0)`
    (`code: Some(0)`, not prevented) after graceful shutdown and stops the process.
11. Re-open the dashboard from the tray; the existing hidden window is shown, unminimized
    and focused, and loads successfully.

## 4. Single instance

12. While the first instance is running, start a second instance
    (`target/debug/relay-desktop.exe`).
13. Expected: the second process exits immediately and the first instance shows
    and focuses the dashboard window (if it was hidden to the tray, it is shown again).

## 5. Bound-port failure is non-fatal (optional)

14. With the app running, start another instance from a second data dir with
    `RELAY_DATA_DIR` pointing to a temp folder while port 8402 is occupied:
    it must not panic; the tray tooltip shows a failure message and
    `<data_dir>/last-error.log` contains the bind error. Quit via the tray.

## 6. Quit releases resources

15. Right-click the tray icon -> 「退出」 (or call the `quit_app` command).
16. Expected: the process exits with code 0 and the port is released:
    ```bash
    curl -sS -o /dev/null -w "%{http_code}\n" http://127.0.0.1:8402/api/health || true
    netstat -ano | grep 8402 || true
    ```
    Both should show no listener.
17. Restart the app; existing data (`relay.db`) and the admin token file are reused.

## Automated checks

- `cargo check -p relay-desktop`
- `cargo clippy -p relay-desktop --all-targets -- -D warnings`
- `bash scripts/check.sh`
- Headless smoke (release exe, isolated temp data dir under `$TMPDIR`/`/tmp`):
  set `RELAY_DATA_DIR=<temp>/relay-smoke-<id>` and `RELAY_MEMORY_SECRET=1`, launch
  `target/release/relay-desktop.exe`, poll `GET http://127.0.0.1:8402/api/health`
  until 200, verify that exact process PID is still alive, then terminate only that PID
  (e.g. `Stop-Process -Id <pid>`), confirm the port is released, and remove the temp
  data dir. Do not disturb a user-launched relay instance that already owns port 8402.
- UI build: `cd apps/desktop-ui && npx tsc --noEmit && npm run build`.

## Notes

- `csp` is left `null` in `tauri.conf.json` so the dashboard webview can `fetch`
  the local relay API; relay-http CORS already allows `http://tauri.localhost`,
  `tauri://localhost` and localhost/127.0.0.1 dev origins.
- Production uses `KeyringSecretBox` (Windows Credential Manager). `RELAY_MEMORY_SECRET=1`
  is only for CI/smoke runs.
- `read_admin_token` is a Tauri IPC command only; the admin token is never returned
  by the HTTP API.
