//! End-to-end tests over synthetic fixtures: scan -> plan -> trash delete -> restore

use agent_sessions_core::adapters::{
    claude_code::ClaudeCodeAdapter, codex::CodexAdapter, grok::GrokAdapter, zcode::ZcodeAdapter,
};
use agent_sessions_core::model::{parse_human_duration, parse_human_size, Session};
use agent_sessions_core::traits::{AgentAdapter, DeletePlan};
use agent_sessions_core::trash::{ExecMode, Trash};
use chrono::{Duration, Utc};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "agent-sessions-test-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn trash_for(base: &Path) -> Trash {
    Trash {
        base: base.join("trash"),
        snapshot_cap: 50 * 1024 * 1024,
    }
}

const SID: &str = "12db8911-5857-4f74-b545-6f917b30c8d8";

// ---------- Claude Code ----------

fn build_claude_fixture(root: &Path) {
    let proj = root.join(".claude/projects/-Users-t-foo");
    std::fs::create_dir_all(&proj).unwrap();
    let jsonl = format!(
        concat!(
            "{{\"type\":\"last-prompt\",\"lastPrompt\":\"hi\"}}\n",
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"帮我分析 graph 模块\"}},\"cwd\":\"/tmp/foo\",\"timestamp\":\"2026-01-01T00:00:00.000Z\",\"sessionId\":\"{sid}\"}}\n",
            "{{\"type\":\"user\",\"isMeta\":true,\"message\":{{\"role\":\"user\",\"content\":\"注入上下文\"}}}}\n",
            "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-x\",\"content\":[{{\"type\":\"text\",\"text\":\"好的\"}}]}},\"sessionId\":\"{sid}\"}}\n",
            "{{\"type\":\"cost-state\",\"totalCostUSD\":0.5,\"modelUsage\":{{\"claude-x\":{{\"inputTokens\":100,\"outputTokens\":200}}}}}}\n"
        ),
        sid = SID
    );
    std::fs::write(proj.join(format!("{}.jsonl", SID)), jsonl).unwrap();
    let sess_dir = proj.join(SID);
    std::fs::create_dir_all(sess_dir.join("subagents")).unwrap();
    std::fs::write(sess_dir.join("subagents/agent-abc.jsonl"), "{}\n").unwrap();
    let fh = root.join(".claude/file-history").join(SID);
    std::fs::create_dir_all(&fh).unwrap();
    std::fs::write(fh.join("abc@v1"), "x").unwrap();
    let hist = format!(
        concat!(
            "{{\"display\":\"别的输入\",\"sessionId\":\"aaa-000\"}}\n",
            "{{\"display\":\"帮我分析 graph 模块\",\"sessionId\":\"{sid}\"}}\n"
        ),
        sid = SID
    );
    std::fs::write(root.join(".claude/history.jsonl"), hist).unwrap();
}

#[test]
fn claude_code_scan_plan_delete_restore() {
    let root = temp_root("cc");
    build_claude_fixture(&root);
    let adapter = ClaudeCodeAdapter {
        root: root.join(".claude"),
    };

    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1, "应扫描到 1 个会话");
    let s = &sessions[0];
    assert_eq!(s.id, SID);
    assert_eq!(s.title.as_deref(), Some("帮我分析 graph 模块"));
    assert_eq!(s.cost_usd, Some(0.5));
    assert_eq!(s.tokens, Some(300));
    assert_eq!(s.project.as_deref(), Some("/tmp/foo"));

    let plan = adapter.plan_delete(s).unwrap();
    assert!(
        plan.file_moves.len() >= 3,
        "jsonl + 会话目录 + file-history"
    );
    assert_eq!(plan.jsonl_filters.len(), 1);

    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::Trash).unwrap();
    assert!(report.entry_id.is_some());

    // Files moved away
    assert!(!root
        .join(".claude/projects/-Users-t-foo")
        .join(format!("{}.jsonl", SID))
        .exists());
    assert!(!root.join(".claude/file-history").join(SID).exists());
    // history.jsonl keeps only non-matching lines
    let hist = std::fs::read_to_string(root.join(".claude/history.jsonl")).unwrap();
    assert_eq!(hist.lines().count(), 1);
    assert!(!hist.contains(SID));

    // Restore
    let entry = report.entry_id.unwrap();
    let notes = trash.restore(&entry).unwrap();
    assert!(notes.iter().any(|n| n.contains("已还原")));
    assert!(root
        .join(".claude/projects/-Users-t-foo")
        .join(format!("{}.jsonl", SID))
        .exists());
    let hist = std::fs::read_to_string(root.join(".claude/history.jsonl")).unwrap();
    assert_eq!(hist.lines().count(), 2);

    // Restore is idempotent: repeating it must not duplicate jsonl lines.
    let notes = trash.restore(&entry).unwrap();
    assert!(notes.iter().any(|n| n.contains("此前已恢复")));
    let hist = std::fs::read_to_string(root.join(".claude/history.jsonl")).unwrap();
    assert_eq!(hist.lines().count(), 2, "重复 restore 不应重复回插");

    let _ = std::fs::remove_dir_all(&root);
}

// ---------- Codex ----------

