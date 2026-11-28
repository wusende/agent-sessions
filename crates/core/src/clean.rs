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
    /// Sessions whose parent is absent from the scanned set are treated as roots, so orphans stay cleanable.
    pub fn select(&self, sessions: &[Session], now: DateTime<Utc>) -> Vec<String> {
        use std::collections::{HashMap, HashSet};
        let mut children_map: HashMap<&str, Vec<&Session>> = Default::default();
        let known_ids: HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        for s in sessions {
            if let Some(p) = &s.parent_id {
                children_map.entry(p.as_str()).or_default().push(s);
            }
        }
        let mut selected: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for s in sessions {
            let is_root = match &s.parent_id {
                None => true,
                Some(p) => !known_ids.contains(p.as_str()),
            };
            if !is_root {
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
            if let Some(project) = &self.project_contains {
                // Unknown project must not pass a project-scoped filter: that would
                // silently widen `delete --project X` to unrelated sessions.
                match &s.project {
                    Some(proj) if proj.contains(project.as_str()) => {}
                    _ => continue,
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

/// Keep the most recent `n` root sessions plus all their descendants, so a
/// `--last N` truncation never splits a parent/child subtree.
pub fn keep_latest_subtrees(picked: Vec<Session>, n: usize) -> Vec<Session> {
    use std::collections::{HashMap, HashSet};
    let keep: HashSet<String> = {
        let ids: HashSet<&str> = picked.iter().map(|s| s.id.as_str()).collect();
        let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
        for s in &picked {
            if let Some(p) = s.parent_id.as_deref() {
                if ids.contains(p) {
                    children.entry(p).or_default().push(s.id.as_str());
                }
            }
        }
        let mut roots: Vec<&Session> = picked
            .iter()
            .filter(|s| match s.parent_id.as_deref() {
                Some(p) => !ids.contains(p),
                None => true,
            })
            .collect();
        roots.sort_by(|a, b| {
            b.updated
                .unwrap_or_default()
                .cmp(&a.updated.unwrap_or_default())
        });
        roots.truncate(n);
        let mut keep: HashSet<String> = HashSet::new();
        let mut stack: Vec<&str> = roots.iter().map(|s| s.id.as_str()).collect();
        while let Some(id) = stack.pop() {
            if keep.insert(id.to_string()) {
                if let Some(kids) = children.get(id) {
                    for k in kids {
                        stack.push(k);
                    }
                }
            }
        }
        keep
    };
    picked
        .into_iter()
        .filter(|s| keep.contains(&s.id))
        .collect()
}
