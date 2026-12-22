//! Clash Verge detection and per-provider outbound proxy resolution.
//!
//! Only a small allowlist of configuration keys is read; subscription data,
//! proxy credentials, and full controller responses are never logged or
//! exposed through the public status structure.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{ProviderCfg, ProxyConfig};
use crate::domain::ProxyMode;

pub const DEFAULT_LISTENER_NAME: &str = "relay-vpn-main";
pub const DEFAULT_LISTENER_PORT: u16 = 17891;
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(3);
pub const CLASH_CONFIG_DIR_ENV: &str = "RELAY_CLASH_CONFIG_DIR";
const MAX_CONFIG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const TCP_HEALTH_TIMEOUT: Duration = Duration::from_millis(300);
const CONTROLLER_TIMEOUT: Duration = Duration::from_millis(1000);

/// Public status returned by GET /api/network/clash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClashStatus {
    pub detected: bool,
    pub config_dir: Option<String>,
    pub listener_name: String,
    pub listener_port: u16,
    pub listener_group: Option<String>,
    pub listener_healthy: bool,
    pub proxy_active: bool,
    pub system_proxy_enabled: bool,
    pub tun_enabled: bool,
    pub mode: Option<String>,
    pub mihomo_version: Option<String>,
    pub group_current_node: Option<String>,
    pub controller_available: bool,
    pub error: Option<String>,
}

impl Default for ClashStatus {
    fn default() -> Self {
        Self {
            detected: false,
            config_dir: None,
            listener_name: DEFAULT_LISTENER_NAME.to_string(),
            listener_port: DEFAULT_LISTENER_PORT,
            listener_group: None,
            listener_healthy: false,
            proxy_active: false,
            system_proxy_enabled: false,
            tun_enabled: false,
            mode: None,
            mihomo_version: None,
            group_current_node: None,
            controller_available: false,
            error: None,
        }
    }
}

pub fn compute_proxy_active(
    listener_healthy: bool,
    system_proxy_enabled: bool,
    tun_enabled: bool,
) -> bool {
    listener_healthy && (system_proxy_enabled || tun_enabled)
}

/// Controller endpoints derived from clash-verge.yaml. Debug never prints the secret.
#[derive(Clone, Default)]
pub struct ControllerEndpoints {
    pub pipe: Option<String>,
    pub tcp: Option<String>,
    pub secret: Option<String>,
}

/// Read-only controller client. Implemented by the system named-pipe/TCP client
/// and by test fakes.
#[async_trait]
pub trait ControllerClient: Send + Sync {
    async fn get(&self, endpoints: &ControllerEndpoints, path: &str) -> Result<Value, String>;
}

/// System proxy flag probe (Windows registry in production).
pub trait SystemProxyProbe: Send + Sync {
    fn system_proxy_enabled(&self) -> bool;
}

/// Listener health probe (TCP connect in production; injectable in tests).
#[async_trait]
pub trait ListenerProbe: Send + Sync {
    async fn healthy(&self, host: &str, port: u16) -> bool;
}

pub struct TcpListenerProbe;

#[async_trait]
impl ListenerProbe for TcpListenerProbe {
    async fn healthy(&self, host: &str, port: u16) -> bool {
        listener_healthy(host, port).await
    }
}

pub struct WindowsSystemProxy;

impl SystemProxyProbe for WindowsSystemProxy {
    fn system_proxy_enabled(&self) -> bool {
        read_system_proxy_enabled()
    }
}

#[cfg(windows)]
fn read_system_proxy_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const INTERNET_SETTINGS: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(INTERNET_SETTINGS)
        .and_then(|key| key.get_value::<u32, _>("ProxyEnable"))
        .map(|value| value == 1)
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn read_system_proxy_enabled() -> bool {
    false
}

pub struct SystemController;

#[async_trait]
impl ControllerClient for SystemController {
    async fn get(&self, endpoints: &ControllerEndpoints, path: &str) -> Result<Value, String> {
        let mut last_error = String::from("no clash controller endpoint configured");
        for pipe in named_pipe_candidates(endpoints.pipe.as_deref()) {
            match pipe_get(&pipe, path).await {
                Ok(value) => return Ok(value),
                Err(err) => last_error = err,
            }
        }
        if let Some(tcp) = endpoints.tcp.as_deref().filter(|value| !value.is_empty()) {
            match tcp_get(tcp, endpoints.secret.as_deref(), path).await {
                Ok(value) => return Ok(value),
                Err(err) => last_error = err,
            }
        }
        Err(last_error)
    }
}