fn build_codex_fixture(root: &Path) -> (String, String) {
    let id = "01a1ee55-2bfb-7d00-bbb8-f98938db268b";
    let dir = root.join(".codex/sessions/2026/05/01");
    std::fs::create_dir_all(&dir).unwrap();
    let jsonl = format!(
        concat!(
            "{{\"timestamp\":\"2026-05-01T00:00:00.000Z\",\"ordinal\":0,\"type\":\"session_meta\",\"payload\":{{\"session_id\":\"{id}\",\"cwd\":\"/tmp/bar\",\"originator\":\"codex-tui\"}}}}\n",
            "{{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"<environment_context>env</environment_context>\"}}]}}}}\n",
            "{{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"hi codex\"}}]}}}}\n"
        ),
        id = id
    );
    std::fs::write(
        dir.join(format!("rollout-2026-05-01T00-00-00-{}.jsonl", id)),
        jsonl,
    )
    .unwrap();

    // state_5.sqlite
    let state = Connection::open(root.join(".codex/state_5.sqlite")).unwrap();
    state
        .execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, title TEXT, cwd TEXT, created_at INTEGER, updated_at INTEGER, tokens_used INTEGER, model TEXT, first_user_message TEXT, archived INTEGER);
             INSERT INTO threads VALUES ('01a1ee55-2bfb-7d00-bbb8-f98938db268b','x','Codex 标题','/tmp/bar',1,2,12345,'gpt-x','hi codex',0);",
        )
        .unwrap();
    // thread_history_1.sqlite
    let th = Connection::open(root.join(".codex/thread_history_1.sqlite")).unwrap();
    th.execute_batch(
        "CREATE TABLE thread_items (thread_id TEXT, item_id TEXT, item_json TEXT);
         INSERT INTO thread_items VALUES ('01a1ee55-2bfb-7d00-bbb8-f98938db268b','i1','{}');
         CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER);
         INSERT INTO thread_history_projection_state VALUES ('01a1ee55-2bfb-7d00-bbb8-f98938db268b', 100);",
    )
    .unwrap();
    (id.to_string(), "/tmp/bar".to_string())
}

#[test]
fn codex_scan_plan_delete_restore() {
    let root = temp_root("codex");
    let (id, _) = build_codex_fixture(&root);
    let adapter = CodexAdapter {
        root: root.join(".codex"),
    };

    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.id, id);
    assert_eq!(
        s.title.as_deref(),
        Some("Codex 标题"),
        "标题应来自 threads 表"
    );
    assert_eq!(s.tokens, Some(12345));
    assert_eq!(
        s.first_prompt.as_deref(),
        Some("hi codex"),
        "应跳过 environment_context"
    );

    let plan = adapter.plan_delete(s).unwrap();
    assert_eq!(plan.db_ops.len(), 2, "state_5 + thread_history_1");

    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::Trash).unwrap();
    assert!(report.entry_id.is_some());

    // Files and db rows all deleted
    let rollouts = std::fs::read_dir(root.join(".codex/sessions/2026/05/01"))
        .unwrap()
        .count();
    assert_eq!(rollouts, 0);
    let conn = Connection::open(root.join(".codex/state_5.sqlite")).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    let conn = Connection::open(root.join(".codex/thread_history_1.sqlite")).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM thread_items", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);

    // Restore
    let entry = report.entry_id.unwrap();
    trash.restore(&entry).unwrap();
    let conn = Connection::open(root.join(".codex/state_5.sqlite")).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "threads 行应回插");
    let rollout = std::fs::read_dir(root.join(".codex/sessions/2026/05/01"))
        .unwrap()
        .count();
    assert_eq!(rollout, 1);

    let _ = std::fs::remove_dir_all(&root);
}

// ---------- ZCode ----------

fn build_zcode_fixture(root: &Path) {
    let cli = root.join(".zcode/cli");
    let dbp = cli.join("db/db.sqlite");
    std::fs::create_dir_all(dbp.parent().unwrap()).unwrap();
    let conn = Connection::open(&dbp).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, FOREIGN KEY(session_id) REFERENCES session(id) ON DELETE CASCADE);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, data TEXT, FOREIGN KEY(message_id) REFERENCES message(id) ON DELETE CASCADE);
         CREATE TABLE session_entry (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, data TEXT, FOREIGN KEY(session_id) REFERENCES session(id) ON DELETE CASCADE);
         INSERT INTO session VALUES ('sess_main-001', NULL, '/tmp/zh', '主会话', 1700000000000, 1700001000000, NULL);
         INSERT INTO session VALUES ('sess_sub-agent1', 'sess_main-001', '/tmp/zh', '子会话', 1700000001000, 1700000500000, NULL);
         INSERT INTO session VALUES ('sess_sub-sub', 'sess_sub-agent1', '/tmp/zh', '孙会话', 1700000002000, 1700000600000, NULL);
         INSERT INTO message VALUES ('m1','sess_main-001','{\"role\":\"user\",\"parts\":[{\"text\":\"你好 zcode\"}]}');
         INSERT INTO message VALUES ('m2','sess_main-001','{\"role\":\"assistant\",\"parts\":[{\"text\":\"你好!\"}]}');
         INSERT INTO part VALUES ('p1','m1','sess_main-001','{\"type\":\"text\",\"text\":\"你好 zcode\"}');
         INSERT INTO session_entry VALUES ('e1','sess_main-001','turn_started','{}');
         ",
    )
    .unwrap();
    // Subagent directory
    let agents = cli.join("agents/sess_main-001/agent_abc");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("transcript.jsonl"), "{}\n".repeat(10)).unwrap();
    let artifacts = cli.join("artifacts/sess_main-001");
    std::fs::create_dir_all(&artifacts).unwrap();
    std::fs::write(artifacts.join("call_1.json"), "{}").unwrap();
}

