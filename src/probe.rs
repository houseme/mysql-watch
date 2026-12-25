use crate::config::{Mysql, secret};
use anyhow::{Context, Result, ensure};
#[derive(Debug)]
struct Exhausted;
impl std::fmt::Display for Exhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "diagnostic budget exhausted")
    }
}
impl std::error::Error for Exhausted {}
use crate::graph::{self, Lock};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{
    Connection, MySqlConnection, Row,
    mysql::{MySqlConnectOptions, MySqlRow, MySqlSslMode},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::time::timeout;

const THREADS: &str = "SELECT /*+ MAX_EXECUTION_TIME(100) */ CAST(PROCESSLIST_ID AS UNSIGNED), CAST(PROCESSLIST_TIME AS UNSIGNED), PROCESSLIST_STATE,THREAD_ID,PROCESSLIST_USER,PROCESSLIST_HOST,CAST(@@server_uuid AS CHAR)
FROM performance_schema.threads
WHERE TYPE='FOREGROUND'
  AND PROCESSLIST_ID IS NOT NULL
  AND PROCESSLIST_ID<>CONNECTION_ID()
  AND PROCESSLIST_COMMAND NOT IN ('Sleep','Daemon','Binlog Dump','Binlog Dump GTID')
  AND NOT (NAME IN ('thread/sql/replica_io','thread/sql/replica_sql','thread/sql/replica_worker','thread/sql/slave_io','thread/sql/slave_sql','thread/sql/slave_worker')
    AND COALESCE(PROCESSLIST_STATE,'') IN ('Waiting for source to send event','Waiting for master to send event',
    'Replica has read all relay log; waiting for more updates','Slave has read all relay log; waiting for more updates','Waiting for an event from Coordinator'))
  AND (PROCESSLIST_TIME>=5 OR PROCESSLIST_STATE LIKE 'Waiting for%metadata lock' OR PROCESSLIST_STATE IN ('Waiting for table flush','Waiting for global read lock','Waiting for table level lock','Waiting for backup lock'))
LIMIT 101";
const MDL:&str="SELECT /*+ MAX_EXECUTION_TIME(200) */ m.OBJECT_SCHEMA,m.OBJECT_NAME,m.OWNER_THREAD_ID,m.LOCK_TYPE,t.PROCESSLIST_ID,t.PROCESSLIST_COMMAND='Sleep',CAST(t.PROCESSLIST_TIME AS UNSIGNED),t.PROCESSLIST_USER,t.PROCESSLIST_HOST
FROM performance_schema.metadata_locks m LEFT JOIN performance_schema.threads t ON t.THREAD_ID=m.OWNER_THREAD_ID
WHERE m.LOCK_STATUS='PENDING' AND m.OBJECT_TYPE='TABLE' LIMIT 101";
const HOLDERS:&str="SELECT /*+ MAX_EXECUTION_TIME(200) */ m.OBJECT_SCHEMA,m.OBJECT_NAME,m.OWNER_THREAD_ID,m.LOCK_TYPE,t.PROCESSLIST_ID,t.PROCESSLIST_COMMAND='Sleep',CAST(t.PROCESSLIST_TIME AS UNSIGNED),t.PROCESSLIST_USER,t.PROCESSLIST_HOST
FROM performance_schema.metadata_locks m LEFT JOIN performance_schema.threads t ON t.THREAD_ID=m.OWNER_THREAD_ID
WHERE m.OBJECT_TYPE='TABLE' AND m.LOCK_STATUS='GRANTED'
AND (m.OBJECT_SCHEMA,m.OBJECT_NAME) IN ((?,?),(?,?),(?,?),(?,?),(?,?)) LIMIT 33";
fn lock(r: MySqlRow, c: &Mysql) -> Result<Lock> {
    Ok(Lock {
        service: crate::evidence::mapping(&r, 7, &c.services)?,
        schema: r.try_get(0)?,
        table: r.try_get(1)?,
        thread: r.try_get(2)?,
        mode: r.try_get(3)?,
        connection: r.try_get(4)?,
        idle: r.try_get::<Option<i64>, _>(5)?.map(|x| x != 0),
        seconds: r.try_get(6)?,
    })
}
const EDGES: &str = "SELECT /*+ MAX_EXECUTION_TIME(200) */ REQUESTING_THREAD_ID,BLOCKING_THREAD_ID
FROM performance_schema.data_lock_waits
LIMIT 101";
const EDGES_WITH_TABLE:&str="SELECT /*+ MAX_EXECUTION_TIME(200) */ w.REQUESTING_THREAD_ID,w.BLOCKING_THREAD_ID,l.OBJECT_SCHEMA,l.OBJECT_NAME
FROM performance_schema.data_lock_waits w
LEFT JOIN performance_schema.data_locks l
 ON l.ENGINE=w.ENGINE AND l.ENGINE_LOCK_ID=w.REQUESTING_ENGINE_LOCK_ID
LIMIT 101";
const HISTORY:&str="SELECT /*+ MAX_EXECUTION_TIME(200) */ THREAD_ID,EVENT_ID,DIGEST,LEFT(DIGEST_TEXT,512),TIMER_WAIT,ROWS_EXAMINED,ROWS_AFFECTED
FROM performance_schema.events_statements_history WHERE THREAD_ID=? ORDER BY EVENT_ID DESC LIMIT 10";
const TRX: &str = "SELECT /*+ MAX_EXECUTION_TIME(200) */ trx_mysql_thread_id, TIMESTAMPDIFF(SECOND,trx_started,NOW()),t.PROCESSLIST_COMMAND='Sleep',t.PROCESSLIST_USER,t.PROCESSLIST_HOST,t.THREAD_ID
FROM information_schema.innodb_trx x JOIN performance_schema.threads t ON t.PROCESSLIST_ID=x.trx_mysql_thread_id
WHERE trx_started<=NOW()-INTERVAL 30 SECOND
LIMIT 51";

#[derive(Deserialize)]
pub struct Thread {
    id: u64,
    seconds: u64,
    command: String,
    state: Option<String>,
}
pub fn analyze(rows: &[Thread]) -> Value {
    classify(rows, 30)
}
fn classify(rows: &[Thread], running_limit: u64) -> Value {
    let idle = rows.iter().filter(|r| r.command == "Sleep").count();
    let active: Vec<_> = rows.iter().filter(|r| r.command != "Sleep").collect();
    let waits: Vec<_> = active
        .iter()
        .filter(|r| {
            r.state
                .as_deref()
                .is_some_and(|s| s.starts_with("Waiting for ") && s.ends_with("metadata lock"))
        })
        .collect();
    let longest = waits.iter().map(|v| v.seconds).max().unwrap_or(0);
    let severity = if longest >= 60 {
        "Emergency"
    } else if longest >= 30
        || active.len() > 100
        || active.iter().any(|r| {
            r.seconds >= running_limit
                || matches!(
                    r.state.as_deref(),
                    Some("Waiting for global read lock" | "Waiting for schema metadata lock")
                )
        })
    {
        "Critical"
    } else if longest >= 5
        || active.iter().any(|r| {
            r.state
                .as_deref()
                .is_some_and(|s| s.starts_with("Waiting for "))
                && r.seconds >= 5
        })
    {
        "Warning"
    } else {
        "Info"
    };
    json!({"severity":severity,"idle":idle,"waiting":waits.len(),"longest":longest,"root":"unknown","truncated":rows.len()>100,"active":active.len(),"connections":active.iter().take(100).map(|r|(r.id,r.seconds)).collect::<Vec<_>>()})
}
#[derive(Default)]
struct Budget {
    used: VecDeque<Instant>,
}
impl Budget {
    fn available(&self) -> bool {
        self.used.len() < 6
            || self
                .used
                .front()
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(60))
    }
    fn take(&mut self) -> bool {
        let now = Instant::now();
        self.used
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if self.used.len() >= 6 {
            return false;
        }
        self.used.push_back(now);
        true
    }
}
#[derive(Default)]
pub struct Probe {
    conn: Option<MySqlConnection>,
    regular: Budget,
    extra: Budget,
    failures: u32,
    retry: Option<Instant>,
    last_trx: Option<Instant>,
    last_topology: Option<Instant>,
    generation: String,
    trx_due: bool,
    deferred_trx: bool,
}
impl Probe {
    pub async fn sample(&mut self, c: &Mysql) -> Result<Value> {
        ensure!(
            self.retry.is_none_or(|t| Instant::now() >= t),
            "probe cooling down"
        );
        ensure!(self.regular.take(), "probe budget exhausted");
        let result = self.run(c).await;
        if result.is_err() || result.as_ref().is_ok_and(|v| v["query_failed"] == true) {
            self.conn = None;
            self.failures += 1;
            self.retry = Some(
                Instant::now()
                    + Duration::from_secs(
                        (30u64 << self.failures.min(5).saturating_sub(1)).min(300),
                    ),
            );
        } else {
            self.failures = 0;
            self.retry = None;
        }
        result
    }
    async fn query(&mut self, q: &'static str) -> Result<Vec<MySqlRow>> {
        let conn = self.conn.as_mut().context("disconnected")?;
        Ok(timeout(Duration::from_millis(500), sqlx::query(q).fetch_all(conn)).await??)
    }
    async fn run(&mut self, c: &Mysql) -> Result<Value> {
        if self.conn.is_none() {
            let mut opts = MySqlConnectOptions::new()
                .host(&secret(&c.host_env)?)
                .port(c.port)
                .username(&secret(&c.username_env)?)
                .password(&secret(&c.password_env)?)
                .ssl_mode(MySqlSslMode::VerifyIdentity)
                .set_names(false)
                .timezone(None)
                .pipes_as_concat(false)
                .no_engine_substitution(false);
            if let Some(id) = &c.mtls {
                opts = opts.ssl_client_cert(&id.cert).ssl_client_key(&id.key);
            }
            if let Some(path) = &c.ca {
                opts = opts.ssl_ca(path);
            }
            self.generation = crate::cloud::hash(
                &getrandom::u64()
                    .map_err(|_| anyhow::anyhow!("generation unavailable"))?
                    .to_le_bytes(),
            );
            self.last_topology = None;
            self.conn =
                Some(timeout(Duration::from_secs(2), MySqlConnection::connect_with(&opts)).await??);
        }
        let mut rows = vec![];
        let mut threads = vec![];
        let mut mapped = std::collections::BTreeMap::new();
        let records = self.query(THREADS).await?;
        let node = records
            .first()
            .map(|r| {
                r.try_get::<&str, _>(6)
                    .map(|uuid| crate::cloud::hash(uuid.as_bytes()))
            })
            .transpose()?;
        let truncated = records.len() > 100;
        for r in records.into_iter().take(100) {
            threads.push(r.try_get::<u64, _>(3)?);
            if let Some(service) = crate::evidence::mapping(&r, 4, &c.services)? {
                mapped.insert(r.try_get::<u64, _>(0)?, service);
            }
            rows.push(Thread {
                id: r.try_get(0)?,
                seconds: r.try_get::<Option<u64>, _>(1)?.unwrap_or(0),
                state: r.try_get(2)?,
                command: "Query".into(),
            });
        }
        let mut out = classify(&rows, c.running_critical_seconds);
        if truncated {
            out["truncated"] = json!(true);
            if out["severity"] != "Emergency" {
                out["severity"] = json!("Critical");
            }
        }
        out.as_object_mut().unwrap().remove("idle");
        out["threads"] = json!(threads);
        out["node"] = json!(node);
        out["generation"] = json!(self.generation);
        out["history_status"] = json!(if !c.statement_history {
            "disabled"
        } else if rows.is_empty() {
            "no_targets"
        } else {
            "budget_or_prior_query"
        });
        self.trx_due = self.deferred_trx
            || rows.is_empty()
                && c.idle_probe
                && self
                    .last_trx
                    .is_none_or(|v| v.elapsed() >= Duration::from_secs(60));
        let requested = !rows.is_empty() || self.trx_due;
        if requested && !self.extra.available() {
            out["incomplete"] = json!(true);
        } else if requested {
            let details = timeout(Duration::from_secs(1), self.details(c, &mut out)).await;

            if !matches!(details, Ok(Ok(()))) {
                if details.is_err() && out["history_status"] == "query_error" {
                    out["history_status"] = json!("timeout");
                }
                if details.is_err()
                    || details
                        .as_ref()
                        .is_ok_and(|r| r.as_ref().is_err_and(|e| !e.is::<Exhausted>()))
                {
                    out["query_failed"] = json!(true);
                }
                out["incomplete"] = json!(true);
            }
        }
        if c.topology
            && !requested
            && self
                .last_topology
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
            && self.extra.take()
        {
            self.last_topology = Some(Instant::now());
            let time = jiff::Timestamp::now().as_second();
            out["topology"] = match self.topology(time).await {
                Ok(v) => v,
                Err(e) => {
                    if !matches!(
                        e.downcast_ref::<sqlx::Error>(),
                        Some(sqlx::Error::Database(_))
                    ) {
                        self.conn = None;
                        out["query_failed"] = json!(true);
                    }
                    json!({"time":time,"status":"unavailable"})
                }
            };
        }
        crate::evidence::summarize(&mut out, mapped, !c.services.is_empty());
        Ok(out)
    }
    async fn topology(&mut self, time: i64) -> Result<Value> {
        let rows=self.query("SELECT /*+ MAX_EXECUTION_TIME(200) */ CAST(@@server_uuid AS CHAR),CAST(@@global.read_only AS UNSIGNED),r.SOURCE_UUID,CAST(r.SERVICE_STATE AS CHAR),CAST(r.CHANNEL_NAME AS CHAR),CAST(r.LAST_ERROR_NUMBER AS UNSIGNED) FROM (SELECT 1) x LEFT JOIN performance_schema.replication_connection_status r ON TRUE LIMIT 17").await?;
        let first = rows.first().context("missing node")?;
        let node = crate::cloud::hash(first.try_get::<&str, _>(0)?.as_bytes());
        let read_only = first.try_get::<u64, _>(1)? != 0;
        let mut channels = Vec::new();
        let mut apply = std::collections::BTreeMap::new();
        if rows
            .first()
            .is_some_and(|r| r.try_get::<Option<String>, _>(3).ok().flatten().is_some())
            && self.extra.take()
        {
            let q = "SELECT /*+ MAX_EXECUTION_TIME(200) */ CAST(a.CHANNEL_NAME AS CHAR), CAST(a.SERVICE_STATE AS CHAR),CAST(a.REMAINING_DELAY AS UNSIGNED), CAST(MAX(w.LAST_ERROR_NUMBER) AS UNSIGNED),CAST(MAX(CASE WHEN YEAR(w.LAST_APPLIED_TRANSACTION_ORIGINAL_COMMIT_TIMESTAMP)>0 THEN TIMESTAMPDIFF(MICROSECOND,w.LAST_APPLIED_TRANSACTION_ORIGINAL_COMMIT_TIMESTAMP,w.LAST_APPLIED_TRANSACTION_END_APPLY_TIMESTAMP) END) AS SIGNED) FROM performance_schema.replication_applier_status a LEFT JOIN performance_schema.replication_applier_status_by_worker w ON a.CHANNEL_NAME=w.CHANNEL_NAME GROUP BY a.CHANNEL_NAME,a.SERVICE_STATE,a.REMAINING_DELAY LIMIT 16";
            match self.query(q).await {
                Ok(list) => {
                    for row in list {
                        let key = row.try_get::<String, _>(0)?;
                        apply.insert(key,json!({"state":row.try_get::<String,_>(1)?,"remaining_delay_s":row.try_get::<Option<u64>,_>(2)?,"worker_error":row.try_get::<Option<u64>,_>(3)?,"last_apply_us":row.try_get::<Option<i64>,_>(4)?}));
                    }
                }
                Err(e)
                    if matches!(
                        e.downcast_ref::<sqlx::Error>(),
                        Some(sqlx::Error::Database(_))
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        for row in rows.iter().take(16) {
            if let Some(state) = row.try_get::<Option<String>, _>(3)? {
                let source = row
                    .try_get::<Option<String>, _>(2)?
                    .filter(|s| !s.is_empty())
                    .map(|s| crate::cloud::hash(s.as_bytes()));
                let key = row.try_get::<String, _>(4)?;
                channels.push(json!({"source":source,"receiver":state,"receiver_error":row.try_get::<u64,_>(5)?,"applier":apply.get(&key)}));
            }
        }
        Ok(
            json!({"node":node,"read_only":read_only,"channels":channels,"truncated":rows.len()>16,"time":time}),
        )
    }
    async fn history(&mut self, out: &mut Value) -> Result<()> {
        let target = out["graph"]["candidate_roots"]
            .as_array()
            .into_iter()
            .flatten()
            .max_by_key(|r| r["affected"].as_u64())
            .and_then(|r| r["thread"].as_u64())
            .or_else(|| {
                out["granted"]
                    .as_array()?
                    .iter()
                    .find(|l| l["idle"] == true)?["thread"]
                    .as_u64()
            })
            .or_else(|| out["threads"][0].as_u64());
        let Some(id) = target else {
            out["history_status"] = json!("no_targets");
            return Ok(());
        };
        ensure!(self.extra.take(), Exhausted);
        out["history_status"] = json!("query_error");
        let conn = self.conn.as_mut().context("disconnected")?;
        let result = timeout(
            Duration::from_millis(500),
            sqlx::query(HISTORY).bind(id).fetch_all(conn),
        )
        .await
        .inspect_err(|_| {
            out["history_status"] = json!("timeout");
        })?;
        let rows = match result {
            Err(sqlx::Error::Database(e)) => {
                out["history_status"] = json!(if e.code().as_deref() == Some("42000") {
                    "access_or_configuration_error"
                } else {
                    "query_error"
                });
                out["incomplete"] = json!(true);
                return Ok(());
            }
            other => other?,
        };
        let records = rows
            .into_iter()
            .map(crate::evidence::statement)
            .collect::<sqlx::Result<Vec<_>>>()?;
        out["history_status"] = json!(if records.is_empty() {
            "empty_or_consumer_disabled"
        } else {
            "available"
        });
        out["history_thread"] = json!(id);
        out["statement_history"] = json!(records);
        Ok(())
    }
    async fn transactions(&mut self, c: &Mysql, out: &mut Value) -> Result<()> {
        if c.long_transactions {
            ensure!(self.extra.take(), Exhausted);
            let mut trx = vec![];
            for r in self.query(TRX).await? {
                trx.push((
                    r.try_get::<u64, _>(0)?,
                    r.try_get::<i64, _>(1)?,
                    r.try_get::<i64, _>(2)?,
                    crate::evidence::mapping(&r, 3, &c.services)?,
                    r.try_get::<u64, _>(5)?,
                ));
            }
            if trx.len() > 50 {
                out["truncated"] = json!(true);
                trx.truncate(50);
            }
            if trx
                .iter()
                .any(|(_, age, idle, _, _)| *age >= 300 && *idle == 1)
            {
                out["severity"] = json!("Emergency");
            } else if trx
                .iter()
                .any(|(_, age, idle, _, _)| *age >= 120 || (*age >= 60 && *idle == 1))
                && out["severity"] != "Emergency"
            {
                out["severity"] = json!("Critical");
            } else if !trx.is_empty() && out["severity"] == "Info" {
                out["severity"] = json!("Warning");
            }
            out["transactions"] = json!(trx);
            self.last_trx = Some(Instant::now());
            self.deferred_trx = false;
        }

        Ok(())
    }
    async fn details(&mut self, c: &Mysql, out: &mut Value) -> Result<()> {
        if self.trx_due {
            self.transactions(c, out).await?;
            if out["active"] == 0 {
                if c.statement_history && out["transactions"][0][4].is_number() {
                    out["threads"] = json!([out["transactions"][0][4]]);
                    self.history(out).await?;
                }
                return Ok(());
            }
        }
        let mut pending = Vec::new();
        let mut granted = Vec::new();
        if out["waiting"] != 0 || out["truncated"] == true {
            ensure!(self.extra.take(), Exhausted);
            pending = self
                .query(MDL)
                .await?
                .into_iter()
                .map(|r| lock(r, c))
                .collect::<Result<Vec<_>>>()?;
            if pending.len() > 100 {
                out["truncated"] = json!(true);
                pending.truncate(100);
            }
            out["pending"] = json!(pending);
            graph::attach(out, &pending, &[], &[], &c.critical_tables);
            if !pending.is_empty() {
                let mut objects = std::collections::BTreeMap::new();
                for l in &pending {
                    let e = objects.entry(l.object()).or_insert((0usize, 0u64));
                    e.0 += 1;
                    e.1 = e.1.max(l.seconds.unwrap_or_default());
                }
                let mut objects: Vec<_> = objects.into_iter().collect();
                objects.sort_by_key(|(_, priority)| std::cmp::Reverse(*priority));
                if objects.len() > 5 {
                    out["truncated"] = json!(true);
                }
                ensure!(self.extra.take(), Exhausted);
                let mut q = sqlx::query(HOLDERS);
                for n in 0..5 {
                    let ((schema, table), _) = objects[n.min(objects.len() - 1)];
                    q = q.bind(schema).bind(table);
                }
                let conn = self.conn.as_mut().context("disconnected")?;
                granted = timeout(Duration::from_millis(500), q.fetch_all(conn))
                    .await??
                    .into_iter()
                    .map(|r| lock(r, c))
                    .collect::<Result<Vec<_>>>()?;
                if granted.len() > 32 {
                    out["truncated"] = json!(true);
                    granted.truncate(32);
                }
                out["granted"] = json!(granted);
                graph::attach(out, &pending, &granted, &[], &c.critical_tables);
            }
        }
        ensure!(self.extra.take(), Exhausted);
        let mut edges = vec![];
        let mut objects = vec![];
        for r in self
            .query(if c.data_lock_objects {
                EDGES_WITH_TABLE
            } else {
                EDGES
            })
            .await?
        {
            if c.data_lock_objects && objects.len() < 100 {
                let schema = r.try_get::<Option<String>, _>(2)?;
                let table = r.try_get::<Option<String>, _>(3)?;
                objects.push(json!({"schema":schema,"table":table,"edge":edges.len()}));
            }
            edges.push((
                r.try_get::<Option<u64>, _>(0)?,
                r.try_get::<Option<u64>, _>(1)?,
            ));
        }
        if edges.len() > 100 {
            out["truncated"] = json!(true);
            edges.truncate(100);
        }
        graph::attach(out, &pending, &granted, &edges, &c.critical_tables);
        out["data_lock_edges"] = json!(edges);
        if c.data_lock_objects {
            out["graph"]["data_objects"] = json!(objects);
        }
        // MDL + holders + data edges leave exactly one diagnostic slot.
        if c.statement_history && (pending.is_empty() || !self.trx_due) {
            if c.long_transactions && !pending.is_empty() {
                self.deferred_trx = true;
                out["transaction_status"] = json!("deferred");
            }
            self.history(out).await?;
        }
        if c.long_transactions && !self.trx_due && !self.deferred_trx {
            self.transactions(c, out).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bound() {
        let mut b = Budget::default();
        for _ in 0..6 {
            assert!(b.take())
        }
        assert!(!b.take())
    }
    #[test]
    fn idle_alone() {
        let t = Thread {
            id: 1,
            seconds: 3600,
            command: "Sleep".into(),
            state: None,
        };
        assert_eq!(analyze(&[t])["severity"], "Info");
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires a disposable TLS MySQL with pending DDL on the fixture table"]
async fn isolated_mdl() {
    let config = Mysql {
        mtls: None,
        enabled: true,
        host_env: "MW_LAB_HOST".into(),
        port: secret("MW_LAB_PORT").unwrap().parse().unwrap(),
        username_env: "MW_LAB_USER".into(),
        password_env: "MW_LAB_PASS".into(),
        ca: Some(secret("MW_LAB_CA").unwrap().into()),
        long_transactions: true,
        topology: false,
        running_critical_seconds: 30,
        critical_tables: vec!["cwt25_game.user_activity_info".into()],
        statement_history: std::env::var_os("MW_LAB_HISTORY").is_some(),
        idle_probe: false,
        services: vec![crate::config::ServiceRule {
            name: "fixture".into(),
            user: Some("root".into()),
            host: None,
        }],
        data_lock_objects: std::env::var_os("MW_LAB_ROW").is_some(),
    };
    let mut probe = Probe::default();
    let result = probe.sample(&config).await.unwrap();
    eprintln!("{result}");
    if std::env::var_os("MW_LAB_DENIED").is_some() {
        assert_eq!(result["history_status"], "access_or_configuration_error");
        assert!(result["waiting"].as_u64().unwrap() > 0);
        assert!(probe.conn.is_some());
        return;
    }
    let row_count = u64::from(config.data_lock_objects);
    if row_count == 1 {
        assert_eq!(result["graph"]["data_objects"][0]["table"], "items");
    }
    assert_eq!(
        result["active"],
        result["waiting"].as_u64().unwrap() + row_count
    );
    let follow;
    let with_trx = if config.statement_history {
        assert_eq!(result["history_status"], "available");
        assert!(result["statement_history"].as_array().unwrap().len() <= 10);
        assert!(!result.to_string().contains("123456789"));
        assert!(
            result["service_mapping"]["counts"]["fixture"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(probe.extra.used.len(), 4);
        follow = probe.sample(&config).await.unwrap();
        assert!(probe.extra.used.len() <= 6);
        &follow
    } else {
        &result
    };
    assert!(
        with_trx["transactions"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row[2] == 1))
    );
    assert!(result["waiting"].as_u64().unwrap() > 0);
    #[cfg(feature = "legacy-profile")]
    assert!(result["activity_waiters"].as_i64().unwrap() > 0);
    assert!(!result["granted"].as_array().unwrap().is_empty());
    assert!(result.get("incomplete").is_none());
    assert_eq!(result["root"], "unknown");
    if std::env::var_os("MW_LAB_CROSS").is_some() {
        assert_eq!(result["tables"].as_array().unwrap().len(), 2);
        assert_eq!(
            result["graph"]["mdl_candidates"].as_array().unwrap().len(),
            2
        );
        assert!(
            result["graph"]["candidate_roots"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["affected"] == 4 + row_count)
        );
        let temp = tempfile::tempdir().unwrap();
        let mut c =
            crate::config::Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = temp.path().join("state");
        c.service.log_dir = temp.path().join("logs");
        let mut db = crate::store::Store::open(&c).unwrap();
        db.snapshot(&result, None, "{}").unwrap();
        crate::archive::export(&c, &db.db).unwrap();
        let dir = std::fs::read_dir(c.service.data_dir.join("incidents"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        if config.statement_history {
            let manifest: Value =
                serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
            assert_eq!(manifest["unavailable"], json!(["cloud_metrics"]));
            assert!(
                std::fs::read_to_string(dir.join("statement-history.jsonl"))
                    .unwrap()
                    .contains("template")
            );
        }
        assert!(
            std::fs::read_to_string(dir.join("affected-tables.json"))
                .unwrap()
                .contains("other.task")
        );
    }
}
