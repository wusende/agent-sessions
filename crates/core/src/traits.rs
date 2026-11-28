use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::model::{AgentKind, Session};

/// A file/directory to move (delete = move into trash; restore puts it back at the original path)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMove {
    pub path: PathBuf,
}

/// Line-filter a .jsonl index file (e.g. history.jsonl):
/// drops lines containing any key substring. Restore re-inserts lines at recorded positions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonlFilter {
    pub path: PathBuf,
    /// Full substring, e.g. "\"sessionId\":\"<uuid>\""
    pub keys: Vec<String>,
}

/// Filters entries[].sessionId in sessions-index.json
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonEntriesFilter {
    pub path: PathBuf,
    pub session_id: String,
}

/// One snapshot query (stored in re-insert order; parent tables first)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotQuery {
    pub table: String,
    pub sql: String,
}

/// Delete operations against one sqlite db: snapshot first, then delete, within one transaction
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbOp {
    pub db_path: PathBuf,
    pub snapshots: Vec<SnapshotQuery>,
    pub deletes: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// A complete delete plan for one session
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeletePlan {
    pub session: Session,
    pub file_moves: Vec<FileMove>,
    pub jsonl_filters: Vec<JsonlFilter>,
    pub json_entry_filters: Vec<JsonEntriesFilter>,
    pub db_ops: Vec<DbOp>,
    pub warnings: Vec<String>,
}

impl DeletePlan {
    pub fn is_empty(&self) -> bool {
        self.file_moves.is_empty()
            && self.jsonl_filters.is_empty()
            && self.json_entry_filters.is_empty()
            && self.db_ops.is_empty()
    }

    /// Human-readable summary (one action per line)
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for m in &self.file_moves {
            lines.push(format!("移出  {}", m.path.display()));
        }
        for f in &self.jsonl_filters {
            lines.push(format!(
                "过滤  {} ({} 条匹配键)",
                f.path.display(),
                f.keys.len()
            ));
        }
        for f in &self.json_entry_filters {
            lines.push(format!("清缓存条目  {}", f.path.display()));
        }
        for d in &self.db_ops {
            lines.push(format!(
                "数据库  {} (快照 {} 表 / 删除 {} 条)",
                d.db_path.display(),
                d.snapshots.len(),
                d.deletes.len()
            ));
        }
        for w in &self.warnings {
            lines.push(format!("注意  {}", w));
        }
        lines
    }
}

/// Adapter: one implementation per agent
pub trait AgentAdapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    /// Whether the data root directory exists
    fn detect(&self) -> bool;
    /// Scan all sessions (read-only)
    fn scan(&self) -> anyhow::Result<Vec<Session>>;
    /// Build a delete plan for one session (read-only, no changes)
    fn plan_delete(&self, session: &Session) -> anyhow::Result<DeletePlan>;
    /// Process names that must not be running before delete (empty = no guard)
    fn process_names(&self) -> Vec<String> {
        vec![]
    }
    /// Export a session as Markdown text
    fn export_markdown(&self, session: &Session) -> anyhow::Result<String>;
}
