use anyhow::Result;
use serde_json::json;
use std::path::{Path, PathBuf};

use super::cc_common::{analyze_cc_jsonl, export_cc_like, uuidish};
use crate::dbutil::dir_size;
use crate::model::{AgentKind, Session};
use crate::traits::{AgentAdapter, DeletePlan, FileMove, JsonEntriesFilter, JsonlFilter};

/// Claude Code:`~/.claude`
pub struct ClaudeCodeAdapter {
    pub root: PathBuf,
}

impl ClaudeCodeAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".claude"),
        }
    }

    fn projects_dir(&self) -> PathBuf {
        self.root.join("projects")
    }
}

impl AgentAdapter for ClaudeCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::ClaudeCode
    }

    fn detect(&self) -> bool {
        self.projects_dir().is_dir()
    }

    fn scan(&self) -> Result<Vec<Session>> {
        use rayon::prelude::*;
        let projects = self.projects_dir();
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
                    if !path.is_file() {
                        continue;
                    }
                    let name = path.file_name()?.to_string_lossy().to_string();
                    if !name.ends_with(".jsonl") {
                        continue;
                    }
                    let stem = name.trim_end_matches(".jsonl").to_string();
                    if !uuidish(&stem) {
                        continue;
                    }
                    let info = analyze_cc_jsonl(&path);
                    let session_dir = proj.join(&stem);
                    let mut size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    if session_dir.is_dir() {
                        size += dir_size(&session_dir);
                    }
                    let updated = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .map(|t| t.into());
                    out.push(Session {
                        id: stem.clone(),
                        agent: AgentKind::ClaudeCode,
                        project: info.cwd.clone(),
                        title: info.title.clone(),
                        first_prompt: info.first_prompt.clone(),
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
                            "dir": if session_dir.is_dir() { Some(session_dir.display().to_string()) } else { None },
                            "project_dir": proj.display().to_string(),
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
        let jsonl = PathBuf::from(
            session
                .source
                .get("jsonl")
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        if jsonl.as_os_str().is_empty() || !jsonl.exists() {
            plan.warnings.push("主 jsonl 不存在,仅清理索引".into());
        } else {
            plan.file_moves.push(FileMove {
                path: jsonl.clone(),
            });
        }
        if let Some(dir) = session.source.get("dir").and_then(|v| v.as_str()) {
            let dir = PathBuf::from(dir);
            if dir.is_dir() {
                plan.file_moves.push(FileMove { path: dir });
            }
        }
        let fh = self.root.join("file-history").join(&session.id);
        if fh.is_dir() {
            plan.file_moves.push(FileMove { path: fh });
        }
        let env = self.root.join("session-env").join(&session.id);
        if env.is_dir() {
            plan.file_moves.push(FileMove { path: env });
        }
        // Input history (dangling entries tolerated; cleaned up alongside)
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
        // sessions-index.json cache entries
        if let Some(pdir) = session.source.get("project_dir").and_then(|v| v.as_str()) {
            let idx = PathBuf::from(pdir).join("sessions-index.json");
            if idx.exists() {
                plan.json_entry_filters.push(JsonEntriesFilter {
                    path: idx,
                    session_id: session.id.clone(),
                });
            }
        }
        Ok(plan)
    }

    fn export_markdown(&self, session: &Session) -> Result<String> {
        let jsonl = PathBuf::from(
            session
                .source
                .get("jsonl")
                .and_then(|v| v.as_str())
                .unwrap_or_default(),
        );
        export_cc_like(&jsonl, "Claude")
    }
}
