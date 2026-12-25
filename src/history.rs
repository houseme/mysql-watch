use crate::{config::Config, storage::atomic};
use anyhow::{Context, Result, ensure};
use jiff::{
    Timestamp,
    civil::Date,
    tz::{Offset, TimeZone},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub fn kind(v: &Value) -> String {
    v["procedure"]
        .as_str()
        .or_else(|| v["fingerprint"].as_str())
        .or_else(|| v["operation"].as_str())
        .unwrap_or("OTHER")
        .to_owned()
}
pub fn index(db: &Connection, v: &Value, collected: i64) -> Result<()> {
    let t = v["event_time"].as_i64().unwrap_or(collected);
    let inserted = db.execute(
        "INSERT OR IGNORE INTO history VALUES(?,?,?,?,?,?)",
        params![
            v["event_id"].as_str().context("event id")?,
            t,
            v["query_time_ms"].as_f64(),
            kind(v),
            v.to_string(),
            collected
        ],
    )?;
    if inserted > 0 {
        db.execute(
            "INSERT OR IGNORE INTO hourly_queue VALUES(?)",
            [t.div_euclid(3600) * 3600],
        )?;
        let day = Timestamp::from_second(t)?.to_zoned_datetime(local()).date();
        db.execute(
            "INSERT OR IGNORE INTO report_queue(day) VALUES(?)",
            [day.to_string()],
        )?;
    }
    Ok(())
}
/// Import only the committed prefix of v0.1 files from this instance.
pub fn import_existing(db: &Connection, dir: &std::path::Path, name: &str) -> Result<()> {
    use std::io::{BufRead, Read};
    let mut stmt = db.prepare("SELECT substr(k,8),v FROM state WHERE k LIKE 'offset-%'")?;
    for pair in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (day, offset) = pair?;
        if day.len() != 10 || day.parse::<Date>().is_err() {
            continue;
        }
        let path = dir.join(format!("{day}.jsonl"));
        if !path.is_file() || path.is_symlink() {
            continue;
        }
        let tx = db.unchecked_transaction()?;
        let file = std::fs::File::open(path)?;
        let len = offset.parse::<u64>()?;
        ensure!(file.metadata()?.len() >= len, "legacy file truncated");
        for line in std::io::BufReader::new(file.take(len)).lines() {
            let mut v: Value = serde_json::from_str(&line?)?;
            ensure!(
                v["instance"] == name && v["redacted"] == true && v["schema_version"] == 1,
                "invalid legacy event"
            );
            let t = v["collected_at"]
                .as_str()
                .context("collection time")?
                .parse::<Timestamp>()?
                .as_second();
            v.as_object_mut().context("event")?.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "event_id"
                        | "instance"
                        | "event_time"
                        | "operation"
                        | "query_time_ms"
                        | "lock_time_ms"
                        | "procedure"
                        | "fingerprint"
                        | "rows_examined"
                        | "redacted"
                        | "collected_at"
                        | "schema_version"
                )
            });
            index(&tx, &v, t)?;
        }
        tx.commit()?;
    }
    Ok(())
}
pub fn local() -> TimeZone {
    TimeZone::fixed(Offset::constant(8))
}
pub fn bounds(date: Date) -> Result<(i64, i64)> {
    let start = date.to_zoned_datetime(local())?.timestamp().as_second();
    Ok((start, start + 86400))
}
const RANKS: [(&str, &str); 6] = [
    ("累计耗时", "total"),
    ("次数", "n"),
    ("最大耗时", "peak"),
    ("平均耗时", "mean"),
    ("最大扫描行数", "scanned"),
    ("锁耗时", "locks"),
];

