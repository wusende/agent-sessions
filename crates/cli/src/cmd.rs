use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, Utc};
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

use agent_sessions_core::adapters;
use agent_sessions_core::clean::CleanFilter;
use agent_sessions_core::config::Config;
use agent_sessions_core::guard;
use agent_sessions_core::model::{
    human_size, parse_human_duration, parse_human_size, truncate_line, AgentKind, Session,
};
use agent_sessions_core::trash::{size_of_path, ExecMode, Trash};

pub fn scan_sessions() -> Result<Vec<Session>> {
    agent_sessions_core::scan_all_default()
}

/// Validated parse helpers: a typo in a filter must fail loudly. Silently dropping
/// an unparseable `--agent` / `--older-than` / `--min-size` would widen a delete
/// to every session.
fn agent_choices() -> String {
    AgentKind::all()
        .iter()
        .map(|k| k.key())
        .collect::<Vec<_>>()
        .join("/")
}

fn parse_agent_arg(v: &Option<String>) -> Result<Option<AgentKind>> {
    match v {
        None => Ok(None),
        Some(s) => match AgentKind::parse_key(s) {
            Some(k) => Ok(Some(k)),
            None => anyhow::bail!("未知 agent: {s} (可选: {})", agent_choices()),
        },
    }
}

fn parse_duration_arg(flag: &str, v: &Option<String>) -> Result<Option<chrono::Duration>> {
    match v {
        None => Ok(None),
        Some(s) => match parse_human_duration(s) {
            Some(d) => Ok(Some(d)),
            None => anyhow::bail!("{flag} 参数无效: {s} (示例: 30d / 12h / 2w,必须大于 0)"),
        },
    }
}

fn parse_size_arg(flag: &str, v: &Option<String>) -> Result<Option<u64>> {
    match v {
        None => Ok(None),
        Some(s) => match parse_human_size(s) {
            Some(n) => Ok(Some(n)),
            None => anyhow::bail!("{flag} 参数无效: {s} (示例: 10M / 1G / 500K)"),
        },
    }
}

fn fmt_time(dt: Option<DateTime<Utc>>) -> String {
    match dt {
        Some(t) => t.with_timezone(&Local).format("%m-%d %H:%M").to_string(),
        None => "-".into(),
    }
}

// ---------- table rendering (box default / md source / text compat) ----------

#[derive(Clone, Copy, PartialEq)]
pub enum Col {
    Left,
    Right,
}

/// Pad to display width (CJK chars are double-width)
fn pad_cell(s: &str, w: usize, align: Col) -> String {
    let dw = s.width();
    let pad = w.saturating_sub(dw);
    match align {
        Col::Left => format!("{}{}", s, " ".repeat(pad)),
        Col::Right => format!("{}{}", " ".repeat(pad), s),
    }
}

/// Render a table. tui = ratatui Table (same style as the in-TUI session table; colored on a TTY, plain text when piped);
/// md = markdown table source; text = borderless plain-text columns.
fn table_string(headers: &[&str], rows: &[Vec<String>], aligns: &[Col], fmt: TableFmt) -> String {
    let n = headers.len();
    match fmt {
        TableFmt::Grid => {
            // comfy-table solid rounded grid (header separator overridden to a plain line for full uniformity)
            use comfy_table::{
                modifiers::{UTF8_ROUND_CORNERS, UTF8_SOLID_INNER_BORDERS},
                presets::UTF8_FULL,
                Cell as CCell, CellAlignment, Color as CColor, ContentArrangement, Table,
                TableComponent,
            };
            let mut t = Table::new();
            t.load_preset(UTF8_FULL);
            t.apply_modifier(UTF8_SOLID_INNER_BORDERS);
            t.apply_modifier(UTF8_ROUND_CORNERS);
            t.set_style(TableComponent::HeaderLines, '─');
            t.set_style(TableComponent::MiddleHeaderIntersections, '┼');
            t.set_style(TableComponent::LeftHeaderIntersection, '├');
            t.set_style(TableComponent::RightHeaderIntersection, '┤');
            // Adapt to terminal width (fallback to 100 columns when piped)
            let term_w = terminal_size::terminal_size()
                .map(|(w, _)| w.0)
                .unwrap_or(100)
                .max(60);
            t.set_content_arrangement(ContentArrangement::Dynamic);
            t.set_width(term_w);
            // Color the header only on a real terminal (no ANSI when piped)
            let colored = std::io::IsTerminal::is_terminal(&std::io::stdout());
            t.set_header(headers.iter().map(|h| {
                let mut c = CCell::new(h.to_string());
                if colored {
                    c = c
                        .fg(CColor::Cyan)
                        .add_attribute(comfy_table::Attribute::Bold);
                }
                c
            }));
            for r in rows {
                let cells = (0..n).map(|i| {
                    let mut c = CCell::new(r.get(i).cloned().unwrap_or_default());
                    if aligns[i] == Col::Right {
                        c = c.set_alignment(CellAlignment::Right);
                    }
                    c
                });
                t.add_row(cells);
            }
            format!("{}\n", t)
        }
        TableFmt::Md => {
            let esc = |s: &str| s.replace('|', "\\|");
            let hdrs: Vec<String> = headers.iter().map(|h| esc(h)).collect();
            let body: Vec<Vec<String>> = rows
                .iter()
                .map(|r| {
                    (0..n)
                        .map(|i| esc(r.get(i).map(|c| c.as_str()).unwrap_or("")))
                        .collect()
                })
                .collect();
            let mut widths: Vec<usize> = hdrs.iter().map(|h| h.width()).collect();
            for r in &body {
                for (i, c) in r.iter().enumerate().take(n) {
                    widths[i] = widths[i].max(c.width());
                }
            }
            let mut s = String::new();
            s.push('|');
            for i in 0..n {
                s.push(' ');
                s.push_str(&pad_cell(&hdrs[i], widths[i], Col::Left));
                s.push_str(" |");
            }
            s.push('\n');
            s.push('|');
            for i in 0..n {
                let dashes = "-".repeat(widths[i]);
                let sep = match aligns[i] {
                    Col::Left => format!(":{}", dashes),
                    Col::Right => format!("{}:", dashes),
                };
                s.push_str(&format!(" {} |", sep));
            }
            s.push('\n');
            for r in &body {
                s.push('|');
                for i in 0..n {
                    s.push(' ');
                    s.push_str(&pad_cell(&r[i], widths[i], aligns[i]));
                    s.push_str(" |");
                }
                s.push('\n');
            }
            s
        }
        TableFmt::Text => {
            let mut widths: Vec<usize> = headers.iter().map(|h| h.width()).collect();
            for r in rows {
                for (i, c) in r.iter().enumerate().take(n) {
                    widths[i] = widths[i].max(c.width());
                }
            }
            let mut s = String::new();
            let hdr: Vec<String> = headers
                .iter()
                .enumerate()
                .map(|(i, h)| pad_cell(h, widths[i], aligns[i]))
                .collect();
            s.push_str(&hdr.join("  "));
            s.push('\n');
            for r in rows {
                let cells: Vec<String> = (0..n)
                    .map(|i| {
                        let c = r.get(i).cloned().unwrap_or_default();
                        pad_cell(&c, widths[i], aligns[i])
                    })
                    .collect();
                s.push_str(&cells.join("  "));
                s.push('\n');
            }
            s
        }
    }
}

