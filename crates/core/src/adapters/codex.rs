use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::dbutil;
use crate::model::{parse_ts_value, truncate_line, AgentKind, Session};
use crate::traits::{AgentAdapter, DbOp, DeletePlan, FileMove, JsonlFilter, SnapshotQuery};

/// Codex CLI: `~/.codex`
pub struct CodexAdapter {
    pub root: PathBuf,
}

impl CodexAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".codex"),
        }
    }

    fn state_db(&self) -> PathBuf {
        self.root.join("state_5.sqlite")
    }

    /// Read the whole threads table from state_5.sqlite (read-only; empty on failure)
    fn threads_map(&self) -> HashMap<String, Value> {
        let mut map = HashMap::new();
        if let Ok(conn) = dbutil::open_read_only(&self.state_db()) {
            if dbutil::table_exists(&conn, "threads") {
                if let Ok(rows) = dbutil::select_rows_json(&conn, "SELECT * FROM threads") {
                    for r in rows {
                        if let Some(id) = r.get("id").and_then(|v| v.as_str()) {
                            map.insert(id.to_string(), r.clone());
                        }
                    }
                }
            }
        }
        map
    }

    /// session_index.jsonl → id → thread_name
    fn index_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::new();
        let p = self.root.join("session_index.jsonl");
        if let Ok(s) = std::fs::read_to_string(&p) {
            for line in s.lines() {
                if let Ok(v) = serde_json::from_str::<Value>(line) {
                    if let (Some(id), Some(name)) = (
                        v.get("id").and_then(|v| v.as_str()),
                        v.get("thread_name").and_then(|v| v.as_str()),
                    ) {
                        map.insert(id.to_string(), name.to_string());
                    }
                }
            }
        }
        map
    }
}

/// Injection noise text emitted by codex (not user input; excluded from exports)
fn is_injection_noise(t: &str) -> bool {
    t.starts_with("<environment_context>")
        || t.starts_with("<user_instructions>")
        || t.starts_with("<turn_aborted>")
}

