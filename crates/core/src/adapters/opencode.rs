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

    /// Export from the migrated schema: messages live in `session_message`
    /// (ordered by `seq`), streamed text in `session_part`, inline `data.text`
    /// / `data.content` otherwise.
    fn export_v2(&self, conn: &rusqlite::Connection, id: &str, mut out: String) -> Result<String> {
        let sql = format!(
            "SELECT id, type, data, time_created FROM session_message WHERE session_id={id} ORDER BY seq"
        );
        let rows = dbutil::select_rows_json(conn, &sql)?;
        let has_parts = dbutil::table_exists(conn, "session_part")
            && dbutil::has_column(conn, "session_part", "message_id");
        let mut part_stmt = if has_parts {
            Some(conn.prepare(
                "SELECT data FROM session_part WHERE message_id=?1 AND type='text' ORDER BY ordinal",
            )?)
        } else {
            None
        };
        for r in rows {
            let who = match r.get("type").and_then(|v| v.as_str()) {
                Some("user") => "🧑 用户",
                Some("assistant") => "🤖 opencode",
                _ => continue,
            };
            let data = super::cc_common::parse_data_cell(r.get("data").unwrap_or(&Value::Null));
            let mut texts: Vec<String> = Vec::new();
            if let (Some(stmt), Some(mid)) =
                (part_stmt.as_mut(), r.get("id").and_then(|v| v.as_str()))
            {
                for p in stmt.query_map([mid], |row| row.get::<_, String>(0))? {
                    let pdata = super::cc_common::parse_data_cell(&Value::String(p?));
                    if pdata.get("synthetic").and_then(|v| v.as_bool()) == Some(true) {
                        continue;
                    }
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
            if texts.is_empty() {
                if let Some(t) = data
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    texts.push(t.to_string());
                }
                if let Some(arr) = data.get("content").and_then(|v| v.as_array()) {
                    for item in arr {
                        if item.get("type").and_then(|v| v.as_str()) != Some("text") {
                            continue;
                        }
                        if item.get("synthetic").and_then(|v| v.as_bool()) == Some(true) {
                            continue;
                        }
                        if let Some(t) = item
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

/// opencode migrated storage to `session_v2`/`session_message`/`session_part`
/// but leaves the legacy `session`/`message`/`part` tables behind (empty after
/// migration). Scan every table set that still holds rows, newest format first,
/// so a half-migrated DB does not silently lose sessions.
struct TableSet {
    session: &'static str,
    message: &'static str,
    part: &'static str,
}

fn table_sets(conn: &rusqlite::Connection) -> Result<Vec<TableSet>> {
    let mut sets = Vec::new();
    for (session, message, part) in [
        ("session_v2", "session_message", "session_part"),
        ("session", "message", "part"),
    ] {
        if !dbutil::table_exists(conn, session) {
            continue;
        }
        let n = dbutil::query_i64(conn, &format!("SELECT COUNT(*) FROM \"{session}\""))?;
        if n > 0 {
            sets.push(TableSet {
                session,
                message,
                part,
            });
        }
    }
    if sets.is_empty()
        && !dbutil::table_exists(conn, "session")
        && !dbutil::table_exists(conn, "session_v2")
    {
        bail!("opencode.db 缺少 session/session_v2 表,格式可能已变化");
    }
    Ok(sets)
}

/// `model` is JSON text (`{"id":...}`) in current DBs, a short label in old ones.
fn model_name(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else if s.starts_with('{') {
                serde_json::from_str::<Value>(s)
                    .ok()
                    .and_then(|j| j.get("id").and_then(|x| x.as_str()).map(str::to_string))
            } else {
                Some(s.to_string())
            }
        }
        Value::Object(o) => o.get("id").and_then(|x| x.as_str()).map(str::to_string),
        _ => None,
    }
}

/// Sum of every token column opencode records; None when the session has no usage.
fn token_total(r: &Value) -> Option<u64> {
    let mut sum = 0u64;
    for c in [
        "tokens_input",
        "tokens_output",
        "tokens_reasoning",
        "tokens_cache_read",
        "tokens_cache_write",
    ] {
        sum += r.get(c).and_then(|v| v.as_u64()).unwrap_or(0);
    }
    (sum > 0).then_some(sum)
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
        let sets = table_sets(&conn)?;
        let mut sessions = Vec::new();
        let mut seen: std::collections::HashSet<String> = Default::default();
        for t in &sets {
            // Batch content sizes and message counts with one GROUP BY instead of 3 small queries per session
            let mut db_size: std::collections::HashMap<String, u64> = Default::default();
            let mut msg_count: std::collections::HashMap<String, u64> = Default::default();
            for table in [t.message, t.part] {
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
            if dbutil::table_exists(&conn, t.message) {
                let sql = format!(
                    "SELECT session_id, COUNT(*) AS c FROM \"{}\" GROUP BY session_id",
                    t.message
                );
                for r in dbutil::select_rows_json(&conn, &sql)? {
                    let Some(sid) = r.get("session_id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let c = r.get("c").and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u64;
                    msg_count.insert(sid.to_string(), c);
                }
            }

            let rows =
                dbutil::select_rows_json(&conn, &format!("SELECT * FROM \"{}\"", t.session))?;
            for r in rows {
                let id = match r.get("id").and_then(|v| v.as_str()) {
                    Some(s) => s.to_string(),
                    None => continue,
                };
                if !seen.insert(id.clone()) {
                    continue; // same id present in the other (partially migrated) table
                }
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
                let cost = r.get("cost").and_then(|v| v.as_f64()).filter(|c| *c > 0.0);
                let archived = r
                    .get("time_archived")
                    .and_then(|v| v.as_i64())
                    .is_some_and(|ts| ts > 0);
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
                    tokens: token_total(&r),
                    cost_usd: cost,
                    model: model_name(r.get("model")),
                    parent_id,
                    archived,
                    source: json!({ "table": t.session }),
                });
            }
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
        let main = session
            .source
            .get("table")
            .and_then(|v| v.as_str())
            .filter(|t| matches!(*t, "session" | "session_v2"))
            .unwrap_or("session");
        // All descendants (incl. grandchildren), with a depth cap for cycle safety
        let all_ids: Vec<String> = dbutil::descendant_ids(&conn, main, &session.id, 8)?;
        let child_count = all_ids.len().saturating_sub(1);
        let all_literals: Vec<String> = all_ids.iter().map(|i| super::sql_literal(i)).collect();
        let in_list = all_literals.join(",");

        let mut snapshots = Vec::new();
        for sid in &all_literals {
            snapshots.push(SnapshotQuery {
                table: main.into(),
                sql: format!("SELECT * FROM \"{main}\" WHERE id={sid}"),
            });
        }
        let mut deletes = Vec::new();
        for t in [
            "session_message",
            "session_part",
            "message",
            "part",
            "todo",
            "session_share",
        ] {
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
        deletes.push(format!("DELETE FROM \"{main}\" WHERE id IN ({in_list})"));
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
        if session.source.get("table").and_then(|v| v.as_str()) == Some("session_v2") {
            return self.export_v2(&conn, &id, out);
        }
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
