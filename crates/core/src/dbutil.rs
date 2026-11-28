use anyhow::{bail, Context, Result};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Duration;

/// Open read-only (for scans). Concurrent reads work while the app holds the WAL db.
pub fn open_read_only(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("打开数据库失败(只读): {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

/// Open writable (for delete/restore). Enables FK explicitly so cascades work.
pub fn open_write(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("打开数据库失败(读写): {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    let _ = conn.execute_batch("PRAGMA foreign_keys=ON;");
    Ok(conn)
}

pub fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |r| r.get::<_, i64>(0),
    )
    .map(|c| c > 0)
    .unwrap_or(false)
}

fn value_ref_to_json(v: ValueRef<'_>) -> serde_json::Value {
    match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(f) => serde_json::Value::from(f),
        ValueRef::Text(t) => serde_json::Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => serde_json::Value::String(format!("<blob {} bytes>", b.len())),
    }
}

/// Run a SELECT and convert each row into a JSON object
pub fn select_rows_json(conn: &Connection, sql: &str) -> Result<Vec<serde_json::Value>> {
    let mut stmt = conn
        .prepare(sql)
        .with_context(|| format!("prepare: {sql}"))?;
    let col_names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows_out = Vec::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut obj = serde_json::Map::new();
        for (i, name) in col_names.iter().enumerate() {
            obj.insert(name.clone(), value_ref_to_json(row.get_ref(i)?));
        }
        rows_out.push(serde_json::Value::Object(obj));
    }
    Ok(rows_out)
}

/// Streaming read with early abort at the snapshot cap, avoiding loading whole tables before rejection.
/// Returns (rows, estimated bytes).
pub fn select_rows_json_capped(
    conn: &Connection,
    sql: &str,
    cap: usize,
    label: &str,
) -> Result<(Vec<serde_json::Value>, usize)> {
    let mut stmt = conn
        .prepare(sql)
        .with_context(|| format!("prepare: {sql}"))?;
    let col_names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows_out = Vec::new();
    let mut total = 0usize;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let mut obj = serde_json::Map::new();
        for (i, name) in col_names.iter().enumerate() {
            obj.insert(name.clone(), value_ref_to_json(row.get_ref(i)?));
        }
        let v = serde_json::Value::Object(obj);
        total += serde_json::to_string(&v)?.len();
        if total > cap {
            bail!(
                "快照超过上限({}): {} — 如确认永久删除请使用 --hard",
                bytesize::to_string(cap as u64, true),
                label
            );
        }
        rows_out.push(v);
    }
    Ok((rows_out, total))
}

/// Single-value query (SELECT of one integer)
pub fn query_i64(conn: &Connection, sql: &str) -> Result<i64> {
    Ok(conn.query_row(sql, [], |r| r.get(0)).unwrap_or(0))
}

fn json_to_rusqlite(v: &serde_json::Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as RV;
    match v {
        serde_json::Value::Null => RV::Null,
        serde_json::Value::Bool(b) => RV::Integer(*b as i64),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                RV::Integer(i)
            } else {
                RV::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => RV::Text(s.clone()),
        _ => RV::Null,
    }
}

/// Re-insert snapshot rows into a table. INSERT OR IGNORE; returns (inserted, ignored).
pub fn insert_rows(
    conn: &Connection,
    table: &str,
    rows: &[serde_json::Value],
) -> Result<(usize, usize)> {
    let mut inserted = 0usize;
    let mut ignored = 0usize;
    for row in rows {
        let obj = match row.as_object() {
            Some(o) if !o.is_empty() => o,
            _ => {
                ignored += 1;
                continue;
            }
        };
        let cols: Vec<&String> = obj.keys().collect();
        let placeholders: Vec<String> = cols.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "INSERT OR IGNORE INTO {} ({}) VALUES ({})",
            table,
            cols.iter()
                .map(|c| format!("\"{}\"", c))
                .collect::<Vec<_>>()
                .join(", "),
            placeholders.join(", ")
        );
        let params: Vec<rusqlite::types::Value> = obj.values().map(json_to_rusqlite).collect();
        match conn.execute(&sql, rusqlite::params_from_iter(params.iter())) {
            Ok(_) => inserted += 1,
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                ignored += 1;
            }
            Err(e) => return Err(e).with_context(|| format!("回插 {table} 失败")),
        }
    }
    Ok((inserted, ignored))
}

/// Whether a column exists (defensive queries)
pub fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    let Ok(mut rows) = stmt.query([]) else {
        return false;
    };
    while let Ok(Some(row)) = rows.next() {
        if let Ok(name) = row.get::<_, String>(1) {
            if name == column {
                return true;
            }
        }
    }
    false
}

/// Collect all descendants of a row in a parent_id chain (including itself), depth-capped against cycles.
pub fn descendant_ids(
    conn: &Connection,
    table: &str,
    root: &str,
    max_depth: usize,
) -> Result<Vec<String>> {
    let sanitize = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    };
    let mut out = vec![root.to_string()];
    let mut frontier = vec![sanitize(root)];
    for _ in 0..max_depth {
        let mut next = Vec::new();
        for pid in &frontier {
            let sql = format!("SELECT id FROM \"{table}\" WHERE parent_id='{pid}'");
            for r in select_rows_json(conn, &sql)? {
                if let Some(id) = r.get("id").and_then(|v| v.as_str()) {
                    let id = id.to_string();
                    if !out.contains(&id) {
                        out.push(id.clone());
                        next.push(sanitize(&id));
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    Ok(out)
}

/// Recursive size of a directory
pub fn dir_size(path: &std::path::Path) -> u64 {
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Read the first/last N bytes of a file (streaming scan of large files)
pub fn head_tail(path: &Path, head: usize, tail: usize) -> Result<(String, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let meta = f.metadata()?;
    let mut head_buf = vec![0u8; head.min(meta.len() as usize)];
    f.read_exact(&mut head_buf)?;
    let mut tail_buf = Vec::new();
    if meta.len() as usize > tail {
        f.seek(SeekFrom::End(-(tail as i64)))?;
    } else {
        f.seek(SeekFrom::Start(0))?;
    }
    f.read_to_end(&mut tail_buf)?;
    Ok((
        String::from_utf8_lossy(&head_buf).into_owned(),
        String::from_utf8_lossy(&tail_buf).into_owned(),
    ))
}

/// Parse each line of text as JSON, ignoring lines that fail
pub fn parse_jsonl_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            if l.is_empty() {
                return None;
            }
            serde_json::from_str::<serde_json::Value>(l).ok()
        })
        .collect()
}

pub fn bail_locked(db: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "数据库被占用或锁定: {} — 请确认对应 agent 已退出后重试",
        db.display()
    )
}
