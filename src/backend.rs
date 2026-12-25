//! Persistent monitoring records. SQLite commits the local projection and outbox together.
use crate::{
    cloud::hash,
    config::{Config, Storage, secret},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde::Deserialize;
use sqlx::{
    Connection as _, MySqlConnection, PgConnection, Row,
    mysql::{MySqlConnectOptions, MySqlSslMode},
    postgres::{PgConnectOptions, PgSslMode},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Sqlite,
    Mysql,
    #[serde(alias = "postgres")]
    Postgresql,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub mtls: Option<crate::tls::Identity>,
    pub namespace: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub username_env: String,
    pub password_env: String,
    pub ca: Option<PathBuf>,
    #[serde(default)]
    pub insecure_loopback: bool,
}

pub fn validate(s: &mut Storage, base: &Path) -> Result<()> {
    let Some(r) = &mut s.remote else {
        ensure!(s.backend == Backend::Sqlite, "missing storage.remote");
        return Ok(());
    };
    ensure!(
        s.backend != Backend::Sqlite,
        "remove storage.remote when using sqlite"
    );
    ensure!(
        r.port > 0
            && !r.host.trim().is_empty()
            && !r.host.contains('/')
            && !r.username_env.is_empty()
            && !r.password_env.is_empty(),
        "invalid storage endpoint"
    );
    for name in [&r.namespace, &r.database] {
        ensure!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "invalid storage namespace or database"
        );
    }
    ensure!(
        !r.insecure_loopback
            || matches!(r.host.as_str(), "127.0.0.1" | "::1") && r.ca.is_none() && r.mtls.is_none(),
        "only numeric loopback permits development mode"
    );
    if let Some(id) = &mut r.mtls {
        id.resolve(base)?;
    }
    r.ca = r.ca.take().map(|p| base.join(p));
    Ok(())
}

