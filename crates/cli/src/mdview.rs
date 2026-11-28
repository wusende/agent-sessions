//! Minimal markdown → terminal transcript renderer (coding-agent style).
//! Lightweight style model (Span/MLine) + ANSI output, no TUI framework involved.
//! Supports fenced code blocks, headings, inline `code`/**bold**/*italic*, lists, quotes, tables, horizontal rules.
//! Defensive: unknown syntax is rendered verbatim, nothing is dropped. Long lines soft-wrap in the terminal.

use agent_sessions_core::transcript::{Role, TranscriptBlock};
use unicode_width::UnicodeWidthStr;

/// Foreground colors used in the transcript
#[derive(Clone, Copy, PartialEq)]
pub enum C {
    Cyan,
    Green,
    Yellow,
    Gray,
}

#[derive(Clone)]
pub struct Span {
    pub text: String,
    pub color: Option<C>,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
}

impl Span {
    fn plain(text: impl Into<String>) -> Self {
        Span {
            text: text.into(),
            color: None,
            bold: false,
            italic: false,
            dim: false,
        }
    }
    fn styled(text: impl Into<String>, color: C, bold: bool, italic: bool, dim: bool) -> Self {
        Span {
            text: text.into(),
            color: Some(color),
            bold,
            italic,
            dim,
        }
    }
}

#[derive(Clone, Default)]
pub struct MLine {
    pub spans: Vec<Span>,
}

fn line(spans: Vec<Span>) -> MLine {
    MLine { spans }
}

/// Transcript blocks → styled lines in coding-agent layout (title + meta + role line/right-aligned timestamp + body)
pub fn build_transcript_lines(
    blocks: &[TranscriptBlock],
    title: &str,
    meta: &str,
    width: u16,
) -> Vec<MLine> {
    let mut out: Vec<MLine> = Vec::new();
    out.push(line(vec![Span {
        text: format!(" {}", title),
        color: None,
        bold: true,
        italic: false,
        dim: false,
    }]));
    if !meta.is_empty() {
        out.push(line(vec![Span::styled(
            format!(" {}", meta),
            C::Gray,
            false,
            false,
            true,
        )]));
    }
    out.push(MLine::default());
    for b in blocks {
        let (icon, color) = match b.role {
            Role::User => ("●", C::Cyan),
            Role::Assistant => ("●", C::Green),
            Role::Other => ("○", C::Gray),
        };
        // Role line: ● You ... with right-aligned gray timestamp (real agent transcript layout)
        let mut spans = vec![
            Span::styled(format!("{} ", icon), color, true, false, false),
            Span::styled(b.label.clone(), color, true, false, false),
        ];
        if let Some(ts) = &b.ts {
            let left_w = format!("{} ", icon).width() + b.label.width();
            let right_w = ts.width();
            let pad = (width as usize)
                .saturating_sub(2)
                .saturating_sub(left_w + right_w)
                .max(1);
            spans.push(Span::plain(" ".repeat(pad)));
            spans.push(Span::styled(ts.clone(), C::Gray, false, false, true));
        }
        out.push(line(spans));
        let body = b.lines.join("\n");
        out.extend(render_markdown_lines(&body, width));
        out.push(MLine::default());
    }
    out
}

