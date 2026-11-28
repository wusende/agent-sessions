use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::dbutil::{self, dir_size};
use crate::model::{parse_ts_value, AgentKind, Session};
use crate::traits::{AgentAdapter, DbOp, DeletePlan, FileMove, SnapshotQuery};

/// ZCode: `~/.zcode/cli` (db.sqlite-centric plus session-keyed directories)
pub struct ZcodeAdapter {
    pub root: PathBuf, // ~/.zcode/cli
}

impl ZcodeAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".zcode").join("cli"),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("db").join("db.sqlite")
    }

    /// Session-keyed directories/files. Unsafe ids (path separators / traversal)
    /// are ignored so a crafted DB row can never point the delete plan outside the data root.
    fn session_paths(&self, id: &str) -> Vec<PathBuf> {
        let mut v = Vec::new();
        if !super::safe_path_component(id) {
            return v;
        }
        let d = self.root.join("agents").join(id);
        if d.is_dir() {
            v.push(d);
        }
        let d = self.root.join("artifacts").join(id);
        if d.is_dir() {
            v.push(d);
        }
        let d = self.root.join("image-cache").join(id);
        if d.is_dir() {
            v.push(d);
        }
        let d = self.root.join("exec").join("bash-startup").join(id);
        if d.is_dir() {
            v.push(d);
        }
        // rollout/model-io-<id>*.jsonl
        if let Ok(rd) = std::fs::read_dir(self.root.join("rollout")) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with(&format!("model-io-{id}")) {
                    v.push(e.path());
                }
            }
        }
        v
    }

    fn db_open_or_empty(&self) -> Option<rusqlite::Connection> {
        if !self.db_path().exists() {
            return None;
        }
        dbutil::open_read_only(&self.db_path()).ok()
    }
}

