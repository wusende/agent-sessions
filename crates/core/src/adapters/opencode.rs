use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::dbutil::{self};
use crate::model::{parse_ts_value, AgentKind, Session};
use crate::traits::{AgentAdapter, DbOp, DeletePlan, SnapshotQuery};

/// opencode: `~/.local/share/opencode/opencode.db` (a single DB holding everything)
pub struct OpencodeAdapter {
    pub db: PathBuf,
}

impl OpencodeAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            db: home
                .join(".local")
                .join("share")
                .join("opencode")
                .join("opencode.db"),
        }
    }
}

impl AgentAdapter for OpencodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Opencode
    }

    fn detect(&self) -> bool {
        self.db.exists()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        let conn = match dbutil::open_read_only(&self.db) {
            Ok(c) => c,
            Err(_) => return Ok(vec![]),
        };
        if !dbutil::table_exists(&conn, "session") {
            bail!("opencode.db 缺少 session 表,格式可能已变化");
        }
        let rows = dbutil::select_rows_json(&conn, "SELECT * FROM session")?;

        // Batch content sizes and message counts with one GROUP BY instead of 3 small queries per session
        let mut db_size: std::collections::HashMap<String, u64> = Default::default();
        let mut msg_count: std::collections::HashMap<String, u64> = Default::default();
        for table in ["message", "part"] {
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
                .map(|s| s.to_string());
            let created = r.get("time_created").and_then(parse_ts_value);
            let updated = r.get("time_updated").and_then(parse_ts_value);
            let parent_id = r
                .get("parent_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let size = db_size.get(&id).copied().unwrap_or(0);
            let message_count = msg_count.get(&id).copied();
            sessions.push(Session {
                id,
                agent: AgentKind::Opencode,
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
                archived: false,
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
        let conn = dbutil::open_read_only(&self.db)?;
        // All descendants (incl. grandchildren), with a depth cap for cycle safety
        let all_ids: Vec<String> = dbutil::descendant_ids(&conn, "session", &session.id, 8)?;
        let child_count = all_ids.len().saturating_sub(1);
        let all_literals: Vec<String> = all_ids.iter().map(|i| super::sql_literal(i)).collect();
        let in_list = all_literals.join(",");

        let mut snapshots = Vec::new();
        for sid in &all_literals {
            snapshots.push(SnapshotQuery {
                table: "session".into(),
                sql: format!("SELECT * FROM session WHERE id={sid}"),
            });
        }
        let mut deletes = Vec::new();
        for t in ["message", "part", "todo", "session_share"] {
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
            db_path: self.db.clone(),
            snapshots,
            deletes,
            note: Some(format!(
                "含 {} 个后代会话;凭据表(account/credential)绝不触碰",
                child_count
            )),
        });
        plan.warnings.push(
            "tool-output/snapshot 目录为内容寻址,无法按会话回收,可用 GC 类命令另行清理".into(),
        );
        Ok(plan)
    }

    fn process_names(&self) -> Vec<String> {
        vec!["opencode".into()]
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let conn = dbutil::open_read_only(&self.db)?;
        let id = super::sql_literal(&session.id);
        let mut out = String::from("# 会话导出(opencode)\n\n");
        // Message data only carries role/model; the text lives in `part`.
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
            let who = match data.get("role").and_then(|v| v.as_str()) {
                Some("user") => "🧑 用户",
                Some("assistant") => "🤖 opencode",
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