pub fn render_markdown_lines(body: &str, width: u16) -> Vec<MLine> {
    let mut out: Vec<MLine> = Vec::new();
    let lines: Vec<&str> = body.lines().collect();
    let mut i = 0usize;
    let mut in_code = false;
    let mut lang = String::new();
    let mut code: Vec<String> = Vec::new();
    let inner_w = width.saturating_sub(2).max(20);

    while i < lines.len() {
        let raw = lines[i];
        let t = raw.trim_end();
        let tt = t.trim_start();

        // Fenced code block
        if tt.starts_with("```") {
            if in_code {
                out.extend(flush_code(&code, &lang));
                in_code = false;
            } else {
                in_code = true;
                lang = tt.trim_start_matches("```").trim().to_string();
                code.clear();
            }
            i += 1;
            continue;
        }
        if in_code {
            code.push(raw.to_string());
            i += 1;
            continue;
        }

        // Table block (consecutive lines starting with '|')
        if tt.starts_with('|') && i + 1 < lines.len() && lines[i + 1].trim_start().starts_with('|')
        {
            let start = i;
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                i += 1;
            }
            out.extend(table_lines(&lines[start..i], inner_w));
            continue;
        }

        // Horizontal rule (--- / *** / ___)
        if is_hr(tt) {
            out.push(hr(inner_w));
            i += 1;
            continue;
        }

        // Heading
        if tt.starts_with('#') {
            let level = tt.chars().take_while(|&c| c == '#').count();
            let after = &tt[level..];
            if after.starts_with(' ') || after.is_empty() {
                let text = after.trim().to_string();
                let spans = match level {
                    1..=2 => vec![Span::styled(text, C::Yellow, true, false, false)],
                    _ => vec![Span {
                        text,
                        color: None,
                        bold: true,
                        italic: false,
                        dim: false,
                    }],
                };
                out.push(line(spans));
                i += 1;
                continue;
            }
        }

        // Blockquote
        if tt.starts_with('>') {
            let content = tt.trim_start_matches('>').trim_start();
            out.push(line(vec![Span::styled(
                format!("▏ {}", content),
                C::Gray,
                false,
                true,
                true,
            )]));
            i += 1;
            continue;
        }

        // Unordered list
        if let Some(rest) = bullet_rest(tt) {
            let indent = tt.len() - tt.trim_start().len();
            let marker = if indent >= 2 { "◦ " } else { "• " };
            let mut spans = vec![Span::plain(" ".repeat(indent))];
            spans.push(Span::styled(
                marker.to_string(),
                C::Cyan,
                false,
                false,
                false,
            ));
            spans.extend(inline_spans(rest, None, false, false, false));
            out.push(line(spans));
            i += 1;
            continue;
        }

        out.push(line(inline_spans(t, None, false, false, false)));
        i += 1;
    }
    if in_code {
        out.extend(flush_code(&code, &lang)); // fallback for an unclosed fence
    }
    out
}

fn bullet_rest(tt: &str) -> Option<&str> {
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = tt.strip_prefix(m) {
            return Some(rest);
        }
    }
    None
}

fn is_hr(tt: &str) -> bool {
    let t = tt.trim();
    if t.len() < 3 {
        return false;
    }
    let first = t.chars().next().unwrap();
    if !"-*_".contains(first) {
        return false;
    }
    t.chars().all(|c| c == first || c == ' ')
}

fn hr(width: u16) -> MLine {
    line(vec![Span::styled(
        "─".repeat(width.min(100) as usize),
        C::Gray,
        false,
        false,
        true,
    )])
}

fn flush_code(code: &[String], lang: &str) -> Vec<MLine> {
    let mut out = vec![];
    if !lang.is_empty() {
        out.push(line(vec![Span::styled(
            format!("─ {} ", lang),
            C::Gray,
            false,
            true,
            true,
        )]));
    }
    for l in code {
        out.push(line(vec![Span::styled(
            format!("│ {}", l),
            C::Gray,
            false,
            false,
            true,
        )]));
    }
    out
}

/// Inline formatting: `code` / **bold** / *italic*
fn inline_spans(s: &str, color: Option<C>, bold: bool, italic: bool, dim: bool) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    let mut rest = s.to_string();
    while !rest.is_empty() {
        let b = rest.find("**");
        let c = rest.find('`');
        let i = rest.find('*');
        let Some(p) = [b, c, i].into_iter().flatten().min() else {
            spans.push(Span {
                text: rest.clone(),
                color,
                bold,
                italic,
                dim,
            });
            break;
        };
        if p > 0 {
            spans.push(Span {
                text: rest[..p].to_string(),
                color,
                bold,
                italic,
                dim,
            });
        }
        let after = &rest[p..];
        if let Some(body) = after.strip_prefix('`') {
            match body.find('`') {
                Some(e) => {
                    spans.push(Span::styled(
                        body[..e].to_string(),
                        C::Cyan,
                        false,
                        false,
                        false,
                    ));
                    rest = body[e + 1..].to_string();
                }
                None => {
                    spans.push(Span {
                        text: after.to_string(),
                        color,
                        bold,
                        italic,
                        dim,
                    });
                    break;
                }
            }
        } else if let Some(body) = after.strip_prefix("**") {
            match body.find("**") {
                Some(e) => {
                    spans.push(Span {
                        text: body[..e].to_string(),
                        color,
                        bold: true,
                        italic,
                        dim,
                    });
                    rest = body[e + 2..].to_string();
                }
                None => {
                    spans.push(Span {
                        text: "**".to_string(),
                        color,
                        bold,
                        italic,
                        dim,
                    });
                    rest = body.to_string();
                }
            }
        } else {
            match after[1..].find('*') {
                Some(e) => {
                    spans.push(Span {
                        text: after[1..1 + e].to_string(),
                        color,
                        bold,
                        italic: true,
                        dim,
                    });
                    rest = after[1 + e + 1..].to_string();
                }
                None => {
                    spans.push(Span {
                        text: "*".to_string(),
                        color,
                        bold,
                        italic,
                        dim,
                    });
                    rest = after[1..].to_string();
                }
            }
        }
    }
    if spans.is_empty() {
        spans.push(Span::plain(String::new()));
    }
    spans
}

