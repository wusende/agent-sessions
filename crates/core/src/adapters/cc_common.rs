use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::dbutil::{head_tail, parse_jsonl_lines};
use crate::model::truncate_line;

/// Sampled parse result of a CC-family jsonl (claude code / commandcode)
#[derive(Debug, Default, Clone)]
pub struct CcScan {
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub cwd: Option<String>,
    pub created: Option<DateTime<Utc>>,
    pub cost_usd: Option<f64>,
    pub tokens: Option<u64>,
    pub model: Option<String>,
}

fn is_uuidish(name: &str) -> bool {
    name.len() >= 32 && name.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

pub fn uuidish(name: &str) -> bool {
    is_uuidish(name)
}

/// Extract real user input from a user message line (excludes injections, tool results, slash-command wrappers)
fn user_text(obj: &Value) -> Option<String> {
    if obj.get("type")?.as_str()? != "user" {
        return None;
    }
    if obj
        .get("isSidechain")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || obj.get("isMeta").and_then(|v| v.as_bool()).unwrap_or(false)
        || obj
            .get("isCompactSummary")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        || obj
            .get("isVisibleInTranscriptOnly")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return None;
    }
    if let Some(ps) = obj.get("promptSource").and_then(|v| v.as_str()) {
        // queued/sdk sources are also accepted; skip unknown ones
        if !matches!(ps, "typed" | "queued" | "sdk") {
            return None;
        }
    }
    let content = obj.get("message")?.get("content")?;
    let text = match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(arr) => arr.iter().find_map(|item| {
            if item.get("type")?.as_str()? == "text" {
                item.get("text")
                    .and_then(|t| t.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        }),
        _ => None,
    }?;
    let text = text.trim();
    if text.is_empty()
        || text.starts_with("<command-")
        || text.starts_with("<local-command")
        || text.starts_with("Caveat:")
    {
        return None;
    }
    Some(text.to_string())
}

fn parse_epoch_ts(v: &Value) -> Option<DateTime<Utc>> {
    if let Some(s) = v.as_str() {
        return DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.with_timezone(&Utc));
    }
    None
}

