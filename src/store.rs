use crate::{config::Config, slow::Batch};
use anyhow::{Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    path::PathBuf,
};

pub struct Store {
    pub db: Connection,
    dir: PathBuf,
    name: String,
    rotate: u64,
    cooldown: u32,
    thresholds: crate::config::Thresholds,
    rules: Vec<crate::config::Rule>,
    pub guard: std::sync::Arc<File>,
}
impl Store {
    // CLI queries must enforce the same instance/source boundary as the writer.
    pub fn open_existing(c: &Config, writable: bool) -> Result<Connection> {
        let flags = if writable {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(c.service.data_dir.join("state.sqlite3"), flags)?;
        let source: String =
            db.query_row("SELECT v FROM state WHERE k='source'", [], |r| r.get(0))?;
        ensure!(
            source == c.instances[0].source(&c.service.log_dir),
            "source mismatch"
        );
        Ok(db)
    }
    pub fn open(c: &Config) -> Result<Self> {
        let root = &c.service.data_dir;
        let dir = c.service.log_dir.clone();
        fs::create_dir_all(root)?;
        fs::create_dir_all(&dir)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("watch.lock"))?;
        lock.try_lock()?;
        let db = Connection::open(root.join("state.sqlite3"))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
 CREATE TABLE IF NOT EXISTS state(k TEXT PRIMARY KEY,v TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS seen(id TEXT PRIMARY KEY,ts INTEGER NOT NULL);
 CREATE INDEX IF NOT EXISTS seen_time ON seen(ts);
 CREATE TABLE IF NOT EXISTS export(seq INTEGER PRIMARY KEY,day TEXT,line TEXT);
 CREATE TABLE IF NOT EXISTS segments(path TEXT PRIMARY KEY,day TEXT,closed INTEGER,bytes INTEGER,stamp INTEGER);
 CREATE TABLE IF NOT EXISTS history(id TEXT PRIMARY KEY,t INTEGER,ms REAL,kind TEXT,body TEXT,collected INTEGER);
 CREATE INDEX IF NOT EXISTS by_time ON history(t);
 CREATE INDEX IF NOT EXISTS by_collection ON history(collected);
 CREATE TABLE IF NOT EXISTS reports(day TEXT PRIMARY KEY,generated INTEGER,checksum TEXT);
 CREATE TABLE IF NOT EXISTS hourly_queue(t INTEGER PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS report_queue(day TEXT PRIMARY KEY);
 CREATE TABLE IF NOT EXISTS model_reviews(period TEXT,input_hash TEXT,model_at INTEGER,decision TEXT,cost_micros INTEGER,reviewed INTEGER,PRIMARY KEY(period,input_hash,model_at));
 CREATE TABLE IF NOT EXISTS schedule(t INTEGER PRIMARY KEY,seconds INTEGER);
 CREATE TABLE IF NOT EXISTS schedule_delays(t INTEGER,previous INTEGER,source TEXT,period INTEGER,missed INTEGER);
 CREATE INDEX IF NOT EXISTS delays_by_time ON schedule_delays(t);
 CREATE TABLE IF NOT EXISTS gaps(id INTEGER PRIMARY KEY,started INTEGER,cursor TEXT,reason TEXT,attempts INTEGER,closed INTEGER);
 CREATE TABLE IF NOT EXISTS ticks(t INTEGER PRIMARY KEY,ok INTEGER);
 CREATE TABLE IF NOT EXISTS cloud_points(metric TEXT,t INTEGER,value REAL,PRIMARY KEY(metric,t));
 CREATE INDEX IF NOT EXISTS cloud_by_time ON cloud_points(t);
 CREATE TABLE IF NOT EXISTS cloud_checks(t INTEGER PRIMARY KEY,body TEXT);
 CREATE TABLE IF NOT EXISTS incidents(id TEXT PRIMARY KEY,started INTEGER,ended INTEGER,dirty INTEGER DEFAULT 1);
 CREATE TABLE IF NOT EXISTS frames(seq INTEGER PRIMARY KEY,incident TEXT,t INTEGER,body TEXT);
 CREATE INDEX IF NOT EXISTS frames_by_time ON frames(t);
 CREATE INDEX IF NOT EXISTS incidents_by_time ON incidents(started);
 CREATE INDEX IF NOT EXISTS frames_by_id ON frames(incident,seq);
 CREATE TABLE IF NOT EXISTS incident_delivery(alert INTEGER PRIMARY KEY,incident TEXT,queued INTEGER,confirmed INTEGER,retries INTEGER DEFAULT 0);
 CREATE INDEX IF NOT EXISTS delivery_by_incident ON incident_delivery(incident);
 CREATE TABLE IF NOT EXISTS notification_log(t INTEGER,kind TEXT);
 CREATE INDEX IF NOT EXISTS notification_time ON notification_log(t);
 CREATE TABLE IF NOT EXISTS cooldowns(k TEXT PRIMARY KEY, sent INTEGER,rank INTEGER);
 CREATE TABLE IF NOT EXISTS alerts(id INTEGER PRIMARY KEY AUTOINCREMENT,body TEXT,attempt INTEGER DEFAULT 0,due INTEGER DEFAULT 0);
 CREATE TRIGGER IF NOT EXISTS notification_added AFTER INSERT ON alerts BEGIN INSERT INTO notification_log VALUES(unixepoch(),'queued'); END;
 CREATE TRIGGER IF NOT EXISTS queue_bound BEFORE INSERT ON alerts WHEN (SELECT count(*) FROM alerts)>=10000 BEGIN SELECT RAISE(ABORT,'alert backlog full'); END;")?;
        db.execute_batch(crate::analysis::SCHEMA)?;
        let i = &c.instances[0];
        let name = i.name.clone();
        let store = Self {
            db,
            dir,
            name,
            rotate: c.storage.rotation_size_mb << 20,
            cooldown: c.feishu.cooldown_seconds,
            thresholds: c.thresholds.clone(),
            rules: c.rules.clone(),
            guard: std::sync::Arc::new(lock),
        };
        let source = i.source(&store.dir);
        if let Some(saved) = store.get("source")? {
            ensure!(
                saved == source,
                "source changed; use separate data directory"
            )
        } else {
            store.set("source", &source)?;
        }
        if let Some(m) = i.cloud_metrics.as_ref().filter(|m| m.enabled) {
            let target = crate::cloud::hash(format!("{}|{:?}", m.cluster, m.node_id).as_bytes());
            if let Some(existing) = store.get("metric_target")? {
                ensure!(
                    existing == target,
                    "metric node changed; isolate data directory"
                );
            } else {
                store.set("metric_target", &target)?;
            }
        }
        store.db.execute(
            "INSERT OR IGNORE INTO state VALUES('ops_since',unixepoch())",
            [],
        )?;
        crate::backend::configure(&store.db, c)?;
        store.flush()?;
        if store.get("history-version")?.is_none() {
            crate::history::import_existing(&store.db, &store.dir, &store.name)?;
            store.set("history-version", "2")?;
        }
        Ok(store)
    }
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT v FROM state WHERE k=?", [key], |r| r.get(0))
            .optional()?)
    }
    pub fn set(&self, k: &str, v: &str) -> Result<()> {
        self.db
            .execute("INSERT OR REPLACE INTO state VALUES (?,?)", [k, v])?;
        Ok(())
    }
    pub fn increment(&self, k: &str, n: i64) -> Result<()> {
        self.db.execute("INSERT INTO state(k,v) VALUES(?,?) ON CONFLICT(k) DO UPDATE SET v=CAST(v AS INTEGER)+excluded.v",params![k,n])?;
        Ok(())
    }
    pub fn refresh(&mut self, c: &Config) {
        self.thresholds = c.thresholds.clone();
        self.cooldown = c.feishu.cooldown_seconds;
    }
    pub fn save(&mut self, b: Batch, notify: bool) -> Result<usize> {
        let now = Timestamp::now();
        let tx = self.db.unchecked_transaction()?;
        let writing = std::time::Instant::now();
        let mut count = 0;
        let mut statements = Vec::new();
        let t = &self.thresholds;
        let mut rank = 0usize;
        let mut minutes = std::collections::BTreeSet::new();
        let mut max = 0.0_f64;
        for (id, mut row) in b.events {
            if tx.execute(
                "INSERT OR IGNORE INTO seen VALUES(?,?)",
                params![id, now.as_second()],
            )? == 0
            {
                continue;
            }
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM history WHERE id=?)",
                [&id],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            count += 1;
            let ms = row["query_time_ms"].as_f64().unwrap_or_default();
            let mut level = if ms >= t.emergency_query_ms as f64 {
                4
            } else if ms >= t.critical_query_ms as f64 {
                3
            } else if ms >= t.warning_query_ms as f64
                || row["rows_examined"].as_u64().unwrap_or_default() >= t.rows_examined_warning
            {
                2
            } else if ms >= t.slow_query_ms as f64 {
                1
            } else {
                0
            };
            for rule in &self.rules {
                if row["procedure"] == rule.procedure
                    && rule
                        .database
                        .as_ref()
                        .is_none_or(|db| row["database"] == *db)
                {
                    if ms >= rule.critical_ms as f64 {
                        level = level.max(3);
                    } else if ms >= rule.warning_ms as f64 {
                        level = level.max(2);
                    }
                }
            }
            rank = rank.max(level);
            max = max.max(ms);
            let timestamp = row["event_time"].as_i64().unwrap_or(now.as_second());
            ensure!(
                Timestamp::from_second(timestamp).is_ok(),
                "invalid event timestamp"
            );
            minutes.insert(timestamp.div_euclid(60) * 60);
            row["event_id"] = json!(id);
            row["instance"] = json!(self.name);
            row["collected_at"] = json!(now.to_string());
            row["schema_version"] = json!(1);
            crate::history::index(&tx, &row, now.as_second())?;

            tx.execute(
                "INSERT INTO export(day,line) VALUES(?,?)",
                params![now.strftime("%Y-%m-%d").to_string(), row.to_string()],
            )?;
            statements.push(row);
        }
        for minute in minutes {
            let (total,same):(i64,i64)=tx.query_row("SELECT coalesce(sum(n),0),coalesce(max(CASE WHEN identified THEN n ELSE 0 END),0) FROM
           (SELECT count(*) n,kind, length(kind)=64 OR json_extract(body,'$.procedure') IS NOT NULL AS identified FROM history WHERE t>=? AND t<? GROUP BY kind)",[minute,minute+60],|r|Ok((r.get(0)?,r.get(1)?)))?;
            if total >= t.critical_burst_per_minute as i64 {
                rank = 4;
            } else if total >= t.slow_burst_per_minute as i64 {
                rank = rank.max(3);
            } else if same >= t.same_sql_per_minute as i64 {
                rank = rank.max(2);
            }
        }
        let level = ["Info", "Slow", "Warning", "Critical", "Emergency"][rank];
        let incident = if count > 0 {
            crate::archive::frame(
                &tx,
                &json!({"severity":if rank>=3{level}else{"Info"},"batch":true,"statements":statements}),
                now.as_second(),
            )?
        } else {
            None
        };
        if notify
            && rank > 0
            && should_send(
                &tx,
                &statements,
                rank as i64,
                i64::from(self.cooldown),
                now.as_second(),
            )?
        {
            tx.execute(
                "INSERT INTO alerts(body) VALUES (?)",
                [format!(
                    "[{level}] {} {} 新增慢日志 {count} 条，最长 {max:.1} ms · {}",
                    self.name,
                    incident.as_deref().unwrap_or_default(),
                    now.as_second()
                )],
            )?;
            if let Some(id) = incident {
                tx.execute("INSERT INTO incident_delivery(alert,incident,queued) VALUES(last_insert_rowid(),?,unixepoch())",[id])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO ticks VALUES(?,1)",
            [now.as_second()],
        )?;
        self.increment("collections", 1)?;
        self.increment("slow_total", count as i64)?;
        tx.execute("DELETE FROM seen WHERE ts<?", [now.as_second() - 172800])?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES('cursor',?)",
            [b.cursor],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES('last_success',?)",
            [now.as_second().to_string()],
        )?;
        tx.execute(
            "DELETE FROM gaps WHERE closed IS NULL AND attempts=1 AND reason='in_progress'",
            [],
        )?;
        tx.execute(
            "UPDATE gaps SET closed=unixepoch() WHERE closed IS NULL",
            [],
        )?;
        tx.commit()?;
        self.set("write_ms", &writing.elapsed().as_millis().to_string())?;
        let flushing = std::time::Instant::now();
        self.flush()?;
        self.set("flush_ms", &flushing.elapsed().as_millis().to_string())?;
        Ok(count)
    }
    pub fn verify_destination(&self, webhook: &str) -> Result<bool> {
        let key = crate::cloud::hash(webhook.as_bytes());
        let queued: bool = self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM alerts)", [], |r| r.get(0))?;
        if queued && self.get("destination")?.as_deref() != Some(&key) {
            self.set("delivery_blocked", "1")?;
            return Ok(false);
        }
        self.set("destination", &key)?;
        self.set("delivery_blocked", "0")?;
        Ok(true)
    }
    pub fn queue_available(&self) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT count(*)<10000 FROM alerts", [], |r| r.get(0))?)
    }
    pub fn failure(&self, source: &str, notify: bool) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.db,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if notify && self.get(source)?.as_deref() != Some("failed") && self.queue_available()? {
            tx.execute(
                "INSERT INTO alerts(body) VALUES(?)",
                [format!(
                    "[Critical] {} {source} 采集失去可见性，请检查监控状态",
                    self.name
                )],
            )?;
        }
        if source == "probe_error" && self.get(source)?.as_deref() != Some("failed") {
            crate::archive::lost(&tx)?;
        }
        self.set(source, "failed")?;
        tx.commit()?;
        Ok(())
    }
    pub fn snapshot(
        &mut self,
        summary: &Value,
        message: Option<&str>,
        incident: &str,
    ) -> Result<()> {
        self.flush()?;
        let now = Timestamp::now();
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES('incident',?)",
            [incident],
        )?;
        let incident_id = crate::archive::frame(&tx, summary, now.as_second())?.unwrap_or_default();
        let row =
            json!({"instance":self.name,"collected_at":now.to_string(),"diagnostics":summary});
        tx.execute(
            "INSERT INTO export(day,line) VALUES(?,?)",
            params![
                format!("locks-{}", now.strftime("%Y-%m-%d")),
                row.to_string()
            ],
        )?;
        if let Some(msg) = message {
            tx.execute(
                "INSERT INTO alerts(body) VALUES (?)",
                [format!("{} {incident_id} {msg}", self.name)],
            )?;
            if !incident_id.is_empty() {
                tx.execute("INSERT INTO incident_delivery(alert,incident,queued) VALUES(last_insert_rowid(),?,unixepoch())",[incident_id])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES('probe',?)",
            [summary.to_string()],
        )?;
        tx.commit()?;
        self.flush()
    }
    pub fn flush(&self) -> Result<()> {
        use std::io::{Read, Seek, SeekFrom, Write};
        // Store the committed length, so a crash after sync but before commit can replay the exact suffix.
        loop {
            let Some(day) = self
                .db
                .query_row("SELECT day FROM export ORDER BY seq LIMIT 1", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            else {
                return Ok(());
            };
            let part_key = format!("part-{day}");
            let part = self
                .get(&part_key)?
                .unwrap_or_else(|| "0".into())
                .parse::<u64>()?;
            let stem = if part == 0 {
                day.clone()
            } else {
                format!("{day}-{part:06}")
            };
            ensure!(
                stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "invalid log day"
            );
            let key = format!("offset-{stem}");
            let offset = self
                .get(&key)?
                .unwrap_or_else(|| "0".into())
                .parse::<u64>()?;
            let name = format!("{stem}.jsonl");
            let path = self.dir.join(&name);
            ensure!(!path.is_symlink(), "symlink log");
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            let len = file.metadata()?.len();
            let mut buf = vec![];
            let mut stmt = self
                .db
                .prepare("SELECT seq,line FROM export WHERE day=? ORDER BY seq")?;
            let mut last = 0;
            let mut closed = false;
            for pair in stmt.query_map([&day], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })? {
                let (seq, line) = pair?;
                if offset + buf.len() as u64 > 0
                    && offset + buf.len() as u64 + line.len() as u64 + 1 > self.rotate
                    && offset + buf.len() as u64 >= len
                {
                    closed = true;
                    break;
                }
                writeln!(buf, "{line}")?;
                last = seq;
            }
            ensure!(
                len >= offset && len - offset <= buf.len() as u64,
                "unexpected export file length"
            );
            file.seek(SeekFrom::Start(offset))?;
            let mut suffix = vec![0; (len - offset) as usize];
            file.read_exact(&mut suffix)?;
            ensure!(buf.starts_with(&suffix), "unexpected export tail");
            file.write_all(&buf[suffix.len()..])?;
            file.sync_all()?;
            let tx = self.db.unchecked_transaction()?;
            self.set(&key, &(offset + buf.len() as u64).to_string())?;
            let bytes = offset + buf.len() as u64;
            closed |= bytes >= self.rotate;
            tx.execute(
                "INSERT OR REPLACE INTO segments VALUES(?,?,?,?,?)",
                params![
                    name,
                    day,
                    closed,
                    bytes as i64,
                    Timestamp::now().as_second()
                ],
            )?;
            if closed {
                self.set(&part_key, &(part + 1).to_string())?;
            }
            tx.execute(
                "DELETE FROM export WHERE day=? AND seq<=?",
                params![day, last],
            )?;
            tx.commit()?;
        }
    }
    pub fn next_alert(&self) -> Result<Option<(i64, String, i64)>> {
        if self
            .get("notify_after")?
            .and_then(|v| v.parse::<i64>().ok())
            .is_some_and(|ts| ts > Timestamp::now().as_second())
        {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT id,body,attempt FROM alerts WHERE due<=? ORDER BY
 CASE WHEN body LIKE '[Emergency]%' OR body LIKE '% [Emergency]%' THEN 0
 WHEN body LIKE '[Critical]%' OR body LIKE '% [Critical]%' THEN 1 ELSE 2 END,id LIMIT 1",
                [Timestamp::now().as_second()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }
    pub fn delivery(&self, id: i64, attempt: i64, ok: bool, cooldown: Option<i64>) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO notification_log VALUES(unixepoch(),?)",
            [if ok { "delivered" } else { "retry" }],
        )?;
        tx.execute("UPDATE incident_delivery SET confirmed=CASE WHEN ?1 THEN unixepoch() END,retries=retries+NOT ?1 WHERE alert=?2",params![ok,id])?;
        if ok {
            tx.execute("DELETE FROM alerts WHERE id=?", [id])?;
        } else {
            self.increment("notify_errors", 1)?;
            let delay =
                [5, 15, 30, 60, 300][attempt.clamp(0, 4) as usize].max(cooldown.unwrap_or(0));
            if let Some(seconds) = cooldown {
                self.set(
                    "notify_after",
                    &(Timestamp::now().as_second() + seconds).to_string(),
                )?;
            }
            self.db.execute(
                "UPDATE alerts SET attempt=attempt+1,due=? WHERE id=?",
                params![Timestamp::now().as_second() + delay, id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

// Suppress only identified, repeated low-severity groups. Keep all evidence.
fn should_send(
    db: &Connection,
    rows: &[Value],
    rank: i64,
    cooldown: i64,
    now: i64,
) -> Result<bool> {
    if cooldown == 0 || rank >= 3 {
        return Ok(true);
    }
    let mut keys = std::collections::BTreeSet::new();
    for row in rows {
        let Some(key) = row["procedure"]
            .as_str()
            .or_else(|| row["fingerprint"].as_str())
        else {
            return Ok(true);
        };
        keys.insert(crate::cloud::hash(
            serde_json::to_string(&(&row["database"], &row["service"], key))?.as_bytes(),
        ));
    }
    db.execute("DELETE FROM cooldowns WHERE sent<=?", [now - cooldown])?;
    let mut fresh = false;
    for key in keys {
        fresh |= db.execute("INSERT INTO cooldowns VALUES(?,?,?) ON CONFLICT(k) DO UPDATE SET sent=excluded.sent,rank=excluded.rank WHERE excluded.rank>rank OR sent>excluded.sent", params![key,now,rank])? > 0;
    }
    if !fresh {
        db.execute("INSERT INTO notification_log VALUES(?,'suppressed')", [now])?;
    }
    Ok(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup(tmp: &tempfile::TempDir) -> Config {
        let mut c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = tmp.path().join("state");
        c.service.log_dir = tmp.path().join("out");
        c
    }
    #[test]
    fn isolated_destination_priority_and_cooldown() {
        let tmp = tempfile::tempdir().unwrap();
        let mut s = Store::open(&setup(&tmp)).unwrap();
        assert!(s.verify_destination("original").unwrap());
        for (i, ms) in [1100, 1100, 3500, 32000].into_iter().enumerate() {
            let event = json!({"query_time_ms":ms,"procedure":"sp_activity_info","event_time":100});
            s.save(
                Batch {
                    events: vec![(i.to_string(), event)],
                    cursor: i.to_string(),
                },
                true,
            )
            .unwrap();
        }
        assert_eq!(
            s.db.query_row("SELECT count(*) FROM alerts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            s.db.query_row(
                "SELECT count(*) FROM notification_log WHERE kind='suppressed'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert!(s.next_alert().unwrap().unwrap().1.contains("Emergency"));
        assert!(!s.verify_destination("changed").unwrap());
        assert!(s.verify_destination("original").unwrap());
    }
    #[test]
    fn incident_delivery_survives_retry_and_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let c = setup(&tmp);
        let mut s = Store::open(&c).unwrap();
        s.save(
            Batch {
                events: vec![("a".into(), json!({"query_time_ms":32000}))],
                cursor: "1".into(),
            },
            true,
        )
        .unwrap();
        let (id, _, attempt) = s.next_alert().unwrap().unwrap();
        s.delivery(id, attempt, false, Some(120)).unwrap();
        s.db.execute("INSERT INTO alerts(body) VALUES('another')", [])
            .unwrap();
        assert!(s.next_alert().unwrap().is_none());
        s.db.execute("DELETE FROM alerts WHERE body='another'", [])
            .unwrap();
        assert!(s.next_alert().unwrap().is_none());
        drop(s);
        let s = Store::open(&c).unwrap();
        s.set("notify_after", "0").unwrap();
        s.db.execute("UPDATE alerts SET due=0 WHERE id=?", [id])
            .unwrap();
        let (retry, _, n) = s.next_alert().unwrap().unwrap();
        assert_eq!((retry, n), (id, 1));
        s.delivery(retry, n, true, None).unwrap();
        assert!(s.next_alert().unwrap().is_none());
        assert!(s.db.query_row("SELECT retries=1 AND confirmed>=queued AND incident IN (SELECT id FROM incidents) FROM incident_delivery WHERE alert=?",[id],|r|r.get::<_,bool>(0)).unwrap());
    }
    #[test]
    fn expired_dedup_cache_does_not_duplicate_history() {
        let t = tempfile::tempdir().unwrap();
        let mut s = Store::open(&setup(&t)).unwrap();
        let batch = || Batch {
            events: vec![("event".into(), json!({"query_time_ms":11000}))],
            cursor: "ok".into(),
        };
        assert_eq!(s.save(batch(), true).unwrap(), 1);
        s.db.execute("DELETE FROM seen", []).unwrap();
        assert_eq!(s.save(batch(), true).unwrap(), 0);
        assert_eq!(s.get("slow_total").unwrap().as_deref(), Some("1"));
    }
    #[test]
    fn full_queue_keeps_failure_state_and_cursor() {
        let t = tempfile::tempdir().unwrap();
        let mut s = Store::open(&setup(&t)).unwrap();
        s.db.execute_batch("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<10000) INSERT INTO alerts(body) SELECT 'pending' FROM n;").unwrap();
        let b = Batch {
            events: vec![("event".into(), json!({"query_time_ms":11000}))],
            cursor: "advance".into(),
        };
        assert!(s.save(b, true).is_err());
        s.failure("error", true).unwrap();
        assert_eq!(s.get("cursor").unwrap(), None);
        assert_eq!(s.get("error").unwrap().as_deref(), Some("failed"));
        assert!(s.next_alert().unwrap().is_some());
    }
    #[test]
    fn background_writer_holds_lock() {
        let t = tempfile::tempdir().unwrap();
        let c = setup(&t);
        let s = Store::open(&c).unwrap();
        let guard = s.guard.clone();
        drop(s);
        assert!(Store::open(&c).is_err());
        drop(guard);
        Store::open(&c).unwrap();
    }
    #[test]
    fn recover_partial_export_and_reject_second_writer() {
        let t = tempfile::tempdir().unwrap();
        let c = setup(&t);
        let s = Store::open(&c).unwrap();
        assert!(Store::open(&c).is_err());
        s.db.execute("INSERT INTO export(day,line) VALUES('test','{}')", [])
            .unwrap();
        let log = c.service.log_dir.join("test.jsonl");
        fs::write(&log, b"{").unwrap();
        drop(s);
        let s = Store::open(&c).unwrap();
        s.flush().unwrap();
        assert_eq!(fs::read(&log).unwrap(), b"{}\n");
    }
    #[test]
    fn queue_and_cursor_are_durable() {
        let t = tempfile::tempdir().unwrap();
        let c = setup(&t);
        let mut s = Store::open(&c).unwrap();
        let batch = || Batch {
            events: vec![("event".into(), json!({"query_time_ms":12000}))],
            cursor: "checkpoint".into(),
        };
        assert_eq!(s.save(batch(), true).unwrap(), 1);
        drop(s);
        let mut s = Store::open(&c).unwrap();
        assert_eq!(s.get("cursor").unwrap().unwrap(), "checkpoint");
        assert_eq!(s.save(batch(), true).unwrap(), 0);
        let (id, _, attempt) = s.next_alert().unwrap().unwrap();
        s.delivery(id, attempt, false, None).unwrap();
        assert!(s.next_alert().unwrap().is_none());
        s.delivery(id, 1, true, None).unwrap();
        assert_eq!(
            s.db.query_row("SELECT COUNT(*) FROM alerts", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
