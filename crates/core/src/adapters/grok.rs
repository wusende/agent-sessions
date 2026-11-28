use anyhow::Result;
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::dbutil::dir_size;
use crate::model::{parse_ts_value, AgentKind, Session};
use crate::traits::{AgentAdapter, DeletePlan, FileMove, JsonlFilter};

/// Grok CLI: `~/.grok/sessions/<url-encoded path>/<uuid>/`
pub struct GrokAdapter {
    pub root: PathBuf, // ~/.grok
}

impl GrokAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".grok"),
        }
    }
}

fn parse_summary(dir: &Path) -> Option<Value> {
    let s = std::fs::read_to_string(dir.join("summary.json")).ok()?;
    serde_json::from_str(&s).ok()
}

impl AgentAdapter for GrokAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Grok
    }

    fn detect(&self) -> bool {
        self.root.join("sessions").is_dir()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        use rayon::prelude::*;
        let sessions_root = self.root.join("sessions");
        let proj_dirs: Vec<PathBuf> = std::fs::read_dir(&sessions_root)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();

        let sessions: Vec<Vec<Session>> = proj_dirs
            .par_iter()
            .filter_map(|proj| {
                let project = percent_decode_str(
                    &proj.file_name().unwrap_or_default().to_string_lossy(),
                )
                .decode_utf8()
                .map(|s| s.to_string())
                .ok();
                let Ok(entries) = std::fs::read_dir(proj) else { return None };
                let mut out = Vec::new();
                for e in entries.flatten() {
                    let dir = e.path();
                    if !dir.is_dir() {
                        continue;
                    }
                    let id = dir.file_name()?.to_string_lossy().to_string();
                    if !super::cc_common::uuidish(&id) {
                        continue;
                    }
                    let summary = parse_summary(&dir);
                    let get_str = |k: &str| {
                        summary
                            .as_ref()
                            .and_then(|s| s.get(k))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    };
                    let title = get_str("generated_title").or_else(|| get_str("session_summary"));
                    let created = summary.as_ref().and_then(|s| s.get("created_at")).and_then(parse_ts_value);
                    let updated = summary.as_ref().and_then(|s| s.get("updated_at")).and_then(parse_ts_value);
                    let updated = updated.or_else(|| {
                        std::fs::metadata(&dir).and_then(|m| m.modified()).ok().map(|t| t.into())
                    });
                    let message_count = summary
                        .as_ref()
                        .and_then(|s| s.get("num_messages"))
                        .and_then(|v| v.as_u64());
                    let model = get_str("current_model_id");
                    let size = dir_size(&dir);
                    out.push(Session {
                        id,
                        agent: AgentKind::Grok,
                        project: project.clone(),
                        title,
                        first_prompt: None,
                        created,
                        updated,
                        size_bytes: size,
                        message_count,
                        tokens: None,
                        cost_usd: None,
                        model,
                        parent_id: None,
                        archived: false,
                        source: json!({
                            "dir": dir.display().to_string(),
                            "prompt_history": proj.join("prompt_history.jsonl").display().to_string(),
                        }),
                    });
                }
                (!out.is_empty()).then_some(out)
            })
            .collect();
        let mut all: Vec<Session> = sessions.into_iter().flatten().collect();
        all.sort_by(|a, b| {
            b.updated
                .unwrap_or_default()
                .cmp(&a.updated.unwrap_or_default())
        });
        Ok(all)
    }

    fn plan_delete(&self, session: &Session) -> Result<DeletePlan> {
        let mut plan = DeletePlan {
            session: session.clone(),
            ..Default::default()
        };
        if let Some(dir) = session.source.get("dir").and_then(|v| v.as_str()) {
            let dir = PathBuf::from(dir);
            if dir.is_dir() {
                plan.file_moves.push(FileMove { path: dir });
            }
        }
        // Scrub prompt_history.jsonl entries that reference the session by sessionId
        if let Some(ph) = session
            .source
            .get("prompt_history")
            .and_then(|v| v.as_str())
        {
            let path = PathBuf::from(ph);
            if path.exists() {
                if let Ok(s) = std::fs::read_to_string(&path) {
                    let k1 = format!("\"sessionId\":\"{}\"", session.id);
                    let k2 = format!("\"sessionId\": \"{}\"", session.id);
                    if s.contains(&k1) || s.contains(&k2) {
                        plan.jsonl_filters.push(JsonlFilter {
                            path,
                            keys: vec![k1, k2],
                        });
                    }
                }
            }
        }
        Ok(plan)
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let dir = PathBuf::from(
            session
                .source
                .get("dir")
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        let chat = dir.join("chat_history.jsonl");
        let content = std::fs::read_to_string(&chat)?;
        let mut out = String::from("# 会话导出(grok)\n\n");
        for line in content.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            // Defensive: locate the role/message fields
            let role = v
                .get("role")
                .or_else(|| v.get("message").and_then(|m| m.get("role")))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            let texts = {
                let mut t = Vec::new();
                super::cc_common::collect_texts(&v, &mut t, 0);
                t
            };
            if texts.is_empty() {
                continue;
            }
            let who = match role {
                "user" => "🧑 用户",
                "assistant" => "🤖 Grok",
                _ => continue,
            };
            out.push_str(&format!("## {}\n\n{}\n\n", who, texts.join("\n\n")));
        }
        Ok(out)
    }
}