#[cfg(windows)]
fn named_pipe_candidates(configured: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(pipe) = configured.filter(|value| !value.is_empty()) {
        out.push(pipe.to_string());
    }
    if let Ok(entries) = std::fs::read_dir(r"\\.\pipe\") {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("verge-mihomo-") || name.starts_with("mihomo-") {
                let full = format!(r"\\.\pipe\{name}");
                if !out.contains(&full) {
                    out.push(full);
                }
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn named_pipe_candidates(_configured: Option<&str>) -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
async fn pipe_get(pipe_name: &str, path: &str) -> Result<Value, String> {
    use bytes::Bytes;
    use http_body_util::{BodyExt, Empty};
    use hyper_util::rt::TokioIo;
    use tokio::net::windows::named_pipe::ClientOptions;

    let exchange = async {
        let pipe = ClientOptions::new()
            .open(pipe_name)
            .map_err(|err| format!("open controller pipe failed: {err}"))?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(pipe))
            .await
            .map_err(|err| format!("controller pipe handshake failed: {err}"))?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let request = http::Request::builder()
            .method(http::Method::GET)
            .uri(path)
            .header(http::header::HOST, "localhost")
            .body(Empty::<Bytes>::new())
            .map_err(|err| format!("controller request build failed: {err}"))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|err| format!("controller pipe request failed: {err}"))?;
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|err| format!("controller pipe body failed: {err}"))?
            .to_bytes();
        if !status.is_success() {
            return Err(format!("controller returned status {}", status.as_u16()));
        }
        serde_json::from_slice::<Value>(&body)
            .map_err(|err| format!("controller response is not JSON: {err}"))
    };
    match tokio::time::timeout(CONTROLLER_TIMEOUT, exchange).await {
        Ok(result) => result,
        Err(_) => Err("controller pipe request timed out".to_string()),
    }
}

#[cfg(not(windows))]
async fn pipe_get(_pipe_name: &str, _path: &str) -> Result<Value, String> {
    Err("named pipe controller is only supported on Windows".to_string())
}

async fn tcp_get(tcp: &str, secret: Option<&str>, path: &str) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(CONTROLLER_TIMEOUT)
        .build()
        .map_err(|err| format!("controller client build failed: {err}"))?;
    let url = format!("http://{}{}", tcp.trim_end_matches('/'), path);
    let mut request = client.get(url);
    if let Some(secret) = secret.filter(|value| !value.is_empty()) {
        request = request.bearer_auth(secret);
    }
    let response = request
        .send()
        .await
        .map_err(|err| format!("controller TCP request failed: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "controller returned status {}",
            response.status().as_u16()
        ));
    }
    response
        .json::<Value>()
        .await
        .map_err(|err| format!("controller response is not JSON: {err}"))
}

#[derive(Default)]
struct MiniYaml {
    scalars: HashMap<String, String>,
    maps: HashMap<String, HashMap<String, String>>,
    lists: HashMap<String, Vec<HashMap<String, String>>>,
}

fn split_key_value(text: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in text.char_indices() {
        match ch {
            '"' if !in_single && !escaped => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            ':' if !in_single && !in_double => {
                let key = text[..idx].trim();
                if key.is_empty() {
                    return None;
                }
                let rest = text[idx + 1..].trim();
                return Some((key, rest));
            }
            _ => {}
        }
        escaped = ch == '\\' && in_double && !escaped;
        if ch != '\\' {
            escaped = false;
        }
    }
    None
}

fn unquote_scalar(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('r') => out.push('\r'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                },
                '"' => return out,
                other => out.push(other),
            }
        }
        return out;
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\'' {
                if chars.peek() == Some(&'\'') {
                    out.push('\'');
                    chars.next();
                } else {
                    return out;
                }
            } else {
                out.push(ch);
            }
        }
        return out;
    }
    if let Some(idx) = raw.find(" #") {
        return raw[..idx].trim_end().to_string();
    }
    raw.to_string()
}