#[derive(Clone, Copy)]
enum TableFmt {
    /// comfy-table solid rounded grid (default; colored header on a TTY, plain text when piped)
    Grid,
    /// Markdown table source
    Md,
    /// Borderless plain-text columns
    Text,
}

fn table_fmt(format: &Option<String>) -> TableFmt {
    match format.as_deref() {
        Some("md") => TableFmt::Md,
        Some("text") => TableFmt::Text,
        _ => TableFmt::Grid,
    }
}

#[derive(serde::Serialize)]
struct AgentsRowJson {
    /// Agent key (claude-code / codex / zcode / …), stable for scripting
    agent: String,
    /// Display name
    name: String,
    detected: bool,
    /// None = agent storage not detected on this machine
    count: Option<usize>,
    size_bytes: Option<u64>,
    root: String,
}

pub fn agents(format: Option<String>, json: bool) -> Result<()> {
    let home = agent_sessions_core::config::home_dir();
    let list = adapters::all_adapters(&home);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut json_rows: Vec<AgentsRowJson> = Vec::new();
    for a in &list {
        let detected = a.detect();
        let mut count = None;
        let mut total = None;
        if detected {
            let sessions = match a.scan() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[warn] 扫描 {} 失败: {}", a.kind().display_name(), e);
                    Vec::new()
                }
            };
            count = Some(sessions.len());
            total = Some(sessions.iter().map(|s| s.size_bytes).sum());
        }
        let root = adapters::adapter_root(&home, a.kind())
            .display()
            .to_string();
        json_rows.push(AgentsRowJson {
            agent: a.kind().key().to_string(),
            name: a.kind().display_name().to_string(),
            detected,
            count,
            size_bytes: total,
            root: root.clone(),
        });
        rows.push(match (count, total) {
            (Some(c), Some(t)) => vec![
                a.kind().display_name().into(),
                c.to_string(),
                human_size(t),
                root,
            ],
            _ => vec![
                a.kind().display_name().into(),
                "-".into(),
                "-".into(),
                "(未检测到)".into(),
            ],
        });
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&json_rows)?);
        return Ok(());
    }
    print!(
        "{}",
        table_string(
            &["AGENT", "会话数", "总大小", "根目录"],
            &rows,
            &[Col::Left, Col::Right, Col::Right, Col::Left],
            table_fmt(&format)
        )
    );
    Ok(())
}

/// Last path segment (directory name); falls back to the full path if none
pub(crate) fn base_name(p: &str) -> String {
    std::path::Path::new(p)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| p.to_string())
}

