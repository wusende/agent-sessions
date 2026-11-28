use anyhow::{bail, Result};
use std::collections::BTreeSet;

use crate::traits::AgentAdapter;

/// Match a process name against an executable token.
/// Exact match, or the token followed by a separator (`codex-cli`, `claude.exe`,
/// `opencode_server`). Plain substring matching is deliberately avoided: `pi`
/// must not match `pipewire`, `omp` must not match `compton`.
fn name_matches(process_name: &str, token: &str) -> bool {
    if process_name == token {
        return true;
    }
    match process_name.strip_prefix(token) {
        Some(rest) => rest.starts_with(['-', '_', '.', ' ']),
        None => false,
    }
}

/// Check whether processes with the given names are running (exact/prefix match, case-insensitive)
pub fn find_running_processes(names: &[String]) -> Vec<String> {
    if names.is_empty() {
        return vec![];
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let mut found: BTreeSet<String> = BTreeSet::new();
    for p in sys.processes().values() {
        let pname = p.name().to_string_lossy().to_lowercase();
        for n in names {
            let n = n.to_lowercase();
            if !n.is_empty() && name_matches(&pname, &n) {
                found.insert(pname);
                break;
            }
        }
    }
    found.into_iter().collect()
}

/// Pre-deletion process guard: refuse if any adapter-declared process is running (allow with a warning when force is set)
pub fn guard(adapter: &dyn AgentAdapter, force: bool) -> Result<Vec<String>> {
    let names = adapter.process_names();
    if names.is_empty() {
        return Ok(vec![]);
    }
    let running = find_running_processes(&names);
    if running.is_empty() {
        return Ok(vec![]);
    }
    let list = running
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if force {
        Ok(vec![format!(
            "--force 跳过进程守卫,检测到仍在运行: {}",
            list
        )])
    } else {
        bail!(
            "{} 的进程仍在运行({});请退出后再删除,或加 --force 强制执行",
            adapter.kind().display_name(),
            list
        )
    }
}

#[cfg(test)]
mod tests {
    use super::name_matches;

    #[test]
    fn process_name_matching_is_not_substring() {
        assert!(name_matches("codex", "codex"));
        assert!(name_matches("codex-cli", "codex"));
        assert!(name_matches("claude.exe", "claude"));
        assert!(name_matches("opencode_server", "opencode"));
        // Generic tokens must not match unrelated binaries.
        assert!(!name_matches("pipewire", "pi"));
        assert!(!name_matches("compton", "omp"));
        assert!(!name_matches("codexbar", "codex"));
    }
}