/// Sample-parse a CC-family session jsonl: first 64KB + last 16KB
pub fn analyze_cc_jsonl(path: &Path) -> CcScan {
    let mut out = CcScan::default();
    let Ok((head, tail)) = head_tail(path, 64 * 1024, 16 * 1024) else {
        return out;
    };
    for obj in parse_jsonl_lines(&head) {
        if out.cwd.is_none() {
            out.cwd = obj
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if out.created.is_none() {
            out.created = obj.get("timestamp").and_then(parse_epoch_ts);
        }
        if out.model.is_none() {
            out.model = obj
                .get("message")
                .and_then(|m| m.get("model"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if out.first_prompt.is_none() {
            if let Some(text) = user_text(&obj) {
                out.title = Some(truncate_line(&text, 80));
                out.first_prompt = Some(truncate_line(&text, 300));
            }
        }
    }
    // Tail section: cost-state records
    for obj in parse_jsonl_lines(&tail) {
        if obj.get("type").and_then(|v| v.as_str()) == Some("cost-state") {
            if let Some(c) = obj.get("totalCostUSD").and_then(|v| v.as_f64()) {
                out.cost_usd = Some(c);
            }
            let mut token_sum = 0u64;
            if let Some(mu) = obj.get("modelUsage").and_then(|v| v.as_object()) {
                for (k, v) in mu {
                    if k.to_lowercase().contains("token") {
                        if let Some(n) = v.as_u64() {
                            token_sum += n;
                        }
                    } else if let Some(inner) = v.as_object() {
                        for (ik, iv) in inner {
                            if ik.to_lowercase().contains("token") {
                                if let Some(n) = iv.as_u64() {
                                    token_sum += n;
                                }
                            }
                        }
                        if out.model.is_none() {
                            out.model = Some(k.clone());
                        }
                    }
                }
            }
            if token_sum > 0 {
                out.tokens = Some(token_sum);
            }
        }
    }
    out
}

/// ISO timestamp -> short format (for transcript display)
pub fn fmt_short_ts(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let dt = DateTime::parse_from_rfc3339(s).ok()?;
    Some(dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
}

/// Arbitrary time value (ISO string / epoch millis) -> short format
pub fn fmt_short_any(v: &Value) -> Option<String> {
    crate::model::parse_ts_value(v)
        .map(|dt| dt.with_timezone(&Local).format("%m-%d %H:%M").to_string())
}

/// CC-family export: stream line by line, extract user/assistant text (with per-message timestamps)
pub fn export_cc_like(path: &Path, assistant_label: &str) -> Result<String> {
    let mut buf = Vec::new();
    let f = std::fs::File::open(path)?;
    let reader = BufReader::new(f);
    let mut total = 0usize;
    const CAP: usize = 2 * 1024 * 1024;
    for line in reader.lines() {
        let Ok(line) = line else { continue };
        let Ok(obj) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let t = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match t {
            "user" => {
                if let Some(text) = user_text(&obj) {
                    match obj.get("timestamp").and_then(fmt_short_ts) {
                        Some(ts) => buf.push(format!("## 🧑 用户\n\n⏱ {}\n\n{}\n", ts, text)),
                        None => buf.push(format!("## 🧑 用户\n\n{}\n", text)),
                    }
                }
            }
            "assistant" => {
                if obj
                    .get("isSidechain")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                {
                    continue;
                }
                let mut parts = Vec::new();
                if let Some(arr) = obj
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                {
                    for item in arr {
                        if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                                parts.push(text.to_string());
                            }
                        }
                    }
                }
                if !parts.is_empty() {
                    match obj.get("timestamp").and_then(fmt_short_ts) {
                        Some(ts) => buf.push(format!(
                            "## 🤖 {}\n\n⏱ {}\n\n{}\n",
                            assistant_label,
                            ts,
                            parts.join("\n\n")
                        )),
                        None => buf.push(format!(
                            "## 🤖 {}\n\n{}\n",
                            assistant_label,
                            parts.join("\n\n")
                        )),
                    }
                }
            }
            _ => {}
        }
        total += line.len();
        if total > CAP {
            buf.push("\n\n> (会话过长,导出已截断)\n".to_string());
            break;
        }
    }
    let mut out = String::new();
    out.push_str(&format!("# 会话导出({})\n\n", assistant_label));
    for b in buf {
        out.push_str(&b);
        out.push('\n');
    }
    Ok(out)
}

/// Order clause for an opencode/zcode-style `part` table. Different versions add
/// or drop `time_created`/`sequence`; ordering by a missing column would fail.
pub fn part_order(conn: &rusqlite::Connection, table: &str) -> String {
    let mut cols = Vec::new();
    if crate::dbutil::has_column(conn, table, "time_created") {
        cols.push("time_created");
    }
    if crate::dbutil::has_column(conn, table, "sequence") {
        cols.push("sequence");
    } else if crate::dbutil::has_column(conn, table, "id") {
        cols.push("id");
    }
    if cols.is_empty() {
        "rowid".to_string()
    } else {
        cols.join(", ")
    }
}

/// Extract display text from a content value: either a plain string or an array
/// of blocks (`{"type":"text","text":...}`). Thinking/tool blocks are ignored.
pub fn content_text(v: &Value) -> Option<String> {
    fn is_context_noise(t: &str) -> bool {
        let t = t.trim_start();
        t.starts_with("<user_info>")
            || t.starts_with("<environment_context>")
            || t.starts_with("<user_instructions>")
            || t.starts_with("<INSTRUCTIONS>")
            || t.starts_with("# AGENTS.md instructions for")
    }
    fn block_text(b: &Value) -> Option<&str> {
        let ty = b.get("type").and_then(|t| t.as_str())?;
        if !matches!(ty, "text" | "input_text" | "output_text") {
            return None;
        }
        b.get("text")
            .and_then(|t| t.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !is_context_noise(s))
    }
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty() && !is_context_noise(t)).then(|| t.to_string())
        }
        Value::Array(arr) => {
            let parts: Vec<&str> = arr.iter().filter_map(block_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n\n"))
        }
        _ => None,
    }
}

/// Append one transcript block in the format `transcript::parse_export` expects.
pub fn append_message(out: &mut String, who: &str, ts: Option<String>, text: &str) {
    out.push_str(&format!("## {}\n\n", who));
    if let Some(ts) = ts {
        out.push_str(&format!("⏱ {}\n\n", ts));
    }
    out.push_str(text.trim_end());
    out.push_str("\n\n");
}

/// Read a jsonl file line by line and collect user/assistant text blocks.
/// `pick` maps one parsed line to `(who, text)`; None skips the line.
/// Stops with a marker once the export exceeds 2 MB.
pub fn export_message_stream(
    path: &Path,
    header: &str,
    mut pick: impl FnMut(&Value) -> Option<(String, Option<String>, String)>,
) -> Result<String> {
    use std::io::BufRead;
    let mut out = String::from(header);
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut buf = String::new();
    loop {
        buf.clear();
        if reader.read_line(&mut buf)? == 0 {
            break;
        }
        let Ok(obj) = serde_json::from_str::<Value>(buf.trim()) else {
            continue;
        };
        if let Some((who, ts, text)) = pick(&obj) {
            append_message(&mut out, &who, ts, &text);
            if out.len() > 2 * 1024 * 1024 {
                out.push_str("\n> (会话过长,导出已截断)\n");
                break;
            }
        }
    }
    Ok(out)
}

/// Recursively collect "text" string fields from any JSON value (defensive; used by zcode/opencode exports)
pub fn collect_texts(v: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 6 {
        return;
    }
    match v {
        Value::String(_) => {}
        Value::Array(arr) => {
            for it in arr {
                collect_texts(it, out, depth + 1);
            }
        }
        Value::Object(obj) => {
            if let Some(t) = obj.get("text").and_then(|t| t.as_str()) {
                if !t.trim().is_empty() {
                    out.push(t.to_string());
                }
            }
            for (_, child) in obj {
                collect_texts(child, out, depth + 1);
            }
        }
        _ => {}
    }
}

/// DB cell storing JSON as TEXT -> JSON Value (defensive)
pub fn parse_data_cell(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
        Value::Null => Value::Null,
        other => other.clone(),
    }
}