#[allow(clippy::too_many_arguments)]
pub fn list(
    agent: Option<String>,
    project: Option<String>,
    older_than: Option<String>,
    min_size: Option<String>,
    search: Option<String>,
    limit: Option<usize>,
    sort: String,
    format: Option<String>,
    json: bool,
    verbose: bool,
    by: Option<String>,
) -> Result<()> {
    // Validate first: a typo must not fall back to "no filter".
    let agent_kind = parse_agent_arg(&agent)?;
    let older = parse_duration_arg("--older-than", &older_than)?;
    let min_size_bytes = parse_size_arg("--min-size", &min_size)?;
    let sessions = scan_sessions()?;
    let filter = CleanFilter {
        agent: agent_kind,
        project_contains: project,
        older_than: older,
        newer_than: None,
        min_size: min_size_bytes,
        search,
        archived_only: false,
    };
    let ids: std::collections::HashSet<String> =
        filter.select(&sessions, Utc::now()).into_iter().collect();
    let mut selected: Vec<&Session> = sessions.iter().filter(|s| ids.contains(&s.id)).collect();
    match sort.as_str() {
        "size" => selected.sort_by_key(|s| std::cmp::Reverse(s.size_bytes)),
        "agent" => selected.sort_by(|a, b| {
            a.agent.key().cmp(b.agent.key()).then(
                b.updated
                    .unwrap_or_default()
                    .cmp(&a.updated.unwrap_or_default()),
            )
        }),
        _ => selected.sort_by(|a, b| {
            b.updated
                .unwrap_or_default()
                .cmp(&a.updated.unwrap_or_default())
        }),
    }
    let matched_count = selected.len();
    let matched_size: u64 = selected.iter().map(|s| s.size_bytes).sum();
    // Aggregation dimension: group by project automatically for a single agent; --by overrides
    let group_by_project = match by.as_deref() {
        Some("project") => true,
        Some("agent") => false,
        _ => agent.is_some(),
    };
    let by_agg: Vec<(String, usize, u64)> = {
        let mut agg: std::collections::BTreeMap<String, (usize, u64)> = Default::default();
        for s in &selected {
            let key = if group_by_project {
                s.project
                    .as_deref()
                    .map(base_name)
                    .unwrap_or_else(|| "-".into())
            } else {
                s.agent.key().to_string()
            };
            let e = agg.entry(key).or_insert((0, 0));
            e.0 += 1;
            e.1 += s.size_bytes;
        }
        let mut v: Vec<(String, usize, u64)> =
            agg.into_iter().map(|(k, (c, sz))| (k, c, sz)).collect();
        if group_by_project {
            v.sort_by_key(|x| std::cmp::Reverse(x.2));
        } else {
            v.sort_by(|a, b| a.0.cmp(&b.0));
        }
        v
    };
    if let Some(n) = limit {
        selected.truncate(n);
    }

    if json {
        let arr: Vec<serde_json::Value> = selected
            .iter()
            .map(|s| serde_json::to_value(s).unwrap_or_default())
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }

    // Minimal 4 columns by default; -v expands all fields (project shows the dir name only, full path via show)
    let (headers, aligns, rows) = if verbose {
        (
            vec![
                "AGENT", "ID", "项目", "标题", "大小", "更新", "tokens", "cost",
            ],
            vec![
                Col::Left,
                Col::Left,
                Col::Left,
                Col::Left,
                Col::Right,
                Col::Left,
                Col::Right,
                Col::Right,
            ],
            selected
                .iter()
                .map(|s| {
                    vec![
                        s.agent.display_name().into(),
                        s.id.chars().take(8).collect(),
                        s.project
                            .as_deref()
                            .map(base_name)
                            .unwrap_or_else(|| "-".into()),
                        s.display_title(),
                        human_size(s.size_bytes),
                        fmt_time(s.updated),
                        s.tokens
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "-".into()),
                        s.cost_usd
                            .map(|c| format!("${:.2}", c))
                            .unwrap_or_else(|| "-".into()),
                    ]
                })
                .collect::<Vec<Vec<String>>>(),
        )
    } else {
        (
            vec!["AGENT", "ID", "标题", "大小", "更新"],
            vec![Col::Left, Col::Left, Col::Left, Col::Right, Col::Left],
            selected
                .iter()
                .map(|s| {
                    vec![
                        s.agent.display_name().into(),
                        s.id.chars().take(8).collect(),
                        s.display_title(),
                        human_size(s.size_bytes),
                        fmt_time(s.updated),
                    ]
                })
                .collect::<Vec<Vec<String>>>(),
        )
    };
    print!(
        "{}",
        table_string(&headers, &rows, &aligns, table_fmt(&format))
    );
    if by_agg.len() > 1 {
        let label = if group_by_project {
            "按项目"
        } else {
            "按 agent"
        };
        if group_by_project {
            println!("{}(按大小):", label);
            for (i, (k, c, sz)) in by_agg.iter().enumerate() {
                if i >= 12 {
                    println!("  …其余 {} 个项目", by_agg.len() - 12);
                    break;
                }
                println!(
                    "  {:<26} {:>5} 条  {:>10}",
                    truncate_line(k, 26),
                    c,
                    human_size(*sz)
                );
            }
        } else {
            let parts: Vec<String> = by_agg
                .iter()
                .map(|(k, c, sz)| format!("{} {} 条/{}", k, c, human_size(*sz)))
                .collect();
            println!("{}: {}", label, parts.join(" · "));
        }
    }
    let extra = if verbose {
        String::new()
    } else {
        " (--verbose 看全部字段)".to_string()
    };
    if matched_count > selected.len() {
        println!(
            "\n共 {} 个会话(显示前 {}), 合计 {}{} — 详情: show <ID>  删除预览: delete <ID>",
            matched_count,
            selected.len(),
            human_size(matched_size),
            extra
        );
    } else {
        println!(
            "\n共 {} 个会话, 合计 {}{} — 详情: show <ID>  删除预览: delete <ID>",
            matched_count,
            human_size(matched_size),
            extra
        );
    }
    Ok(())
}

