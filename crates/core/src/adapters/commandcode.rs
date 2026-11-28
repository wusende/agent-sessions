use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

use super::cc_common::{analyze_cc_jsonl, uuidish};
use crate::dbutil::dir_size;
use crate::model::{AgentKind, Session};
use crate::traits::{AgentAdapter, DeletePlan, FileMove, JsonlFilter};

/// Command Code: `~/.commandcode` (CC-family variant)
pub struct CommandCodeAdapter {
    pub root: PathBuf,
}

impl CommandCodeAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".commandcode"),
        }
    }
}

impl AgentAdapter for CommandCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::CommandCode
    }

    fn detect(&self) -> bool {
        self.root.join("projects").is_dir()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        use rayon::prelude::*;
        let projects = self.root.join("projects");
        let proj_dirs: Vec<PathBuf> = std::fs::read_dir(&projects)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();

        let sessions: Vec<Vec<Session>> = proj_dirs
            .par_iter()
            .filter_map(|proj| {
                let Ok(files) = std::fs::read_dir(proj) else { return None };
                let mut out = Vec::new();
                for f in files.flatten() {
                    let path = f.path();
                    let name = match path.file_name() {
                        Some(n) => n.to_string_lossy().to_string(),
                        None => continue,
                    };
                    if !(name.ends_with(".jsonl") && !name.ends_with(".checkpoints.jsonl")) {
                        continue;
                    }
                    let stem = name.trim_end_matches(".jsonl").to_string();
                    if !uuidish(&stem) {
                        continue;
                    }
                    let meta_path = proj.join(format!("{}.meta.json", stem));
                    let meta: serde_json::Value = std::fs::read_to_string(&meta_path)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or(serde_json::Value::Null);
                    let meta_title = meta
                        .get("title")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string());
                    let info = analyze_cc_jsonl(&path);
                    let cps = proj.join(format!("{}.checkpoints.jsonl", stem));
                    let fh = self.root.join("file-history").join(&stem);
                    let mut size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    size += std::fs::metadata(&meta_path).map(|m| m.len()).unwrap_or(0);
                    if cps.exists() {
                        size += std::fs::metadata(&cps).map(|m| m.len()).unwrap_or(0);
                    }
                    if fh.is_dir() {
                        size += dir_size(&fh);
                    }
                    let updated = std::fs::metadata(&path).and_then(|m| m.modified()).ok().map(|t| t.into());
                    out.push(Session {
                        id: stem.clone(),
                        agent: AgentKind::CommandCode,
                        project: info.cwd.clone().or_else(|| Some(proj.display().to_string())),
                        title: meta_title.or(info.title),
                        first_prompt: info.first_prompt,
                        created: info.created,
                        updated,
                        size_bytes: size,
                        message_count: None,
                        tokens: info.tokens,
                        cost_usd: info.cost_usd,
                        model: info.model,
                        parent_id: None,
                        archived: false,
                        source: json!({
                            "jsonl": path.display().to_string(),
                            "meta": if meta_path.exists() { Some(meta_path.display().to_string()) } else { None },
                            "checkpoints": if cps.exists() { Some(cps.display().to_string()) } else { None },
                            "file_history": if fh.is_dir() { Some(fh.display().to_string()) } else { None },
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
        for key in ["jsonl", "meta", "checkpoints", "file_history"] {
            if let Some(path) = session.source_path(key) {
                if path.exists() {
                    plan.file_moves.push(FileMove { path });
                }
            }
        }
        let hist = self.root.join("history.jsonl");
        if hist.exists() {
            plan.jsonl_filters.push(JsonlFilter {
                path: hist,
                keys: vec![
                    format!("\"sessionId\":\"{}\"", session.id),
                    format!("\"sessionId\": \"{}\"", session.id),
                ],
            });
        }
        Ok(plan)
    }

    fn process_names(&self) -> Vec<String> {
        vec!["commandcode".into(), "command-code".into()]
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let jsonl = session
            .source_path("jsonl")
            .ok_or_else(|| anyhow::anyhow!("会话缺少 jsonl 路径信息,无法导出"))?;
        // Command Code uses pi-style events: {"type":"message","message":{"role","content"}}.
        super::cc_common::export_message_stream(&jsonl, "# 会话导出(Command Code)\n\n", |o| {
            if o.get("type").and_then(|v| v.as_str()) != Some("message") {
                return None;
            }
            let m = o.get("message")?;
            let who = match m.get("role").and_then(|v| v.as_str()) {
                Some("user") => "🧑 用户",
                Some("assistant") => "🤖 Command Code",
                _ => return None,
            };
            let text = super::cc_common::content_text(m.get("content")?)?;
            let ts = o
                .get("timestamp")
                .or_else(|| m.get("timestamp"))
                .and_then(super::cc_common::fmt_short_any);
            Some((who.to_string(), ts, text))
        })
    }
}
