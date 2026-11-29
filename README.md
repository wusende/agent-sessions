# agent-sessions

[![CI](https://github.com/wusende/agent-sessions/actions/workflows/ci.yml/badge.svg)](https://github.com/wusende/agent-sessions/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/agent-sessions-cli.svg)](https://crates.io/crates/agent-sessions-cli)
[![npm](https://img.shields.io/npm/v/agent-sessions-cli.svg)](https://www.npmjs.com/package/agent-sessions-cli)
[![license](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Scan, inspect and safely delete AI coding-agent sessions** — one CLI for
Claude Code, Codex, opencode, ZCode, Grok, Command Code, omp and pi. Reclaim
disk space from session stores, read transcripts, and export before you clean.

## Why

Every agent stores its sessions differently: plain JSONL, date-partitioned rollouts, SQLite databases. Deleting a file leaves ghost entries in the agent's resume list; touching the SQLite state can corrupt it. `agent-sessions` knows each format, cleans up completely, and keeps every deletion recoverable.

## Install

From a registry:

```bash
cargo install agent-sessions-cli
npm install -g agent-sessions-cli
```

From source:

```bash
cargo build --release
# binary at target/release/agent-sessions
```

The npm package bundles prebuilt binaries for Linux (glibc, x64/arm64), macOS
(universal2) and Windows x64; installing needs only the npm registry. Its
`postinstall` script only prints a notice — no downloads, no configuration.

Requires Rust 1.75+.

## User stories

### Discover what's on your disk

> **As a developer with eight agents installed,**
> **I want one command that shows where each agent stores sessions and how much space they occupy,**
> **so that I know what is eating my disk.**

```bash
agent-sessions agents
```

> **As a heavy user,**
> **I want per-agent usage stats (sessions, size, tokens, cost, time span),**
> **so that I understand how my usage grows over time.**

```bash
agent-sessions stats
```

### Find the sessions you care about

> **As a disk-conscious user,**
> **I want to filter sessions by age, size, agent, project or keyword,**
> **so that I can focus on the ones worth cleaning up.**

```bash
agent-sessions list --older-than 30d --min-size 10M
agent-sessions list --agent codex --search "websocket"
```

> **As a user deciding what to delete,**
> **I want aggregated stats under the same filters (how many sessions, how many GiB),**
> **so that I know what a cleanup would free before running it.**

```bash
agent-sessions stats --older-than 30d          # what would 30d+ cleanup free?
agent-sessions stats --agent zcode             # single agent: auto-aggregates by project
```

> **As a ZCode user with hundreds of sessions,**
> **I want a per-project breakdown inside one agent,**
> **so that I can see which project is the real hoarder.**

```bash
agent-sessions stats --agent zcode --by project
```

### Clean up safely

> **As a user who wants a no-surprises flow,**
> **I want every deletion to preview its exact plan first and execute only on confirmation,**
> **so that cleanup is always a deliberate two-step.**

```bash
agent-sessions delete --older-than 30d         # dry-run: shows the full plan
agent-sessions delete --older-than 30d --yes   # execute: moves sessions into trash
```

> **As a user doing targeted cleanups,**
> **I want to delete my 10 most recent sessions, everything matching a keyword, or a whole project,**
> **so that I never have to copy-paste session ids around.**

```bash
agent-sessions delete --last 10 --yes
agent-sessions delete --search "experiment" --yes
agent-sessions delete --agent zcode --project chat_v2 --yes
agent-sessions delete --older-than 30d --min-size 10M --hard   # permanent
```

> **As a cautious user,**
> **I want deletions to land in a trash with a full manifest,**
> **so that any mistake can be restored — files moved back, SQLite rows re-inserted.**

```bash
agent-sessions trash                 # list entries + disk usage
agent-sessions trash --restore <entry>
agent-sessions trash --purge <entry> --yes
agent-sessions trash --empty --yes
```

> **As a user whose agents are still running,**
> **I want the tool to refuse deleting those agents' sessions,**
> **so that a live agent can never be corrupted by a concurrent delete.**

Guards check for running `claude` / `codex` / `opencode` / `zcode` / `grok` /
`commandcode` / `omp` / `pi` processes before execution; dry-run previews always
work. Process names are matched exactly or by prefix (`codex`, `codex-cli`),
never by bare substring. Agents that run inside a generic Node runtime may not
be detectable and then rely on the `--force` semantics: exit the agent first.

### Read and keep

> **As a reviewer,**
> **I want to read a session rendered the way my coding agent renders it —**
> **role markers, right-aligned timestamps, headings, bold, inline code, code blocks, lists, quotes and tables —**
> **so that reviewing a past conversation feels like living in the agent.**

```bash
agent-sessions show <id-prefix>
agent-sessions show <id-prefix> --meta   # metadata card instead
```

> **As a user archiving work,**
> **I want to export a session as Markdown before deleting it,**
> **so that valuable context survives the cleanup.**

```bash
agent-sessions export <id-prefix> -o session.md
```

### Scripting and integrations

> **As a tool author,**
> **I want machine-readable output from every inspection and mutation command,**
> **so that I can build dashboards and automation without parsing tables.**

```bash
agent-sessions agents --json     # agent/name/detected/count/size_bytes/root
agent-sessions stats --json      # {by, rows[], total}; --by project works too
agent-sessions delete --json ... # {mode: preview|executed, hard, count, total_bytes, sessions[]}
agent-sessions trash --json      # id/agent/session_id/title/project/deleted_at/restored/size_bytes/files
```

`list --json` has been available since v0.1. JSON goes to stdout; progress and
warnings go to stderr. `delete --json` still defaults to the dry-run preview
(`"mode": "preview"`) — add `--yes` to execute, and `trash --json` marks
restored entries (`"restored": true`, ~1KB manifest residue) so integrations
never mistake them for recoverable data.

## Safety design

1. **Dry-run by default** — `delete` prints the exact plan; `--yes` executes.
2. **Trash with manifests** — deletions move to `~/.local/share/agent-sessions/trash/<agent>/<ts>_<id>/`; the manifest records original paths and the deleted SQLite rows, and is persisted before each destructive step (including inside the SQLite transaction). `trash --restore` replays them; restoring twice is safe and never duplicates index lines.
3. **Snapshot cap** — SQLite row snapshots are streamed with an early-abort limit (default 200 MB, global across every database in one delete); over-limit sessions are refused with a hint instead of being deleted blindly.
4. **Process guards** — refuses to delete sessions of a running agent (`--force` overrides).
5. **Transactional SQLite** — `BEGIN IMMEDIATE` + `busy_timeout` + explicit `PRAGMA foreign_keys=ON`, so cascades fire and a locked db aborts instead of half-deleting.
6. **Credentials never touched** — `settings.json`, `auth` files, `config.toml`, opencode credential tables are all on the deny list.
7. **No silent scope widening** — unknown `--agent`, unparseable `--older-than` / `--min-size`, non-positive durations and unknown `--format` values are hard errors.

## Supported agents

| Agent | Storage | Kind |
|---|---|---|
| ZCode | `~/.zcode/cli/db/db.sqlite` + session-keyed dirs | SQLite-centric + files |
| opencode | `~/.local/share/opencode/opencode.db` | SQLite |
| Claude Code | `~/.claude/projects/` JSONL | Files |
| Codex | `~/.codex/sessions/` + `state_5.sqlite` etc. | Files + SQLite index |
| grok | `~/.grok/sessions/<urlencoded-path>/<uuid>/` | Files |
| Command Code | `~/.commandcode/projects/` | Files |
| omp | `~/.omp/agent/sessions/` | Files |
| pi | `~/.pi/agent/sessions/` | Files |

## Configuration

`config.toml` (macOS: `~/Library/Application Support/agent-sessions/config.toml`):

```toml
# enabled agents (default: all)
enabled_agents = ["claude-code", "codex", "zcode"]

# trash directory (default: data dir + /trash)
# trash_dir = "/path/to/trash"

# SQLite snapshot cap in MB (default 200)
snapshot_cap_mb = 200
```

## Known limitations

- ZCode `workspace/draft-*` directories are user workspaces and are never touched.
- opencode `tool-output/` and `snapshot/` are content-addressed and cannot be reclaimed per session.
- omp's `agent.db` / `history.db` are tiny and their schema is not fully mapped; they are skipped on purpose.
- Usage stats show tokens/cost only where the agent records them (Claude Code `cost-state`, Codex `threads.tokens_used`); nothing is invented.
- Agent updates may change storage formats. Adapters fail safe: unknown structures are skipped with a warning, never deleted blindly.

## License

MIT