/// Single-session detail card.
/// Session details: by default prints the rendered session body (coding agent transcript style, colored on a TTY);
/// --meta prints a metadata card (id/paths/times/tokens etc. on demand)
pub fn show(id: String, agent: Option<String>, meta: bool) -> Result<()> {
    let sessions = scan_sessions()?;
    let targets = resolve_sessions(&sessions, &[id], agent.as_ref())?;
    let s = &targets[0];

    if meta {
        let local = |t: Option<chrono::DateTime<chrono::Utc>>| {
            t.map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "-".into())
        };
        println!("[{}] {}", s.agent.display_name(), s.display_title());
        println!("id        {}", s.id);
        if let Some(p) = &s.project {
            println!("项目      {}", p);
        }
        println!("创建      {}", local(s.created));
        println!("更新      {}", local(s.updated));
        println!("大小      {}", human_size(s.size_bytes));
        if let Some(m) = s.message_count {
            println!("消息      {}", m);
        }
        if let Some(t) = s.tokens {
            println!("tokens    {}", t);
        }
        if let Some(c) = s.cost_usd {
            println!("成本      ${:.4}", c);
        }
        if let Some(m) = &s.model {
            println!("模型      {}", m);
        }
        if let Some(p) = &s.parent_id {
            println!("父会话    {}", p);
        }
        if s.archived {
            println!("状态      已归档");
        }
        if let Some(fp) = &s.first_prompt {
            println!("\n首条输入:\n  {}", truncate_line(fp, 600));
        }
        if let Some(obj) = s.source.as_object() {
            let keys = [
                "jsonl",
                "path",
                "dir",
                "meta",
                "checkpoints",
                "file_history",
                "project_dir",
                "prompt_history",
            ];
            let paths: Vec<(String, String)> = keys
                .iter()
                .filter_map(|k| {
                    obj.get(*k)
                        .and_then(|v| v.as_str())
                        .map(|v| (k.to_string(), v.to_string()))
                })
                .collect();
            if !paths.is_empty() {
                println!("\n存储:");
                for (k, v) in paths {
                    println!("  {:<14} {}", k, v);
                }
            }
        }
        println!(
            "\n阅读全文: agent-sessions show {}   导出: agent-sessions export {} -o 会话.md",
            s.id.chars().take(8).collect::<String>(),
            s.id.chars().take(8).collect::<String>()
        );
        return Ok(());
    }

    // Default: markdown-rendered session body (coding agent transcript style)
    let home = agent_sessions_core::config::home_dir();
    let list = adapters::all_adapters(&home);
    let adapter = adapters::find_adapter(&list, s.agent)
        .with_context(|| format!("找不到 {} 适配器", s.agent.display_name()))?;
    let md = adapter.export_markdown(s)?;
    let blocks = agent_sessions_core::transcript::parse_export(&md);
    let term_w = terminal_size::terminal_size()
        .map(|(w, _)| w.0)
        .unwrap_or(100)
        .max(60);
    let meta_line = format!(
        "{} · {} · {}",
        s.agent.display_name(),
        base_name(s.project.as_deref().unwrap_or("-")),
        human_size(s.size_bytes)
    );
    let lines =
        crate::mdview::build_transcript_lines(&blocks, &s.display_title(), &meta_line, term_w);
    let colored = std::io::IsTerminal::is_terminal(&std::io::stdout());
    print!("{}", crate::mdview::lines_to_ansi(&lines, colored));
    Ok(())
}

/// Session filter args (shared semantics across list/stats/delete)
#[derive(Default)]
pub struct StatFilter {
    pub agent: Option<String>,
    pub project: Option<String>,
    pub older_than: Option<String>,
    pub newer_than: Option<String>,
    pub min_size: Option<String>,
    pub search: Option<String>,
}

impl StatFilter {
    fn to_clean(&self) -> Result<CleanFilter> {
        Ok(CleanFilter {
            agent: parse_agent_arg(&self.agent)?,
            project_contains: self.project.clone(),
            older_than: parse_duration_arg("--older-than", &self.older_than)?,
            newer_than: parse_duration_arg("--newer-than", &self.newer_than)?,
            min_size: parse_size_arg("--min-size", &self.min_size)?,
            search: self.search.clone(),
            archived_only: false,
        })
    }
}

#[derive(serde::Serialize)]
struct StatsRowJson {
    /// Grouping key: agent key ("zcode") or project base name, per `by`
    key: String,
    /// Display name (agent) or the same as `key` (project)
    name: String,
    count: usize,
    size_bytes: u64,
    tokens: u64,
    cost_usd: f64,
    oldest: Option<String>,
    newest: Option<String>,
}

#[derive(serde::Serialize)]
struct StatsJson {
    by: String,
    rows: Vec<StatsRowJson>,
    total: StatsTotalJson,
}

#[derive(serde::Serialize)]
struct StatsTotalJson {
    count: usize,
    size_bytes: u64,
}

