use std::sync::Arc;

use relay_core::admin::AdminService;
use relay_core::RelayCore;

#[derive(Clone)]
pub struct AppState {
    pub core: Arc<RelayCore>,
    pub admin: AdminService,
}

impl AppState {
    pub fn new(core: Arc<RelayCore>) -> Self {
        let admin = AdminService::new(core.clone());
        Self { core, admin }
    }
}

#[derive(Debug, Clone)]
pub struct HttpCfg {
    /// Extra exact origins allowed in addition to the built-in Tauri and
    /// localhost dev origins.
    pub extra_allowed_origins: Vec<String>,
    pub max_body_bytes: usize,
}

impl Default for HttpCfg {
    fn default() -> Self {
        Self {
            extra_allowed_origins: Vec::new(),
            max_body_bytes: 32 * 1024 * 1024,
        }
    }
}
