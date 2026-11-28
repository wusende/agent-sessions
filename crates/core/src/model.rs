use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Supported agent kinds
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AgentKind {
    #[default]
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "zcode")]
    ZCode,
    #[serde(rename = "opencode")]
    Opencode,
    #[serde(rename = "grok")]
    Grok,
    #[serde(rename = "commandcode")]
    CommandCode,
    #[serde(rename = "omp")]
    Omp,
    #[serde(rename = "pi")]
    Pi,
}

impl AgentKind {
    /// Single source of truth for the agent list (adapters, stats, CLI help).
    pub const ALL: [AgentKind; 8] = [
        AgentKind::ClaudeCode,
        AgentKind::Codex,
        AgentKind::ZCode,
        AgentKind::Opencode,
        AgentKind::Grok,
        AgentKind::CommandCode,
        AgentKind::Omp,
        AgentKind::Pi,
    ];

    pub fn key(&self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "claude-code",
            AgentKind::Codex => "codex",
            AgentKind::ZCode => "zcode",
            AgentKind::Opencode => "opencode",
            AgentKind::Grok => "grok",
            AgentKind::CommandCode => "commandcode",
            AgentKind::Omp => "omp",
            AgentKind::Pi => "pi",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::ZCode => "ZCode",
            AgentKind::Opencode => "opencode",
            AgentKind::Grok => "grok",
            AgentKind::CommandCode => "Command Code",
            AgentKind::Omp => "omp",
            AgentKind::Pi => "pi",
        }
    }

    pub fn parse_key(s: &str) -> Option<Self> {
        let s = s.to_lowercase();
        Some(match s.as_str() {
            "claude-code" | "claude" | "cc" => AgentKind::ClaudeCode,
            "codex" => AgentKind::Codex,
            "zcode" => AgentKind::ZCode,
            "opencode" => AgentKind::Opencode,
            "grok" => AgentKind::Grok,
            "commandcode" | "command-code" => AgentKind::CommandCode,
            "omp" => AgentKind::Omp,
            "pi" => AgentKind::Pi,
            _ => return None,
        })
    }

    pub fn all() -> &'static [AgentKind] {
        &Self::ALL
    }
}

/// Unified session record. `source` holds adapter-private location info (paths/coordinates),
/// filled during scan, consumed by plan_delete, opaque to callers.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Session {
    pub id: String,
    pub agent: AgentKind,
    pub project: Option<String>,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub created: Option<DateTime<Utc>>,
    pub updated: Option<DateTime<Utc>>,
    pub size_bytes: u64,
    pub message_count: Option<u64>,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub model: Option<String>,
    /// Sub-agent sessions point at their parent session id
    pub parent_id: Option<String>,
    pub archived: bool,
    #[serde(default)]
    pub source: serde_json::Value,
}

impl Session {
    /// Adapter-private path from `source` (e.g. "jsonl", "dir"); None when absent or empty.
    pub fn source_path(&self, key: &str) -> Option<std::path::PathBuf> {
        self.source
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
    }

    /// Display title: prefers title, falls back to truncated first_prompt
    pub fn display_title(&self) -> String {
        if let Some(t) = &self.title {
            let t = t.trim();
            if !t.is_empty() {
                return truncate_line(t, 60);
            }
        }
        if let Some(p) = &self.first_prompt {
            let p = p.trim();
            if !p.is_empty() {
                return truncate_line(p, 60);
            }
        }
        "(无标题)".to_string()
    }
}

pub fn truncate_line(s: &str, max_chars: usize) -> String {
    let s = s.replace(['\n', '\r'], " ");
    let s = s.trim();
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let t: String = s.chars().take(max_chars).collect();
        format!("{}…", t.trim_end())
    }
}

/// Human-readable byte size
pub fn human_size(bytes: u64) -> String {
    bytesize::to_string(bytes, true)
}

/// Parses "30d" / "12h" / "45m" / "90d" etc. Non-positive durations are rejected:
/// `--older-than -1d` / `0d` must never silently widen a deletion to everything.
pub fn parse_human_duration(s: &str) -> Option<chrono::Duration> {
    let s = s.trim().to_lowercase();
    let (num, unit) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic())?);
    let n: i64 = num.trim().parse().ok()?;
    if n <= 0 {
        return None;
    }
    match unit {
        "d" | "day" | "days" => Some(chrono::Duration::days(n)),
        "h" | "hour" | "hours" => Some(chrono::Duration::hours(n)),
        "m" | "min" | "minutes" => Some(chrono::Duration::minutes(n)),
        "w" | "week" | "weeks" => Some(chrono::Duration::weeks(n)),
        _ => None,
    }
}

/// Parses "10M" / "1G" / "500K" / "10MB" etc.
pub fn parse_human_size(s: &str) -> Option<u64> {
    s.parse::<bytesize::ByteSize>().map(|b| b.as_u64()).ok()
}

/// Parses various time representations (sqlite integer ms/s, ISO strings)
pub fn parse_ts_value(v: &serde_json::Value) -> Option<DateTime<Utc>> {
    match v {
        serde_json::Value::Number(n) => {
            if let Some(ms) = n.as_i64() {
                // Heuristic: epoch ms > 10^12; epoch seconds > 10^9
                if ms > 1_000_000_000_000 {
                    DateTime::from_timestamp_millis(ms)
                } else if ms > 1_000_000_000 {
                    DateTime::from_timestamp(ms, 0)
                } else {
                    None
                }
            } else {
                n.as_f64()
                    .and_then(|f| DateTime::from_timestamp_millis((f * 1000.0) as i64))
            }
        }
        serde_json::Value::String(s) => {
            if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                return Some(dt.with_timezone(&Utc));
            }
            // Try omp directory-name style times like "2026-11-17T09-40-38-584Z" (needs 23 ASCII bytes to avoid slice panics)
            if s.len() >= 23 && s.is_ascii() {
                let norm = format!(
                    "{}-{}-{}T{}:{}:{}.{}Z",
                    &s[0..4],
                    &s[5..7],
                    &s[8..10],
                    &s[11..13],
                    &s[14..16],
                    &s[17..19],
                    s[20..23].trim_end_matches('-')
                );
                if let Ok(dt) = DateTime::parse_from_rfc3339(&norm) {
                    return Some(dt.with_timezone(&Utc));
                }
            }
            None
        }
        _ => None,
    }
}