pub fn stats(
    format: Option<String>,
    filter: StatFilter,
    by: Option<String>,
    json: bool,
) -> Result<()> {
    let clean = filter.to_clean()?;
    let all = scan_sessions()?;
    let ids: std::collections::HashSet<String> =
        clean.select(&all, Utc::now()).into_iter().collect();
    let sessions: Vec<&Session> = all.iter().filter(|s| ids.contains(&s.id)).collect();
    let group_by_project = match by.as_deref() {
        Some("project") => true,
        Some("agent") => false,
        _ => filter.agent.is_some(), // auto group by project when viewing a single agent
    };
    let by_label = if group_by_project { "project" } else { "agent" };
    if sessions.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&StatsJson {
                    by: by_label.to_string(),
                    rows: vec![],
                    total: StatsTotalJson {
                        count: 0,
                        size_bytes: 0
                    },
                })?
            );
            return Ok(());
        }
        println!("筛选条件下没有会话");
        return Ok(());
    }

    #[derive(Default)]
    struct Agg {
        count: usize,
        size: u64,
        tokens: u64,
        cost: f64,
        oldest: Option<DateTime<Utc>>,
        newest: Option<DateTime<Utc>>,
    }
    let mut agg: std::collections::BTreeMap<String, Agg> = Default::default();
    for s in &sessions {
        let key = if group_by_project {
            s.project
                .as_deref()
                .map(base_name)
                .unwrap_or_else(|| "-".into())
        } else {
            s.agent.key().to_string()
        };
        let a = agg.entry(key).or_default();
        a.count += 1;
        a.size += s.size_bytes;
        a.tokens += s.tokens.unwrap_or(0);
        a.cost += s.cost_usd.unwrap_or(0.0);
        a.oldest = match (a.oldest, s.created) {
            (_, Some(t)) => Some(a.oldest.map_or(t, |o: DateTime<Utc>| o.min(t))),
            (o, None) => o,
        };
        a.newest = match (a.newest, s.updated) {
            (_, Some(t)) => Some(a.newest.map_or(t, |o: DateTime<Utc>| o.max(t))),
            (o, None) => o,
        };
    }

    // JSON 分支必须在表格 rows 构建之前 return——表格路径对 agg 做 into_iter 的 move
    if json {
        let row_of = |k: &str, a: &Agg| StatsRowJson {
            key: k.to_string(),
            name: if group_by_project {
                k.to_string()
            } else {
                AgentKind::all()
                    .iter()
                    .find(|kind| kind.key() == k)
                    .map(|kind| kind.display_name().to_string())
                    .unwrap_or_else(|| k.to_string())
            },
            count: a.count,
            size_bytes: a.size,
            tokens: a.tokens,
            cost_usd: a.cost,
            oldest: a.oldest.map(|t| t.to_rfc3339()),
            newest: a.newest.map(|t| t.to_rfc3339()),
        };
        let mut json_rows: Vec<StatsRowJson> = Vec::new();
        if group_by_project {
            let mut keys: Vec<&String> = agg.keys().collect();
            keys.sort_by_key(|k| std::cmp::Reverse(agg[*k].size));
            for k in &keys {
                json_rows.push(row_of(k, &agg[*k]));
            }
        } else {
            for kind in AgentKind::all() {
                if let Some(a) = agg.get(kind.key()) {
                    json_rows.push(row_of(kind.key(), a));
                }
            }
        }
        let all_size: u64 = sessions.iter().map(|s| s.size_bytes).sum();
        println!(
            "{}",
            serde_json::to_string_pretty(&StatsJson {
                by: by_label.to_string(),
                rows: json_rows,
                total: StatsTotalJson {
                    count: sessions.len(),
                    size_bytes: all_size
                },
            })?
        );
        return Ok(());
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    if group_by_project {
        let mut v: Vec<(String, Agg)> = agg.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1.size));
        for (k, a) in v {
            rows.push(vec![
                k,
                a.count.to_string(),
                human_size(a.size),
                if a.tokens > 0 {
                    a.tokens.to_string()
                } else {
                    "-".into()
                },
                if a.cost > 0.0 {
                    format!("${:.2}", a.cost)
                } else {
                    "-".into()
                },
                fmt_time(a.oldest),
                fmt_time(a.newest),
            ]);
        }
    } else {
        for kind in AgentKind::all() {
            let Some(a) = agg.get(kind.key()) else {
                continue;
            };
            rows.push(vec![
                kind.display_name().into(),
                a.count.to_string(),
                human_size(a.size),
                if a.tokens > 0 {
                    a.tokens.to_string()
                } else {
                    "-".into()
                },
                if a.cost > 0.0 {
                    format!("${:.2}", a.cost)
                } else {
                    "-".into()
                },
                fmt_time(a.oldest),
                fmt_time(a.newest),
            ]);
        }
    }
    let first_col = if group_by_project { "项目" } else { "AGENT" };
    print!(
        "{}",
        table_string(
            &[
                first_col,
                "数量",
                "总大小",
                "tokens",
                "cost",
                "最老",
                "最新更新"
            ],
            &rows,
            &[
                Col::Left,
                Col::Right,
                Col::Right,
                Col::Right,
                Col::Right,
                Col::Right,
                Col::Right
            ],
            table_fmt(&format)
        )
    );
    let all_size: u64 = sessions.iter().map(|s| s.size_bytes).sum();
    println!("\n合计 {} 个会话, {}", sessions.len(), human_size(all_size));
    Ok(())
}

fn resolve_sessions(
    sessions: &[Session],
    ids: &[String],
    agent: Option<&String>,
) -> Result<Vec<Session>> {
    let mut out = Vec::new();
    for raw in ids {
        let matches: Vec<&Session> = sessions
            .iter()
            .filter(|s| {
                if let Some(a) = agent {
                    if AgentKind::parse_key(a) != Some(s.agent) {
                        return false;
                    }
                }
                s.id.starts_with(raw.as_str())
            })
            .collect();
        match matches.len() {
            0 => bail!("未找到会话: {}(可用 list 查看,或加长前缀)", raw),
            1 => out.push(matches[0].clone()),
            _ => {
                eprintln!("id 前缀 \"{}\" 匹配到 {} 个会话:", raw, matches.len());
                for (i, m) in matches.iter().enumerate() {
                    if i >= 10 {
                        eprintln!("  …(共 {} 个,略)", matches.len());
                        break;
                    }
                    eprintln!("  [{}] {} {}", m.agent.key(), m.id, m.display_title());
                }
                bail!("请加长前缀或用 --agent 指定 agent");
            }
        }
    }
    Ok(out)
}

