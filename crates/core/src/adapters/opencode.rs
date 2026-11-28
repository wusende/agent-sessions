use anyhow::{bail, Result};
use serde_json::json;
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
        let id = super::sqlsafe(&session.id);
        // All descendants (incl. grandchildren), with a depth cap for cycle safety
        let all_ids: Vec<String> = dbutil::descendant_ids(&conn, "session", &id, 8)?;
        let child_count = all_ids.len().saturating_sub(1);
        let all_sqlsafe: Vec<String> = all_ids.iter().map(|i| super::sqlsafe(i)).collect();
        let in_list = all_sqlsafe.join("','");

        let mut snapshots = Vec::new();
        for sid in &all_sqlsafe {
            snapshots.push(SnapshotQuery {
                table: "session".into(),
                sql: format!("SELECT * FROM session WHERE id='{sid}'"),
            });
        }
        let mut deletes = Vec::new();
        for t in ["message", "part", "todo", "session_share"] {
            if dbutil::table_exists(&conn, t) && dbutil::has_column(&conn, t, "session_id") {
                snapshots.push(SnapshotQuery {
                    table: t.to_string(),
                    sql: format!("SELECT * FROM \"{t}\" WHERE session_id IN ('{in_list}')"),
                });
                deletes.push(format!(
                    "DELETE FROM \"{t}\" WHERE session_id IN ('{in_list}')"
                ));
            }
        }
        deletes.push(format!("DELETE FROM session WHERE id IN ('{in_list}')"));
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
        let id = super::sqlsafe(&session.id);
        let mut out = String::from("# 会话导出(opencode)\n\n");
        let sql = format!(
            "SELECT data, time_created FROM message WHERE session_id='{id}' ORDER BY time_created"
        );
        let rows = dbutil::select_rows_json(&conn, &sql)?;
        let mut count = 0;
        for r in rows {
            let data = r
                .get("data")
                .cloned()
                .map(|v| {
                    serde_json::from_str::<serde_json::Value>(v.as_str().unwrap_or(""))
                        .unwrap_or(serde_json::Value::Null)
                })
                .unwrap_or(serde_json::Value::Null);
            let role = data
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let mut texts = Vec::new();
            super::cc_common::collect_texts(&data, &mut texts, 0);
            if texts.is_empty() {
                continue;
            }
            let who = match role.as_str() {
                "user" => "🧑 用户",
                "assistant" => "🤖 opencode",
                _ => "📝 其他",
            };
            let ts_line = r
                .get("time_created")
                .and_then(super::cc_common::fmt_short_any)
                .map(|t| format!("⏱ {}\n\n", t))
                .unwrap_or_default();
            out.push_str(&format!(
                "## {}\n\n{}{}\n\n",
                who,
                ts_line,
                texts.join("\n\n")
            ));
            count += 1;
            if count > 400 {
                out.push_str("\n> (消息过多,导出已截断)\n");
                break;
            }
        }
        Ok(out)
    }
}