/// Markdown table block → comfy-table rendered text
fn table_lines(rows: &[&str], width: u16) -> Vec<MLine> {
    use comfy_table::{
        modifiers::{UTF8_ROUND_CORNERS, UTF8_SOLID_INNER_BORDERS},
        presets::UTF8_FULL_CONDENSED,
        ContentArrangement, Table,
    };
    let parsed: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            let t = r.trim();
            let t = t.strip_prefix('|').unwrap_or(t);
            let t = t.strip_suffix('|').unwrap_or(t);
            t.split('|').map(|c| c.trim().to_string()).collect()
        })
        .collect();
    // Drop |---|---| separator rows
    let data: Vec<&Vec<String>> = parsed
        .iter()
        .filter(|r| {
            !r.iter()
                .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '))
        })
        .collect();
    if data.is_empty() {
        return vec![];
    }
    let mut t = Table::new();
    if data.len() > 1 {
        t.set_header(data[0].clone());
        for r in &data[1..] {
            t.add_row((*r).clone());
        }
    } else {
        for r in &data {
            t.add_row((*r).clone());
        }
    }
    t.load_preset(UTF8_FULL_CONDENSED);
    t.apply_modifier(UTF8_SOLID_INNER_BORDERS);
    t.apply_modifier(UTF8_ROUND_CORNERS);
    t.set_content_arrangement(ContentArrangement::Dynamic);
    t.set_width(width.max(30));
    let mut out = Vec::new();
    for l in t.to_string().lines() {
        out.push(line(vec![Span::plain(l.to_string())]));
    }
    out
}

/// MLine sequence → ANSI text. With colored=false, plain text is emitted (pipe mode).
/// No hard wrapping; long lines soft-wrap in the terminal.
pub fn lines_to_ansi(lines: &[MLine], colored: bool) -> String {
    fn color_code(c: C) -> &'static str {
        match c {
            C::Cyan => "36",
            C::Green => "32",
            C::Yellow => "33",
            C::Gray => "90",
        }
    }
    let mut out = String::new();
    let mut cur: Option<(Option<C>, bool, bool, bool)> = None;
    for l in lines {
        let mut line = String::new();
        for s in &l.spans {
            let key = (s.color, s.bold, s.italic, s.dim);
            if colored && cur != Some(key) {
                let mut codes: Vec<&str> = Vec::new();
                if let Some(c) = s.color {
                    codes.push(color_code(c));
                }
                if s.bold {
                    codes.push("1");
                }
                if s.italic {
                    codes.push("3");
                }
                if s.dim {
                    codes.push("2");
                }
                if codes.is_empty() {
                    line.push_str("\x1b[0m");
                } else {
                    line.push_str(&format!("\x1b[{}m", codes.join(";")));
                }
                cur = Some(key);
            }
            line.push_str(&s.text);
        }
        if colored {
            // Any colored span requires a reset at end of line,
            // otherwise the newline would inherit the previous line's color
            if cur.is_some() {
                line.push_str("\x1b[0m");
                cur = None;
            }
            out.push_str(&line);
        } else {
            out.push_str(line.trim_end());
        }
        out.push('\n');
    }
    if colored {
        out.push_str("\x1b[0m");
    }
    out
}