/// Delete pipeline: guard -> plan -> preview / execute
#[derive(serde::Serialize)]
struct DeleteSessionJson {
    agent: String,
    id: String,
    title: String,
    size_bytes: u64,
}

#[derive(serde::Serialize)]
struct DeleteJson {
    /// "preview"（默认 dry-run）或 "executed"（--yes 已执行）
    mode: String,
    hard: bool,
    count: usize,
    total_bytes: u64,
    sessions: Vec<DeleteSessionJson>,
}

fn delete_pipeline(
    targets: &[Session],
    yes: bool,
    hard: bool,
    force: bool,
    verbose: bool,
    format: Option<String>,
    json: bool,
) -> Result<()> {
    let cfg = Config::load();
    let home = agent_sessions_core::config::home_dir();
    let list = adapters::all_adapters(&home);
    let trash = Trash::from_config(&cfg);

    let mut plans = Vec::new();
    for s in targets {
        let adapter = adapters::find_adapter(&list, s.agent)
            .with_context(|| format!("找不到 {} 适配器", s.agent.display_name()))?;
        let plan = adapter.plan_delete(s)?;
        if plan.is_empty() {
            eprintln!("[warn] {} 没有可删除的内容,跳过", s.display_title());
            continue;
        }
        plans.push(plan);
    }
    if plans.is_empty() {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&DeleteJson {
                    mode: if yes { "executed" } else { "preview" }.into(),
                    hard,
                    count: 0,
                    total_bytes: 0,
                    sessions: vec![],
                })?
            );
            return Ok(());
        }
        println!("没有需要删除的内容");
        return Ok(());
    }

    let mode = if hard {
        ExecMode::Hard
    } else {
        ExecMode::Trash
    };
    let mode_label = if hard {
        "物理删除"
    } else {
        "移入回收站"
    };
    let compact = plans.len() > 5;
    if !yes {
        let sizes: Vec<u64> = plans
            .iter()
            .map(|p| p.file_moves.iter().map(|m| size_of_path(&m.path)).sum())
            .collect();
        let total: u64 = sizes.iter().sum();
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&DeleteJson {
                    mode: "preview".into(),
                    hard,
                    count: plans.len(),
                    total_bytes: total,
                    sessions: plans
                        .iter()
                        .zip(sizes.iter())
                        .map(|(p, sz)| DeleteSessionJson {
                            agent: p.session.agent.key().to_string(),
                            id: p.session.id.clone(),
                            title: p.session.display_title(),
                            size_bytes: *sz,
                        })
                        .collect(),
                })?
            );
            return Ok(());
        }
        println!(
            "\n=== DRY-RUN 预览({} 个会话,未做任何修改)===\n",
            plans.len()
        );
        let rows: Vec<Vec<String>> = plans
            .iter()
            .zip(sizes.iter())
            .map(|(plan, sz)| {
                vec![
                    plan.session.agent.display_name().into(),
                    plan.session.id.chars().take(8).collect(),
                    plan.session.display_title(),
                    human_size(*sz),
                    mode_label.into(),
                ]
            })
            .collect();
        print!(
            "{}",
            table_string(
                &["AGENT", "ID", "标题", "大小", "计划"],
                &rows,
                &[Col::Left, Col::Left, Col::Left, Col::Right, Col::Left],
                table_fmt(&format)
            )
        );
        if verbose {
            println!("\n详细计划:");
            for plan in &plans {
                println!(
                    "\n[{}] {} — {}",
                    plan.session.agent.display_name(),
                    plan.session.id,
                    plan.session.display_title()
                );
                for line in plan.summary_lines() {
                    println!("  {}", line);
                }
            }
        }
        println!(
            "\n共 {} 个会话, {} {}",
            plans.len(),
            if hard {
                "预计释放"
            } else {
                "预计移入回收站"
            },
            human_size(total)
        );
        if hard {
            println!("确认执行请加 --yes(物理删除,不可恢复)");
        } else {
            println!("确认执行请加 --yes(移入回收站,可 restore;trash --empty 后才释放磁盘)");
        }
        return Ok(());
    }

    // Guard only runs right before actual execution (preview has no side effects, so dry-run must not be blocked by process guards)
    {
        let mut seen = std::collections::HashSet::new();
        for plan in &plans {
            if seen.insert(plan.session.agent) {
                if let Some(a) = adapters::find_adapter(&list, plan.session.agent) {
                    for w in guard::guard(a, force)? {
                        // json 模式下警告走 stderr，别混进 stdout 的 JSON
                        if json {
                            eprintln!("⚠ {w}");
                        } else {
                            println!("⚠ {w}");
                        }
                    }
                }
            }
        }
    }

    let mut total_freed = 0u64;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut json_results: Vec<DeleteSessionJson> = Vec::new();
    let mut notes_by_row: Vec<(String, String, Vec<String>)> = Vec::new();
    for plan in &plans {
        let report = trash.execute(plan, mode)?;
        total_freed += report.freed_bytes;
        json_results.push(DeleteSessionJson {
            agent: plan.session.agent.key().to_string(),
            id: plan.session.id.clone(),
            title: plan.session.display_title(),
            size_bytes: report.freed_bytes,
        });
        rows.push(vec![
            plan.session.agent.display_name().into(),
            plan.session.id.chars().take(8).collect(),
            plan.session.display_title(),
            human_size(report.freed_bytes),
            mode_label.into(),
        ]);
        // In batch execution show only anomalies/warnings, not full details
        let notes: Vec<String> = report
            .notes
            .iter()
            .filter(|n| !compact || n.contains("注意") || n.contains("失败") || n.contains("跳过"))
            .cloned()
            .collect();
        if !notes.is_empty() {
            notes_by_row.push((
                plan.session.agent.key().to_string(),
                plan.session.id.clone(),
                notes,
            ));
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&DeleteJson {
                mode: "executed".into(),
                hard,
                count: json_results.len(),
                total_bytes: total_freed,
                sessions: json_results,
            })?
        );
        return Ok(());
    }
    println!();
    print!(
        "{}",
        table_string(
            &["AGENT", "ID", "标题", "大小", "结果"],
            &rows,
            &[Col::Left, Col::Left, Col::Left, Col::Right, Col::Left],
            table_fmt(&format)
        )
    );
    for (key, id, notes) in &notes_by_row {
        println!("\n[{}] {}", key, id);
        for n in notes {
            println!("  {}", n);
        }
    }
    if hard {
        println!("\n完成,已释放 {}", human_size(total_freed));
        println!("(物理删除,不可恢复)");
    } else {
        println!("\n完成,已移入回收站 {}", human_size(total_freed));
        println!("(文件仍在回收站中占用磁盘,trash --empty 后释放)");
        println!("恢复: agent-sessions trash --restore <条目>");
    }
    Ok(())
}

