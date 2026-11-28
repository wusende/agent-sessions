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

use crate::traits::AgentAdapter;

/// Sanitize a string for SQL (session ids are uuids/filenames; whitelist characters only)
pub fn sqlsafe(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

/// Build all adapters (home is the user's home directory)
pub fn all_adapters(home: &Path) -> Vec<Box<dyn AgentAdapter>> {
    vec![
        Box::new(claude_code::ClaudeCodeAdapter::from_home(home)),
        Box::new(codex::CodexAdapter::from_home(home)),
        Box::new(zcode::ZcodeAdapter::from_home(home)),
        Box::new(opencode::OpencodeAdapter::from_home(home)),
        Box::new(grok::GrokAdapter::from_home(home)),
        Box::new(commandcode::CommandCodeAdapter::from_home(home)),
        Box::new(omp::OmpAdapter::from_home(home)),
        Box::new(pi::PiAdapter::from_home(home)),
    ]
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
        crate::model::AgentKind::ClaudeCode => home.join(".claude"),
        crate::model::AgentKind::Codex => home.join(".codex"),
        crate::model::AgentKind::ZCode => home.join(".zcode").join("cli"),
        crate::model::AgentKind::Opencode => home.join(".local").join("share").join("opencode"),
        crate::model::AgentKind::Grok => home.join(".grok"),
        crate::model::AgentKind::CommandCode => home.join(".commandcode"),
        crate::model::AgentKind::Omp => home.join(".omp").join("agent"),
        crate::model::AgentKind::Pi => home.join(".pi").join("agent"),
    }
}
