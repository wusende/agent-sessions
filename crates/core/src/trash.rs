use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::config::{move_into, Config};
use crate::dbutil;
use crate::traits::{DeletePlan, JsonEntriesFilter, JsonlFilter};

/// Execution mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// Dry-run: preview only, no modifications.
    DryRun,
    /// Move to trash (recoverable).
    Trash,
    /// Hard delete (unrecoverable; SQLite snapshot skipped).
    Hard,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FileEntry {
    pub original: String,
    pub stored: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DbRows {
    pub db: String,
    pub table: String,
    pub rows: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonlRemoved {
    pub path: String,
    /// (0-based original line index, line content)
    pub lines: Vec<(usize, String)>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct JsonEntriesRemoved {
    pub path: String,
    pub entries: Vec<serde_json::Value>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub agent: String,
    pub session_id: String,
    pub title: Option<String>,
    pub project: Option<String>,
    pub created_at: String,
    pub files: Vec<FileEntry>,
    pub db_rows: Vec<DbRows>,
    pub jsonl_removed: Vec<JsonlRemoved>,
    pub json_entries_removed: Vec<JsonEntriesRemoved>,
    pub skipped: Vec<String>,
    /// Set once every phase finished. A missing value marks an interrupted delete.
    #[serde(default)]
    pub completed_at: Option<String>,
    /// Set after a successful restore. Repeated restores skip DB/index re-insertion.
    #[serde(default)]
    pub restored_at: Option<String>,
}

#[derive(Debug)]
pub struct ExecReport {
    pub mode: ExecMode,
    pub freed_bytes: u64,
    pub entry_id: Option<String>,
    pub notes: Vec<String>,
}

pub struct Trash {
    pub base: PathBuf,
    pub snapshot_cap: u64,
}

/// A jsonl filter applied to a copy of the file: kept lines plus the removed ones.
struct JsonlScanned {
    kept: Vec<String>,
    removed: Vec<(usize, String)>,
}

/// The rewritten document plus removed `entries[]` elements.
struct JsonEntriesScanned {
    value: serde_json::Value,
    removed: Vec<serde_json::Value>,
}

impl Trash {
    pub fn from_config(cfg: &Config) -> Self {
        Trash {
            base: cfg.trash_base(),
            snapshot_cap: cfg.snapshot_cap_bytes(),
        }
    }

    fn entry_dir(&self, agent_key: &str, session_id: &str) -> Result<PathBuf> {
        let ts = Utc::now().format("%Y%m%d-%H%M%S");
        let short: String = session_id.chars().take(12).collect();
        let sanitized: String = short
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir_name = |suffix: Option<usize>| match suffix {
            Some(n) => format!("{}_{}-{}", ts, sanitized, n),
            None => format!("{}_{}", ts, sanitized),
        };
        let mut dir = self.base.join(agent_key).join(dir_name(None));
        let mut n = 1;
        while dir.exists() {
            dir = self.base.join(agent_key).join(dir_name(Some(n)));
            n += 1;
        }
        Ok(dir)
    }

    /// Execute a delete plan.
    pub fn execute(&self, plan: &DeletePlan, mode: ExecMode) -> Result<ExecReport> {
        match mode {
            ExecMode::DryRun => {
                let mut freed = 0u64;
                for m in &plan.file_moves {
                    freed += size_of_path(&m.path);
                }
                Ok(ExecReport {
                    mode,
                    freed_bytes: freed,
                    entry_id: None,
                    notes: plan.summary_lines(),
                })
            }
            ExecMode::Hard => self.execute_hard(plan),
            ExecMode::Trash => self.execute_trash(plan),
        }
    }

    fn execute_hard(&self, plan: &DeletePlan) -> Result<ExecReport> {
        let mut notes = Vec::new();
        let mut freed = 0u64;
        // 1. SQLite: skip the snapshot and delete rows directly (without VACUUM the file does not shrink immediately; not counted in freed)
        for op in &plan.db_ops {
            Trash::run_db_deletes(op)?;
            notes.push(format!("已删除数据库行: {}", op.db_path.display()));
        }
        // 2. Files
        for m in &plan.file_moves {
            freed += size_of_path(&m.path);
            if m.path.is_dir() {
                fs::remove_dir_all(&m.path)
                    .with_context(|| format!("删除目录 {}", m.path.display()))?;
            } else if m.path.exists() {
                fs::remove_file(&m.path)
                    .with_context(|| format!("删除文件 {}", m.path.display()))?;
            }
        }
        // 3. Index filtering (removed rows are not snapshotted to disk, but they are still removed)
        for f in &plan.jsonl_filters {
            let removed = apply_jsonl_filter(f)?;
            notes.push(format!("过滤 {}: 移除 {} 行", f.path.display(), removed));
        }
        for f in &plan.json_entry_filters {
            let removed = apply_json_entries_filter(f)?;
            notes.push(format!("清缓存 {}: 移除 {} 条", f.path.display(), removed));
        }
        for w in &plan.warnings {
            notes.push(format!("注意: {}", w));
        }
        Ok(ExecReport {
            mode: ExecMode::Hard,
            freed_bytes: freed,
            entry_id: None,
            notes,
        })
    }

    fn execute_trash(&self, plan: &DeletePlan) -> Result<ExecReport> {
        let entry = self.entry_dir(plan.session.agent.key(), &plan.session.id)?;
        let files_dir = entry.join("files");
        fs::create_dir_all(&files_dir)?;
        let mut manifest = Manifest {
            id: format!(
                "{}/{}",
                plan.session.agent.key(),
                entry.file_name().unwrap_or_default().to_string_lossy()
            ),
            agent: plan.session.agent.display_name().to_string(),
            session_id: plan.session.id.clone(),
            title: plan.session.title.clone(),
            project: plan.session.project.clone(),
            created_at: Utc::now().to_rfc3339(),
            files: vec![],
            db_rows: vec![],
            jsonl_removed: vec![],
            json_entries_removed: vec![],
            skipped: plan.warnings.clone(),
            completed_at: None,
            restored_at: None,
        };
        // Make the entry discoverable immediately: an interrupted delete must never
        // leave data removed from the agent without a manifest describing it.
        write_manifest(&entry, &manifest)?;

        // 1. SQLite: snapshot + delete inside one transaction. Snapshots are persisted
        //    to the manifest before COMMIT, so a crash after COMMIT cannot lose them.
        let mut snapshot_bytes = 0u64;
        for op in &plan.db_ops {
            self.run_db_snapshot_and_delete(op, &entry, &mut manifest, &mut snapshot_bytes)?;
        }

        // 2. Move files into the trash. Record the intended move first; if the move
        //    fails, roll the manifest entry back. A crash can only leave an extra
        //    manifest row whose `stored` path is missing (restore skips it safely).
        let mut freed = 0u64;
        for (i, m) in plan.file_moves.iter().enumerate() {
            let Some(name) = m.path.file_name() else {
                manifest
                    .skipped
                    .push(format!("无文件名,跳过: {}", m.path.display()));
                continue;
            };
            if !m.path.exists() {
                manifest
                    .skipped
                    .push(format!("不存在,跳过: {}", m.path.display()));
                continue;
            }
            let size = size_of_path(&m.path);
            let is_dir = m.path.is_dir();
            let stored = format!("{}/{}", i, name.to_string_lossy());
            manifest.files.push(FileEntry {
                original: m.path.display().to_string(),
                stored: stored.clone(),
                is_dir,
                size,
            });
            write_manifest(&entry, &manifest)?;
            match move_into(&m.path, &files_dir.join(i.to_string())) {
                Ok(_) => freed += size,
                Err(e) => {
                    manifest.files.retain(|f| f.stored != stored);
                    manifest
                        .skipped
                        .push(format!("移动失败,跳过: {} ({})", m.path.display(), e));
                    write_manifest(&entry, &manifest)?;
                }
            }
        }

        // 3. Index filters: record what is about to be removed before rewriting the file.
        for f in &plan.jsonl_filters {
            if let Some(scanned) = scan_jsonl_filter(f)? {
                manifest.jsonl_removed.push(JsonlRemoved {
                    path: f.path.display().to_string(),
                    lines: scanned.removed,
                });
                write_manifest(&entry, &manifest)?;
                write_lines_atomic(&f.path, &scanned.kept)?;
            }
        }
        for f in &plan.json_entry_filters {
            if let Some(scanned) = scan_json_entries_filter(f)? {
                manifest.json_entries_removed.push(JsonEntriesRemoved {
                    path: f.path.display().to_string(),
                    entries: scanned.removed,
                });
                write_manifest(&entry, &manifest)?;
                fs::write(&f.path, serde_json::to_vec_pretty(&scanned.value)?)?;
            }
        }

        manifest.completed_at = Some(Utc::now().to_rfc3339());
        write_manifest(&entry, &manifest)?;

        Ok(ExecReport {
            mode: ExecMode::Trash,
            freed_bytes: freed,
            entry_id: Some(manifest.id),
            notes: plan.summary_lines(),
        })
    }

    fn run_db_deletes(op: &crate::traits::DbOp) -> Result<()> {
        let db = &op.db_path;
        if !db.exists() {
            return Ok(()); // db missing, skip
        }
        let conn = dbutil::open_write(db)?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|_| dbutil::bail_locked(db))?;
        let result = (|| -> Result<()> {
            for sql in &op.deletes {
                conn.execute(sql, [])?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        Ok(())
    }

    /// In one transaction: snapshot (rows in restore order), persist them, then delete.
    /// `total_bytes` is shared across all DBs so the cap is global, not per-DB.
    fn run_db_snapshot_and_delete(
        &self,
        op: &crate::traits::DbOp,
        entry: &Path,
        manifest: &mut Manifest,
        total_bytes: &mut u64,
    ) -> Result<()> {
        let db = &op.db_path;
        if !db.exists() {
            return Ok(());
        }
        let conn = dbutil::open_write(db)?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|_| dbutil::bail_locked(db))?;
        let result = (|| -> Result<()> {
            for q in &op.snapshots {
                if !dbutil::table_exists(&conn, &q.table) {
                    continue;
                }
                // Streamed read with early abort: an over-cap table is never fully loaded into memory
                let remaining = self.snapshot_cap.saturating_sub(*total_bytes) as usize;
                let (rows, bytes) = dbutil::select_rows_json_capped(
                    &conn,
                    &q.sql,
                    remaining,
                    &format!("{} 的 {} 表", db.display(), q.table),
                )?;
                *total_bytes += bytes as u64;
                manifest.db_rows.push(DbRows {
                    db: db.display().to_string(),
                    table: q.table.clone(),
                    rows,
                });
            }
            // Persist before COMMIT: if the process dies right after the delete,
            // the rows can still be restored.
            write_manifest(entry, manifest)?;
            for sql in &op.deletes {
                conn.execute(sql, [])?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        Ok(())
    }

    /// Entry directory (entry_id looks like `<agent>/<timestamp>_<id>`).
    /// Rejects separators beyond the single agent/entry split and any `.`/`..` component.
    pub fn entry_path(&self, entry_id: &str) -> Result<PathBuf> {
        let trimmed = entry_id.trim_end_matches('/');
        let parts: Vec<&str> = trimmed.split('/').collect();
        let safe = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', '\0']);
        if parts.len() != 2 || !parts.iter().all(|p| safe(p)) {
            bail!("非法回收站条目 id: {entry_id}");
        }
        Ok(self.base.join(parts[0]).join(parts[1]))
    }

    /// Trash root directory.
    pub fn base_dir(&self) -> &Path {
        &self.base
    }

    /// Permanently delete a single entry; returns bytes freed.
    pub fn purge(&self, entry_id: &str) -> Result<u64> {
        let dir = self.entry_path(entry_id)?;
        if !dir.exists() {
            bail!("回收站条目不存在: {}", entry_id);
        }
        if !dir.join("manifest.json").exists() {
            bail!("不是回收站条目(缺 manifest.json): {}", entry_id);
        }
        let size = size_of_path(&dir);
        fs::remove_dir_all(&dir).with_context(|| format!("删除 {}", dir.display()))?;
        // Also remove the now-empty agent directory
        if let Some(parent) = dir.parent() {
            if parent != self.base
                && fs::read_dir(parent)
                    .map(|mut it| it.next().is_none())
                    .unwrap_or(false)
            {
                let _ = fs::remove_dir(parent);
            }
        }
        Ok(size)
    }

    /// Empty the trash; returns (entry count, bytes freed).
    pub fn empty(&self) -> Result<(usize, u64)> {
        let mut count = 0usize;
        let mut bytes = 0u64;
        let Ok(agent_dirs) = fs::read_dir(&self.base) else {
            return Ok((0, 0));
        };
        for ad in agent_dirs.flatten() {
            if !ad.path().is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(ad.path()) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_dir() || !p.join("manifest.json").exists() {
                    continue;
                }
                bytes += size_of_path(&p);
                fs::remove_dir_all(&p).with_context(|| format!("删除 {}", p.display()))?;
                count += 1;
            }
            let _ = fs::remove_dir(ad.path());
        }
        Ok((count, bytes))
    }

    /// List trash entries.
    pub fn list(&self) -> Vec<Manifest> {
        let mut out = Vec::new();
        let Ok(agent_dirs) = fs::read_dir(&self.base) else {
            return out;
        };
        for ad in agent_dirs.flatten() {
            let Ok(entries) = fs::read_dir(ad.path()) else {
                continue;
            };
            for e in entries.flatten() {
                let mf = e.path().join("manifest.json");
                if let Ok(s) = fs::read_to_string(&mf) {
                    if let Ok(m) = serde_json::from_str::<Manifest>(&s) {
                        out.push(m);
                    }
                }
            }
        }
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        out
    }

    /// Restore a single trash entry.
    /// Idempotent: repeated restores skip DB rows and index entries already returned,
    /// and only fill in files whose original path is still missing.
    pub fn restore(&self, entry_id: &str) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let entry_dir = self.entry_path(entry_id)?;
        if !entry_dir.exists() {
            bail!("回收站条目不存在: {}", entry_id);
        }
        let manifest_path = entry_dir.join("manifest.json");
        let raw = fs::read_to_string(&manifest_path).context("读取 manifest")?;
        let mut m: Manifest = serde_json::from_str(&raw).context("解析 manifest")?;
        let already = m.restored_at.is_some();
        if already {
            notes.push("条目此前已恢复:跳过数据库/索引回插,仅补回缺失文件".into());
        }

        // 1. Reinsert SQLite rows (manifest order = insert order, parent tables first).
        if !already {
            for dbrows in &m.db_rows {
                let db = PathBuf::from(&dbrows.db);
                if !safe_manifest_path(&db) {
                    notes.push(format!("跳过(非法路径): {}", dbrows.db));
                    continue;
                }
                if !db.exists() {
                    notes.push(format!("跳过(库不存在): {}", db.display()));
                    continue;
                }
                let conn = dbutil::open_write(&db)?;
                conn.execute_batch("BEGIN IMMEDIATE")
                    .map_err(|_| dbutil::bail_locked(&db))?;
                let r = dbutil::insert_rows(&conn, &dbrows.table, &dbrows.rows);
                match r {
                    Ok((ins, ig)) => {
                        conn.execute_batch("COMMIT")?;
                        notes.push(format!(
                            "回插 {} 表 {}: 插入 {} 忽略 {}",
                            db.display(),
                            dbrows.table,
                            ins,
                            ig
                        ));
                    }
                    Err(e) => {
                        let _ = conn.execute_batch("ROLLBACK");
                        return Err(e);
                    }
                }
            }
        }

        // 2. Put files back (always: a previous partial restore may have missed some).
        let files_dir = entry_dir.join("files");
        for f in &m.files {
            let stored_rel = Path::new(&f.stored);
            if stored_rel.is_absolute() || has_parent_dir(stored_rel) {
                notes.push(format!("跳过(非法存储路径): {}", f.stored));
                continue;
            }
            let stored = files_dir.join(stored_rel);
            let original = PathBuf::from(&f.original);
            if !safe_manifest_path(&original) {
                notes.push(format!("跳过(非法原路径): {}", f.original));
                continue;
            }
            if !stored.exists() {
                notes.push(format!("跳过(回收站文件缺失): {}", f.stored));
                continue;
            }
            if original.exists() {
                notes.push(format!("跳过(原位置已存在): {}", f.original));
                continue;
            }
            let Some(parent) = original.parent() else {
                notes.push(format!("跳过(无父目录): {}", f.original));
                continue;
            };
            fs::create_dir_all(parent)?;
            match move_into(&stored, parent) {
                Ok(_) => notes.push(format!("已还原: {}", f.original)),
                Err(e) => notes.push(format!("还原失败 {}: {}", f.original, e)),
            }
        }

        // 3. Reinsert jsonl lines / json entries (skipped on a repeat restore).
        if !already {
            for jr in &m.jsonl_removed {
                let path = PathBuf::from(&jr.path);
                if !safe_manifest_path(&path) {
                    notes.push(format!("跳过(非法路径): {}", jr.path));
                    continue;
                }
                if !path.exists() {
                    notes.push(format!("跳过(文件不存在): {}", jr.path));
                    continue;
                }
                let content = fs::read_to_string(&path)?;
                let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
                let mut inserted = 0usize;
                for (idx, line) in &jr.lines {
                    let at = (*idx).min(lines.len());
                    // A previous partial restore may already have put this line back.
                    if lines.get(at).map(|l| l == line).unwrap_or(false) {
                        continue;
                    }
                    lines.insert(at, line.clone());
                    inserted += 1;
                }
                if inserted > 0 {
                    fs::write(&path, lines.join("\n") + "\n")?;
                }
                notes.push(format!("回插 {}: {} 行", jr.path, inserted));
            }
            for je in &m.json_entries_removed {
                let path = PathBuf::from(&je.path);
                if !safe_manifest_path(&path) {
                    notes.push(format!("跳过(非法路径): {}", je.path));
                    continue;
                }
                if !path.exists() {
                    notes.push(format!("跳过(文件不存在): {}", je.path));
                    continue;
                }
                let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
                let mut added = 0usize;
                if let Some(obj) = v.as_object_mut() {
                    let entries = obj
                        .entry("entries")
                        .or_insert_with(|| serde_json::Value::Array(vec![]));
                    if let Some(arr) = entries.as_array_mut() {
                        for e in &je.entries {
                            if !arr.contains(e) {
                                arr.push(e.clone());
                                added += 1;
                            }
                        }
                    }
                }
                if added > 0 {
                    fs::write(&path, serde_json::to_vec_pretty(&v)?)?;
                }
                notes.push(format!("回插条目 {}: {} 条", je.path, added));
            }
        }

        if m.restored_at.is_none() {
            m.restored_at = Some(Utc::now().to_rfc3339());
        }
        write_manifest(&entry_dir, &m)?;
        notes.push(format!("条目保留在回收站(可 purge): {}", entry_id));
        Ok(notes)
    }
}

pub fn size_of_path(p: &Path) -> u64 {
    if p.is_dir() {
        dbutil::dir_size(p)
    } else {
        fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

/// Rewrite the manifest atomically (tmp + rename), so a crash never leaves invalid JSON.
fn write_manifest(entry: &Path, manifest: &Manifest) -> Result<()> {
    fs::create_dir_all(entry)?;
    let tmp = entry.join("manifest.json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(manifest)?)?;
    fs::rename(&tmp, entry.join("manifest.json"))?;
    Ok(())
}

fn has_parent_dir(p: &Path) -> bool {
    p.components().any(|c| matches!(c, Component::ParentDir))
}

/// Manifest paths are user-editable data. Reject traversal; absolute paths are
/// legitimate (the session stores record real home paths).
fn safe_manifest_path(p: &Path) -> bool {
    !p.as_os_str().is_empty() && !has_parent_dir(p)
}

/// Read a jsonl file and split it into kept/removed lines. None = missing file or no match.
fn scan_jsonl_filter(f: &JsonlFilter) -> Result<Option<JsonlScanned>> {
    if !f.path.exists() {
        return Ok(None);
    }
    let content = fs::read_to_string(&f.path)?;
    let mut kept: Vec<String> = Vec::new();
    let mut removed: Vec<(usize, String)> = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        if f.keys.iter().any(|k| line.contains(k.as_str())) {
            removed.push((idx, line.to_string()));
        } else {
            kept.push(line.to_string());
        }
    }
    if removed.is_empty() {
        return Ok(None);
    }
    Ok(Some(JsonlScanned { kept, removed }))
}

fn write_lines_atomic(path: &Path, kept: &[String]) -> Result<()> {
    let tmp = path.with_extension("tmp-rewrite");
    let mut content = kept.join("\n");
    if !kept.is_empty() {
        content.push('\n');
    }
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Read `entries[]` and drop the matching session ids. None = missing/corrupt file or no match.
fn scan_json_entries_filter(f: &JsonEntriesFilter) -> Result<Option<JsonEntriesScanned>> {
    if !f.path.exists() {
        return Ok(None);
    }
    let mut v: serde_json::Value = match serde_json::from_str(&fs::read_to_string(&f.path)?) {
        Ok(v) => v,
        Err(_) => return Ok(None), // corrupted cache file, leave it untouched
    };
    let mut removed = Vec::new();
    if let Some(obj) = v.as_object_mut() {
        if let Some(arr) = obj.get_mut("entries").and_then(|e| e.as_array_mut()) {
            let mut kept = Vec::new();
            for e in arr.drain(..) {
                let sid = e.get("sessionId").and_then(|s| s.as_str()).unwrap_or("");
                if sid == f.session_id {
                    removed.push(e);
                } else {
                    kept.push(e);
                }
            }
            *arr = kept;
        }
    }
    if removed.is_empty() {
        return Ok(None);
    }
    Ok(Some(JsonEntriesScanned { value: v, removed }))
}

fn apply_jsonl_filter(f: &JsonlFilter) -> Result<usize> {
    match scan_jsonl_filter(f)? {
        Some(scanned) => {
            write_lines_atomic(&f.path, &scanned.kept)?;
            Ok(scanned.removed.len())
        }
        None => Ok(0),
    }
}

fn apply_json_entries_filter(f: &JsonEntriesFilter) -> Result<usize> {
    match scan_json_entries_filter(f)? {
        Some(scanned) => {
            fs::write(&f.path, serde_json::to_vec_pretty(&scanned.value)?)?;
            Ok(scanned.removed.len())
        }
        None => Ok(0),
    }
}