/// Filter args for delete (ids and filters are mutually exclusive)
#[derive(Default)]
pub struct DeleteFilter {
    pub older_than: Option<String>,
    pub newer_than: Option<String>,
    pub min_size: Option<String>,
    pub search: Option<String>,
    pub project: Option<String>,
    /// Delete archived sessions only
    pub archived_only: bool,
    /// Delete the most recent N sessions (by update time)
    pub last: Option<usize>,
}

impl DeleteFilter {
    fn has_any(&self) -> bool {
        self.older_than.is_some()
            || self.newer_than.is_some()
            || self.min_size.is_some()
            || self.search.is_some()
            || self.project.is_some()
            || self.archived_only
            || self.last.is_some()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn delete(
    ids: Vec<String>,
    agent: Option<String>,
    filter: DeleteFilter,
    yes: bool,
    hard: bool,
    force: bool,
    verbose: bool,
    format: Option<String>,
    json: bool,
) -> Result<()> {
    let has_filter = filter.has_any();
    if !ids.is_empty() && has_filter {
        bail!("id 与筛选条件不能同时使用:点名删除用 id,批量删除用筛选条件");
    }
    if filter.last == Some(0) {
        bail!("--last 必须大于 0");
    }
    // Validate every filter before scanning: an unparseable flag must never
    // degrade into "no filter" and delete the whole store.
    let agent_kind = parse_agent_arg(&agent)?;
    let older = parse_duration_arg("--older-than", &filter.older_than)?;
    let newer = parse_duration_arg("--newer-than", &filter.newer_than)?;
    let min_size_bytes = parse_size_arg("--min-size", &filter.min_size)?;
    let sessions = scan_sessions()?;
    let targets = if !ids.is_empty() {
        resolve_sessions(&sessions, &ids, agent.as_ref())?
    } else if has_filter {
        // Filter-based delete: reuse the clean rule engine
        let f = CleanFilter {
            agent: agent_kind,
            project_contains: filter.project,
            older_than: older,
            newer_than: newer,
            min_size: min_size_bytes,
            search: filter.search,
            archived_only: filter.archived_only,
        };
        let picked_ids: std::collections::HashSet<String> =
            f.select(&sessions, Utc::now()).into_iter().collect();
        let picked: Vec<Session> = sessions
            .iter()
            .filter(|s| picked_ids.contains(&s.id))
            .cloned()
            .collect();
        if picked.is_empty() {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&DeleteJson {
                        mode: if yes { "executed" } else { "preview" }.into(),
                        hard,
                        count: 0,
                        total_bytes: 0,
                        sessions: vec![],
                    })?
                );
                return Ok(());
            }
            println!("没有匹配的会话");
            return Ok(());
        }
        // --last N: keep the N most recent ROOT sessions, then expand their
        // descendants so truncation never splits a parent/child subtree.
        if let Some(n) = filter.last {
            let matched = picked.len();
            let kept = agent_sessions_core::clean::keep_latest_subtrees(picked, n);
            if !json {
                println!(
                    "匹配 {} 个会话,取最近 {} 个主会话(含子会话共 {} 个)",
                    matched,
                    n,
                    kept.len()
                );
            }
            kept
        } else {
            if !json {
                println!("匹配 {} 个会话(含子会话)", picked.len());
            }
            picked
        }
    } else {
        bail!(
            "delete 需要 id 或至少一个筛选条件:\n  \
             --older-than 30d / --newer-than 1d / --min-size 10M /\n  \
             --search <关键词> / --project <路径> / --last N / --archived-only"
        );
    };
    delete_pipeline(&targets, yes, hard, force, verbose, format, json)
}

