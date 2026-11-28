use anyhow::Result;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::dbutil::{self, dir_size};
use crate::model::{parse_ts_value, truncate_line, AgentKind, Session};
use crate::traits::{AgentAdapter, DeletePlan, FileMove};

/// omp: `~/.omp/agent/sessions/<project>/<ts>_<uuid>/` directory plus a same-named .jsonl
pub struct OmpAdapter {
    pub root: PathBuf, // ~/.omp/agent
}

impl OmpAdapter {
    pub fn from_home(home: &Path) -> Self {
        Self {
            root: home.join(".omp").join("agent"),
        }
    }
}

impl AgentAdapter for OmpAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Omp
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
                let project = proj.file_name()?.to_string_lossy().trim_matches('-').to_string();
                let Ok(entries) = std::fs::read_dir(proj) else { return None };
                let mut out = Vec::new();
                let mut seen: std::collections::HashSet<String> = Default::default();
                for e in entries.flatten() {
                    let path = e.path();
                    let name = path.file_name()?.to_string_lossy().to_string();
                    // Directory shaped like 2026-11-17T09-40-38-584Z_01a1e8e1-... or a same-named .jsonl
                    let base = if path.is_dir() {
                        name.clone()
                    } else if name.ends_with(".jsonl") && seen.contains(name.trim_end_matches(".jsonl")) {
                        continue; // Already covered by the directory pass
                    } else if name.ends_with(".jsonl") {
                        name.trim_end_matches(".jsonl").to_string()
                    } else {
                        continue;
                    };
                    if !seen.insert(base.clone()) {
                        continue;
                    }
                    let dir = proj.join(&base);
                    let jsonl = proj.join(format!("{}.jsonl", base));
                    let stat_target = if dir.is_dir() { dir.clone() } else { jsonl.clone() };
                    let mut size = 0u64;
                    if dir.is_dir() {
                        size += dir_size(&dir);
                    }
                    if jsonl.exists() {
                        size += std::fs::metadata(&jsonl).map(|m| m.len()).unwrap_or(0);
                    }
                    // Metadata: timestamp prefix from the dir name + first jsonl line
                    let created = parse_ts_value(&json!(base.split('_').next().unwrap_or("")));
                    let mut title = None;
                    let mut first_prompt = None;
                    let mut updated = None;
                    if let Ok((head, _)) = dbutil::head_tail(&jsonl, 16 * 1024, 0) {
                        for obj in dbutil::parse_jsonl_lines(&head) {
                            if title.is_none() {
                                title = obj
                                    .get("title")
                                    .or_else(|| obj.get("thread_name"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| truncate_line(s, 80));
                            }
                            if first_prompt.is_none() {
                                first_prompt = obj
                                    .get("message")
                                    .or_else(|| obj.get("prompt"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| truncate_line(s, 300));
                            }
                            if updated.is_none() {
                                updated = obj.get("timestamp").and_then(parse_ts_value);
                            }
                        }
                    }
                    let updated = updated.or_else(|| {
                        std::fs::metadata(&stat_target)
                            .and_then(|m| m.modified())
                            .ok()
                            .map(|t| t.into())
                    });
                    out.push(Session {
                        id: base.clone(),
                        agent: AgentKind::Omp,
                        project: Some(project.clone()),
                        title,
                        first_prompt,
                        created,
                        updated,
                        size_bytes: size,
                        message_count: None,
                        tokens: None,
                        cost_usd: None,
                        model: None,
                        parent_id: None,
                        archived: false,
                        source: json!({
                            "dir": if dir.is_dir() { Some(dir.display().to_string()) } else { None },
                            "jsonl": if jsonl.exists() { Some(jsonl.display().to_string()) } else { None },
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
        for key in ["dir", "jsonl"] {
            if let Some(p) = session.source.get(key).and_then(|v| v.as_str()) {
                let path = PathBuf::from(p);
                if path.exists() {
                    plan.file_moves.push(FileMove { path });
                }
            }
        }
        // agent.db/history.db are small and their schema is not fully confirmed; skip conservatively
        plan.warnings
            .push("omp 的 agent.db/history.db 体量小且 schema 未确认,不做库清理".into());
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
        let content = std::fs::read_to_string(&jsonl)?;
        let mut out = String::from("# 会话导出(omp)\n\n");
        for line in content.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let role = v
                .get("role")
                .or_else(|| v.get("type"))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            let mut texts = Vec::new();
            super::cc_common::collect_texts(&v, &mut texts, 0);
            if texts.is_empty() {
                continue;
            }
            let who = match role {
                "user" | "prompt" => "🧑 用户",
                "assistant" | "agent" | "response" => "🤖 omp",
                _ => continue,
            };
            out.push_str(&format!("## {}\n\n{}\n\n", who, texts.join("\n\n")));
        }
        Ok(out)
    }
}
