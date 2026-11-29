mod cmd;
mod mdview;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "agent-sessions",
    version,
    about = "跨 agent 统一会话管理:扫描 / 统计 / 安全删除 / 导出",
    long_about = "支持 Claude Code / Codex / ZCode / opencode / grok / commandcode / omp / pi。\n默认 dry-run;删除默认移入自管回收站,可 restore。",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Detect each agent's session storage and disk usage
    Agents {
        /// Output format: grid (default, single-line rounded grid) / md (markdown source) / text
        #[arg(long, default_value = "grid", value_parser = ["grid", "md", "text"])]
        format: String,
        /// JSON output (takes precedence over format)
        #[arg(long)]
        json: bool,
    },
    /// List sessions
    List {
        /// Filter by agent (claude-code/codex/zcode/opencode/grok/commandcode/omp/pi)
        #[arg(long)]
        agent: Option<String>,
        /// Project path contains
        #[arg(long)]
        project: Option<String>,
        /// Older than this duration, e.g. 30d / 12h / 2w
        #[arg(long)]
        older_than: Option<String>,
        /// Larger than this size, e.g. 10M / 1G
        #[arg(long)]
        min_size: Option<String>,
        /// Keyword search (title / first prompt / project / id)
        #[arg(long)]
        search: Option<String>,
        /// Show only the first N rows
        #[arg(short = 'n', long)]
        limit: Option<usize>,
        /// Expand all fields (AGENT/project/tokens/cost); default shows ID/title/size/updated
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Footer aggregation dimension: agent (default) / project (auto-switches when --agent is given)
        #[arg(long, value_parser = ["agent", "project"])]
        by: Option<String>,
        /// Sort: date (default) / size / agent
        #[arg(long, default_value = "date", value_parser = ["date", "size", "agent"])]
        sort: String,
        /// Output format: grid (default, single-line rounded grid) / md (markdown source) / text
        #[arg(long, default_value = "grid", value_parser = ["grid", "md", "text"])]
        format: String,
        /// JSON output (takes precedence over format)
        #[arg(long)]
        json: bool,
    },
    /// Show a single session (renders the transcript by default)
    Show {
        /// Session id (unique prefix allowed)
        id: String,
        /// Agent to disambiguate
        #[arg(long)]
        agent: Option<String>,
        /// Print the metadata card instead of the transcript
        #[arg(long)]
        meta: bool,
    },
    /// Usage stats per agent
    /// Stats with time/size/keyword filters
    Stats {
        /// Filter by agent (claude-code/codex/zcode/opencode/grok/commandcode/omp/pi)
        #[arg(long)]
        agent: Option<String>,
        /// Project path contains
        #[arg(long)]
        project: Option<String>,
        /// Older than this duration, e.g. 30d
        #[arg(long)]
        older_than: Option<String>,
        /// Newer than this duration, e.g. 1d
        #[arg(long)]
        newer_than: Option<String>,
        /// Larger than this size, e.g. 10M
        #[arg(long)]
        min_size: Option<String>,
        /// Keyword search (title / first prompt / project / id)
        #[arg(long)]
        search: Option<String>,
        /// Aggregation dimension: agent (default; auto-switches to project with --agent) / project
        #[arg(long, value_parser = ["agent", "project"])]
        by: Option<String>,
        /// Output format: grid (default, single-line rounded grid) / md (markdown source) / text
        #[arg(long, default_value = "grid", value_parser = ["grid", "md", "text"])]
        format: String,
        /// JSON output (takes precedence over format)
        #[arg(long)]
        json: bool,
    },
    /// Delete sessions: by id or by filters (dry-run preview by default; --yes to execute)
    Delete {
        /// Session ids (unique prefix allowed; either ids or filters)
        ids: Vec<String>,
        /// Agent to disambiguate
        #[arg(long)]
        agent: Option<String>,
        /// Delete the most recent N sessions (by update time)
        #[arg(long)]
        last: Option<usize>,
        /// Only delete sessions older than this duration, e.g. 30d
        #[arg(long)]
        older_than: Option<String>,
        /// Only delete sessions newer than this duration, e.g. 1d
        #[arg(long)]
        newer_than: Option<String>,
        /// Only delete sessions larger than this size, e.g. 10M
        #[arg(long)]
        min_size: Option<String>,
        /// Keyword filter (title / first prompt / project / id)
        #[arg(long)]
        search: Option<String>,
        /// Project path contains
        #[arg(long)]
        project: Option<String>,
        /// Only delete archived sessions
        #[arg(long)]
        archived_only: bool,
        /// Really execute (preview only by default)
        #[arg(long)]
        yes: bool,
        /// Hard delete, bypassing the trash
        #[arg(long)]
        hard: bool,
        /// Force execution even if the target agent is running
        #[arg(long)]
        force: bool,
        /// Show the detailed delete plan for each session (files / db moved)
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Output format: grid (default, single-line rounded grid) / md (markdown source) / text
        #[arg(long, default_value = "grid", value_parser = ["grid", "md", "text"])]
        format: String,
        /// JSON output (takes precedence over format)
        #[arg(long)]
        json: bool,
    },
    /// Export a session as Markdown
    Export {
        /// Session id (unique prefix allowed)
        id: String,
        #[arg(long)]
        agent: Option<String>,
        /// Output path (defaults to ~/Downloads/)
        #[arg(short, long)]
        out: Option<String>,
    },
    /// Trash: list / restore / purge
    Trash {
        /// Restore the given entry (files moved back + SQLite rows re-inserted)
        #[arg(long)]
        restore: Option<String>,
        /// Hard-delete the given entry (preview by default; --yes to execute)
        #[arg(long)]
        purge: Option<String>,
        /// Purge all entries (preview by default; --yes to execute)
        #[arg(long)]
        empty: bool,
        /// Really execute (required by purge / empty)
        #[arg(long)]
        yes: bool,
        /// Show only the most recent N entries (default 20)
        #[arg(short = 'n', long)]
        limit: Option<usize>,
        /// Show all entries
        #[arg(long)]
        all: bool,
        /// Output format: grid (default, single-line rounded grid) / md (markdown source) / text
        #[arg(long, default_value = "grid", value_parser = ["grid", "md", "text"])]
        format: String,
        /// JSON output (takes precedence over format)
        #[arg(long)]
        json: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        // arg_required_else_help: clap prints help and exits when no args are given
        None => Ok(()),
        Some(Cmd::Agents { format, json }) => cmd::agents(Some(format), json),
        Some(Cmd::List {
            agent,
            project,
            older_than,
            min_size,
            search,
            limit,
            verbose,
            by,
            sort,
            format,
            json,
        }) => cmd::list(
            agent,
            project,
            older_than,
            min_size,
            search,
            limit,
            sort,
            Some(format),
            json,
            verbose,
            by,
        ),
        Some(Cmd::Show { id, agent, meta }) => cmd::show(id, agent, meta),
        Some(Cmd::Stats {
            agent,
            project,
            older_than,
            newer_than,
            min_size,
            search,
            by,
            format,
            json,
        }) => cmd::stats(
            Some(format),
            cmd::StatFilter {
                agent,
                project,
                older_than,
                newer_than,
                min_size,
                search,
            },
            by,
            json,
        ),
        Some(Cmd::Delete {
            ids,
            agent,
            last,
            older_than,
            newer_than,
            min_size,
            search,
            project,
            archived_only,
            yes,
            hard,
            force,
            verbose,
            format,
            json,
        }) => cmd::delete(
            ids,
            agent,
            cmd::DeleteFilter {
                older_than,
                newer_than,
                min_size,
                search,
                project,
                archived_only,
                last,
            },
            yes,
            hard,
            force,
            verbose,
            Some(format),
            json,
        ),
        Some(Cmd::Export { id, agent, out }) => cmd::export(id, agent, out),
        Some(Cmd::Trash {
            restore,
            purge,
            empty,
            yes,
            limit,
            all,
            format,
            json,
        }) => cmd::trash(restore, purge, empty, yes, limit, all, Some(format), json),
    }
}
