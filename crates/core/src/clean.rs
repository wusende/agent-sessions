use chrono::{DateTime, Duration, Utc};

use crate::model::Session;

#[derive(Debug, Clone, Default)]
pub struct CleanFilter {
    pub agent: Option<crate::model::AgentKind>,
    pub older_than: Option<Duration>,
    /// Keep only sessions newer than this duration (inverse filter; backs the "delete recent" action)
    pub newer_than: Option<Duration>,
    pub min_size: Option<u64>,
    pub project_contains: Option<String>,
    /// Keyword search (title / first prompt / project / id, case-insensitive)
    pub search: Option<String>,
    /// Match archived sessions only
    pub archived_only: bool,
}

impl CleanFilter {
    /// Select sessions matching the filter. Selecting a parent automatically pulls in all descendants (recursive, incl. grandchildren).
    pub fn select(&self, sessions: &[Session], now: DateTime<Utc>) -> Vec<String> {
        let mut children_map: std::collections::HashMap<&str, Vec<&Session>> = Default::default();
        for s in sessions {
            if let Some(p) = &s.parent_id {
                children_map.entry(p.as_str()).or_default().push(s);
            }
        }
        let mut selected: Vec<String> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for s in sessions {
            if s.parent_id.is_some() {
                continue; // Children are selected via their parent
            }
            if let Some(agent) = self.agent {
                if s.agent != agent {
                    continue;
                }
            }
            if self.archived_only && !s.archived {
                continue;
            }
            if let (Some(project), Some(proj)) = (&self.project_contains, &s.project) {
                if !proj.contains(project.as_str()) {
                    continue;
                }
            }
            if s.size_bytes < self.min_size.unwrap_or(0) {
                continue;
            }
            if let Some(d) = self.older_than {
                let ref_time = s.updated.or(s.created);
                match ref_time {
                    Some(t) if now.signed_duration_since(t) >= d => {}
                    _ => continue,
                }
            }
            if let Some(d) = self.newer_than {
                let ref_time = s.updated.or(s.created);
                match ref_time {
                    // Keep only if newer than the cutoff
                    Some(t) if now.signed_duration_since(t) < d => {}
                    _ => continue,
                }
            }
            if let Some(q) = &self.search {
                let hay = format!(
                    "{} {} {} {}",
                    s.title.as_deref().unwrap_or(""),
                    s.first_prompt.as_deref().unwrap_or(""),
                    s.project.as_deref().unwrap_or(""),
                    s.id
                )
                .to_lowercase();
                if !hay.contains(&q.to_lowercase()) {
                    continue;
                }
            }
            // DFS to collect all descendants; cycle-safe: only visit sessions not already queued
            if seen.insert(s.id.clone()) {
                selected.push(s.id.clone());
            }
            let mut stack = vec![s.id.clone()];
            while let Some(pid) = stack.pop() {
                if let Some(kids) = children_map.get(pid.as_str()) {
                    for c in kids {
                        if seen.insert(c.id.clone()) {
                            selected.push(c.id.clone());
                            stack.push(c.id.clone());
                        }
                    }
                }
            }
        }
        selected
    }
}
