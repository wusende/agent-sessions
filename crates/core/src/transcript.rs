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
/// Defensive: unknown formats are treated as Other; no content is dropped.
pub fn parse_export(md: &str) -> Vec<TranscriptBlock> {
    let mut blocks: Vec<TranscriptBlock> = Vec::new();
    let mut cur: Option<TranscriptBlock> = None;
    for raw in md.lines() {
        let line = raw.trim_end();
        if let Some(h) = line.strip_prefix("## ") {
            if let Some(b) = cur.take() {
                blocks.push(b);
            }
            let (role, label) = if h.contains("用户") {
                (Role::User, "You".to_string())
            } else {
                let name = h.replace("🤖", "").trim().to_string();
                if name.is_empty() {
                    (Role::Other, h.to_string())
                } else {
                    (Role::Assistant, name)
                }
            };
            cur = Some(TranscriptBlock {
                role,
                label,
                ts: None,
                lines: vec![],
            });
            continue;
        }
        // Timestamp metadata line (adapter emits "⏱ <time>" right after the header)
        if let Some(ts) = line.strip_prefix("⏱") {
            if let Some(b) = cur.as_mut() {
                let t = ts.trim();
                if !t.is_empty() {
                    b.ts = Some(t.to_string());
                }
            }
            continue;
        }
        if line.starts_with("# ") {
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