// Aggregate the window once. Only the bounded leaderboards cross into Rust.
fn groups(db: &Connection, a: i64, b: i64, limit: usize) -> Result<Vec<Vec<Value>>> {
    let ranks = RANKS
        .iter()
        .enumerate()
        .map(|(i, (_, field))| {
            format!(
                "SELECT {i}, * FROM (SELECT * FROM grouped ORDER BY {field} DESC, kind LIMIT ?3)"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let sql = format!(
        "WITH grouped AS MATERIALIZED (
 SELECT kind,count(*) n,max(ms) peak,sum(ms) total,avg(ms) mean,
 max(json_extract(body,'$.rows_examined')) scanned,sum(json_extract(body,'$.lock_time_ms')) locks
 FROM history WHERE t>=?1 AND t<?2 GROUP BY kind) {ranks}"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut rows = stmt.query(params![a, b, limit as i64])?;
    let mut boards = vec![Vec::new(); RANKS.len()];
    while let Some(r) = rows.next()? {
        boards[r.get::<_, i64>(0)? as usize].push(json!({
        "group":r.get::<_,String>(1)?,"count":r.get::<_,i64>(2)?,
        "max_ms":r.get::<_,f64>(3)?,"total_ms":r.get::<_,f64>(4)?,
        "avg_ms":r.get::<_,f64>(5)?,"rows_examined":r.get::<_,Option<i64>>(6)?,
        "lock_ms":r.get::<_,Option<f64>>(7)?
        }));
    }
    Ok(boards)
}
pub fn report(
    c: &Config,
    db: &Connection,
    date: Date,
    hour: Option<u32>,
    save: bool,
    notify: bool,
) -> Result<String> {
    let (mut a, mut b) = bounds(date)?;
    let (label, title) = if let Some(h) = hour {
        ensure!(h < 24, "invalid hour");
        a += i64::from(h) * 3600;
        b = a + 3600;
        (format!("{date}-{h:02}"), "小时报")
    } else {
        (date.to_string(), "日报")
    };
    let (n,k,avg,peak):(i64,i64,f64,f64)=db.query_row("SELECT count(*),count(distinct kind),coalesce(avg(ms),0),coalesce(max(ms),0) FROM history WHERE t>=? AND t<?",[a,b],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let percentile = |p: i64| -> Result<Option<f64>> {
        Ok(db
            .query_row(
                "SELECT ms FROM history WHERE t>=? AND t<? ORDER BY ms LIMIT 1 OFFSET ?",
                [a, b, ((n * p + 99) / 100 - 1).max(0)],
                |r| r.get(0),
            )
            .optional()?)
    };
    let count = |sql: &str, start, end| db.query_row(sql, [start, end], |r| r.get::<_, i64>(0));
    let previous = count(
        "SELECT count(*) FROM history WHERE t>=? AND t<?",
        a - (b - a),
        a,
    )?;
    let delta = if previous > 0 {
        format!("{:+.1}%", 100. * (n - previous) as f64 / previous as f64)
    } else {
        "无基线".into()
    };
    let (ticks, expected) = crate::coverage::slots(db, a, b, c.coverage_interval())?;
    let failed = count(
        "SELECT count(*) FROM ticks WHERE ok=0 AND t>=? AND t<?",
        a,
        b,
    )?;
    let incidents = count(
        "SELECT count(*) FROM incidents WHERE started>=? AND started<?",
        a,
        b,
    )?;

    let (p95, p99) = (percentile(95)?, percentile(99)?);
    let mut text = format!(
        "# {} · {label} 慢查询{title}（北京时间）\n\n慢日志 {n} 条，分组 {k} 个，环比 {delta}。平均 {avg:.2} ms，最大 {peak:.2} ms，P95 {} ms，P99 {} ms。\n\n采集成功 {ticks} 轮，失败 {failed} 轮，预计 {expected} 轮，缺少 {} 轮成功记录。事故 {incidents} 起。仅统计已收录样本，无指纹时按操作类型粗分组，分位数采用最近秩。事件按来源时间统计，覆盖按采集时间统计。\n",
        c.instances[0].name,
        json!(p95),
        json!(p99),
        (expected - ticks).max(0)
    );
    if c.instances[0].probe_only() {
        text.push_str("\n仅现场采样，未配置慢日志。覆盖指探测轮次，无法统计已完成的慢查询。\n");
    }
    let mut brief = text.clone();
    let boards = groups(db, a, b, c.report.top_sql)?;
    for ((title, order), board) in RANKS.iter().copied().zip(&boards) {
        text.push_str(&format!("\n## {title}排序\n\n|分组|次数|累计 ms|最大 ms|平均 ms|最大扫描行数|锁 ms|\n|---|---:|---:|---:|---:|---:|---:|\n"));
        for (i, row) in board.iter().enumerate() {
            let label = row["group"].as_str().unwrap_or("?");
            text.push_str(&format!(
                "|{label}|{}|{}|{}|{}|{}|{}|\n",
                row["count"],
                row["total_ms"],
                row["max_ms"],
                row["avg_ms"],
                row["rows_examined"],
                row["lock_ms"]
            ));
            if order == "total" && i < 5 {
                brief.push_str(&format!(
                    "\n{label} × {}，累计 {} ms",
                    row["count"], row["total_ms"]
                ));
            }
        }
    }
    for (title, sql) in [
        (
            "小时分布",
            "SELECT strftime('%H',t,'unixepoch','+8 hours'),count(*) FROM history WHERE t>=? AND t<? GROUP BY 1 ORDER BY 1",
        ),
        (
            "数据库分布",
            "SELECT coalesce(json_extract(body,'$.database'),'未知'),count(*) FROM history WHERE t>=? AND t<? GROUP BY 1 ORDER BY 2 DESC LIMIT 100",
        ),
    ] {
        text.push_str(&format!("\n## {title}\n\n"));
        for pair in db.prepare(sql)?.query_map([a, b], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })? {
            let (key, num) = pair?;
            text.push_str(&format!("- {key} · {num} 条\n"));
        }
    }
    if hour.is_none() {
        text.push_str("\n## 相比前七日的日均次数变化\n\n");
        let mut q=db.prepare("SELECT kind,sum(t>=?1) AS today,sum(t<?1) AS past FROM history WHERE t>=?2 AND t<?3 GROUP BY kind HAVING today>0 ORDER BY today-past/7.0 DESC LIMIT ?4")?;
        for row in q.query_map(params![a, a - 7 * 86400, b, c.report.top_sql as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })? {
            let (key, today, past) = row?;
            let desc = if past == 0 {
                "前七日未见，缺少基线".into()
            } else {
                format!(
                    "较前七日均值 {:+.1}%",
                    100. * (today as f64 * 7. / past as f64 - 1.)
                )
            };
            text.push_str(&format!("- {key} · {today} 次，{desc}\n"));
        }
    }
    if save {
        let facts = json!({"window_seconds":b-a,"count":n,"groups":k,"previous_count":previous,"mean_ms":avg,"max_ms":peak,"p95_ms":p95,"p99_ms":p99,"incidents":incidents,"expected_rounds":expected,"successful_rounds":ticks,"failed_rounds":failed});
        let notes = crate::analysis::record(db, &label, a, b, facts, boards[0].first())?;
        text.push_str(&format!("\n## 本地分析\n\n{notes}\n"));
        let dir = c.service.data_dir.join("reports");
        ensure!(!dir.is_symlink(), "report symlink");
        atomic(&dir.join(format!("{label}.md")), text.as_bytes())?;

        db.execute(
            "INSERT OR REPLACE INTO reports VALUES(?,?,?)",
            params![
                label,
                Timestamp::now().as_second(),
                crate::cloud::hash(text.as_bytes())
            ],
        )?;
        if notify && c.report.daily_feishu && c.feishu.enabled {
            db.execute("INSERT INTO alerts(body) VALUES(?)", [brief])?;
        }
    }
    Ok(text)
}
pub fn scheduled(c: &Config, db: &Connection, notify: bool) -> Result<()> {
    retry_busy(|| scheduled_once(c, db, notify))
}
pub fn retry_busy<T>(mut operation: impl FnMut() -> Result<T>) -> Result<T> {
    // A WAL reader cannot upgrade an obsolete snapshot after another writer
    // commits. Re-open the snapshot without holding a write lock during reporting.
    for attempt in 0..=3 {
        match operation() {
            Err(e)
                if attempt < 3
                    && e.downcast_ref::<rusqlite::Error>().is_some_and(|e| {
                        matches!(
                            e.sqlite_error_code(),
                            Some(
                                rusqlite::ErrorCode::DatabaseBusy
                                    | rusqlite::ErrorCode::DatabaseLocked
                            )
                        )
                    }) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50 << attempt));
            }
            result => return result,
        }
    }
    unreachable!()
}
fn scheduled_once(c: &Config, db: &Connection, notify: bool) -> Result<()> {
    if c.report.hourly_enabled {
        let last = Timestamp::now().as_second().div_euclid(3600) * 3600 - 3600;
        let previous: Option<String> = db
            .query_row("SELECT v FROM state WHERE k='hourly-last'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if previous != Some(last.to_string()) {
            db.execute("INSERT OR IGNORE INTO hourly_queue VALUES(?)", [last])?;
        }
        for _ in 0..4 {
            let Some(start) = db
                .query_row(
                    "SELECT t FROM hourly_queue WHERE t<=? ORDER BY t DESC LIMIT 1",
                    [last],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            else {
                break;
            };
            let dt = Timestamp::from_second(start)?.to_zoned_datetime(local());
            let tx = db.unchecked_transaction()?;
            report(c, &tx, dt.date(), Some(dt.hour() as u32), true, false)?;
            tx.execute("DELETE FROM hourly_queue WHERE t=?", [start])?;
            if last == start {
                tx.execute(
                    "INSERT OR REPLACE INTO state VALUES('hourly-last',?)",
                    [start.to_string()],
                )?;
            }
            tx.commit()?;
        }
    }
    if !c.report.daily_enabled {
        return Ok(());
    }
    let now = Timestamp::now().to_zoned_datetime(local());
    let yesterday = now.date().yesterday().context("yesterday")?;
    let due = if u32::from(now.hour() as u8) >= c.report.daily_hour {
        yesterday
    } else {
        yesterday.yesterday().unwrap()
    };
    let key = "daily-last";
    let last: Option<String> = db
        .query_row("SELECT v FROM state WHERE k=?", [key], |r| r.get(0))
        .optional()?;
    if last.as_deref() != Some(&due.to_string()) {
        db.execute(
            "INSERT OR IGNORE INTO report_queue(day) VALUES(?)",
            [due.to_string()],
        )?;
    }
    for _ in 0..3 {
        let Some(day) = db
            .query_row(
                "SELECT day FROM report_queue WHERE day<=? ORDER BY day DESC LIMIT 1",
                [due.to_string()],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            break;
        };
        let date = day.parse()?;
        let tx = db.unchecked_transaction()?;
        report(
            c,
            &tx,
            date,
            None,
            true,
            notify && date == yesterday && last.as_ref() != Some(&day),
        )?;
        tx.execute("DELETE FROM report_queue WHERE day=?", [&day])?;
        if date == due {
            tx.execute(
                "INSERT OR REPLACE INTO state VALUES(?,?)",
                params![key, day],
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

pub fn list(db: &Connection, cmd: &crate::Cmd) -> Result<()> {
    use crate::Cmd::*;
    match cmd {
        Slow(f) | Top(f) => {
            let (a, b) = if let Some(d) = f.date {
                bounds(d)?
            } else {
                let now = Timestamp::now().as_second();
                (now - f.since, now + 1)
            };
            let min = f.min_duration.map_or(f.min_ms, |v| v as f64 * 1000.);
            ensure!(
                (1..=1000).contains(&f.limit) && min.is_finite() && min >= 0.,
                "invalid query bounds"
            );
            let base = "FROM history WHERE t>=? AND t<? AND ms>=? AND (? IS NULL OR kind=?)";
            let sql = if matches!(cmd, Top(_)) {
                format!("SELECT json_object('group',kind,'count',count(*),'total_ms',sum(ms),'max_ms',max(ms))
 {base} GROUP BY kind ORDER BY sum(ms) DESC LIMIT ?")
            } else {
                format!("SELECT body {base} ORDER BY t DESC,id LIMIT ?")
            };
            let args = params![a, b, min, f.procedure, f.procedure, f.limit as i64];
            for r in db
                .prepare(&sql)?
                .query_map(args, |r| r.get::<_, String>(0))?
            {
                println!("{}", r?);
            }
        }
        Incidents { id } => {
            let mut q = db.prepare(
                "SELECT id,started,ended,dirty FROM incidents
 WHERE (?1 IS NULL OR id=?1) ORDER BY started DESC LIMIT 100",
            )?;
            let mut rows = q.query([id])?;
            while let Some(r) = rows.next()? {
                let id = r.get::<_, String>(0)?;
                let start = r.get::<_, i64>(1)?;
                let end = r.get::<_, Option<i64>>(2)?;
                let dirty = r.get::<_, bool>(3)?;
                println!(
                    "{}",
                    json!({"id":id,"start":start,"end":end,"pending":dirty})
                );
            }
        }
        Timeline { incident } | Blockers { incident } => {
            let mut stmt = db.prepare("SELECT t,body FROM frames WHERE incident=? ORDER BY seq")?;
            let mut rows = stmt.query([crate::archive::resolve_id(db, incident)?])?;
            while let Some(row) = rows.next()? {
                let t = row.get::<_, i64>(0)?;
                let v: Value = serde_json::from_str(&row.get::<_, String>(1)?)?;
                let data = if matches!(cmd, Blockers { .. }) {
                    &v["graph"]
                } else {
                    &v
                };
                println!("{}", json!({"time":t,"data":data}));
            }
        }
        _ => anyhow::bail!("invalid history command"),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_report_recomputed_without_repeated_delivery() {
        let t = tempfile::tempdir().unwrap();
        let mut c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = t.path().join("data");
        c.service.log_dir = t.path().join("logs");
        c.report.daily_hour = 0;
        c.report.daily_feishu = true;
        c.feishu.enabled = true;
        let store = crate::store::Store::open(&c).unwrap();
        let db = &store.db;
        let day = Timestamp::now()
            .to_zoned_datetime(local())
            .date()
            .yesterday()
            .unwrap();
        let (a, b) = bounds(day).unwrap();
        for time in [a - 1, a, b - 1, b] {
            index(
                db,
                &json!({"event_id":time.to_string(),"event_time":time,"query_time_ms":3}),
                time,
            )
            .unwrap();
        }
        scheduled(&c, db, true).unwrap();
        let file = c.service.data_dir.join("reports").join(format!("{day}.md"));
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("慢日志 2 条")
        );
        index(
            db,
            &json!({"event_id":"late","event_time":a+100,"query_time_ms":5}),
            b + 10,
        )
        .unwrap();
        scheduled(&c, db, true).unwrap();
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("慢日志 3 条")
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM alerts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
}

#[test]
fn stale_report_snapshot_reopens_after_concurrent_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("report.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;CREATE TABLE counts(n INTEGER);INSERT INTO counts VALUES(0);",
    )
    .unwrap();
    let other = Connection::open(path).unwrap();
    let mut attempts = 0;
    retry_busy(|| {
        attempts += 1;
        let tx = db.unchecked_transaction()?;
        let n = tx.query_row("SELECT n FROM counts", [], |r| r.get::<_, i64>(0))?;
        if attempts == 1 {
            other.execute("UPDATE counts SET n=7", [])?;
        }
        tx.execute("UPDATE counts SET n=?", [n + 1])?;
        tx.commit()?;
        Ok(())
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(
        db.query_row("SELECT n FROM counts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        8
    );
}
