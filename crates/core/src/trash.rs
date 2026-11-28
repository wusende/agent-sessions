use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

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
        let mut dir = self
            .base
            .join(agent_key)
            .join(format!("{}_{}", ts, sanitized));
        let mut n = 1;
        while dir.exists() {
            n += 1;
            dir = self
                .base
                .join(agent_key)
                .join(format!("{}_{}-{}", ts, sanitized, n));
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
            let removed = filter_jsonl_file(f, None)?;
            notes.push(format!("过滤 {}: 移除 {} 行", f.path.display(), removed));
        }
        for f in &plan.json_entry_filters {
            let removed = filter_json_entries(f, None)?;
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
        };

        // 1. SQLite: snapshot + delete inside a transaction
        for op in &plan.db_ops {
            let snap = self.run_db_snapshot_and_delete(op)?;
            if !snap.is_empty() {
                for (table, rows) in snap {
                    manifest.db_rows.push(DbRows {
                        db: op.db_path.display().to_string(),
                        table,
                        rows,
                    });
                }
            }
        }

        // 2. Move files into the trash
        let mut freed = 0u64;
        for (i, m) in plan.file_moves.iter().enumerate() {
            if !m.path.exists() {
                manifest
                    .skipped
                    .push(format!("不存在,跳过: {}", m.path.display()));
                continue;
            }
            let size = size_of_path(&m.path);
            let is_dir = m.path.is_dir();
            // Store as files/<i>_<original name> to avoid name clashes
            let dst_dir = files_dir.join(format!("{}", i));
            match move_into(&m.path, &dst_dir) {
                Ok(stored) => {
                    freed += size;
                    manifest.files.push(FileEntry {
                        original: m.path.display().to_string(),
                        stored: format!(
                            "{}/{}",
                            i,
                            stored.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        is_dir,
                        size,
                    });
                }
                Err(e) => {
                    manifest
                        .skipped
                        .push(format!("移动失败,跳过: {} ({})", m.path.display(), e));
                }
            }
        }

        // 3. Index filtering (removed lines/entries are written to the entry first, then merged into the manifest)
        for f in &plan.jsonl_filters {
            filter_jsonl_file(f, Some(&entry))?;
        }
        for f in &plan.json_entry_filters {
            filter_json_entries(f, Some(&entry))?;
        }
        collect_side_records(&entry, &mut manifest)?;

        // 4. Write manifest (side-record files are cleaned up only after the manifest is persisted)
        fs::create_dir_all(&entry)?;
        let manifest_path = entry.join("manifest.json");
        fs::write(&manifest_path, serde_json::to_vec_pretty(&manifest)?)?;
        cleanup_side_records(&entry);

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

    /// In one transaction: snapshot (rows in restore order) then delete. Returns a list of (table, rows).
    fn run_db_snapshot_and_delete(
        &self,
        op: &crate::traits::DbOp,
    ) -> Result<Vec<(String, Vec<serde_json::Value>)>> {
        let db = &op.db_path;
        if !db.exists() {
            return Ok(vec![]);
        }
        let conn = dbutil::open_write(db)?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|_| dbutil::bail_locked(db))?;
        let result = (|| -> Result<Vec<(String, Vec<serde_json::Value>)>> {
            let mut out = Vec::new();
            let mut total_bytes = 0usize;
            for q in &op.snapshots {
                if !dbutil::table_exists(&conn, &q.table) {
                    continue;
                }
                // Streamed read with early abort: an over-cap table is never fully loaded into memory
                let remaining = self.snapshot_cap.saturating_sub(total_bytes as u64) as usize;
                let (rows, bytes) = dbutil::select_rows_json_capped(
                    &conn,
                    &q.sql,
                    remaining,
                    &format!("{} 的 {} 表", db.display(), q.table),
                )?;
                total_bytes += bytes;
                out.push((q.table.clone(), rows));
            }
            for sql in &op.deletes {
                conn.execute(sql, [])?;
            }
            Ok(out)
        })();
        match result {
            Ok(v) => {
                conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// Entry directory (entry_id looks like `<agent>/<timestamp>_<id>`)
    pub fn entry_path(&self, entry_id: &str) -> PathBuf {
        self.base.join(entry_id.trim_end_matches('/'))
    }

    /// Trash root directory.
    pub fn base_dir(&self) -> &Path {
        &self.base
    }

    /// Permanently delete a single entry; returns bytes freed.
    pub fn purge(&self, entry_id: &str) -> Result<u64> {
        let dir = self.entry_path(entry_id);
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
    pub fn restore(&self, entry_id: &str) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let entry_dir = self.base.join(entry_id);
        if !entry_dir.exists() {
            bail!("回收站条目不存在: {}", entry_id);
        }
        let manifest_path = entry_dir.join("manifest.json");
        let raw = fs::read_to_string(&manifest_path).context("读取 manifest")?;
        let m: Manifest = serde_json::from_str(&raw).context("解析 manifest")?;

        // 1. Reinsert SQLite rows (manifest order = insert order, parent tables first)
        for dbrows in &m.db_rows {
            let db = PathBuf::from(&dbrows.db);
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

        // 2. Put files back
        let files_dir = entry_dir.join("files");
        for f in &m.files {
            let stored = files_dir.join(&f.stored);
            let original = PathBuf::from(&f.original);
            if !stored.exists() {
                notes.push(format!("跳过(回收站文件缺失): {}", f.stored));
                continue;
            }
            if original.exists() {
                notes.push(format!("跳过(原位置已存在): {}", f.original));
                continue;
            }
            if let Some(parent) = original.parent() {
                fs::create_dir_all(parent)?;
            }
            match move_into(&stored, original.parent().unwrap()) {
                Ok(_) => notes.push(format!("已还原: {}", f.original)),
                Err(e) => notes.push(format!("还原失败 {}: {}", f.original, e)),
            }
        }

        // 3. Reinsert jsonl lines
        for jr in &m.jsonl_removed {
            let path = PathBuf::from(&jr.path);
            if !path.exists() {
                notes.push(format!("跳过(文件不存在): {}", jr.path));
                continue;
            }
            let content = fs::read_to_string(&path)?;
            let mut lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
            for (idx, line) in &jr.lines {
                let at = (*idx).min(lines.len());
                lines.insert(at, line.clone());
            }
            fs::write(&path, lines.join("\n") + "\n")?;
            notes.push(format!("回插 {}: {} 行", jr.path, jr.lines.len()));
        }

        // 4. Reinsert json entries
        for je in &m.json_entries_removed {
            let path = PathBuf::from(&je.path);
            if !path.exists() {
                notes.push(format!("跳过(文件不存在): {}", je.path));
                continue;
            }
            let mut v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
            if let Some(obj) = v.as_object_mut() {
                let entries = obj
                    .entry("entries")
                    .or_insert_with(|| serde_json::Value::Array(vec![]));
                if let Some(arr) = entries.as_array_mut() {
                    for e in &je.entries {
                        arr.push(e.clone());
                    }
                }
            }
            fs::write(&path, serde_json::to_vec_pretty(&v)?)?;
            notes.push(format!("回插条目 {}: {} 条", je.path, je.entries.len()));
        }

        notes.push(format!("条目保留在回收站(可重复 restore): {}", entry_id));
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

/// Filter lines of a jsonl file by keys.
/// When record_dir is Some, write the removed lines to record_dir/records-jsonl.jsonl (JSONL records with line numbers).
/// Returns the number of removed lines.
fn filter_jsonl_file(f: &JsonlFilter, record_dir: Option<&Path>) -> Result<usize> {
    if !f.path.exists() {
        return Ok(0);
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
        return Ok(0);
    }
    // Write back atomically
    let tmp = f.path.with_extension("tmp-rewrite");
    fs::write(
        &tmp,
        kept.join("\n") + if kept.is_empty() { "" } else { "\n" },
    )?;
    fs::rename(&tmp, &f.path)?;
    if let Some(dir) = record_dir {
        let rec: Vec<serde_json::Value> = removed
            .iter()
            .map(|(i, l)| serde_json::json!({"line": i, "content": l}))
            .collect();
        let path_str = f.path.display().to_string();
        let record = serde_json::json!({ "path": path_str, "lines": rec });
        // Append to records-jsonl.jsonl
        use std::io::Write;
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("records-jsonl.jsonl"))
        {
            writeln!(file, "{}", record)?;
        }
    }
    Ok(removed.len())
}

/// Filter the entries[] array of sessions-index.json.
fn filter_json_entries(f: &JsonEntriesFilter, record_dir: Option<&Path>) -> Result<usize> {
    if !f.path.exists() {
        return Ok(0);
    }
    let mut v: serde_json::Value = match serde_json::from_str(&fs::read_to_string(&f.path)?) {
        Ok(v) => v,
        Err(_) => return Ok(0), // corrupted cache file, leave it untouched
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
        return Ok(0);
    }
    fs::write(&f.path, serde_json::to_vec_pretty(&v)?)?;
    if let Some(dir) = record_dir {
        use std::io::Write;
        let path_str = f.path.display().to_string();
        let record = serde_json::json!({ "path": path_str, "entries": removed });
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("records-json-entries.jsonl"))
        {
            writeln!(file, "{}", record)?;
        }
    }
    Ok(removed.len())
}

/// Read side-record files from the trash entry directory and merge them into the manifest.
fn collect_side_records(entry: &Path, manifest: &mut Manifest) -> Result<()> {
    // jsonl lines
    let p = entry.join("records-jsonl.jsonl");
    if p.exists() {
        for line in fs::read_to_string(&p)?.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                let path = v
                    .get("path")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut lines = Vec::new();
                if let Some(arr) = v.get("lines").and_then(|l| l.as_array()) {
                    for it in arr {
                        let idx = it.get("line").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
                        let content = it
                            .get("content")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        lines.push((idx, content));
                    }
                }
                manifest.jsonl_removed.push(JsonlRemoved { path, lines });
            }
        }
    }
    // json entries
    let p = entry.join("records-json-entries.jsonl");
    if p.exists() {
        for line in fs::read_to_string(&p)?.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                let path = v
                    .get("path")
                    .and_then(|s| s.as_str())
                    .unwrap_or("")
                    .to_string();
                let entries = v
                    .get("entries")
                    .and_then(|e| e.as_array())
                    .cloned()
                    .unwrap_or_default();
                manifest
                    .json_entries_removed
                    .push(JsonEntriesRemoved { path, entries });
            }
        }
    }
    Ok(())
}

/// Clean up side-record files after the manifest is persisted.
fn cleanup_side_records(entry: &Path) {
    let _ = fs::remove_file(entry.join("records-jsonl.jsonl"));
    let _ = fs::remove_file(entry.join("records-json-entries.jsonl"));
}