fn parse_wanted_yaml(
    content: &str,
    want_scalars: &[&str],
    want_maps: &[&str],
    want_lists: &[&str],
) -> MiniYaml {
    let mut out = MiniYaml::default();
    let mut current_key: Option<String> = None;
    let mut list_entry_indent: Option<usize> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed_start = line.trim_start_matches(' ');
        if trimmed_start.is_empty() || trimmed_start.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed_start.len();
        if indent == 0 {
            list_entry_indent = None;
            let Some((key, rest)) = split_key_value(trimmed_start) else {
                current_key = None;
                continue;
            };
            let keep_key = want_scalars.contains(&key)
                || want_maps.contains(&key)
                || want_lists.contains(&key);
            if !keep_key {
                current_key = None;
                continue;
            }
            if rest.is_empty() {
                current_key = Some(key.to_string());
            } else {
                if want_scalars.contains(&key) {
                    out.scalars.insert(key.to_string(), unquote_scalar(rest));
                }
                current_key = None;
            }
            continue;
        }
        let Some(section) = current_key.as_deref() else {
            continue;
        };
        let trimmed = trimmed_start;
        let is_list_section = want_lists.contains(&section);
        if is_list_section {
            if let Some(remainder) = trimmed.strip_prefix("- ") {
                if list_entry_indent.is_none() || list_entry_indent == Some(indent) {
                    list_entry_indent = Some(indent);
                    let entry = out.lists.entry(section.to_string()).or_default();
                    entry.push(HashMap::new());
                    if let Some((key, value)) = split_key_value(remainder.trim()) {
                        if let Some(map) = entry.last_mut() {
                            map.insert(key.to_string(), unquote_scalar(value));
                        }
                    }
                }
                continue;
            }
            if trimmed == "-" {
                continue;
            }
            if let Some(entry_indent) = list_entry_indent {
                if indent > entry_indent {
                    if let Some((key, value)) = split_key_value(trimmed) {
                        if let Some(map) = out
                            .lists
                            .get_mut(section)
                            .and_then(|entries| entries.last_mut())
                        {
                            map.insert(key.to_string(), unquote_scalar(value));
                        }
                    }
                }
            }
        } else if want_maps.contains(&section) {
            if let Some((key, value)) = split_key_value(trimmed) {
                out.maps
                    .entry(section.to_string())
                    .or_default()
                    .insert(key.to_string(), unquote_scalar(value));
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListenerCfg {
    name: String,
    kind: String,
    port: u16,
    listen: String,
    proxy: Option<String>,
}

fn parse_merge_listeners(content: &str) -> Vec<ListenerCfg> {
    let doc = parse_wanted_yaml(content, &[], &[], &["listeners"]);
    let Some(entries) = doc.lists.get("listeners") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for map in entries {
        let Some(port) = map
            .get("port")
            .and_then(|value| value.trim().parse::<u16>().ok())
            .filter(|port| *port != 0)
        else {
            continue;
        };
        let name = map.get("name").cloned().unwrap_or_default();
        let kind = map
            .get("type")
            .cloned()
            .unwrap_or_else(|| "http".to_string())
            .to_ascii_lowercase();
        let listen = map
            .get("listen")
            .cloned()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let proxy = map
            .get("proxy")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        out.push(ListenerCfg {
            name,
            kind,
            port,
            listen,
            proxy,
        });
    }
    out
}

#[derive(Default)]
struct ClashVergeConfig {
    mode: Option<String>,
    tun_enabled: Option<bool>,
    external_controller: Option<String>,
    external_controller_pipe: Option<String>,
    secret: Option<String>,
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn non_empty(value: Option<&String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn parse_clash_verge(content: &str) -> ClashVergeConfig {
    let doc = parse_wanted_yaml(
        content,
        &[
            "mode",
            "external-controller",
            "external-controller-pipe",
            "secret",
        ],
        &["tun"],
        &[],
    );
    ClashVergeConfig {
        mode: non_empty(doc.scalars.get("mode")),
        tun_enabled: doc
            .maps
            .get("tun")
            .and_then(|tun| tun.get("enable"))
            .and_then(|value| parse_bool(value)),
        external_controller: non_empty(doc.scalars.get("external-controller")),
        external_controller_pipe: non_empty(doc.scalars.get("external-controller-pipe")),
        secret: non_empty(doc.scalars.get("secret")),
    }
}

#[derive(Default)]
struct VergeConfig {
    enable_tun_mode: Option<bool>,
}

fn parse_verge(content: &str) -> VergeConfig {
    let doc = parse_wanted_yaml(content, &["enable_tun_mode"], &[], &[]);
    VergeConfig {
        enable_tun_mode: doc
            .scalars
            .get("enable_tun_mode")
            .and_then(|value| parse_bool(value)),
    }
}

fn read_capped(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > MAX_CONFIG_FILE_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

fn is_loopback(listen: &str) -> bool {
    matches!(
        listen.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    )
}

fn is_wildcard(listen: &str) -> bool {
    matches!(listen.trim(), "0.0.0.0" | "*" | "::" | "[::]")
}

fn connect_host(listen: &str) -> &str {
    let trimmed = listen.trim();
    if is_wildcard(trimmed) || trimmed.is_empty() {
        "127.0.0.1"
    } else {
        trimmed
    }
}

fn pick_listener(merge: &[ListenerCfg], clash: &[ListenerCfg]) -> Option<ListenerCfg> {
    for listener in merge.iter().chain(clash.iter()) {
        if listener.name == DEFAULT_LISTENER_NAME {
            return Some(listener.clone());
        }
    }
    merge
        .iter()
        .chain(clash.iter())
        .find(|listener| {
            is_loopback(&listener.listen) && matches!(listener.kind.as_str(), "http" | "mixed")
        })
        .cloned()
}

fn default_listener() -> ListenerCfg {
    ListenerCfg {
        name: DEFAULT_LISTENER_NAME.to_string(),
        kind: "http".to_string(),
        port: DEFAULT_LISTENER_PORT,
        listen: "127.0.0.1".to_string(),
        proxy: None,
    }
}

const RUNTIME_SELECTOR_GROUP: &str = "relay-vpn";
const MAX_GROUP_DEPTH: usize = 6;

/// Prefer the stable runtime selector group injected by the global extension
/// script; otherwise fall back to the listener's configured group if present.
fn select_listener_group(proxies: Option<&Value>, configured: Option<&str>) -> Option<String> {
    let Some(map) = proxies
        .and_then(|payload| payload.get("proxies"))
        .and_then(Value::as_object)
    else {
        return configured.map(str::to_string);
    };
    if map.contains_key(RUNTIME_SELECTOR_GROUP) {
        return Some(RUNTIME_SELECTOR_GROUP.to_string());
    }
    if let Some(group) = configured {
        if map.contains_key(group) {
            return Some(group.to_string());
        }
    }
    configured.map(str::to_string)
}

/// Extract the current leaf node for a proxy group from a Mihomo /proxies payload,
/// following nested selector/URLTest groups up to a bounded depth. Cycles and
/// over-deep chains resolve to None without panicking or looping forever.
fn extract_group_node(proxies: &Value, group: &str) -> Option<String> {
    let map = proxies.get("proxies")?.as_object()?;
    let mut current = group.to_string();
    let mut visited = HashSet::new();
    visited.insert(current.clone());
    for _ in 0..MAX_GROUP_DEPTH {
        let entry = map.get(&current)?;
        let now = entry.get("now")?.as_str()?;
        let is_group = map
            .get(now)
            .is_some_and(|next| next.get("now").is_some() || next.get("all").is_some());
        if !is_group {
            return Some(now.to_string());
        }
        if !visited.insert(now.to_string()) {
            return None;
        }
        current = now.to_string();
    }
    None
}

async fn listener_healthy(host: &str, port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect((host, port));
    matches!(
        tokio::time::timeout(TCP_HEALTH_TIMEOUT, connect).await,
        Ok(Ok(_))
    )
}

pub struct ClashDetector {
    config_dir: Option<PathBuf>,
    controller: Arc<dyn ControllerClient>,
    system_proxy: Arc<dyn SystemProxyProbe>,
    listener_probe: Arc<dyn ListenerProbe>,
    ttl: Duration,
    cache: Mutex<Option<(Instant, ClashStatus)>>,
}

impl std::fmt::Debug for ClashDetector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClashDetector")
            .field("config_dir", &self.config_dir)
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ClashDetector {
    pub fn system() -> Self {
        Self::with_parts(
            system_config_dir(),
            Arc::new(SystemController),
            Arc::new(WindowsSystemProxy),
        )
    }

    pub fn with_parts(
        config_dir: Option<PathBuf>,
        controller: Arc<dyn ControllerClient>,
        system_proxy: Arc<dyn SystemProxyProbe>,
    ) -> Self {
        Self::with_parts_and_probe(
            config_dir,
            controller,
            system_proxy,
            Arc::new(TcpListenerProbe),
        )
    }

    pub fn with_parts_and_probe(
        config_dir: Option<PathBuf>,
        controller: Arc<dyn ControllerClient>,
        system_proxy: Arc<dyn SystemProxyProbe>,
        listener_probe: Arc<dyn ListenerProbe>,
    ) -> Self {
        Self {
            config_dir,
            controller,
            system_proxy,
            listener_probe,
            ttl: DEFAULT_CACHE_TTL,
            cache: Mutex::new(None),
        }
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub async fn status(&self, refresh: bool) -> ClashStatus {
        if !refresh {
            let guard = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((at, status)) = guard.as_ref() {
                if at.elapsed() < self.ttl {
                    return status.clone();
                }
            }
        }
        let status = self.detect().await;
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some((Instant::now(), status.clone()));
        status
    }

    pub async fn detect(&self) -> ClashStatus {
        let accessible = self
            .config_dir
            .as_deref()
            .map(Path::is_dir)
            .unwrap_or(false);
        let config_dir = if accessible {
            self.config_dir
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        } else {
            None
        };

        let mut merge_listeners = Vec::new();
        let mut clash_config = ClashVergeConfig::default();
        let mut verge_config = VergeConfig::default();

        if accessible {
            if let Some(path) = self.config_dir.clone() {
                if let Some(content) = read_capped(&path.join("profiles").join("Merge.yaml")) {
                    merge_listeners = parse_merge_listeners(&content);
                }
                if let Some(content) = read_capped(&path.join("clash-verge.yaml")) {
                    clash_config = parse_clash_verge(&content);
                }
                if let Some(content) = read_capped(&path.join("verge.yaml")) {
                    verge_config = parse_verge(&content);
                }
            }
        }

        let clash_listeners = if accessible {
            self.config_dir
                .as_ref()
                .and_then(|path| read_capped(&path.join("clash-verge.yaml")))
                .map(|content| parse_merge_listeners(&content))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let configured_listener = pick_listener(&merge_listeners, &clash_listeners);

        let endpoints = ControllerEndpoints {
            pipe: clash_config.external_controller_pipe.clone(),
            tcp: clash_config.external_controller.clone(),
            secret: clash_config.secret.clone(),
        };

        let (version_result, configs_result, proxies_result) = tokio::join!(
            self.controller.get(&endpoints, "/version"),
            self.controller.get(&endpoints, "/configs"),
            self.controller.get(&endpoints, "/proxies"),
        );
        let mut last_error = None;
        let controller_available =
            version_result.is_ok() || configs_result.is_ok() || proxies_result.is_ok();
        if !controller_available {
            last_error = version_result
                .as_ref()
                .err()
                .cloned()
                .or_else(|| configs_result.as_ref().err().cloned())
                .or_else(|| proxies_result.as_ref().err().cloned());
        }

        let mihomo_version = version_result.ok().and_then(|value| {
            value
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let (controller_mode, controller_tun) = match configs_result {
            Ok(value) => (
                value
                    .get("mode")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                value
                    .get("tun")
                    .and_then(|tun| tun.get("enable"))
                    .and_then(Value::as_bool),
            ),
            Err(_) => (None, None),
        };
        let mode = controller_mode.or(clash_config.mode.clone());
        let configured_group = configured_listener
            .as_ref()
            .and_then(|listener| listener.proxy.as_deref());
        let runtime_proxies = proxies_result.as_ref().ok();
        let listener_group = select_listener_group(runtime_proxies, configured_group);
        let group_current_node = match (runtime_proxies, listener_group.as_deref()) {
            (Some(value), Some(group)) => extract_group_node(value, group),
            _ => None,
        };

        let tun_enabled = controller_tun
            .or(clash_config.tun_enabled)
            .or(verge_config.enable_tun_mode)
            .unwrap_or(false);
        let system_proxy_enabled = self.system_proxy.system_proxy_enabled();
        let listener = configured_listener.unwrap_or_else(default_listener);
        let healthy = self
            .listener_probe
            .healthy(connect_host(&listener.listen), listener.port)
            .await;
        let proxy_active = compute_proxy_active(healthy, system_proxy_enabled, tun_enabled);
        let detected = accessible || healthy || controller_available;
        let error = if controller_available || !accessible {
            None
        } else {
            Some(last_error.unwrap_or_else(|| "clash controller unavailable".to_string()))
        };

        ClashStatus {
            detected,
            config_dir,
            listener_name: listener.name,
            listener_port: listener.port,
            listener_group,
            listener_healthy: healthy,
            proxy_active,
            system_proxy_enabled,
            tun_enabled,
            mode,
            mihomo_version,
            group_current_node,
            controller_available,
            error,
        }
    }
}

fn system_config_dir() -> Option<PathBuf> {
    if let Some(override_dir) = std::env::var_os(CLASH_CONFIG_DIR_ENV) {
        if !override_dir.is_empty() {
            return Some(PathBuf::from(override_dir));
        }
    }
    #[cfg(windows)]
    {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("io.github.clash-verge-rev.clash-verge-rev"))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Cached Clash access plus provider proxy resolution.
pub struct ClashService {
    detector: Arc<ClashDetector>,
    fixed: Option<ClashStatus>,
}

impl ClashService {
    pub fn new(detector: Arc<ClashDetector>, fixed: Option<ClashStatus>) -> Self {
        Self { detector, fixed }
    }

    pub async fn status(&self, refresh: bool) -> ClashStatus {
        if let Some(fixed) = &self.fixed {
            return fixed.clone();
        }
        self.detector.status(refresh).await
    }

    pub async fn resolve_provider_proxy(&self, provider: &ProviderCfg) -> ProxyConfig {
        match provider.proxy_mode {
            ProxyMode::Direct => ProxyConfig::Direct,
            ProxyMode::Clash => {
                let status = self.status(false).await;
                if status.proxy_active && status.listener_healthy && status.listener_port != 0 {
                    ProxyConfig::Proxy {
                        url: format!("http://127.0.0.1:{}", status.listener_port),
                        username: None,
                        password: None,
                    }
                } else {
                    ProxyConfig::Direct
                }
            }
            ProxyMode::Manual => match provider.proxy_url.as_deref() {
                Some(url) if !url.is_empty() => ProxyConfig::Proxy {
                    url: url.to_string(),
                    username: provider.proxy_username.clone(),
                    password: provider.proxy_password.to_proxy_config_password(),
                },
                _ => ProxyConfig::Direct,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct FakeController {
        responses: HashMap<String, Result<Value, String>>,
    }

    #[async_trait]
    impl ControllerClient for FakeController {
        async fn get(&self, _endpoints: &ControllerEndpoints, path: &str) -> Result<Value, String> {
            self.responses
                .get(path)
                .cloned()
                .unwrap_or_else(|| Err("not found".to_string()))
        }
    }

    struct FixedSystemProxy(bool);

    impl SystemProxyProbe for FixedSystemProxy {
        fn system_proxy_enabled(&self) -> bool {
            self.0
        }
    }

    struct FixedListenerProbe {
        healthy: bool,
        calls: Mutex<Vec<(String, u16)>>,
    }

    impl FixedListenerProbe {
        fn new(healthy: bool) -> Self {
            Self {
                healthy,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, u16)> {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    #[async_trait]
    impl ListenerProbe for FixedListenerProbe {
        async fn healthy(&self, host: &str, port: u16) -> bool {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((host.to_string(), port));
            self.healthy
        }
    }

    struct CountingController {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl ControllerClient for CountingController {
        async fn get(
            &self,
            _endpoints: &ControllerEndpoints,
            _path: &str,
        ) -> Result<Value, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("offline".to_string())
        }
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, content).expect("write fixture");
    }

    #[test]
    fn merge_listeners_parse_named_listener_and_ignore_other_keys() {
        let content = r#"
secret: subscription-should-not-be-stored
listeners:
  - name: relay-vpn-main
    type: http
    port: 17891
    listen: 127.0.0.1
    proxy: "Example Group"
    users: []
  - name: other
    type: socks
    port: 1080
    listen: 127.0.0.1
"#;
        let listeners = parse_merge_listeners(content);
        assert_eq!(listeners.len(), 2);
        assert_eq!(listeners[0].name, "relay-vpn-main");
        assert_eq!(listeners[0].port, 17891);
        assert_eq!(listeners[0].kind, "http");
        assert_eq!(listeners[0].listen, "127.0.0.1");
        assert_eq!(listeners[0].proxy.as_deref(), Some("Example Group"));
        assert_eq!(listeners[1].port, 1080);
    }

    #[test]
    fn clash_verge_document_reads_only_wanted_keys() {
        let content = r#"
mode: global
mixed-port: 7897
external-controller: ''
secret: set-your-secret
external-controller-pipe: \\.\pipe\verge-mihomo-sidecar-abc
tun:
  enable: true
  stack: mips
proxies:
  node-secret: { type: vmess, server: example.com }
"#;
        let parsed = parse_clash_verge(content);
        assert_eq!(parsed.mode.as_deref(), Some("global"));
        assert_eq!(parsed.tun_enabled, Some(true));
        assert_eq!(parsed.external_controller, None);
        assert_eq!(
            parsed.external_controller_pipe.as_deref(),
            Some(r"\\.\pipe\verge-mihomo-sidecar-abc")
        );
        assert!(parsed.secret.is_some());
    }

    #[test]
    fn verge_document_reads_tun_flag() {
        let parsed = parse_verge("enable_tun_mode: true\nenable_system_proxy: false\n");
        assert_eq!(parsed.enable_tun_mode, Some(true));
    }

    #[test]
    fn proxy_active_requires_healthy_listener_and_system_proxy_or_tun() {
        assert!(!compute_proxy_active(false, true, true));
        assert!(!compute_proxy_active(true, false, false));
        assert!(compute_proxy_active(true, true, false));
        assert!(compute_proxy_active(true, false, true));
        assert!(compute_proxy_active(true, true, true));
    }

    #[test]
    fn group_node_follows_nested_groups_to_leaf() {
        let payload = json!({
            "proxies": {
                "relay-vpn": {"type": "Selector", "now": "Example Group", "all": ["Example Group", "Example Group 2"]},
                "Example Group": {"type": "Selector", "now": "自动选择", "all": ["自动选择", "DIRECT"]},
                "自动选择": {"type": "URLTest", "now": "Example Node", "all": ["Example Node"]},
                "Example Node": {"type": "Vmess", "name": "Example Node"}
            }
        });
        assert_eq!(
            extract_group_node(&payload, "relay-vpn").as_deref(),
            Some("Example Node")
        );
        assert_eq!(
            extract_group_node(&payload, "Example Group").as_deref(),
            Some("Example Node")
        );
        assert_eq!(extract_group_node(&payload, "missing"), None);
    }

    #[test]
    fn group_node_cycle_and_unknown_are_safe() {
        let payload = json!({
            "proxies": {
                "a": {"type": "Selector", "now": "b", "all": ["b"]},
                "b": {"type": "Selector", "now": "a", "all": ["a"]},
                "d": {"type": "Selector", "now": "unknown-node", "all": ["unknown-node"]}
            }
        });
        assert_eq!(extract_group_node(&payload, "a"), None);
        assert_eq!(extract_group_node(&payload, "missing"), None);
        assert_eq!(
            extract_group_node(&payload, "d").as_deref(),
            Some("unknown-node")
        );
    }

    async fn detect_with_proxies(listener_proxy: &str, proxies: Value) -> (ClashStatus, u16) {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local listener");
        let port = listener.local_addr().expect("addr").port();
        write(
            &dir.path().join("profiles").join("Merge.yaml"),
            &format!(
                "listeners:\n  - name: relay-vpn-main\n    type: http\n    port: {port}\n    listen: 127.0.0.1\n    proxy: \"{listener_proxy}\"\n"
            ),
        );
        write(
            &dir.path().join("clash-verge.yaml"),
            "mode: rule\nexternal-controller: ''\nsecret: supersecret\ntun:\n  enable: false\n",
        );
        write(
            &dir.path().join("verge.yaml"),
            "enable_tun_mode: false\nenable_system_proxy: true\n",
        );
        let mut responses = HashMap::new();
        responses.insert(
            "/version".to_string(),
            Ok(json!({"version": "v1.19.35", "meta": true})),
        );
        responses.insert(
            "/configs".to_string(),
            Ok(json!({"mode": "rule", "mixed-port": 7897, "tun": {"enable": false}})),
        );
        responses.insert("/proxies".to_string(), Ok(proxies));
        let detector = ClashDetector::with_parts_and_probe(
            Some(dir.path().to_path_buf()),
            Arc::new(FakeController { responses }),
            Arc::new(FixedSystemProxy(true)),
            Arc::new(FixedListenerProbe::new(true)),
        );
        (detector.detect().await, port)
    }

    #[tokio::test]
    async fn detect_prefers_runtime_relay_vpn_group_and_nested_chain() {
        let proxies = json!({
            "proxies": {
                "relay-vpn": {"type": "Selector", "now": "Example Group", "all": ["Example Group", "自动选择", "故障转移"]},
                "Example Group": {"type": "Selector", "now": "Example Node", "all": ["Example Node"]},
                "Example Node": {"type": "Vmess"}
            }
        });
        let (status, port) = detect_with_proxies("Example Group", proxies).await;
        assert!(status.detected);
        assert_eq!(status.listener_name, "relay-vpn-main");
        assert_eq!(status.listener_port, port);
        assert_eq!(status.listener_group.as_deref(), Some("relay-vpn"));
        assert!(status.listener_healthy);
        assert!(status.system_proxy_enabled);
        assert!(!status.tun_enabled);
        assert!(status.proxy_active);
        assert_eq!(status.mode.as_deref(), Some("rule"));
        assert_eq!(status.mihomo_version.as_deref(), Some("v1.19.35"));
        assert_eq!(status.group_current_node.as_deref(), Some("Example Node"));
        assert!(status.controller_available);
        assert!(status.error.is_none());
    }

    #[tokio::test]
    async fn detect_falls_back_to_configured_listener_group() {
        let proxies = json!({
            "proxies": {
                "Example Group": {"type": "Selector", "now": "Example Node 2", "all": ["Example Node 2"]},
                "Example Node 2": {"type": "Vmess"}
            }
        });
        let (status, _port) = detect_with_proxies("Example Group", proxies).await;
        assert_eq!(status.listener_group.as_deref(), Some("Example Group"));
        assert_eq!(status.group_current_node.as_deref(), Some("Example Node 2"));
    }

    #[tokio::test]
    async fn default_listener_17891_is_probed_when_config_has_no_listener() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener_probe = Arc::new(FixedListenerProbe::new(true));
        let mut responses = HashMap::new();
        responses.insert(
            "/version".to_string(),
            Ok(json!({"version": "v1.19.35", "meta": true})),
        );
        responses.insert(
            "/configs".to_string(),
            Ok(json!({"mode": "global", "tun": {"enable": false}})),
        );
        responses.insert(
            "/proxies".to_string(),
            Ok(json!({
                "proxies": {
                    "relay-vpn": {"type": "Selector", "now": "Example Group", "all": ["Example Group", "自动选择", "故障转移"]},
                    "Example Group": {"type": "Selector", "now": "Example Node", "all": ["Example Node"]},
                    "Example Node": {"type": "Vmess"}
                }
            })),
        );
        let detector = ClashDetector::with_parts_and_probe(
            Some(dir.path().to_path_buf()),
            Arc::new(FakeController { responses }),
            Arc::new(FixedSystemProxy(true)),
            listener_probe.clone(),
        );
        let status = detector.detect().await;
        assert_eq!(
            listener_probe.calls(),
            vec![("127.0.0.1".to_string(), 17891)]
        );
        assert!(status.listener_healthy);
        assert_eq!(status.listener_name, DEFAULT_LISTENER_NAME);
        assert_eq!(status.listener_port, DEFAULT_LISTENER_PORT);
        assert_eq!(status.listener_group.as_deref(), Some("relay-vpn"));
        assert_eq!(status.group_current_node.as_deref(), Some("Example Node"));
        assert!(status.proxy_active);
        assert_eq!(status.mihomo_version.as_deref(), Some("v1.19.35"));
        assert!(status.controller_available);
    }

    #[tokio::test]
    async fn status_cache_reuses_results_until_refresh() {
        let dir = tempfile::tempdir().expect("tempdir");
        let controller = Arc::new(CountingController {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let detector = ClashDetector::with_parts_and_probe(
            Some(dir.path().to_path_buf()),
            controller.clone(),
            Arc::new(FixedSystemProxy(false)),
            Arc::new(FixedListenerProbe::new(false)),
        )
        .with_ttl(Duration::from_secs(60));
        let first = detector.status(false).await;
        let calls_after_first = controller.calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(calls_after_first, 3);
        let second = detector.status(false).await;
        assert_eq!(
            controller.calls.load(std::sync::atomic::Ordering::SeqCst),
            calls_after_first
        );
        assert_eq!(first, second);
        let _ = detector.status(true).await;
        assert_eq!(
            controller.calls.load(std::sync::atomic::Ordering::SeqCst),
            calls_after_first + 3
        );
    }

    #[tokio::test]
    async fn missing_config_files_are_tolerated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let detector = ClashDetector::with_parts_and_probe(
            Some(dir.path().to_path_buf()),
            Arc::new(FakeController {
                responses: HashMap::new(),
            }),
            Arc::new(FixedSystemProxy(false)),
            Arc::new(FixedListenerProbe::new(false)),
        );
        let status = detector.detect().await;
        assert!(status.detected);
        assert_eq!(status.listener_name, DEFAULT_LISTENER_NAME);
        assert_eq!(status.listener_port, DEFAULT_LISTENER_PORT);
        assert!(!status.listener_healthy);
        assert!(!status.proxy_active);
        assert!(!status.controller_available);
        assert!(!status.system_proxy_enabled);
        assert!(!status.tun_enabled);
    }
}