fn first_user_text_from_rollout(head: &str, tail: &str) -> Option<String> {
    for obj in dbutil::parse_jsonl_lines(head)
        .into_iter()
        .chain(dbutil::parse_jsonl_lines(tail))
    {
        if obj.get("type").and_then(|v| v.as_str()) == Some("event_msg") {
            if let Some(p) = obj.get("payload") {
                if p.get("type").and_then(|v| v.as_str()) == Some("user_message") {
                    if let Some(m) = p.get("message").and_then(|v| v.as_str()) {
                        let m = m.trim();
                        if !m.is_empty() && !is_injection_noise(m) {
                            return Some(m.to_string());
                        }
                    }
                }
            }
        }
        if obj.get("type").and_then(|v| v.as_str()) == Some("response_item") {
            if let Some(p) = obj.get("payload") {
                if p.get("role").and_then(|v| v.as_str()) == Some("user") {
                    if let Some(arr) = p.get("content").and_then(|c| c.as_array()) {
                        for item in arr {
                            if item.get("type").and_then(|v| v.as_str()) == Some("input_text") {
                                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                    let t = t.trim();
                                    if !t.is_empty() && !is_injection_noise(t) {
                                        return Some(t.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn sum_token_fields(v: &Value) -> u64 {
    let mut sum = 0u64;
    match v {
        Value::Object(obj) => {
            for (k, val) in obj {
                if k.to_lowercase().contains("token") {
                    if let Some(n) = val.as_u64() {
                        sum += n;
                    }
                } else {
                    sum += sum_token_fields(val);
                }
            }
        }
        Value::Array(arr) => {
            for it in arr {
                sum += sum_token_fields(it);
            }
        }
        _ => {}
    }
    sum
}

impl AgentAdapter for CodexAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }

    fn detect(&self) -> bool {
        self.root.join("sessions").is_dir() || self.root.join("archived_sessions").is_dir()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        use rayon::prelude::*;
        let threads = self.threads_map();
        let idx = self.index_map();

        let mut files: Vec<(PathBuf, bool)> = Vec::new(); // (path, archived)
        let sessions_root = self.root.join("sessions");
        if sessions_root.is_dir() {
            for e in walkdir::WalkDir::new(&sessions_root)
                .max_depth(4)
                .follow_links(false)
                .into_iter()
                .filter_map(|e| e.ok())
            {
                if e.file_type().is_file() {
                    let name = e.file_name().to_string_lossy();
                    if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                        files.push((e.path().to_path_buf(), false));
                    }
                }
            }
        }
        let arch = self.root.join("archived_sessions");
        if arch.is_dir() {
            for e in std::fs::read_dir(&arch)?.flatten() {
                let p = e.path();
                let name = p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if name.starts_with("rollout-") && name.ends_with(".jsonl") {
                    files.push((p, true));
                }
            }
        }

        let sessions: Vec<Session> = files
            .par_iter()
            .filter_map(|(path, archived)| {
                let Ok((head, tail)) = dbutil::head_tail(path, 24 * 1024, 24 * 1024) else {
                    return None;
                };
                let meta = dbutil::parse_jsonl_lines(&head)
                    .into_iter()
                    .find(|o| o.get("type").and_then(|v| v.as_str()) == Some("session_meta"))?;
                let payload = meta.get("payload")?;
                let id = payload
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .or_else(|| payload.get("id").and_then(|v| v.as_str()))?
                    .to_string();
                let cwd = payload
                    .get("cwd")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let created = payload
                    .get("timestamp")
                    .and_then(parse_ts_value)
                    .or_else(|| meta.get("timestamp").and_then(parse_ts_value));
                let thread = threads.get(&id);
                let title = thread
                    .and_then(|t| t.get("title"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| idx.get(&id).cloned())
                    .or_else(|| {
                        first_user_text_from_rollout(&head, &tail).map(|t| truncate_line(&t, 80))
                    });
                let first_prompt = thread
                    .and_then(|t| t.get("first_user_message"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| truncate_line(s, 300))
                    .or_else(|| {
                        first_user_text_from_rollout(&head, &tail).map(|t| truncate_line(&t, 300))
                    });
                let tokens = thread
                    .and_then(|t| t.get("tokens_used"))
                    .and_then(|v| v.as_u64())
                    .or_else(|| {
                        // Fallback: tail token_usage_record
                        let sum = dbutil::parse_jsonl_lines(&tail)
                            .into_iter()
                            .filter(|o| {
                                o.get("type").and_then(|v| v.as_str()) == Some("token_usage_record")
                                    || o.get("type").and_then(|v| v.as_str()) == Some("event_msg")
                            })
                            .map(|o| sum_token_fields(&o))
                            .sum::<u64>();
                        (sum > 0).then_some(sum)
                    });
                let model = thread
                    .and_then(|t| t.get("model"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                let updated = thread
                    .and_then(|t| t.get("updated_at"))
                    .and_then(parse_ts_value)
                    .or_else(|| {
                        std::fs::metadata(path)
                            .and_then(|m| m.modified())
                            .ok()
                            .map(|t| t.into())
                    });
                let is_archived = *archived
                    || thread
                        .and_then(|t| t.get("archived"))
                        .and_then(|v| v.as_i64())
                        .map(|v| v != 0)
                        .unwrap_or(false);
                Some(Session {
                    id,
                    agent: AgentKind::Codex,
                    project: cwd,
                    title,
                    first_prompt,
                    created,
                    updated,
                    size_bytes: size,
                    message_count: None,
                    tokens,
                    cost_usd: None,
                    model,
                    parent_id: None,
                    archived: is_archived,
                    source: json!({ "path": path.display().to_string() }),
                })
            })
            .collect();

        let mut sessions = sessions;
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
        let tid = super::sqlsafe(&session.id);

        // 1. state_5.sqlite: the threads row (cascades to attachments/stage1_outputs)
        //    build snapshots/deletes only for tables that actually exist (schema-drift safe)
        let state = self.state_db();
        if state.exists() {
            if let Ok(conn) = dbutil::open_read_only(&state) {
                if dbutil::table_exists(&conn, "threads") {
                    let mut snapshots = vec![SnapshotQuery {
                        table: "threads".into(),
                        sql: format!("SELECT * FROM threads WHERE id='{tid}'"),
                    }];
                    let mut deletes = vec![format!("DELETE FROM threads WHERE id='{tid}'")];
                    // Child tables: snapshot + delete when present (re-inserted after threads)
                    for t in ["thread_attachments", "stage1_outputs"] {
                        if dbutil::table_exists(&conn, t) {
                            snapshots.push(SnapshotQuery {
                                table: t.to_string(),
                                sql: format!("SELECT * FROM \"{t}\" WHERE thread_id='{tid}'"),
                            });
                            deletes
                                .insert(0, format!("DELETE FROM \"{t}\" WHERE thread_id='{tid}'"));
                        }
                    }
                    plan.db_ops.push(DbOp {
                        db_path: state.clone(),
                        snapshots,
                        deletes,
                        note: Some(
                            "threads 行删除时 FK 级联清 thread_attachments/stage1_outputs".into(),
                        ),
                    });
                }
            }
        }
        // 2. thread_history_1.sqlite (rollout-derived projection)
        let th = self.root.join("thread_history_1.sqlite");
        if th.exists() {
            if let Ok(conn) = dbutil::open_read_only(&th) {
                let mut snapshots = Vec::new();
                let mut deletes = Vec::new();
                for t in [
                    "thread_items",
                    "thread_turns",
                    "thread_realtime_items",
                    "thread_history_projection_state",
                ] {
                    if dbutil::table_exists(&conn, t) {
                        snapshots.push(SnapshotQuery {
                            table: t.to_string(),
                            sql: format!("SELECT * FROM \"{t}\" WHERE thread_id='{tid}'"),
                        });
                        deletes.push(format!("DELETE FROM \"{t}\" WHERE thread_id='{tid}'"));
                    }
                }
                if !snapshots.is_empty() {
                    plan.db_ops.push(DbOp {
                        db_path: th,
                        snapshots,
                        deletes,
                        note: Some("thread_history 是 rollout 的派生投影,重投影可重建".into()),
                    });
                }
            }
        }
        // 3. logs_2.sqlite: diagnostic logs, deleted without snapshot
        let logs = self.root.join("logs_2.sqlite");
        if logs.exists() {
            plan.db_ops.push(DbOp {
                db_path: logs,
                snapshots: vec![],
                deletes: vec![format!("DELETE FROM logs WHERE thread_id='{tid}'")],
                note: Some("诊断日志表,不留快照;如需释放空间可手动 VACUUM".into()),
            });
        }
        // 4. rollout file
        if let Some(p) = session.source.get("path").and_then(|v| v.as_str()) {
            plan.file_moves.push(FileMove {
                path: PathBuf::from(p),
            });
        }
        // 5. input history / session index
        let hist = self.root.join("history.jsonl");
        if hist.exists() {
            plan.jsonl_filters.push(JsonlFilter {
                path: hist,
                keys: vec![
                    format!("\"session_id\":\"{}\"", session.id),
                    format!("\"session_id\": \"{}\"", session.id),
                ],
            });
        }
        let sidx = self.root.join("session_index.jsonl");
        if sidx.exists() {
            plan.jsonl_filters.push(JsonlFilter {
                path: sidx,
                keys: vec![format!("\"id\":\"{}\"", session.id)],
            });
        }
        Ok(plan)
    }

    fn process_names(&self) -> Vec<String> {
        vec!["codex".into()]
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let path = PathBuf::from(
            session
                .source
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        let (head, tail) = dbutil::head_tail(&path, 512 * 1024, 512 * 1024)?;
        let mut out = String::from("# 会话导出(Codex)\n\n");
        let mut total = 0usize;
        // In newer rollouts, response_item already contains all user messages;
        // event_msg user_message is a redundant copy, only needed by old versions without response_item user
        let mut saw_ri_user = false;
        for obj in dbutil::parse_jsonl_lines(&head)
            .into_iter()
            .chain(dbutil::parse_jsonl_lines(&tail))
        {
            let ty = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ty == "session_meta" {
                continue;
            }
            if ty == "response_item" {
                if let Some(p) = obj.get("payload") {
                    let role = p.get("role").and_then(|v| v.as_str()).unwrap_or("");
                    if role != "user" && role != "assistant" {
                        continue;
                    }
                    let mut texts = Vec::new();
                    if let Some(arr) = p.get("content").and_then(|c| c.as_array()) {
                        for it in arr {
                            if it.get("type").and_then(|v| v.as_str()) == Some("input_text")
                                || it.get("type").and_then(|v| v.as_str()) == Some("output_text")
                            {
                                if let Some(t) = it.get("text").and_then(|v| v.as_str()) {
                                    if !is_injection_noise(t.trim()) {
                                        texts.push(t.to_string());
                                    }
                                }
                            }
                        }
                    }
                    if !texts.is_empty() {
                        let who = if role == "user" {
                            "🧑 用户"
                        } else {
                            "🤖 Codex"
                        };
                        if role == "user" {
                            saw_ri_user = true;
                        }
                        let ts_line = obj
                            .get("timestamp")
                            .and_then(super::cc_common::fmt_short_ts)
                            .map(|t| format!("⏱ {}\n\n", t))
                            .unwrap_or_default();
                        out.push_str(&format!(
                            "## {}\n\n{}{}\n\n",
                            who,
                            ts_line,
                            texts.join("\n\n")
                        ));
                    }
                }
            } else if ty == "event_msg" {
                if let Some(p) = obj.get("payload") {
                    if p.get("type").and_then(|v| v.as_str()) == Some("user_message") {
                        if let Some(t) = p.get("message").and_then(|v| v.as_str()) {
                            if !is_injection_noise(t.trim()) && !saw_ri_user {
                                let ts_line = obj
                                    .get("timestamp")
                                    .and_then(super::cc_common::fmt_short_ts)
                                    .map(|s| format!("⏱ {}\n\n", s))
                                    .unwrap_or_default();
                                out.push_str(&format!("## 🧑 用户\n\n{}{}\n\n", ts_line, t));
                            }
                        }
                    }
                }
            }
            total += out.len();
            if total > 2 * 1024 * 1024 {
                out.push_str("\n> (会话过长,导出已截断)\n");
                break;
            }
        }
        Ok(out)
    }
}
