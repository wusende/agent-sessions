use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// Enabled agent keys; None = all
    pub enabled_agents: Option<Vec<String>>,
    /// Trash directory; None = trash/ under the default data dir
    pub trash_dir: Option<PathBuf>,
    /// SQLite row-snapshot cap (MB); trash-mode deletion is refused beyond it, default 200
    pub snapshot_cap_mb: Option<u64>,
}

impl Config {
    pub fn load() -> Self {
        let path = config_path();
        match std::fs::read_to_string(&path) {
            Ok(s) => match toml::from_str(&s) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("[warn] 配置解析失败,使用默认值 ({}) : {e}", path.display());
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    pub fn is_agent_enabled(&self, key: &str) -> bool {
        match &self.enabled_agents {
            None => true,
            Some(list) => list.iter().any(|s| s.eq_ignore_ascii_case(key)),
        }
    }

    pub fn snapshot_cap_bytes(&self) -> u64 {
        self.snapshot_cap_mb
            .unwrap_or(200)
            .saturating_mul(1024 * 1024)
    }

    pub fn trash_base(&self) -> PathBuf {
        self.trash_dir.clone().unwrap_or_else(|| {
            if let Some(pd) = directories::ProjectDirs::from("rs", "", "agent-sessions") {
                pd.data_dir().join("trash")
            } else {
                PathBuf::from(".agent-sessions-trash")
            }
        })
    }
}

pub fn config_path() -> PathBuf {
    if let Some(pd) = directories::ProjectDirs::from("rs", "", "agent-sessions") {
        pd.config_dir().join("config.toml")
    } else {
        PathBuf::from("agent-sessions.toml")
    }
}

pub fn home_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Move a file/directory into the trash entry directory, falling back to copy+remove across devices.
/// Returns the path where the entry was actually stored.
pub fn move_into(src: &std::path::Path, dst_dir: &std::path::Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dst_dir)?;
    let dst = dst_dir.join(
        src.file_name()
            .ok_or_else(|| anyhow::anyhow!("无文件名: {}", src.display()))?,
    );
    match std::fs::rename(src, &dst) {
        Ok(()) => Ok(dst),
        Err(_) => {
            // Cross-filesystem: copy + remove
            if src.is_dir() {
                copy_dir_all(src, &dst).with_context(|| format!("复制 {}", src.display()))?;
                std::fs::remove_dir_all(src)
                    .with_context(|| format!("删除原目录 {}", src.display()))?;
            } else {
                std::fs::copy(src, &dst).with_context(|| format!("复制 {}", src.display()))?;
                std::fs::remove_file(src)
                    .with_context(|| format!("删除原文件 {}", src.display()))?;
            }
            Ok(dst)
        }
    }
}

pub fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in walkdir::WalkDir::new(src)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let rel = entry
            .path()
            .strip_prefix(src)
            .context("strip_prefix 失败")?;
        let target = dst.join(rel);
        if entry.path_is_symlink() {
            // WalkDir does not follow links; recreate them instead of silently dropping them.
            #[cfg(unix)]
            {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let link = std::fs::read_link(entry.path())?;
                std::os::unix::fs::symlink(link, &target)?;
            }
            continue;
        }
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &target)?;
            if let Ok(meta) = entry.metadata() {
                // Preserve mtime before permissions (a read-only file cannot be opened for writing).
                if let Ok(mtime) = meta.modified() {
                    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&target) {
                        let _ = f.set_modified(mtime);
                    }
                }
                let _ = std::fs::set_permissions(&target, meta.permissions());
            }
        }
    }
    Ok(())
}
