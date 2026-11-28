use anyhow::{bail, Result};
use std::collections::BTreeSet;

use crate::traits::AgentAdapter;

/// Check whether processes with the given names are running (substring match, case-insensitive)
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
            if !n.is_empty() && pname.contains(&n) {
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