#[test]
fn zcode_scan_plan_delete_restore() {
    let root = temp_root("zcode");
    build_zcode_fixture(&root);
    let adapter = ZcodeAdapter {
        root: root.join(".zcode/cli"),
    };

    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 3, "主会话 + 子会话 + 孙会话");
    let main = sessions.iter().find(|s| s.id == "sess_main-001").unwrap();
    assert_eq!(main.title.as_deref(), Some("主会话"));
    assert_eq!(main.message_count, Some(2));
    assert!(main.size_bytes > 0);

    // Parts supply the text; message.data's nested copy must not duplicate it.
    let md = adapter.export_markdown(main).unwrap();
    assert!(md.contains("你好 zcode"), "zcode 导出为空: {md}");
    assert_eq!(md.matches("你好 zcode").count(), 1, "不应重复: {md}");

    let plan = adapter.plan_delete(main).unwrap();
    // 1 db op + agents/artifacts directories; the plan must cover all 3 sessions
    assert_eq!(plan.db_ops.len(), 1);
    assert!(plan.file_moves.len() >= 2);
    let del = &plan.db_ops[0].deletes.last().unwrap();
    assert!(
        del.contains("sess_main-001")
            && del.contains("sess_sub-agent1")
            && del.contains("sess_sub-sub"),
        "删除语句应含孙级会话 id: {del}"
    );

    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::Trash).unwrap();

    // db rows deleted (child sessions/messages/parts included)
    let conn = Connection::open(root.join(".zcode/cli/db/db.sqlite")).unwrap();
    for (sql, expect) in [
        ("SELECT COUNT(*) FROM session", 0i64),
        ("SELECT COUNT(*) FROM message", 0),
        ("SELECT COUNT(*) FROM part", 0),
        ("SELECT COUNT(*) FROM session_entry", 0),
    ] {
        let n: i64 = conn.query_row(sql, [], |r| r.get(0)).unwrap();
        assert_eq!(n, expect, "{}", sql);
    }
    assert!(!root.join(".zcode/cli/agents/sess_main-001").exists());

    // Restore
    let entry = report.entry_id.unwrap();
    trash.restore(&entry).unwrap();
    let conn = Connection::open(root.join(".zcode/cli/db/db.sqlite")).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 3, "主+子+孙会话行应回插");
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM message", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
    assert!(root.join(".zcode/cli/agents/sess_main-001").exists());

    let _ = std::fs::remove_dir_all(&root);
}

// ---------- grok ----------

#[test]
fn grok_scan_delete() {
    let root = temp_root("grok");
    let sess = root.join(".grok/sessions/%2Ftmp%2Fgrokproj/01a07a12-a688-7242-8e39-647638eb09d5");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::write(
        sess.join("summary.json"),
        r#"{"info":{"id":"01a07a12-a688-7242-8e39-647638eb09d5","cwd":"/tmp/grokproj"},"session_summary":"测试会话","created_at":"2026-09-07T04:13:57.780878Z","updated_at":"2026-09-07T04:14:10.092552Z","num_messages":4,"current_model_id":"grok-4.6","generated_title":"用户询问身份"}"#,
    )
    .unwrap();
    std::fs::write(
        sess.join("chat_history.jsonl"),
        concat!(
            "{\"type\":\"system\",\"content\":\"sys prompt\"}\n",
            "{\"type\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hi grok\"}]}\n",
            "{\"type\":\"user\",\"synthetic_reason\":\"context\",\"content\":[{\"type\":\"text\",\"text\":\"injected context\"}]}\n",
            "{\"type\":\"assistant\",\"content\":\"hello back\"}\n"
        ),
    )
    .unwrap();

    let adapter = GrokAdapter {
        root: root.join(".grok"),
    };
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.title.as_deref(), Some("用户询问身份"));
    assert_eq!(s.model.as_deref(), Some("grok-4.6"));
    assert_eq!(s.message_count, Some(4));
    assert_eq!(s.project.as_deref(), Some("/tmp/grokproj"), "URL 解码");

    let md = adapter.export_markdown(s).unwrap();
    assert!(
        md.contains("hi grok") && md.contains("hello back"),
        "grok 导出: {md}"
    );
    assert!(!md.contains("injected context"), "synthetic 行不应导出");
    assert!(!md.contains("sys prompt"));

    let plan = adapter.plan_delete(s).unwrap();
    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::Trash).unwrap();
    assert!(!sess.exists());
    assert!(report.entry_id.is_some());
    trash.restore(&report.entry_id.unwrap()).unwrap();
    assert!(sess.exists());

    let _ = std::fs::remove_dir_all(&root);
}

// ---------- snapshot cap ----------

#[test]
fn snapshot_cap_rejects_large_content() {
    let root = temp_root("cap");
    build_zcode_fixture(&root);
    let adapter = ZcodeAdapter {
        root: root.join(".zcode/cli"),
    };
    let sessions = adapter.scan().unwrap();
    let main = sessions.iter().find(|s| s.id == "sess_main-001").unwrap();
    let plan = adapter.plan_delete(main).unwrap();

    // Tiny cap -> reject
    let trash = Trash {
        base: root.join("trash"),
        snapshot_cap: 1,
    };
    let err = trash.execute(&plan, ExecMode::Trash).unwrap_err();
    assert!(
        err.to_string().contains("--hard"),
        "错误信息应提示 --hard, got: {}",
        err
    );
    // Transaction rolled back, data intact
    let conn = Connection::open(root.join(".zcode/cli/db/db.sqlite")).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 3, "拒绝时不应有部分删除");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- clean rules ----------

