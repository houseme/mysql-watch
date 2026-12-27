use crate::store::Store;
use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub fn begin(s: &Store, t: i64) -> Result<()> {
    let cursor = s.get("cursor")?;
    s.db.execute("INSERT INTO gaps(started,cursor,reason,attempts) SELECT ?,?,'in_progress',0 WHERE NOT EXISTS(SELECT 1 FROM gaps WHERE closed IS NULL)",params![t,cursor])?;
    s.db.execute(
        "UPDATE gaps SET attempts=attempts+1 WHERE closed IS NULL",
        [],
    )?;
    Ok(())
}
pub fn failed(s: &Store, e: &anyhow::Error) -> Result<()> {
    let reason = if e.is::<tokio::time::error::Elapsed>() {
        "timeout"
    } else if e.is::<std::io::Error>() {
        "io"
    } else if e.is::<rusqlite::Error>() {
        "sqlite"
    } else {
        let msg = e.to_string();
        if msg.contains("page") || msg.contains("window") {
            "pagination"
        } else if msg.contains("file") || msg.contains("generation") || msg.contains("rotation") {
            "file_identity"
        } else if msg.contains("disk") {
            "disk"
        } else {
            "source_or_format"
        }
    };
    s.db.execute("UPDATE gaps SET reason=? WHERE closed IS NULL", [reason])?;
    Ok(())
}
pub fn gaps(db: &Connection) -> Result<Value> {
    let mut q=db.prepare("SELECT id,started,reason,attempts,closed,cursor FROM gaps WHERE closed IS NULL OR attempts>1 OR reason!='in_progress' ORDER BY id DESC LIMIT 100")?;
    let mut v = vec![];
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        v.push(json!({"id":r.get::<_,i64>(0)?,"started":r.get::<_,i64>(1)?,"reason":r.get::<_,String>(2)?,"attempts":r.get::<_,i64>(3)?,"closed":r.get::<_,Option<i64>>(4)?,"cursor":r.get::<_,Option<String>>(5)?}));
    }
    Ok(json!(v))
}
pub fn period(db: &Connection, t: i64, seconds: u64) -> Result<()> {
    db.execute("INSERT OR REPLACE INTO schedule SELECT ?1,?2 WHERE coalesce((SELECT seconds FROM schedule ORDER BY t DESC LIMIT 1),0)<>?2",params![t,seconds as i64])?;
    Ok(())
}
pub fn slots(db: &Connection, a: i64, b: i64, default: u64) -> Result<(i64, i64)> {
    let mut q=db.prepare("SELECT t,seconds FROM schedule WHERE t>=coalesce((SELECT max(t) FROM schedule WHERE t<=?1),?1) AND t<?2 ORDER BY t")?;
    let changes = q
        .query_map([a, b], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut start, mut step, mut ok, mut expected) = (a, default as i64, 0, 0);
    for (end, next) in changes.into_iter().chain([(b, 0)]) {
        if next == step {
            continue;
        }
        if end > start {
            expected += (end - start + step - 1) / step;
            ok += db.query_row(
                "SELECT count(distinct (t-?1)/?3) FROM ticks WHERE t>=?1 AND t<?2 AND ok=1",
                [start, end, step],
                |r| r.get::<_, i64>(0),
            )?;
        }
        start = end.max(a);
        step = next;
    }
    Ok((ok, expected))
}
#[test]
fn changed_period() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("create table schedule(t integer primary key,seconds);create table ticks(t,ok);insert into ticks values(0,1),(2,1),(30,1),(60,1),(105,0)").unwrap();
    period(&db, 0, 30).unwrap();
    period(&db, 60, 45).unwrap();
    assert_eq!(slots(&db, 0, 150, 30).unwrap(), (3, 4));
}

pub fn delays(db: &Connection) -> Result<Value> {
    if !db.table_exists(None, "schedule_delays")? {
        return Ok(json!([]));
    }
    let mut q = db.prepare(
        "SELECT t,previous,source,period,missed FROM schedule_delays ORDER BY t DESC LIMIT 100",
    )?;
    let rows=q.query_map([],|r|Ok(json!({"time":r.get::<_,i64>(0)?,"previous":r.get::<_,i64>(1)?,"source":r.get::<_,String>(2)?,"period":r.get::<_,i64>(3)?,"missed":r.get::<_,i64>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

#[test]
fn midnight_period_and_late_input() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("state.sqlite3");
    let db = Connection::open(&file).unwrap();
    db.execute_batch("CREATE TABLE schedule(t INTEGER PRIMARY KEY,seconds);CREATE TABLE ticks(t INTEGER PRIMARY KEY,ok);INSERT INTO ticks VALUES(86340,1),(86370,0),(86400,1),(86445,0),(86490,1);").unwrap();
    period(&db, 86310, 30).unwrap();
    period(&db, 86400, 45).unwrap();
    drop(db);
    let db = Connection::open(file).unwrap();
    assert_eq!(slots(&db, 86340, 86400, 60).unwrap(), (1, 2));
    assert_eq!(slots(&db, 86400, 86535, 60).unwrap(), (2, 3));
    assert_eq!(slots(&db, 86340, 86535, 60).unwrap(), (3, 5));
    db.execute("INSERT INTO ticks VALUES(86460,1)", []).unwrap();
    assert_eq!(slots(&db, 86340, 86535, 60).unwrap(), (4, 5));
}

#[test]
fn same_initial_step_does_not_split_a_slot() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("create table schedule(t integer primary key,seconds);create table ticks(t,ok);insert into schedule values(13,30);insert into ticks values(12,1),(13,1)").unwrap();
    assert_eq!(slots(&db, 0, 86400, 30).unwrap(), (1, 2880));
}
