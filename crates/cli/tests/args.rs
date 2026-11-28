//! CLI integration tests for destructive-flag validation.
//! Unparseable filters must fail instead of silently meaning "no filter".

use std::process::Command;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agent-sessions"));
    let home = std::env::temp_dir().join(format!(
        "agent-sessions-args-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&home).unwrap();
    c.env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .current_dir(&home);
    c
}

fn assert_rejected(args: &[&str], needle: &str) {
    let out = bin().args(args).output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?} 应失败, stderr: {stderr}");
    assert!(
        stderr.contains(needle),
        "{args:?} stderr 应包含 {needle:?}: {stderr}"
    );
}

#[test]
fn unknown_agent_rejected() {
    assert_rejected(
        &["delete", "--agent", "claud-code", "--older-than", "30d"],
        "未知 agent",
    );
}

#[test]
fn bad_duration_rejected() {
    assert_rejected(&["delete", "--older-than", "30zz"], "参数无效");
}

#[test]
fn zero_duration_rejected() {
    assert_rejected(&["list", "--older-than", "0d"], "参数无效");
}

#[test]
fn bad_size_rejected() {
    assert_rejected(&["stats", "--min-size", "10MZ"], "参数无效");
}

#[test]
fn zero_last_rejected() {
    assert_rejected(&["delete", "--last", "0"], "大于 0");
}

#[test]
fn bad_format_rejected() {
    assert_rejected(&["list", "--format", "xml"], "invalid value");
}