pub fn export(id: String, agent: Option<String>, out: Option<String>) -> Result<()> {
    let sessions = scan_sessions()?;
    let targets = resolve_sessions(&sessions, &[id], agent.as_ref())?;
    let s = &targets[0];
    let home = agent_sessions_core::config::home_dir();
    let list = adapters::all_adapters(&home);
    let adapter = adapters::find_adapter(&list, s.agent).context("找不到适配器")?;
    let md = adapter.export_markdown(s)?;
    let path = match out {
        Some(p) => PathBuf::from(p),
        None => {
            let mut dir = home.clone();
            dir.push("Downloads");
            dir.push(format!(
                "agent-sessions-{}-{}.md",
                s.agent.key(),
                s.id.chars().take(8).collect::<String>()
            ));
            dir
        }
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(&path, md)?;
    println!("已导出: {}", path.display());
    Ok(())
}

#[derive(serde::Serialize)]
struct TrashEntryJson {
    /// Entry id (`<agent_key>/<timestamp>_<session>`)，restore/purge 用
    id: String,
    /// Agent key（条目目录前缀，脚本判别用）
    agent: String,
    /// Display name（manifest 记录）
    name: String,
    session_id: String,
    title: Option<String>,
    project: Option<String>,
    /// 删除时刻（RFC3339，manifest.created_at 即删除时刻）
    deleted_at: String,
    /// restore 不删条目目录：true = 已恢复的残留记录
    restored: bool,
    /// 条目目录实际落盘字节（恢复后只剩 manifest，约 1KB）
    size_bytes: u64,
    files: usize,
}

#[allow(clippy::too_many_arguments)]
pub fn trash(
    restore: Option<String>,
    purge: Option<String>,
    empty: bool,
    yes: bool,
    limit: Option<usize>,
    all: bool,
    format: Option<String>,
    json: bool,
) -> Result<()> {
    let trash = Trash::from_config(&Config::load());
    let base = trash.base_dir().to_path_buf();

    let actions = restore.is_some() as u8 + purge.is_some() as u8 + empty as u8;
    if actions > 1 {
        bail!("--restore / --purge / --empty 只能选一个");
    }

    if let Some(id) = restore {
        let notes = trash.restore(&id)?;
        for n in notes {
            println!("{}", n);
        }
        println!("\n✓ 恢复完成: {}", id);
        return Ok(());
    }

    if let Some(id) = purge {
        let entry = trash.entry_path(&id)?;
        if !entry.join("manifest.json").exists() {
            bail!("回收站条目不存在: {}(用 agent-sessions trash 查看)", id);
        }
        let size = size_of_path(&entry);
        if !yes {
            println!("回收站: {}", base.display());
            println!("将物理删除: {}", id);
            println!("预计释放: {}", human_size(size));
            println!("确认执行请加 --yes(不可恢复)");
            return Ok(());
        }
        let freed = trash.purge(&id)?;
        println!("✓ 已清理条目 {},释放 {}", id, human_size(freed));
        return Ok(());
    }

    let items = trash.list();
    if json {
        let rows: Vec<TrashEntryJson> = items
            .iter()
            .map(|m| {
                let size = trash
                    .entry_path(&m.id)
                    .map(|p| size_of_path(&p))
                    .unwrap_or(0);
                TrashEntryJson {
                    agent: m.id.split('/').next().unwrap_or("").to_string(),
                    name: m.agent.clone(),
                    id: m.id.clone(),
                    session_id: m.session_id.clone(),
                    title: m.title.clone(),
                    project: m.project.clone(),
                    deleted_at: m.created_at.clone(),
                    restored: m.restored_at.is_some(),
                    size_bytes: size,
                    files: m.files.len(),
                }
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    let sizes: Vec<u64> = items
        .iter()
        .map(|m| {
            trash
                .entry_path(&m.id)
                .map(|p| size_of_path(&p))
                .unwrap_or(0)
        })
        .collect();
    let total: u64 = sizes.iter().sum();

    if empty {
        if items.is_empty() {
            println!("回收站为空: {}", base.display());
            return Ok(());
        }
        if !yes {
            println!("回收站: {}", base.display());
            println!("将清空 {} 个条目,释放 {}", items.len(), human_size(total));
            println!("确认执行请加 --yes(不可恢复)");
            return Ok(());
        }
        let (n, bytes) = trash.empty()?;
        println!("✓ 已清空回收站 {} 个条目,释放 {}", n, human_size(bytes));
        return Ok(());
    }

    if items.is_empty() {
        println!("回收站为空: {}", base.display());
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .zip(sizes.iter())
        .take(if all {
            items.len()
        } else {
            limit.unwrap_or(20).max(1)
        })
        .map(|(m, sz)| {
            vec![
                m.id.clone(),
                truncate_line(m.title.as_deref().unwrap_or("-"), 20),
                human_size(*sz),
            ]
        })
        .collect();
    print!(
        "{}",
        table_string(
            &["条目", "标题", "大小"],
            &rows,
            &[Col::Left, Col::Left, Col::Right],
            table_fmt(&format)
        )
    );
    println!("\n目录: {}", base.display());
    println!("占用: {} · {} 个条目", human_size(total), items.len());
    if rows.len() < items.len() {
        println!("仅显示最近 {} 条(--all 显示全部)", rows.len());
    }
    println!("恢复单条: agent-sessions trash --restore <条目>");
    println!("清理单条: agent-sessions trash --purge <条目> --yes");
    println!("清空全部: agent-sessions trash --empty --yes");
    Ok(())
}