#[test]
fn clean_filter_selects_and_includes_children() {
    use agent_sessions_core::clean::CleanFilter;
    let mk = |id: &str, parent: Option<&str>, updated_days_ago: i64, size: u64| Session {
        id: id.into(),
        agent: agent_sessions_core::model::AgentKind::ClaudeCode,
        parent_id: parent.map(|s| s.to_string()),
        updated: Some(Utc::now() - Duration::days(updated_days_ago)),
        size_bytes: size,
        ..Default::default()
    };
    let sessions = vec![
        mk("old-parent", None, 60, 1000),
        mk("child-1", Some("old-parent"), 60, 10),
        mk("new-one", None, 3, 1000),
        mk("small-old", None, 60, 10),
    ];
    let filter = CleanFilter {
        older_than: Some(Duration::days(30)),
        min_size: Some(100),
        ..Default::default()
    };
    let ids = filter.select(&sessions, Utc::now());
    assert_eq!(ids, vec!["old-parent".to_string(), "child-1".to_string()]);
}

#[test]
fn human_parse() {
    assert_eq!(parse_human_duration("30d"), Some(Duration::days(30)));
    assert_eq!(parse_human_duration("12h"), Some(Duration::hours(12)));
    assert_eq!(parse_human_duration("2w"), Some(Duration::weeks(2)));
    assert!(parse_human_size("10M").unwrap() >= 10 * 1000 * 1000 - 1);
    assert!(parse_human_size("1G").unwrap() >= 1000 * 1000 * 1000 - 1);
}

// ---------- dry-run makes no changes ----------

#[test]
fn dry_run_makes_no_changes() {
    let root = temp_root("dry");
    build_claude_fixture(&root);
    let adapter = ClaudeCodeAdapter {
        root: root.join(".claude"),
    };
    let sessions = adapter.scan().unwrap();
    let plan = adapter.plan_delete(&sessions[0]).unwrap();
    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::DryRun).unwrap();
    assert!(report.entry_id.is_none());
    assert!(root
        .join(".claude/projects/-Users-t-foo")
        .join(format!("{}.jsonl", SID))
        .exists());
    let hist = std::fs::read_to_string(root.join(".claude/history.jsonl")).unwrap();
    assert_eq!(hist.lines().count(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- export ----------

#[test]
fn export_claude_markdown() {
    let root = temp_root("export");
    build_claude_fixture(&root);
    let adapter = ClaudeCodeAdapter {
        root: root.join(".claude"),
    };
    let sessions = adapter.scan().unwrap();
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert!(md.contains("## 🧑 用户"));
    assert!(md.contains("帮我分析 graph 模块"));
    assert!(md.contains("## 🤖 Claude"));
    assert!(md.contains("好的"));
    assert!(!md.contains("注入上下文"), "isMeta 行不应导出");
    let _ = std::fs::remove_dir_all(&root);
}

// Ensure the plan model is serializable (the manifest depends on it)
#[test]
fn plan_is_serializable() {
    let root = temp_root("ser");
    build_codex_fixture(&root);
    let adapter = CodexAdapter {
        root: root.join(".codex"),
    };
    let sessions = adapter.scan().unwrap();
    let plan = adapter.plan_delete(&sessions[0]).unwrap();
    let s = serde_json::to_string(&plan).unwrap();
    let back: DeletePlan = serde_json::from_str(&s).unwrap();
    assert_eq!(back.db_ops.len(), plan.db_ops.len());
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- opencode ----------

#[test]
fn opencode_scan_delete_restore() {
    use agent_sessions_core::adapters::opencode::OpencodeAdapter;
    let root = temp_root("oc");
    let dbp = root.join(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(dbp.parent().unwrap()).unwrap();
    let conn = Connection::open(&dbp).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT, FOREIGN KEY(session_id) REFERENCES session(id) ON DELETE CASCADE);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, data TEXT, FOREIGN KEY(session_id) REFERENCES session(id) ON DELETE CASCADE);
         CREATE TABLE account (id TEXT PRIMARY KEY, access_token TEXT);  -- 凭据表,绝不能动
         INSERT INTO account VALUES ('a1','secret-token-do-not-touch');
         INSERT INTO session VALUES ('ses_abc', NULL, '/tmp/oc', '测试会话', 1700000000000, 1700002000000);
         INSERT INTO message VALUES ('m1','ses_abc','{\"role\":\"user\"}');
         INSERT INTO part VALUES ('p1','m1','ses_abc','{\"type\":\"text\",\"text\":\"你好 opencode\"}');
        ",
    )
    .unwrap();

    let adapter = OpencodeAdapter::from_home(&root);
    assert!(adapter.detect());
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title.as_deref(), Some("测试会话"));
    assert!(sessions[0].size_bytes > 0);

    // Text lives in `part`, not `message.data`; the export must read it exactly once.
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert!(md.contains("你好 opencode"), "opencode 导出为空: {md}");
    assert_eq!(md.matches("你好 opencode").count(), 1);

    let plan = adapter.plan_delete(&sessions[0]).unwrap();
    assert_eq!(plan.db_ops.len(), 1);
    let trash = trash_for(&root);
    trash.execute(&plan, ExecMode::Trash).unwrap();

    let conn = Connection::open(&dbp).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    // Credentials table intact
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM account", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);

    let entries = trash.list();
    trash.restore(&entries[0].id).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM session", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "会话行应回插");
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM message", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn opencode_v2_scan_delete_restore() {
    use agent_sessions_core::adapters::opencode::OpencodeAdapter;
    let root = temp_root("ocv2");
    let dbp = root.join(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(dbp.parent().unwrap()).unwrap();
    let conn = Connection::open(&dbp).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
         CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, data TEXT);
         CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER, time_archived INTEGER, cost REAL, tokens_input INTEGER, tokens_output INTEGER, tokens_reasoning INTEGER, tokens_cache_read INTEGER, tokens_cache_write INTEGER, model TEXT);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
         CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, data TEXT, PRIMARY KEY(message_id, ordinal));
         INSERT INTO session_v2 VALUES ('ses_v2', NULL, '/tmp/oc2', '迁移后会话', 1700000000000, 1700002000000, NULL, 0.25, 100, 50, 10, 20, 0, '{\"id\":\"deepseek-v4\",\"providerID\":\"opencode-go\"}');
         INSERT INTO session_message VALUES ('msg_u','ses_v2','user',0,1700000001000,'{\"text\":\"你好 v2\"}');
         INSERT INTO session_message VALUES ('msg_a','ses_v2','assistant',1,1700000002000,'{\"content\":[]}');
         INSERT INTO session_message VALUES ('msg_b','ses_v2','assistant',2,1700000003000,'{\"content\":[{\"type\":\"text\",\"text\":\"内联回复\"}]}');
         INSERT INTO session_part VALUES ('msg_a','ses_v2',0,'text','{\"type\":\"text\",\"text\":\"流式回复\"}');
        ",
    )
    .unwrap();

    let adapter = OpencodeAdapter::from_home(&root);
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1, "空 session 表不应遮蔽 session_v2");
    let s = &sessions[0];
    assert_eq!(s.title.as_deref(), Some("迁移后会话"));
    assert!(s.size_bytes > 0);
    assert_eq!(s.tokens, Some(180));
    assert_eq!(s.cost_usd, Some(0.25));
    assert_eq!(s.model.as_deref(), Some("deepseek-v4"));
    assert_eq!(s.message_count, Some(3));

    let md = adapter.export_markdown(s).unwrap();
    assert!(md.contains("你好 v2"), "{md}");
    assert!(md.contains("流式回复"), "{md}");
    assert!(md.contains("内联回复"), "{md}");
    assert_eq!(md.matches("流式回复").count(), 1);

    let plan = adapter.plan_delete(s).unwrap();
    let trash = trash_for(&root);
    trash.execute(&plan, ExecMode::Trash).unwrap();
    let conn = Connection::open(&dbp).unwrap();
    for t in ["session_v2", "session_message", "session_part"] {
        let n: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{t} 应清空");
    }
    let entries = trash.list();
    trash.restore(&entries[0].id).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_v2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- commandcode ----------

