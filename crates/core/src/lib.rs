//! agent-sessions-core: cross-agent session scanning / stats / safe deletion / export

pub mod adapters;
pub mod clean;
pub mod config;
pub mod dbutil;
pub mod guard;
pub mod model;
pub mod traits;
pub mod transcript;
pub mod trash;

use anyhow::Result;
use config::Config;

/// Scan all enabled agents (parallelized within each adapter)
pub fn scan_all(cfg: &Config) -> Result<Vec<model::Session>> {
    let home = config::home_dir();
    let adapters = adapters::all_adapters(&home);
    let mut sessions = Vec::new();
    for a in &adapters {
        if !cfg.is_agent_enabled(a.kind().key()) {
            continue;
        }
        if !a.detect() {
            continue;
        }
        match a.scan() {
            Ok(mut ss) => sessions.append(&mut ss),
            Err(e) => {
                // One adapter failing must not abort the whole scan; log to stderr
                eprintln!("[warn] 扫描 {} 失败: {}", a.kind().display_name(), e);
            }
        }
    }
    Ok(sessions)
}

/// Unified scan entry point (default config)
pub fn scan_all_default() -> Result<Vec<model::Session>> {
    scan_all(&Config::load())
}
