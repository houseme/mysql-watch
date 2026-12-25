use crate::{
    cloud::{self, hash},
    config::Config,
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
};

pub struct Batch {
    pub events: Vec<(String, Value)>,
    pub cursor: String,
}
fn kind(sql: &str) -> &'static str {
    let word = sql.split_whitespace().next().unwrap_or("");
    [
        "SELECT", "UPDATE", "DELETE", "INSERT", "REPLACE", "CALL", "ALTER", "CREATE", "DROP",
    ]
    .into_iter()
    .find(|v| word.eq_ignore_ascii_case(v))
    .unwrap_or("OTHER")
}
fn event(
    time: i64,
    seconds: f64,
    sql: &str,
    rows: Option<u64>,
    lock: Option<f64>,
    rules: &[crate::config::Rule],
) -> Result<Value> {
    ensure!(
        seconds.is_finite() && (0.0..=31536000.).contains(&seconds),
        "invalid duration"
    );
    // Only expose a closed set of operation names. Never export source SQL or parameters.
    let operation = kind(sql);
    let procedure = if operation == "CALL" {
        let name = sql
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .split('(')
            .next()
            .unwrap_or("")
            .rsplit('.')
            .next()
            .unwrap_or("")
            .trim_matches('`');
        #[cfg(feature = "legacy-profile")]
        let builtins = ["sp_activity_add_byid", "sp_activity_info"].into_iter();
        #[cfg(not(feature = "legacy-profile"))]
        let builtins = std::iter::empty::<&str>();
        builtins
            .chain(rules.iter().map(|r| r.procedure.as_str()))
            .find(|s| s.eq_ignore_ascii_case(name))
    } else {
        None
    };
    Ok(
        json!({"event_time":time,"query_time_ms":seconds*1000.,"lock_time_ms":lock.map(|n|n*1000.),"operation":operation,"procedure":procedure,"rows_examined":rows,"redacted":true}),
    )
}
fn add_page(
    data: &Value,
    batch: &mut Batch,
    seen: &mut HashMap<String, usize>,
    limit: usize,
    services: &[crate::config::ServiceRule],
    rules: &[crate::config::Rule],
) -> Result<(usize, usize)> {
    let total = data["TotalCount"].as_u64().context("missing TotalCount")? as usize;
    if total == 0 && data["Items"].is_null() {
        return Ok((0, 0));
    }
    let items = data["Items"].as_array().context("missing Items")?;
    ensure!(
        items.len() <= limit && items.len() <= total,
        "invalid page size"
    );
    for item in items {
        let t = item["Timestamp"].as_i64().context("missing time")?;
        let sql = item["SqlText"]
            .as_str()
            .or_else(|| item["SqlTemplate"].as_str())
            .unwrap_or("");
        let mut v = event(
            t,
            item["QueryTime"].as_f64().context("missing duration")?,
            sql,
            item["RowsExamined"].as_u64(),
            item["LockTime"].as_f64(),
            rules,
        )?;
        if let Some(name) = crate::evidence::service(
            services,
            item["UserName"].as_str(),
            item["UserHost"].as_str(),
        ) {
            v["service"] = json!(name);
        }
        if let Some(db) = item["Database"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }) {
            v["database"] = json!(db);
        }
        if let Some(template) = item["SqlTemplate"].as_str().filter(|s| !s.is_empty()) {
            v["fingerprint"] = json!(hash(template.as_bytes()));
        }
        let key = hash(item.to_string().as_bytes());
        let count = seen.entry(key.clone()).or_default();
        *count += 1;
        batch.events.push((format!("{key}-{count}"), v));
    }
    Ok((total, items.len()))
}
pub async fn collect(
    cfg: &Config,
    old: Option<String>,
    fleet: &crate::Fleet,
    until: Option<i64>,
) -> Result<Batch> {
    let i = &cfg.instances[0];

    ensure!(!i.probe_only(), "no log source configured");
    if !i.cloud() {
        let path = i.slow_file.clone().context("file")?;
        let services = i.services.clone();
        let rules = cfg.rules.clone();
        return tokio::task::spawn_blocking(move || file(&path, old.as_deref(), &services, &rules))
            .await?;
    }
    let http = fleet.http()?;
    collect_window(
        cfg,
        old,
        until.unwrap_or_else(|| Timestamp::now().as_second()),
        async |start, end, offset, size| cloud::page(http, i, start, end, offset, size).await,
    )
    .await
}
async fn collect_window(
    cfg: &Config,
    old: Option<String>,
    now: i64,
    fetch: impl AsyncFn(i64, i64, usize, usize) -> Result<Value>,
) -> Result<Batch> {
    let i = &cfg.instances[0];
    let s = &cfg.scheduler;
    let (last, recheck, resume): (i64, i64, Option<i64>) = match old {
        Some(v) => serde_json::from_str(&v)?,
        None => (now - s.startup_lookback_seconds, now, None),
    };
    ensure!(
        last <= now && now - last < 28 * 86400,
        "clock regression or gap exceeds local catch-up limit"
    );
    let reconcile = now - recheck >= s.reconcile_interval_seconds
        && now - last <= s.interval_seconds as i64 * 2;
    let start = resume.unwrap_or_else(|| {
        let normal = last - s.overlap_seconds;
        if reconcile {
            normal.min(now - s.reconcile_lookback_seconds)
        } else {
            normal
        }
    });
    let target_end = now.min(last + 900);
    let mut end = target_end;
    let mut size = 100;
    let mut retries = 0;
    let mut previous = None;
    'window: loop {
        let mut batch = Batch {
            events: vec![],
            cursor: json!([
                last.max(end),
                if reconcile && end == now {
                    now
                } else {
                    recheck
                },
                (end < target_end).then_some(end)
            ])
            .to_string(),
        };
        let mut seen = HashMap::new();
        let mut expected = None;
        loop {
            let offset = batch.events.len();
            let page = match fetch(start, end, offset, size).await {
                Ok(p) => p,
                Err(_) if retries == 0 => {
                    size = 50;
                    retries += 1;
                    continue 'window;
                }
                Err(e) => return Err(e),
            };
            let (total, n) = add_page(&page, &mut batch, &mut seen, size, &i.services, &cfg.rules)?;
            ensure!(
                expected.is_none_or(|v| v == total) && offset + n <= total,
                "unstable page"
            );
            if total > 1000 {
                ensure!(
                    end - start > 1,
                    "dense window exceeds safe limit; cursor retained"
                );
                previous = None;
                end = start + (end - start) / 2;
                continue 'window;
            }
            expected = Some(total);
            if offset + n == total {
                if offset > 0 || previous.is_some() {
                    if let Some(ref first) = previous {
                        ensure!(*first == seen, "unstable page contents");
                    } else {
                        previous = Some(seen);
                        continue 'window;
                    }
                }
                return Ok(batch);
            }
            ensure!(n > 0, "incomplete page");
        }
    }
}