// All expressions are internal constants. Never copy application credentials, accounts,
// session tokens, delivery bodies or any raw input SQL.
const TYPES: [(&str, &str, &str, &str, &str); 6] = [
    ("slow", "history", "@id", "@t", "@body"),
    (
        "incident",
        "incidents",
        "@id",
        "@started",
        "json_object('id',@id,'started',@started,'ended',@ended)",
    ),
    (
        "frame",
        "frames",
        "@incident||'-'||@seq",
        "@t",
        "json_object('incident',@incident,'sample',json(@body))",
    ),
    (
        "metric",
        "cloud_points",
        "@metric||'-'||@t",
        "@t",
        "json_object('metric',@metric,'value',@value)",
    ),
    (
        "analysis",
        "analysis_results",
        "@period",
        "@start_utc",
        "json_object('period',@period,'facts',json(@facts_json),'conclusion',@conclusion,'model',@model,'model_conclusion',@model_conclusion,'updated_at',@updated_at)",
    ),
    (
        "tick",
        "ticks",
        "cast(@t as text)",
        "@t",
        "json_object('ok',@ok)",
    ),
];
fn projection(kind: &str, trigger: bool) -> Result<String> {
    let (_, table, key, t, body) = TYPES
        .iter()
        .find(|x| x.0 == kind)
        .context("unknown record kind")?;
    let sql =
        format!("SELECT '{kind}' AS kind,{key} AS record_id,{t} AS event_time,{body} AS payload");
    Ok(if trigger {
        sql.replace('@', "NEW.")
    } else {
        format!("{} FROM {table}", sql.replace('@', ""))
    })
}
pub fn configure(db: &Connection, c: &Config) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS storage_outbox(seq INTEGER PRIMARY KEY AUTOINCREMENT,kind TEXT NOT NULL,record_id TEXT NOT NULL,event_time INTEGER NOT NULL,payload TEXT NOT NULL,UNIQUE(kind,record_id));")?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS queue_stats(id INTEGER PRIMARY KEY,items INTEGER,bytes INTEGER);
    CREATE TABLE IF NOT EXISTS queued_at(seq INTEGER PRIMARY KEY,t INTEGER);
    INSERT INTO queue_stats SELECT 1,(SELECT count(*) FROM storage_outbox),
        (SELECT coalesce(sum(length(cast(payload AS blob))),0) FROM storage_outbox)
        WHERE NOT EXISTS(SELECT 1 FROM queue_stats WHERE id=1);
    CREATE TRIGGER IF NOT EXISTS out_added AFTER INSERT ON storage_outbox BEGIN
      INSERT INTO queued_at VALUES(NEW.seq,unixepoch());
      UPDATE queue_stats SET items=items+1,bytes=bytes+length(cast(NEW.payload AS blob)) WHERE id=1;
    END;
    CREATE TRIGGER IF NOT EXISTS out_removed AFTER DELETE ON storage_outbox BEGIN
      DELETE FROM queued_at WHERE seq=OLD.seq;
      UPDATE queue_stats SET items=items-1,bytes=bytes-length(cast(OLD.payload AS blob)) WHERE id=1;
    END;")?;
    tx.execute_batch("INSERT OR IGNORE INTO queued_at SELECT seq, unixepoch() FROM storage_outbox WHERE NOT EXISTS(SELECT 1 FROM queued_at);")?;
    let target = c
        .storage
        .remote
        .as_ref()
        .map(|r| {
            hash(
                format!(
                    "{:?}|{}|{}|{}|{}|{}",
                    c.storage.backend, r.host, r.port, r.database, r.namespace, c.instances[0].name
                )
                .as_bytes(),
            )
        })
        .unwrap_or_default();
    let changed: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM state WHERE k='backend_target' AND v=?)",
        [&target],
        |r| r.get(0),
    )?;
    if !changed {
        tx.commit()?;
        return Ok(());
    }
    ensure!(
        !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM state WHERE k='backfill')",
            [],
            |r| r.get::<_, bool>(0)
        )?,
        "finish backfill before switching"
    );
    ensure!(
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM storage_outbox)", [], |r| r
            .get::<_, bool>(0))?,
        "pending records: sync previous backend before changing destination"
    );
    tx.execute(
        "INSERT OR REPLACE INTO state VALUES('backend_target',?)",
        [&target],
    )?;
    tx.execute(
        "DELETE FROM state WHERE k IN ('storage_sync','backfill','remote_success','remote_error')",
        [],
    )?;
    for (kind, table, key, ..) in TYPES {
        for event in ["INSERT", "UPDATE"] {
            let name = format!("mw_{kind}_{event}");
            if target.is_empty() {
                tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}"))?;
                continue;
            }
            // Explicit UPSERT protects newer writes while a previous batch is in flight.
            let select = projection(kind, true)?;
            let when = if event == "UPDATE" && kind == "incident" {
                "WHEN NEW.ended IS NOT OLD.ended"
            } else {
                ""
            };
            tx.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS {name} AFTER {event} ON {table} {when} BEGIN
 DELETE FROM storage_outbox WHERE kind='{kind}' AND record_id=({key});
 INSERT INTO storage_outbox(kind,record_id,event_time,payload) {select}; END;",
                key = key.replace('@', "NEW.")
            ))?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn stats(db: &Connection) -> Result<serde_json::Value> {
    use rusqlite::OptionalExtension;
    let (items, bytes): (i64, i64) =
        db.query_row("SELECT items,bytes FROM queue_stats WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let oldest: Option<i64> = db
        .query_row(
            "SELECT unixepoch()-t FROM queued_at WHERE seq=(SELECT min(seq) FROM storage_outbox)",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let state = |k: &str| {
        db.query_row("SELECT v FROM state WHERE k=?", [k], |r| {
            r.get::<_, String>(0)
        })
        .optional()
    };
    Ok(
        serde_json::json!({"items":items,"bytes":bytes,"oldest_seconds":oldest,"success":state("remote_success")?,"error":state("remote_error")?,"backfill":state("backfill")?}),
    )
}

// Cursor and pending records are committed together. The next page is not
// materialized until the previous one is acknowledged by the remote database.
fn page(s: &Store) -> Result<bool> {
    let tx = s.db.unchecked_transaction()?;
    let (mut idx, mut last): (usize, i64) = s
        .get("backfill")?
        .map(|v| serde_json::from_str(&v))
        .transpose()?
        .unwrap_or_default();
    while let Some((kind, table, ..)) = TYPES.get(idx) {
        let end:Option<i64>=tx.query_row(&format!("SELECT max(rowid) FROM (SELECT rowid FROM {table} WHERE rowid>? ORDER BY rowid LIMIT 128)"),[last],|r|r.get(0))?;
        if let Some(end) = end {
            tx.execute(&format!("INSERT OR IGNORE INTO storage_outbox(kind,record_id,event_time,payload) {} WHERE rowid>? AND rowid<=?",projection(kind,false)?),[last,end])?;
            s.set("backfill", &serde_json::to_string(&(idx, end))?)?;
            tx.commit()?;
            return Ok(true);
        }
        idx += 1;
        last = 0;
    }
    tx.execute("DELETE FROM state WHERE k='backfill'", [])?;
    tx.commit()?;
    Ok(false)
}
pub async fn backfill(c: &Config, s: &Store, pages: Option<u32>) -> Result<()> {
    let mut conn = None;
    let mut n = 0;
    loop {
        while sync(c, &s.db, false, &mut conn).await? > 0 {}
        if pages == Some(n) {
            println!("paused; resume with storage-sync --backfill");
            return Ok(());
        }
        ensure!(
            crate::storage::pressure(c)? == crate::storage::Pressure::Normal,
            "backfill paused: storage pressure"
        );
        if !page(s)? {
            println!("backfill completed: {n} pages");
            return Ok(());
        }
        n += 1;
    }
}
pub enum RemoteDb {
    Mysql(MySqlConnection),
    Pg(PgConnection),
}
async fn connect(c: &Config) -> Result<RemoteDb> {
    let r = c.storage.remote.as_ref().context("missing remote")?;
    let user = secret(&r.username_env)?;
    let pass = secret(&r.password_env)?;
    if c.storage.backend == Backend::Mysql {
        let mut opts = MySqlConnectOptions::new()
            .host(&r.host)
            .port(r.port)
            .database(&r.database)
            .username(&user)
            .password(&pass)
            .ssl_mode(if r.insecure_loopback {
                MySqlSslMode::Required
            } else {
                MySqlSslMode::VerifyIdentity
            });
        if let Some(id) = &r.mtls {
            opts = opts.ssl_client_cert(&id.cert).ssl_client_key(&id.key);
        }
        if let Some(ca) = &r.ca {
            opts = opts.ssl_ca(ca)
        }
        Ok(RemoteDb::Mysql(MySqlConnection::connect_with(&opts).await?))
    } else {
        let mut opts = PgConnectOptions::new()
            .host(&r.host)
            .port(r.port)
            .database(&r.database)
            .username(&user)
            .password(&pass)
            .ssl_mode(if r.insecure_loopback {
                PgSslMode::Disable
            } else {
                PgSslMode::VerifyFull
            });
        if let Some(id) = &r.mtls {
            opts = opts.ssl_client_cert(&id.cert).ssl_client_key(&id.key);
        }
        if let Some(ca) = &r.ca {
            opts = opts.ssl_root_cert(ca)
        }
        Ok(RemoteDb::Pg(PgConnection::connect_with(&opts).await?))
    }
}
const MYSQL:&str="CREATE TABLE IF NOT EXISTS mysql_watch_records(
 scope VARCHAR(64) NOT NULL,instance_name VARCHAR(64) NOT NULL,kind VARCHAR(16) NOT NULL,
 record_id VARCHAR(255) NOT NULL,event_time BIGINT NOT NULL,payload LONGTEXT NOT NULL,
 PRIMARY KEY(scope,instance_name,kind,record_id),INDEX mw_time(scope,instance_name,kind,event_time)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin";
const PG: &str = "CREATE TABLE IF NOT EXISTS mysql_watch_records(
 scope VARCHAR(64) NOT NULL,instance_name VARCHAR(64) NOT NULL,kind VARCHAR(16) NOT NULL,
 record_id VARCHAR(255) NOT NULL,event_time BIGINT NOT NULL,payload TEXT NOT NULL,
 PRIMARY KEY(scope,instance_name,kind,record_id))";
struct Entry {
    seq: i64,
    kind: String,
    key: String,
    t: i64,
    body: String,
}

async fn upload(c: &Config, entries: &[Entry], cached: Option<RemoteDb>) -> Result<RemoteDb> {
    let r = c.storage.remote.as_ref().context("remote")?;
    let instance = &c.instances[0].name;
    let mut conn = if let Some(conn) = cached {
        conn
    } else {
        let mut conn = connect(c).await?;
        match &mut conn {
            RemoteDb::Mysql(m) => {
                sqlx::query(MYSQL).execute(m).await?;
            }
            RemoteDb::Pg(p) => {
                let mut tx = p.begin().await?;
                sqlx::query("SELECT pg_advisory_xact_lock(817031254)")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(PG).execute(&mut *tx).await?;
                sqlx::query("CREATE INDEX IF NOT EXISTS mw_time ON mysql_watch_records(scope,instance_name,kind,event_time)").execute(&mut *tx).await?;
                tx.commit().await?;
            }
        }
        conn
    };
    if entries.is_empty() {
        return Ok(conn);
    }
    // One parameterized upsert statement per batch, atomic on InnoDB and PostgreSQL.
    macro_rules! write_batch {
 ($db:ty,$connection:expr,$suffix:literal)=>{{
 let mut q=sqlx::QueryBuilder::<$db>::new("INSERT INTO mysql_watch_records(scope,instance_name,kind,record_id,event_time,payload) ");
 q.push_values(entries,|mut row,item|{
 row.push_bind(&r.namespace).push_bind(instance).push_bind(&item.kind).push_bind(&item.key).push_bind(item.t).push_bind(&item.body);
 });
 q.push($suffix);
 q.build().persistent(false).execute($connection).await?;
 }};
 }
    match &mut conn {
        RemoteDb::Mysql(m) => write_batch!(
            sqlx::MySql,
            m,
            " AS incoming ON DUPLICATE KEY UPDATE event_time=incoming.event_time,payload=incoming.payload"
        ),
        RemoteDb::Pg(p) => write_batch!(
            sqlx::Postgres,
            p,
            " ON CONFLICT(scope,instance_name,kind,record_id) DO UPDATE SET event_time=excluded.event_time,payload=excluded.payload"
        ),
    }
    Ok(conn)
}

pub async fn verify(c: &Config) -> Result<()> {
    if c.storage.remote.is_none() {
        return Ok(());
    }
    tokio::time::timeout(Duration::from_secs(5), connect(c))
        .await
        .context("storage connection timed out")?
        .map_err(|_| anyhow::anyhow!("storage connection failed; verify credentials and TLS"))?;
    Ok(())
}
pub async fn sync(
    c: &Config,
    db: &Connection,
    check: bool,
    connection: &mut Option<RemoteDb>,
) -> Result<usize> {
    let items = {
        let mut stmt=db.prepare("SELECT seq,kind,record_id,event_time,payload FROM storage_outbox ORDER BY seq LIMIT 128")?;
        let mut rows = stmt.query([])?;
        let mut items = vec![];
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let body: String = row.get(4)?;
            bytes += body.len();
            items.push(Entry {
                seq: row.get(0)?,
                kind: row.get(1)?,
                key: row.get(2)?,
                t: row.get(3)?,
                body,
            });
            if bytes >= 1024 * 1024 {
                break;
            }
        }
        items
    };
    if items.is_empty() && !check {
        return Ok(0);
    }
    let send = tokio::time::timeout(
        Duration::from_secs(15),
        upload(c, &items, connection.take()),
    )
    .await;
    match send {
        Ok(Ok(conn)) => *connection = Some(conn),
        failed => {
            let kind = match failed {
                Err(_) => "timeout",
                Ok(Err(e)) => match e.downcast_ref::<sqlx::Error>() {
                    Some(sqlx::Error::Database(_)) => "database",
                    Some(sqlx::Error::Tls(_)) => "tls",
                    Some(sqlx::Error::Io(_)) => "network",
                    _ => "configuration_or_protocol",
                },
                _ => unreachable!(),
            };
            db.execute(
                "INSERT OR REPLACE INTO state VALUES('remote_error',?)",
                [kind],
            )?;
            anyhow::bail!("storage {kind}; outbox retained")
        }
    }
    let tx = db.unchecked_transaction()?;
    if let Some(last) = items.last() {
        tx.execute("DELETE FROM storage_outbox WHERE seq<=?", [last.seq])?;
    }
    tx.execute_batch("DELETE FROM state WHERE k='remote_error'; INSERT OR REPLACE INTO state VALUES('remote_success',unixepoch()),('storage_sync','ok');")?;
    tx.commit()?;
    Ok(items.len())
}
/// Verify retained local records only. The remote may have a longer retention period.
pub async fn compare(c: &Config) -> Result<()> {
    let r = c.storage.remote.as_ref().context("remote required")?;
    let db = Store::open_existing(c, false)?;
    let name = &c.instances[0].name;
    let mut conn = tokio::time::timeout(Duration::from_secs(10), connect(c))
        .await?
        .map_err(|_| anyhow::anyhow!("storage connection failed"))?;
    let mut failures = 0;
    for (kind, ..) in TYPES {
        let mut last = 0;
        let mut checked = 0;
        let mut mismatch = 0;
        let sql = projection(kind, false)?.replacen("SELECT ", "SELECT rowid,", 1)
            + " WHERE rowid>? ORDER BY rowid LIMIT 128";
        loop {
            let local = db
                .prepare(&sql)?
                .query_map([last], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if local.is_empty() {
                break;
            }
            macro_rules! query {
                ($driver:ty,$conn:expr) => {{
                    let mut b = sqlx::QueryBuilder::<$driver>::new(
                        "SELECT record_id,event_time,payload FROM mysql_watch_records WHERE scope=",
                    );
                    b.push_bind(&r.namespace)
                        .push(" AND instance_name=")
                        .push_bind(name)
                        .push(" AND kind=")
                        .push_bind(kind)
                        .push(" AND record_id IN (");
                    let mut ids = b.separated(",");
                    for (_, id, ..) in &local {
                        ids.push_bind(id);
                    }
                    b.push(")");
                    tokio::time::timeout(
                        Duration::from_secs(15),
                        b.build_query_as::<(String, i64, String)>().fetch_all($conn),
                    )
                    .await??
                }};
            }
            let remote = match &mut conn {
                RemoteDb::Pg(p) => query!(sqlx::Postgres, p),
                RemoteDb::Mysql(m) => query!(sqlx::MySql, m),
            };
            let remote = remote
                .into_iter()
                .map(|(id, t, body)| (id, (t, body)))
                .collect::<std::collections::HashMap<_, _>>();
            for (seq, id, t, body) in local {
                last = seq;
                checked += 1;
                if remote.get(&id) != Some(&(t, body)) {
                    mismatch += 1;
                }
            }
        }
        println!("{kind}: checked={checked} mismatches={mismatch}");
        failures += mismatch;
    }
    ensure!(failures == 0, "remote records differ");
    Ok(())
}
pub async fn read(c: &Config, kind: &str, limit: u32) -> Result<()> {
    let sql = projection(kind, false)?;
    let rows = if let Some(r) = &c.storage.remote {
        let instance = &c.instances[0].name;
        match connect(c).await? {
 RemoteDb::Mysql(mut conn)=>sqlx::query("SELECT record_id,event_time,payload FROM mysql_watch_records WHERE scope=? AND instance_name=? AND kind=? ORDER BY event_time DESC,record_id DESC LIMIT ?").bind(&r.namespace).bind(instance).bind(kind).bind(i64::from(limit)).fetch_all(&mut conn).await?.into_iter().map(|r|Ok((r.try_get(0)?,r.try_get(1)?,r.try_get(2)?))).collect::<sqlx::Result<Vec<(String,i64,String)>>>()?,
 RemoteDb::Pg(mut conn)=>sqlx::query("SELECT record_id,event_time,payload FROM mysql_watch_records WHERE scope=$1 AND instance_name=$2 AND kind=$3 ORDER BY event_time DESC,record_id DESC LIMIT $4").bind(&r.namespace).bind(instance).bind(kind).bind(i64::from(limit)).fetch_all(&mut conn).await?.into_iter().map(|r|Ok((r.try_get(0)?,r.try_get(1)?,r.try_get(2)?))).collect::<sqlx::Result<Vec<(String,i64,String)>>>()?
 }
    } else {
        let db = Store::open_existing(c, false)?;
        let mut q = db.prepare(&format!(
            "{sql} ORDER BY event_time DESC,record_id DESC LIMIT ?"
        ))?;
        q.query_map([limit], |r| Ok((r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<(String, i64, String)>>>()?
    };
    for (key, time, body) in rows {
        println!(
            "{}",
            serde_json::json!({"id":key,"time":time,"data":serde_json::from_str::<serde_json::Value>(&body)?})
        );
    }
    Ok(())
}

pub async fn drain(c: &Config, s: &Store) -> Result<()> {
    let mut total = 0;
    let mut connection = None;
    loop {
        match sync(c, &s.db, total == 0, &mut connection).await {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) => {
                s.set("storage_sync", "failed")?;
                return Err(e);
            }
        }
    }
    s.set("storage_sync", "ok")?;
    println!("stored {total} records in {:?}", c.storage.backend);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    #[test]
    fn outbox_is_atomic_and_cannot_cross_destinations() {
        let root = tempfile::tempdir().unwrap();
        let mut c = Config::load(Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = root.path().join("data");
        c.service.log_dir = root.path().join("logs");
        c.storage.backend = Backend::Postgresql;
        c.storage.remote = Some(Remote {
            namespace: "lab".into(),
            database: "monitor".into(),
            host: "localhost".into(),
            port: 5432,
            username_env: "USR".into(),
            password_env: "PWD".into(),
            ca: None,
            mtls: None,
            insecure_loopback: false,
        });
        let s = Store::open(&c).unwrap();
        let count = || {
            s.db.query_row("SELECT count(*) FROM storage_outbox", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        let tx = s.db.unchecked_transaction().unwrap();
        tx.execute("INSERT INTO ticks VALUES(1,1)", []).unwrap();
        tx.rollback().unwrap();
        assert_eq!(count(), 0);
        s.db.execute("INSERT INTO cloud_points VALUES('Qps',1,10)", [])
            .unwrap();
        let cutoff: i64 =
            s.db.query_row("SELECT max(seq) FROM storage_outbox", [], |r| r.get(0))
                .unwrap();
        s.db.execute("UPDATE cloud_points SET value=20", [])
            .unwrap();
        s.db.execute("DELETE FROM storage_outbox WHERE seq<=?", params![cutoff])
            .unwrap();
        assert_eq!(count(), 1);
        c.storage.remote.as_mut().unwrap().namespace = "other".into();
        assert!(configure(&s.db, &c).is_err());
        assert_eq!(count(), 1);
        assert!(projection("users", false).is_err());
        assert!(projection("sessions", false).is_err());
    }
    #[test]
    fn resume_skips_acknowledged_rows() {
        let temp = tempfile::tempdir().unwrap();
        let mut c = Config::load(Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = temp.path().join("state");
        c.service.log_dir = temp.path().join("logs");
        let s = Store::open(&c).unwrap();
        s.db.execute_batch("WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<140) INSERT INTO ticks SELECT x,1 FROM n").unwrap();
        assert!(page(&s).unwrap());
        assert_eq!(stats(&s.db).unwrap()["items"], 128);
        s.db.execute("DELETE FROM storage_outbox", []).unwrap();
        drop(s);
        let s = Store::open(&c).unwrap();
        assert!(page(&s).unwrap());
        assert_eq!(stats(&s.db).unwrap()["items"], 12);
        assert!(!page(&s).unwrap());
    }
    #[test]
    fn loopback_only_for_development() {
        let mut s = Storage {
            backend: Backend::Mysql,
            remote: Some(Remote {
                namespace: "lab".into(),
                database: "monitor".into(),
                host: "192.0.2.20".into(),
                port: 3306,
                username_env: "USR".into(),
                password_env: "PWD".into(),
                ca: None,
                mtls: None,
                insecure_loopback: true,
            }),
            ..Default::default()
        };
        assert!(validate(&mut s, Path::new(".")).is_err());
        s.remote.as_mut().unwrap().insecure_loopback = false;
        validate(&mut s, Path::new(".")).unwrap();
    }
}