#[test]
fn commandcode_scan_delete() {
    use agent_sessions_core::adapters::commandcode::CommandCodeAdapter;
    let root = temp_root("ccmd");
    let proj = root.join(".commandcode/projects/users-wuxin-docs");
    std::fs::create_dir_all(&proj).unwrap();
    let sid = "31f550cb-8c86-45db-8f42-fd7461858fc3";
    std::fs::write(
        proj.join(format!("{}.meta.json", sid)),
        r#"{"traceIds":["a"],"title":"DynamicScroller 重算"}"#,
    )
    .unwrap();
    std::fs::write(
        proj.join(format!("{}.jsonl", sid)),
        concat!(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"看看这个 bug\"},\"cwd\":\"/Users/t/docs\",\"timestamp\":\"2026-02-02T00:00:00.000Z\"}\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"好的\"}]}}\n",
        ),
    )
    .unwrap();
    std::fs::write(
        proj.join(format!("{}.checkpoints.jsonl", sid)),
        "{\"cp\":1}\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".commandcode/history.jsonl"),
        format!(
            "{{\"display\":\"看看这个 bug\",\"sessionId\":\"{}\"}}\n",
            sid
        ),
    )
    .unwrap();

    let adapter = CommandCodeAdapter {
        root: root.join(".commandcode"),
    };
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0].title.as_deref(),
        Some("DynamicScroller 重算"),
        "标题应来自 meta.json"
    );
    assert_eq!(sessions[0].project.as_deref(), Some("/Users/t/docs"));

    let plan = adapter.plan_delete(&sessions[0]).unwrap();
    assert!(plan.file_moves.len() >= 3, "jsonl + meta + checkpoints");
    let trash = trash_for(&root);
    let report = trash.execute(&plan, ExecMode::Trash).unwrap();
    assert!(!proj.join(format!("{}.jsonl", sid)).exists());
    let hist = std::fs::read_to_string(root.join(".commandcode/history.jsonl")).unwrap();
    assert_eq!(hist.lines().count(), 0);
    trash.restore(&report.entry_id.unwrap()).unwrap();
    assert!(proj.join(format!("{}.jsonl", sid)).exists());
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- trash purge / empty ----------

