pub mod cc_common;
pub mod claude_code;
pub mod codex;
pub mod commandcode;
pub mod grok;
pub mod omp;
pub mod opencode;
pub mod pi;
pub mod zcode;

use std::path::{Path, PathBuf};

use crate::model::AgentKind;
use crate::traits::AgentAdapter;

pub use crate::dbutil::sql_literal;

/// Build all adapters (home is the user's home directory).
/// `AgentKind::ALL` is the single source of truth; the match below is exhaustive,
/// so adding a variant forces both arms to be updated.
pub fn all_adapters(home: &Path) -> Vec<Box<dyn AgentAdapter>> {
    AgentKind::ALL
        .iter()
        .map(|k| adapter_for(home, *k))
        .collect()
}

fn adapter_for(home: &Path, kind: AgentKind) -> Box<dyn AgentAdapter> {
    match kind {
        AgentKind::ClaudeCode => Box::new(claude_code::ClaudeCodeAdapter::from_home(home)),
        AgentKind::Codex => Box::new(codex::CodexAdapter::from_home(home)),
        AgentKind::ZCode => Box::new(zcode::ZcodeAdapter::from_home(home)),
        AgentKind::Opencode => Box::new(opencode::OpencodeAdapter::from_home(home)),
        AgentKind::Grok => Box::new(grok::GrokAdapter::from_home(home)),
        AgentKind::CommandCode => Box::new(commandcode::CommandCodeAdapter::from_home(home)),
        AgentKind::Omp => Box::new(omp::OmpAdapter::from_home(home)),
        AgentKind::Pi => Box::new(pi::PiAdapter::from_home(home)),
    }
}

pub fn find_adapter(
    adapters: &[Box<dyn AgentAdapter>],
    kind: crate::model::AgentKind,
) -> Option<&dyn AgentAdapter> {
    adapters
        .iter()
        .find(|a| a.kind() == kind)
        .map(|a| a.as_ref())
}

pub fn adapter_root(home: &Path, kind: crate::model::AgentKind) -> PathBuf {
    match kind {
        AgentKind::ClaudeCode => home.join(".claude"),
        AgentKind::Codex => home.join(".codex"),
        AgentKind::ZCode => home.join(".zcode").join("cli"),
        AgentKind::Opencode => home.join(".local").join("share").join("opencode"),
        AgentKind::Grok => home.join(".grok"),
        AgentKind::CommandCode => home.join(".commandcode"),
        AgentKind::Omp => home.join(".omp").join("agent"),
        AgentKind::Pi => home.join(".pi").join("agent"),
    }
}

/// Whether an id is safe to use as a single path component (no separators / traversal).
pub fn safe_path_component(s: &str) -> bool {
    !s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\']) && !s.contains('\0')
}
