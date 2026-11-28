use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

use crate::model::{AgentKind, Session};
use crate::traits::{AgentAdapter, DeletePlan, FileMove};

/// pi: `~/.pi/agent/sessions/<project>/<session>.json` (rarely any local data; implemented defensively)
pub struct PiAdapter {
    pub root: PathBuf, // ~/.pi/agent
}

impl PiAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".pi").join("agent"),
        }
    }
}

impl AgentAdapter for PiAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Pi
    }

    fn detect(&self) -> bool {
        self.root.join("sessions").is_dir()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        let sessions_root = self.root.join("sessions");
        let mut sessions = Vec::new();
        for proj in std::fs::read_dir(&sessions_root)?.filter_map(|e| e.ok()) {
            let proj_path = proj.path();
            if !proj_path.is_dir() {
                continue;
            }
            let project = proj_path
                .file_name()
                .map(|s| s.to_string_lossy().trim_matches('-').to_string());
            for e in std::fs::read_dir(&proj_path)?.flatten() {
                let path = e.path();
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                if !(name.ends_with(".json") || name.ends_with(".jsonl")) {
                    continue;
                }
                let id = name
                    .trim_end_matches(".jsonl")
                    .trim_end_matches(".json")
                    .to_string();
                let meta = std::fs::metadata(&path).ok();
                let mtime = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .map(|t| t.into());
                let size = meta.map(|m| m.len()).unwrap_or(0);
                sessions.push(Session {
                    id,
                    agent: AgentKind::Pi,
                    project: project.clone(),
                    title: None,
                    first_prompt: None,
                    created: mtime,
                    updated: mtime,
                    size_bytes: size,
                    message_count: None,
                    tokens: None,
                    cost_usd: None,
                    model: None,
                    parent_id: None,
                    archived: false,
                    source: json!({ "path": path.display().to_string() }),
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
        if let Some(path) = session.source_path("path") {
            if path.exists() {
                plan.file_moves.push(FileMove { path });
            }
        }
        Ok(plan)
    }

    fn process_names(&self) -> Vec<String> {
        vec!["pi".into()]
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let path = session
            .source_path("path")
            .ok_or_else(|| anyhow::anyhow!("会话缺少文件路径信息,无法导出"))?;
        // pi JSONL: {"type":"message","message":{"role","content","timestamp"}}.
        super::cc_common::export_message_stream(&path, "# 会话导出(pi)\n\n", |o| {
            if o.get("type").and_then(|v| v.as_str()) != Some("message") {
                return None;
            }
            let m = o.get("message")?;
            let who = match m.get("role").and_then(|v| v.as_str()) {
                Some("user") => "🧑 用户",
                Some("assistant") => "🤖 pi",
                _ => return None,
            };
            let text = super::cc_common::content_text(m.get("content")?)?;
            let ts = m
                .get("timestamp")
                .and_then(super::cc_common::fmt_short_any)
                .or_else(|| o.get("timestamp").and_then(super::cc_common::fmt_short_any));
            Some((who.to_string(), ts, text))
        })
    }
}