fn field(s: &str, key: &str) -> Option<f64> {
    s.split_once(key)?.1.split_whitespace().next()?.parse().ok()
}
fn identity(path: &std::path::Path) -> Result<String> {
    Ok(hash(
        format!("{:?}", file_id::get_file_id(path)?).as_bytes(),
    ))
}
fn file(
    path: &std::path::Path,
    old: Option<&str>,
    services: &[crate::config::ServiceRule],
    rules: &[crate::config::Rule],
) -> Result<Batch> {
    let current = identity(path)?;
    let prior: Value = old
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or(Value::Null);
    let id = prior[2].as_str().unwrap_or(&current);
    let mut source = path.to_path_buf();
    let mut successor = path.to_path_buf();
    if id != current {
        let base = path.file_name().context("file name")?.to_string_lossy();
        let mut found = None;
        for e in std::fs::read_dir(path.parent().context("parent")?)?.take(4096) {
            let e = e?;
            if e.file_type()?.is_file()
                && e.file_name().to_string_lossy().starts_with(base.as_ref())
                && identity(&e.path())? == id
            {
                found = Some(e.path());
                break;
            }
        }
        source = found.context("old generation unavailable; cursor retained")?;
        // Numeric rotations can span more than one polling interval.
        if let Some(n) = source
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix(base.as_ref()))
            .and_then(|s| s.strip_prefix('.'))
            .and_then(|s| s.parse::<u32>().ok())
            && n > 1
        {
            successor = path.with_file_name(format!("{base}.{}", n - 1));
            ensure!(
                successor.is_file() && !successor.is_symlink(),
                "missing rotated generation"
            );
        }
        if let Some(expected) = prior[4].as_str() {
            ensure!(
                identity(&successor)? == expected,
                "successor changed; review rotation"
            );
        }
    }
    ensure!(source.is_file(), "slow log must be a regular file");
    let mut f = File::open(&source)?;
    ensure!(identity(&source)? == id, "rotation during open");
    let len = f.metadata()?.len();
    // Do not continue past an unverified tail or a copy-truncated file.
    let (start, anchor) = if old.is_some() {
        (
            prior[0].as_u64().context("offset")?,
            prior[1].as_str().context("anchor")?.to_string(),
        )
    } else {
        (0, hash(b""))
    };
    ensure!(len >= start, "file truncated");
    let pos = start.saturating_sub(256);
    f.seek(SeekFrom::Start(pos))?;
    let mut tail = vec![0; (start - pos) as usize];
    f.read_exact(&mut tail)?;
    ensure!(hash(&tail) == anchor, "file changed; review rotation");
    let mut bytes = vec![];
    if id != current && len == start {
        // Wait for a second observation of EOF before moving to a new generation.
        if prior[3] == true {
            ensure!(identity(path)? == current, "rotation during handover");
            return file(&successor, None, services, rules);
        }
    }
    f.take(4 * 1024 * 1024).read_to_end(&mut bytes)?;
    let mut events = vec![];
    let mut end = 0;
    let headers: Vec<_> = bytes
        .windows(7)
        .enumerate()
        .filter(|(j, b)| (*j == 0 || bytes[*j - 1] == b'\n') && *b == b"# Time:")
        .map(|(j, _)| j)
        .collect();
    if !bytes.is_empty()
        && headers.is_empty()
        && bytes.ends_with(b"\n")
        && !bytes.windows(12).any(|b| b == b"Time      Id")
    {
        anyhow::bail!("unrecognized slow log; cursor retained");
    }
    for (idx, &at) in headers.iter().enumerate().take(1000) {
        let next = headers.get(idx + 1).copied().unwrap_or(bytes.len());
        let record = String::from_utf8_lossy(&bytes[at..next]);
        if next == bytes.len()
            && (!(record.ends_with('\n') && record.trim_end().ends_with(';'))
                || start + (next as u64) < len)
        {
            break;
        }
        ensure!(
            record.trim_end().ends_with(';'),
            "malformed slow log record"
        );
        let timing = record
            .lines()
            .find(|l| l.starts_with("# Query_time:"))
            .context("unknown slow log format")?;
        let (ts, sql) = record
            .split_once("\nSET timestamp=")
            .and_then(|(_, v)| v.split_once(';'))
            .context("no SET timestamp")?;
        let mut v = event(
            ts.trim().parse().context("invalid timestamp")?,
            field(timing, "Query_time:").context("duration")?,
            sql,
            field(timing, "Rows_examined:").map(|n| n as u64),
            field(timing, "Lock_time:"),
            rules,
        )?;
        if let Some(header) = record
            .lines()
            .find_map(|line| line.strip_prefix("# User@Host: "))
            && let Some((u, h)) = header.split_once(" @ ")
        {
            let user = u.split('[').next().map(str::trim);
            let host = h
                .split_once('[')
                .and_then(|(_, s)| s.split_once(']'))
                .map(|(ip, _)| ip.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| h.split_whitespace().next());
            if let Some(label) = crate::evidence::service(services, user, host) {
                v["service"] = json!(label);
            }
        }
        // Offsets and file identifiers can both repeat after a generation is deleted.
        let record_key = hash(&bytes[at..next]);
        events.push((format!("file-{id}-{}-{record_key}", start + at as u64), v));
        end = next;
    }
    ensure!(identity(&source)? == id, "rotation during read");
    ensure!(
        id == current || end != 0 || bytes.is_empty(),
        "partial record on old generation"
    );
    ensure!(end > 0 || bytes.len() < 4 * 1024 * 1024, "record too large");
    tail.extend_from_slice(&bytes[..end]);
    Ok(Batch {
        events,
        cursor: json!([
            start + end as u64,
            hash(&tail[tail.len().saturating_sub(256)..]),
            id,
            id != current && start + end as u64 == len,
            if id != current {
                Some(identity(&successor)?)
            } else {
                None
            }
        ])
        .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_events_are_distinct_but_stable() {
        let row = json!({"Timestamp":1,"QueryTime":5,"SqlText":"CALL sp_activity_info('secret')"});
        let page = json!({"Items":[row,row],"TotalCount":2});
        let run = || {
            let mut b = Batch {
                events: vec![],
                cursor: String::new(),
            };
            add_page(&page, &mut b, &mut HashMap::new(), 100, &[], &[]).unwrap();
            b.events
        };
        let a = run();
        assert_eq!(a, run());
        assert_ne!(a[0].0, a[1].0);
        assert!(!a[0].1.to_string().contains("secret"));
    }
}
#[cfg(test)]
mod replay_pages {
    use super::*;
    #[tokio::test]
    async fn reconcile_late_rows_and_refuse_dense_second() {
        let c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        let cursor = json!([1970, 1000, null]).to_string();
        let late = collect_window(&c, Some(cursor.clone()), 2000, async |start, end, _, _| {
            assert!(start <= 1500 && end == 2000);
            Ok(json!({"TotalCount":1,"Items":[{"Timestamp":1500,"QueryTime":2}]}))
        })
        .await
        .unwrap();
        assert_eq!(late.events.len(), 1);
        let dense = collect_window(&c, Some(cursor), 2000, async |_, _, _, _| {
            Ok(json!({"TotalCount":1001,"Items":[{"Timestamp":1500,"QueryTime":2}]}))
        })
        .await;
        assert!(matches!(dense,Err(e) if e.to_string().contains("dense window")));
    }
    #[tokio::test]
    async fn page_reorder_and_drift() {
        let c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        for drift in [true, false] {
            let call = std::cell::Cell::new(0);
            let result = collect_window(&c, None, 1000, async |_, _, offset, _| {
                let n = call.get();
                call.set(n + 1);
                let ms = if n < 2 {
                    offset
                } else if drift {
                    1
                } else {
                    1 - offset
                };
                Ok(json!({"TotalCount":2,"Items":[{"Timestamp":950,"QueryTime":ms}]}))
            })
            .await;
            assert_eq!(result.is_err(), drift);
        }
        let empty = collect_window(&c, None, 1000, async |_, _, _, _| {
            Ok(json!({"TotalCount":1,"Items":[]}))
        })
        .await;
        assert!(empty.is_err());
    }
}