#[test]
fn trash_purge_and_empty() {
    let root = temp_root("trash-purge");
    let trash = trash_for(&root);

    let make = |agent: &str, name: &str, size: usize| {
        let dir = trash.base.join(agent).join(name);
        std::fs::create_dir_all(dir.join("files")).unwrap();
        let manifest = serde_json::json!({
            "id": format!("{}/{}", agent, name),
            "agent": agent,
            "session_id": name,
            "title": "t",
            "project": null,
            "created_at": "2026-01-01T00:00:00Z",
            "files": [],
            "db_rows": [],
            "jsonl_removed": [],
            "json_entries_removed": [],
            "skipped": []
        });
        std::fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("files/payload.bin"), vec![0u8; size]).unwrap();
        dir
    };

    let a = make("codex", "20260101-000000_s1", 1024);
    make("codex", "20260101-000001_s2", 2048);
    assert_eq!(trash.list().len(), 2);

    let id = format!("codex/{}", a.file_name().unwrap().to_string_lossy());
    let freed = trash.purge(&id).unwrap();
    assert!(freed >= 1024);
    assert!(!a.exists());
    assert_eq!(trash.list().len(), 1);

    let (n, bytes) = trash.empty().unwrap();
    assert_eq!(n, 1);
    assert!(bytes >= 2048);
    assert!(!trash.base.join("codex").exists());
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- parse_ts_value edge cases (regression: lengths 20-22 used to panic) ----------

#[test]
fn parse_ts_value_edge_cases() {
    use agent_sessions_core::model::parse_ts_value;
    // Non-standard strings of length 20-22: must not panic
    for s in [
        "2026-11-17T09:40:38.",
        "2026-11-17T09:40:38Zx",
        "2026-11-17T09-40-38",
        "乱七八糟的一段时间戳哦",
    ] {
        let _ = parse_ts_value(&serde_json::json!(s));
    }
    // Timestamp prefix in omp directory names
    let t = parse_ts_value(&serde_json::json!("2026-11-17T09-40-38-584Z"));
    assert!(t.is_some());
    // RFC3339
    assert!(parse_ts_value(&serde_json::json!("2026-01-01T00:00:00.000Z")).is_some());
    // Millisecond timestamp
    assert!(parse_ts_value(&serde_json::json!(1700000000000i64)).is_some());
    // Invalid values
    assert!(parse_ts_value(&serde_json::json!(null)).is_none());
    assert!(parse_ts_value(&serde_json::json!("")).is_none());
}

// ---------- clean: grandchildren included ----------

#[test]
fn clean_filter_includes_grandchildren() {
    use agent_sessions_core::clean::CleanFilter;
    let mk = |id: &str, parent: Option<&str>, days_ago: i64| Session {
        id: id.into(),
        parent_id: parent.map(|s| s.to_string()),
        updated: Some(Utc::now() - Duration::days(days_ago)),
        ..Default::default()
    };
    let sessions = vec![
        mk("root", None, 60),
        mk("child", Some("root"), 60),
        mk("grandchild", Some("child"), 60),
        mk("other", None, 1),
    ];
    let filter = CleanFilter {
        older_than: Some(Duration::days(30)),
        ..Default::default()
    };
    let ids = filter.select(&sessions, Utc::now());
    for expected in ["root", "child", "grandchild"] {
        assert!(ids.iter().any(|i| i == expected), "应连带 {}", expected);
    }
    assert!(!ids.iter().any(|i| i == "other"));
}

// ---------- transcript parsing (TUI reading view dependency) ----------

#[test]
fn transcript_parse_export_blocks() {
    use agent_sessions_core::transcript::{parse_export, Role};
    let md = concat!(
        "# 会话导出(Codex)\n\n",
        "## 🧑 用户\n\n⏱ 11-21 10:32\n\nhi codex\n",
        "## 🤖 Codex\n\n你好!```python\ncode()\n```\n",
        "## 🧑 用户\n\n第二个问题\n",
        "> (会话过长,导出已截断)\n",
    );
    let blocks = parse_export(md);
    assert_eq!(blocks.len(), 3, "3 个对话块,大标题与空块被丢弃");
    assert_eq!(blocks[0].role, Role::User);
    assert_eq!(blocks[0].label, "You");
    assert_eq!(
        blocks[0].ts.as_deref(),
        Some("11-21 10:32"),
        "⏱ 元数据行应解析为时间戳"
    );
    assert_eq!(blocks[0].lines, vec!["hi codex"], "⏱ 行不应混入正文");
    assert_eq!(blocks[1].role, Role::Assistant);
    assert_eq!(blocks[1].label, "Codex");
    assert!(blocks[1].ts.is_none(), "无 ⏱ 行时 ts 应为 None");
    assert!(blocks[1].lines.iter().any(|l| l.contains("code()")));
    assert!(!blocks[1].lines.iter().any(|l| l.starts_with('#')));
    assert_eq!(blocks[2].role, Role::User);
    assert!(blocks.iter().all(|b| !b.lines.is_empty()));
}

// ---------- filter safety ----------

#[test]
fn project_filter_excludes_unknown_project() {
    use agent_sessions_core::clean::CleanFilter;
    let mk = |id: &str, project: Option<&str>| Session {
        id: id.into(),
        project: project.map(|s| s.to_string()),
        ..Default::default()
    };
    let sessions = vec![mk("known", Some("/tmp/foo")), mk("unknown", None)];
    let filter = CleanFilter {
        project_contains: Some("foo".into()),
        ..Default::default()
    };
    let ids = filter.select(&sessions, Utc::now());
    assert_eq!(
        ids,
        vec!["known".to_string()],
        "project 未知的会话不应通过筛选"
    );
}

