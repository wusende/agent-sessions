use anyhow::{bail, Context, Result};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::time::Duration;

/// Single-quoted SQL string literal (doubles embedded quotes). Use for ids
/// instead of stripping unsafe characters: stripping silently turns `a.b` into
/// `ab`, which no longer matches the row.
pub fn sql_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Quoted SQL identifier, restricted to `[A-Za-z0-9_]`. Table/column names come
/// from constants or the trash manifest, so reject anything exotic.
pub fn quote_ident(s: &str) -> Result<String> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("非法 SQL 标识符: {s}");
    }
    Ok(format!("\"{s}\""))
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| *b != b'\n' && *b != b'\r').collect();
    if bytes.len() & 3 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let pad = chunk.iter().filter(|b| **b == b'=').count();
        let mut n = 0u32;
        for c in chunk.iter() {
            let v = if *c == b'=' { 0 } else { val(*c)? };
            n = (n << 6) | v;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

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
        // BLOB columns are snapshotted losslessly; `json_to_rusqlite` turns the
        // marker back into a blob. Writing "<blob N bytes>" as TEXT would corrupt data.
        ValueRef::Blob(b) => serde_json::json!({ "$blob": b64_encode(b) }),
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
        serde_json::Value::Object(o) => match o.get("$blob").and_then(|b| b.as_str()) {
            Some(encoded) => b64_decode(encoded).map(RV::Blob).unwrap_or(RV::Null),
            None => RV::Null,
        },
        _ => RV::Null,
    }
}

/// Existing column names of a table (empty when the table is missing).
pub fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
    let Ok(ident) = quote_ident(table) else {
        return vec![];
    };
    let sql = format!("PRAGMA table_info({ident})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return vec![];
    };
    let Ok(mut rows) = stmt.query([]) else {
        return vec![];
    };
    let mut out = Vec::new();
    while let Ok(Some(row)) = rows.next() {
        if let Ok(name) = row.get::<_, String>(1) {
            out.push(name);
        }
    }
    out
}

/// Re-insert snapshot rows into a table. INSERT OR IGNORE; returns (inserted, ignored).
/// Columns missing from the current schema (agent upgrade removed them) are skipped
/// instead of making the whole restore fail.
pub fn insert_rows(
    conn: &Connection,
    table: &str,
    rows: &[serde_json::Value],
) -> Result<(usize, usize)> {
    let table_ident = quote_ident(table)?;
    let existing: Vec<String> = table_columns(conn, table);
    if existing.is_empty() {
        bail!("回插失败: 表 {table} 不存在");
    }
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
        let cols: Vec<&String> = obj
            .keys()
            .filter(|c| existing.iter().any(|e| e == *c))
            .collect();
        if cols.is_empty() {
            ignored += 1;
            continue;
        }
        let placeholders: Vec<String> = cols.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "INSERT OR IGNORE INTO {} ({}) VALUES ({})",
            table_ident,
            cols.iter()
                .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(", "),
            placeholders.join(", ")
        );
        let params: Vec<rusqlite::types::Value> =
            cols.iter().map(|c| json_to_rusqlite(&obj[*c])).collect();
        match conn.execute(&sql, rusqlite::params_from_iter(params.iter())) {
            Ok(0) => ignored += 1,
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
    table_columns(conn, table).iter().any(|c| c == column)
}

/// Collect all descendants of a row in a parent_id chain (including itself), depth-capped against cycles.
pub fn descendant_ids(
    conn: &Connection,
    table: &str,
    root: &str,
    max_depth: usize,
) -> Result<Vec<String>> {
    let ident = quote_ident(table)?;
    let sql = format!("SELECT id FROM {ident} WHERE parent_id=?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut out = vec![root.to_string()];
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(root.to_string());
    let mut frontier = vec![root.to_string()];
    let mut exhausted = false;
    for _ in 0..max_depth {
        let mut next = Vec::new();
        for pid in &frontier {
            // Bound parameter: ids containing quotes/dots are preserved verbatim.
            let ids = stmt.query_map([pid], |r| r.get::<_, String>(0))?;
            for id in ids {
                let id = id?;
                if seen.insert(id.clone()) {
                    next.push(id.clone());
                    out.push(id);
                }
            }
        }
        if next.is_empty() {
            exhausted = true;
            break;
        }
        frontier = next;
    }
    if !exhausted && !frontier.is_empty() {
        // Never silently leave deeper descendants behind: refuse the plan instead.
        bail!("{table} 的会话层级超过 {max_depth} 层,拒绝删除以免遗漏后代");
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

/// Read head+tail as one non-overlapping window. Small files are read once;
/// large files yield head + "\n" + tail. Use this instead of chaining
/// `head_tail`, which returns the whole file twice when `len <= head + tail`
/// (duplicated messages / double-counted records).
pub fn read_window(path: &Path, head: usize, tail: usize) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = f.metadata()?.len() as usize;
    if len <= head + tail {
        let mut all = Vec::with_capacity(len);
        f.read_to_end(&mut all)?;
        return Ok(String::from_utf8_lossy(&all).into_owned());
    }
    let mut head_buf = vec![0u8; head];
    f.read_exact(&mut head_buf)?;
    f.seek(SeekFrom::End(-(tail as i64)))?;
    let mut tail_buf = vec![0u8; tail];
    f.read_exact(&mut tail_buf)?;
    let mut out = String::from_utf8_lossy(&head_buf).into_owned();
    out.push('\n');
    out.push_str(&String::from_utf8_lossy(&tail_buf));
    Ok(out)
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

#[cfg(test)]
mod tests {
    use super::{b64_decode, b64_encode};

    #[test]
    fn base64_round_trip() {
        for n in 0..32usize {
            let data: Vec<u8> = (0..n).map(|i| ((i * 37 + 11) % 256) as u8).collect();
            let encoded = b64_encode(&data);
            assert_eq!(b64_decode(&encoded).unwrap(), data, "len={n}");
        }
        assert!(b64_decode("abc").is_none());
    }
}