impl AgentAdapter for ZcodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::ZCode
    }

    fn detect(&self) -> bool {
        self.db_path().exists()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        let Some(conn) = self.db_open_or_empty() else {
            return Ok(vec![]);
        };
        if !dbutil::table_exists(&conn, "session") {
            bail!("db.sqlite 缺少 session 表,格式可能已变化");
        }
        let rows = dbutil::select_rows_json(&conn, "SELECT * FROM session")?;

        // One GROUP BY pass for content sizes and message counts, replacing 3-4 small queries per session
        let mut db_size: std::collections::HashMap<String, u64> = Default::default();
        let mut msg_count: std::collections::HashMap<String, u64> = Default::default();
        for table in ["message", "part", "session_entry"] {
            if !dbutil::table_exists(&conn, table) {
                continue;
            }
            let sql = format!("SELECT session_id, COALESCE(SUM(LENGTH(data)),0) AS sz FROM \"{table}\" GROUP BY session_id");
            for r in dbutil::select_rows_json(&conn, &sql)? {
                let Some(sid) = r.get("session_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let sz = r.get("sz").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u64;
                *db_size.entry(sid.to_string()).or_insert(0) += sz;
            }
        }
        if dbutil::table_exists(&conn, "message") {
            let sql =
                "SELECT session_id, COUNT(*) AS c FROM message GROUP BY session_id".to_string();
            for r in dbutil::select_rows_json(&conn, &sql)? {
                let Some(sid) = r.get("session_id").and_then(|v| v.as_str()) else {
                    continue;
                };
                let c = r.get("c").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u64;
                msg_count.insert(sid.to_string(), c);
            }
        }

        let mut sessions = Vec::new();
        for r in rows {
            let id = match r.get("id").and_then(|v| v.as_str()) {
                Some(s) => s.to_string(),
                None => continue,
            };
            let title = r
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let project = r
                .get("directory")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    r.get("path")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                });
            let created = r.get("time_created").and_then(parse_ts_value);
            let updated = r.get("time_updated").and_then(parse_ts_value);
            let parent_id = r
                .get("parent_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let archived = r
                .get("time_archived")
                .map(|v| !v.is_null())
                .unwrap_or(false);
            let paths = self.session_paths(&id);
            let mut size: u64 = paths.iter().map(|p| dir_size(p)).sum();
            // Sub-agent dirs live under the parent's agents dir; dir_size(parent) already covers them
            if parent_id.is_none() {
                size += db_size.get(&id).copied().unwrap_or(0);
            }
            let message_count = if parent_id.is_none() {
                msg_count.get(&id).copied()
            } else {
                None
            };
            sessions.push(Session {
                id,
                agent: AgentKind::ZCode,
                project,
                title,
                first_prompt: None,
                created,
                updated,
                size_bytes: size,
                message_count,
                tokens: None,
                cost_usd: None,
                model: None,
                parent_id,
                archived,
                source: json!({}),
            });
        }
        sessions.sort_by(|a, b| {
            b.updated
                .unwrap_or_default()
                .cmp(&a.updated.unwrap_or_default())
        });
        Ok(sessions)
    }

    fn plan_delete(&self, session: &Session) -> Result<DeletePlan> {
        let mut plan = DeletePlan {
            session: session.clone(),
            ..Default::default()
        };
        let db = self.db_path();
        if !db.exists() {
            bail!("db.sqlite 不存在");
        }
        let conn = dbutil::open_read_only(&db)?;

        // All descendants (incl. grand-child sub-agents), depth-capped to guard against cycles
        let all_ids: Vec<String> = dbutil::descendant_ids(&conn, "session", &session.id, 8)?;
        let child_count = all_ids.len().saturating_sub(1);
        let all_literals: Vec<String> = all_ids.iter().map(|i| super::sql_literal(i)).collect();
        let in_list = all_literals.join(",");

        // Snapshots (restore order): session rows (parent → child) → content tables
        let mut snapshots = Vec::new();
        for sid in &all_literals {
            snapshots.push(SnapshotQuery {
                table: "session".into(),
                sql: format!("SELECT * FROM session WHERE id={sid}"),
            });
        }
        let content_tables = [
            "message",
            "part",
            "session_entry",
            "todo",
            "turn_usage",
            "model_usage",
            "tool_usage",
            "session_input",
            "input_history",
        ];
        let mut deletes = Vec::new();
        for t in content_tables {
            // Defensive: include only tables that exist and have a session_id column
            if dbutil::table_exists(&conn, t) && dbutil::has_column(&conn, t, "session_id") {
                snapshots.push(SnapshotQuery {
                    table: t.to_string(),
                    sql: format!("SELECT * FROM \"{t}\" WHERE session_id IN ({in_list})"),
                });
                deletes.push(format!(
                    "DELETE FROM \"{t}\" WHERE session_id IN ({in_list})"
                ));
            }
        }
        deletes.push(format!("DELETE FROM session WHERE id IN ({in_list})"));
        plan.db_ops.push(DbOp {
            db_path: db.clone(),
            snapshots,
            deletes,
            note: Some(format!(
                "含 {} 个后代会话;FK 级联清 message/part/todo 等内容表",
                child_count
            )),
        });

        // Directories/files
        for sid in &all_ids {
            for p in self.session_paths(sid) {
                plan.file_moves.push(FileMove { path: p });
            }
        }
        plan.warnings
            .push("workspace/draft-* 工作区为用户文件,保留不动".into());
        Ok(plan)
    }

    fn process_names(&self) -> Vec<String> {
        vec!["zcode".into()]
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let db = self.db_path();
        let conn = dbutil::open_read_only(&db)?;
        let id = super::sql_literal(&session.id);
        let mut out = String::from("# 会话导出(ZCode)\n\n");
        // Text lives in `part`; message rows carry role plus internal injections
        // (`synthetic`, `visibility=model-only`) that must not appear in the transcript.
        let sql = if dbutil::has_column(&conn, "message", "time_created") {
            format!("SELECT id, data, time_created FROM message WHERE session_id={id} ORDER BY time_created")
        } else {
            format!("SELECT id, data FROM message WHERE session_id={id} ORDER BY rowid")
        };
        let rows = dbutil::select_rows_json(&conn, &sql)?;
        let has_parts =
            dbutil::table_exists(&conn, "part") && dbutil::has_column(&conn, "part", "message_id");
        let mut part_stmt = if has_parts {
            Some(conn.prepare(&format!(
                "SELECT data FROM part WHERE message_id=?1 ORDER BY {}",
                super::cc_common::part_order(&conn, "part")
            ))?)
        } else {
            None
        };
        for r in rows {
            let data = super::cc_common::parse_data_cell(r.get("data").unwrap_or(&Value::Null));
            if data.get("synthetic").and_then(|v| v.as_bool()) == Some(true)
                || data.get("visibility").and_then(|v| v.as_str()) == Some("model-only")
            {
                continue;
            }
            let who = match data.get("role").and_then(|v| v.as_str()) {
                Some("user") => "🧑 用户",
                Some("assistant") => "🤖 ZCode",
                _ => continue,
            };
            let mut texts: Vec<String> = Vec::new();
            if let (Some(stmt), Some(mid)) =
                (part_stmt.as_mut(), r.get("id").and_then(|v| v.as_str()))
            {
                for p in stmt.query_map([mid], |row| row.get::<_, String>(0))? {
                    let pdata = super::cc_common::parse_data_cell(&Value::String(p?));
                    if pdata.get("synthetic").and_then(|v| v.as_bool()) == Some(true) {
                        continue;
                    }
                    if pdata.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(t) = pdata
                            .get("text")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            texts.push(t.to_string());
                        }
                    }
                }
            }
            if texts.is_empty() && part_stmt.is_none() {
                // Legacy DB without a part table: best-effort scan of message data.
                super::cc_common::collect_texts(&data, &mut texts, 0);
            }
            if texts.is_empty() {
                continue;
            }
            let ts = r
                .get("time_created")
                .and_then(super::cc_common::fmt_short_any);
            super::cc_common::append_message(&mut out, who, ts, &texts.join("\n\n"));
            if out.len() > 2 * 1024 * 1024 {
                out.push_str("\n> (会话过长,导出已截断)\n");
                break;
            }
        }
        Ok(out)
    }
}