#[test]
fn orphan_child_is_selectable() {
    use agent_sessions_core::clean::CleanFilter;
    let sessions = vec![Session {
        id: "orphan".into(),
        parent_id: Some("deleted-parent".into()),
        updated: Some(Utc::now() - Duration::days(60)),
        ..Default::default()
    }];
    let filter = CleanFilter {
        older_than: Some(Duration::days(30)),
        ..Default::default()
    };
    let ids = filter.select(&sessions, Utc::now());
    assert_eq!(
        ids,
        vec!["orphan".to_string()],
        "父会话缺失的子会话应可被清理"
    );
}

#[test]
fn non_positive_duration_rejected() {
    assert!(parse_human_duration("0d").is_none());
    assert!(parse_human_duration("-1d").is_none());
}

// ---------- sqlite blob / schema-drift round trip ----------

#[test]
fn sqlite_blob_round_trip() {
    use agent_sessions_core::dbutil;
    let root = temp_root("blob");
    let a = Connection::open(root.join("a.db")).unwrap();
    a.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY, data BLOB, n INTEGER, s TEXT);")
        .unwrap();
    a.execute(
        "INSERT INTO t VALUES ('x', ?1, 42, 'hi')",
        [&b"\x00\xff\x01\x02"[..]],
    )
    .unwrap();
    let rows = dbutil::select_rows_json(&a, "SELECT * FROM t").unwrap();
    assert_eq!(
        rows[0].get("data").unwrap(),
        &serde_json::json!({"$blob": "AP8BAg=="}),
        "blob 应无损编码"
    );

    let b = Connection::open(root.join("b.db")).unwrap();
    b.execute_batch("CREATE TABLE t (id TEXT PRIMARY KEY, data BLOB, n INTEGER, s TEXT);")
        .unwrap();
    // Extra column simulates a snapshot taken before an agent removed it (schema drift).
    let mut drifted = rows.clone();
    drifted[0]["legacy_col"] = serde_json::json!("gone");
    let (ins, ig) = dbutil::insert_rows(&b, "t", &drifted).unwrap();
    assert_eq!((ins, ig), (1, 0));
    let got: Vec<u8> = b
        .query_row("SELECT data FROM t WHERE id='x'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(got, b"\x00\xff\x01\x02".to_vec(), "blob 应原样回插");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn codex_export_does_not_duplicate_small_rollouts() {
    let root = temp_root("codex-export");
    build_codex_fixture(&root);
    let adapter = CodexAdapter {
        root: root.join(".codex"),
    };
    let sessions = adapter.scan().unwrap();
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert_eq!(
        md.matches("hi codex").count(),
        1,
        "小 rollout 的 head/tail 窗口不应重复导出: {md}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn last_truncation_keeps_subtrees() {
    use agent_sessions_core::clean::keep_latest_subtrees;
    let mk = |id: &str, parent: Option<&str>, days: i64| Session {
        id: id.into(),
        parent_id: parent.map(|s| s.to_string()),
        updated: Some(Utc::now() - Duration::days(days)),
        ..Default::default()
    };
    let sessions = vec![
        mk("old-root", None, 90),
        mk("new-root", None, 1),
        // Much older child; it must still ride along with its root.
        mk("new-child", Some("new-root"), 80),
    ];
    let kept = keep_latest_subtrees(sessions, 1);
    let ids: Vec<&str> = kept.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&"new-root"));
    assert!(ids.contains(&"new-child"), "子会话不应被截断丢弃");
    assert!(!ids.contains(&"old-root"));
}

#[test]
fn descendant_depth_limit_is_a_hard_error() {
    use agent_sessions_core::dbutil;
    let root = temp_root("depth");
    let conn = Connection::open(root.join("d.db")).unwrap();
    conn.execute_batch("CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT);")
        .unwrap();
    conn.execute("INSERT INTO session VALUES ('s0', NULL)", [])
        .unwrap();
    for i in 1..10 {
        conn.execute(
            "INSERT INTO session VALUES (?1, ?2)",
            rusqlite::params![format!("s{i}"), format!("s{}", i - 1)],
        )
        .unwrap();
    }
    // 10 levels, limit 8: must fail instead of silently leaving s8/s9 behind.
    let err = dbutil::descendant_ids(&conn, "session", "s0", 8).unwrap_err();
    assert!(err.to_string().contains("层级超过"), "{err}");
    // 20 levels: enough headroom.
    let ids = dbutil::descendant_ids(&conn, "session", "s0", 20).unwrap();
    assert_eq!(ids.len(), 10);
    let _ = std::fs::remove_dir_all(&root);
}

// ---------- omp / pi export ----------

