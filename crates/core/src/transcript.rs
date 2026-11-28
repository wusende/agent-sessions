//! Parse Markdown transcripts exported by the adapters into structured conversation blocks,
//! for TUI rendering in a coding-agent transcript style (reading flow like pi / omp / codex).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    Other,
}

#[derive(Debug, Clone)]
pub struct TranscriptBlock {
    pub role: Role,
    /// Display label for the role (e.g. You / Claude / Codex / ZCode)
    pub label: String,
    /// Message timestamp (pre-formatted by the adapter, e.g. "11-21 10:32")
    pub ts: Option<String>,
    pub lines: Vec<String>,
}

/// Parse the exported Markdown (per-message sections headed by `## 🧑 …` / `## 🤖 <agent>`).
/// Only those emoji-prefixed headings are role markers; ordinary Markdown headings in
/// the message body (`## 实现细节`, `# 注释`) are kept as content.
/// Defensive: unknown formats are treated as Other; no content is dropped.
pub fn parse_export(md: &str) -> Vec<TranscriptBlock> {
    let mut blocks: Vec<TranscriptBlock> = Vec::new();
    let mut cur: Option<TranscriptBlock> = None;
    for raw in md.lines() {
        let line = raw.trim_end();
        if let Some(h) = line.strip_prefix("## ") {
            let parsed = h
                .strip_prefix('🧑')
                .map(|_| (Role::User, "You".to_string()))
                .or_else(|| {
                    h.strip_prefix('🤖')
                        .map(|n| (Role::Assistant, n.trim().to_string()))
                })
                .or_else(|| {
                    h.strip_prefix('📝')
                        .map(|n| (Role::Other, n.trim().to_string()))
                });
            if let Some((role, mut label)) = parsed {
                // A Markdown heading inside a message body is not a role marker.
                if label.is_empty() {
                    label = "·".to_string();
                }
                if let Some(b) = cur.take() {
                    blocks.push(b);
                }
                cur = Some(TranscriptBlock {
                    role,
                    label,
                    ts: None,
                    lines: vec![],
                });
                continue;
            }
        }
        // Timestamp metadata line (adapter emits "⏱ <time>" right after the header)
        if let Some(ts) = line.strip_prefix("⏱") {
            if let Some(b) = cur.as_mut() {
                // Only the metadata line right after the header: allow blank
                // separator lines, but not text that merely starts with ⏱.
                if b.ts.is_none() && b.lines.iter().all(|l| l.trim().is_empty()) {
                    let t = ts.trim();
                    if !t.is_empty() {
                        b.lines.clear();
                        b.ts = Some(t.to_string());
                        continue;
                    }
                }
            }
        }
        if line.starts_with("# ") && cur.is_none() && blocks.is_empty() {
            continue; // Document title
        }
        match cur.as_mut() {
            Some(b) => b.lines.push(line.to_string()),
            None => {
                if !line.is_empty() {
                    cur = Some(TranscriptBlock {
                        role: Role::Other,
                        label: "·".to_string(),
                        ts: None,
                        lines: vec![line.to_string()],
                    });
                }
            }
        }
    }
    if let Some(b) = cur.take() {
        blocks.push(b);
    }
    for b in &mut blocks {
        while b.lines.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
            b.lines.pop();
        }
        while b
            .lines
            .first()
            .map(|l| l.trim().is_empty())
            .unwrap_or(false)
        {
            b.lines.remove(0);
        }
    }
    blocks.retain(|b| !b.lines.is_empty());
    blocks
}