#[test]
fn omp_export_message_events() {
    use agent_sessions_core::adapters::omp::OmpAdapter;
    let root = temp_root("omp-exp");
    let proj = root.join(".omp/agent/sessions/-tmp-proj");
    std::fs::create_dir_all(&proj).unwrap();
    let base = "2026-11-08T00-00-00-000Z_01a1b905-1981-73b9-9433-c7cb67782270";
    let lines = [
        serde_json::json!({"type":"session","id":"01a1b905-1981-73b9-9433-c7cb67782270","timestamp":"2026-11-08T00:00:00.000Z","cwd":"/tmp/proj"}),
        serde_json::json!({"type":"message","timestamp":"2026-11-08T00:00:01.000Z","message":{"role":"system","content":"sys prompt"}}),
        serde_json::json!({"type":"message","timestamp":"2026-11-08T00:00:02.000Z","message":{"role":"user","content":[{"type":"text","text":"omp question"}]}}),
        serde_json::json!({"type":"message","timestamp":"2026-11-08T00:00:03.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"omp answer"}]}}),
        serde_json::json!({"type":"message","timestamp":"2026-11-08T00:00:04.000Z","message":{"role":"toolResult","content":[{"type":"text","text":"tool output"}]}}),
    ];
    let body: String = lines
        .iter()
        .map(|l| format!("{}\n", l))
        .collect::<Vec<_>>()
        .join("");
    std::fs::write(proj.join(format!("{base}.jsonl")), body).unwrap();

    let adapter = OmpAdapter::from_home(&root);
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert!(
        md.contains("omp question") && md.contains("omp answer"),
        "omp 导出: {md}"
    );
    assert!(!md.contains("tool output") && !md.contains("hidden") && !md.contains("sys prompt"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pi_export_message_events() {
    use agent_sessions_core::adapters::pi::PiAdapter;
    let root = temp_root("pi-exp");
    let proj = root.join(".pi/agent/sessions/-tmp-proj");
    std::fs::create_dir_all(&proj).unwrap();
    let base = "2026-11-08T00-00-00-000Z_01a1b943-805f-72f0-9792-97256602f42f";
    let lines = [
        serde_json::json!({"type":"session","id":"01a1b943-805f-72f0-9792-97256602f42f","timestamp":"2026-11-08T00:00:00.000Z","cwd":"/tmp/proj"}),
        serde_json::json!({"type":"message","message":{"role":"system","content":"sys prompt","timestamp":1794000000000i64}}),
        serde_json::json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":"pi question"}],"timestamp":1794000001000i64}}),
        serde_json::json!({"type":"message","message":{"role":"assistant","content":[{"type":"thinking","text":"hidden"},{"type":"text","text":"pi answer"}],"timestamp":1794000002000i64}}),
        serde_json::json!({"type":"message","message":{"role":"toolResult","content":[{"type":"text","text":"tool output"}],"timestamp":1794000003000i64}}),
    ];
    let body: String = lines
        .iter()
        .map(|l| format!("{}\n", l))
        .collect::<Vec<_>>()
        .join("");
    std::fs::write(proj.join(format!("{base}.jsonl")), body).unwrap();

    let adapter = PiAdapter::from_home(&root);
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert!(
        md.contains("pi question") && md.contains("pi answer"),
        "pi 导出: {md}"
    );
    assert!(!md.contains("tool output") && !md.contains("hidden") && !md.contains("sys prompt"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn commandcode_export_message_events() {
    use agent_sessions_core::adapters::commandcode::CommandCodeAdapter;
    let root = temp_root("ccmd-exp");
    let proj = root.join(".commandcode/projects/home-ares-demo");
    std::fs::create_dir_all(&proj).unwrap();
    let sid = "31f550cb-8c86-45db-8f42-fd7461858fc3";
    let lines = [
        serde_json::json!({"type":"session","version":3,"id":sid,"timestamp":"2026-11-08T00:00:00.000Z","cwd":"/tmp/demo"}),
        serde_json::json!({"type":"message","id":"u1","parentId":null,"timestamp":"2026-11-08T00:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"cc question"}]}}),
        serde_json::json!({"type":"message","id":"a1","parentId":"u1","timestamp":"2026-11-08T00:00:02.000Z","message":{"role":"assistant","content":[{"type":"thinking","text":"hidden"},{"type":"text","text":"cc answer"}]}}),
        serde_json::json!({"type":"message","id":"t1","parentId":"a1","timestamp":"2026-11-08T00:00:03.000Z","message":{"role":"toolResult","content":[{"type":"text","text":"tool output"}]}}),
    ];
    let body: String = lines
        .iter()
        .map(|l| format!("{}\n", l))
        .collect::<Vec<_>>()
        .join("");
    std::fs::write(proj.join(format!("{sid}.jsonl")), body).unwrap();

    let adapter = CommandCodeAdapter {
        root: root.join(".commandcode"),
    };
    let sessions = adapter.scan().unwrap();
    assert_eq!(sessions.len(), 1);
    let md = adapter.export_markdown(&sessions[0]).unwrap();
    assert!(
        md.contains("cc question") && md.contains("cc answer"),
        "commandcode 导出: {md}"
    );
    assert!(!md.contains("tool output") && !md.contains("hidden"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn transcript_keeps_body_headings_and_late_timestamp() {
    use agent_sessions_core::transcript::{parse_export, Role};
    let md = concat!(
        "# 会话导出(pi)\n\n",
        "## 🧑 用户\n\n⏱ 01-01 00:00\n\n问题\n\n",
        "## 🤖 pi\n\n## 正文标题\n\n内容\n# 注释\n⏱ 不是时间戳\n\n",
        "## 🧑 用户\n\n继续\n"
    );
    let blocks = parse_export(md);
    assert_eq!(
        blocks.len(),
        3,
        "{:?}",
        blocks.iter().map(|b| &b.label).collect::<Vec<_>>()
    );
    assert_eq!(blocks[0].role, Role::User);
    assert_eq!(blocks[0].ts.as_deref(), Some("01-01 00:00"));
    assert_eq!(blocks[1].label, "pi");
    assert!(blocks[1].ts.is_none(), "正文中的 ⏱ 行不应成为时间戳");
    for expected in ["## 正文标题", "# 注释", "⏱ 不是时间戳"] {
        assert!(
            blocks[1].lines.iter().any(|l| l == expected),
            "正文行被丢弃: {expected}"
        );
    }
    assert_eq!(blocks[2].lines, vec!["继续".to_string()]);
}
