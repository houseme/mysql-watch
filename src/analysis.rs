use crate::{
    cloud,
    config::{Model, secret},
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::time::Duration;

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS analysis_results(
 period TEXT PRIMARY KEY, start_utc INTEGER NOT NULL,end_utc INTEGER NOT NULL,
 facts_json TEXT NOT NULL, input_hash TEXT NOT NULL, conclusion TEXT NOT NULL,
 updated_at INTEGER NOT NULL,model TEXT,model_conclusion TEXT,model_at INTEGER
 );
 CREATE TABLE IF NOT EXISTS model_usage(id INTEGER PRIMARY KEY,model TEXT,source_start INTEGER,source_end INTEGER,generated INTEGER,input_tokens INTEGER,output_tokens INTEGER);
 CREATE TABLE IF NOT EXISTS model_calls(
 id INTEGER PRIMARY KEY,started INTEGER NOT NULL,period TEXT NOT NULL,request_key TEXT NOT NULL,status TEXT NOT NULL
 );
 CREATE INDEX IF NOT EXISTS calls_by_start ON model_calls(started);
 CREATE INDEX IF NOT EXISTS calls_by_period ON model_calls(period,id)";

/// Only aggregate numbers are eligible for transfer. Group names and local
/// conclusions never enter a model request.
pub fn record(
    db: &Connection,
    label: &str,
    a: i64,
    b: i64,
    mut facts: Value,
    top: Option<&Value>,
) -> Result<String> {
    let (total, emergency, scans,small): (f64, i64, i64,i64) = db.query_row(
        "SELECT coalesce(sum(ms),0),count(*) FILTER(WHERE ms>=30000),
 count(*) FILTER(WHERE json_extract(body,'$.rows_examined')>=1000000),count(*) FILTER(WHERE ms>=30000 AND json_extract(body,'$.rows_examined') BETWEEN 0 AND 10)
 FROM history WHERE t>=? AND t<?",
        [a, b],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?,r.get(3)?)),
    )?;
    let (samples, mdl, edges, gaps): (i64, Option<i64>, Option<i64>, i64) = db.query_row(
        "SELECT count(*),max(json_extract(body,'$.waiting')),
 max(json_array_length(body,'$.data_lock_edges')),
 count(*) FILTER(WHERE json_extract(body,'$.incomplete') OR json_extract(body,'$.truncated'))
 FROM frames WHERE t>=? AND t<? AND json_extract(body,'$.batch') IS NOT TRUE",
        [a, b],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let mut cloud_peaks = json!({});
    for metric in ["CpuUseRate", "Qps", "ThreadsConnected", "ThreadsRunning"] {
        let peak: Option<f64> = db.query_row(
            "SELECT max(value) FROM cloud_points WHERE metric=? AND t>=? AND t<?",
            params![metric, a, b],
            |r| r.get(0),
        )?;
        cloud_peaks[metric] = json!(peak);
    }
    let share = top
        .and_then(|g| g["total_ms"].as_f64())
        .filter(|_| total > 0.)
        .map(|m| 100. * m / total);
    facts["total_ms"] = json!(total);
    facts["top_share_percent"] = json!(share);
    facts["at_least_30s"] = json!(emergency);
    facts["scans_ge_1m"] = json!(scans);
    facts["slow_30s_scans_le_10"] = json!(small);
    facts["diagnostic_samples"] = json!(samples);
    facts["incomplete_samples"] = json!(gaps);
    facts["mdl_waiters_peak"] = json!((samples > 0).then_some(mdl));
    facts["data_edges_peak"] = json!((samples > 0).then_some(edges));
    facts["cloud_peaks"] = cloud_peaks;
    let mut notes = vec![];
    if facts["count"] == 0 {
        notes.push("未收录慢查询，无法据此判断业务是否正常。".to_string());
    }
    if let (Some(row), Some(pct)) = (top, share) {
        notes.push(format!(
            "{} 占累计慢查询耗时的 {pct:.1}%（{} 条），建议优先核查该分组的执行路径。",
            row["group"].as_str().unwrap_or("未知"),
            row["count"]
        ));
    }
    if emergency > 0 {
        notes.push(format!("{emergency} 条耗时至少 30 秒。建议按时间对照连接积压和锁等待，累计耗时不等同于停服时长。"));
    }
    if small > 0 {
        notes.push(format!("其中 {small} 条扫描不超过 10 行。建议单独检查这些调用的等待事件及事务边界，避免仅凭时长判断缺索引。"));
    }
    if scans > 0 {
        notes.push(format!(
            "{scans} 条扫描至少百万行，建议离线核查索引与过滤条件。"
        ));
    }
    if let Some(cpu) = facts["cloud_peaks"]["CpuUseRate"]
        .as_f64()
        .filter(|v| *v >= 85.0)
    {
        notes.push(format!(
            "窗口内 CPU 峰值 {cpu:.1}%，需对照慢查询时间线确认是否同时发生。"
        ));
    }
    if mdl.unwrap_or_default() > 0 || edges.unwrap_or_default() > 0 {
        let observed = |n: Option<i64>| n.map_or_else(|| "未知".to_owned(), |v| v.to_string());
        let mdl = observed(mdl);
        let edges = observed(edges);
        notes.push(format!("现场峰值为 {mdl} 个 MDL 等待、{edges} 条数据锁等待边。请按事故时间线核对持锁连接和事务。"));
    } else {
        notes.push("本窗口缺少直接锁等待证据，不能排除阻塞或判定根因。".into());
    }
    if gaps > 0 || facts["successful_rounds"].as_i64() < facts["expected_rounds"].as_i64() {
        notes.push("样本覆盖不完整，结论仅适用于已采集数据。".into());
    }
    let conclusion = notes.join("\n");
    let input = serde_json::to_string(&facts)?;
    let hash = cloud::hash(input.as_bytes());
    db.execute("INSERT INTO analysis_results(period,start_utc,end_utc,facts_json,input_hash,conclusion,updated_at)
 VALUES(?,?,?,?,?,?,?) ON CONFLICT(period) DO UPDATE SET facts_json=excluded.facts_json,input_hash=excluded.input_hash,
 conclusion=excluded.conclusion,updated_at=excluded.updated_at,model=NULL,model_conclusion=NULL,model_at=NULL
 WHERE input_hash<>excluded.input_hash OR conclusion<>excluded.conclusion",
 params![label,a,b,input,hash,conclusion,Timestamp::now().as_second()])?;
    Ok(conclusion)
}

fn answer(v: &Value) -> Result<&str> {
    let choice = &v["choices"][0];
    ensure!(choice["finish_reason"] == "stop", "model output incomplete");
    let s = choice["message"]["content"]
        .as_str()
        .context("empty model answer")?
        .trim();
    ensure!(
        !s.is_empty()
            && s.len() <= 16384
            && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t'),
        "invalid model output"
    );
    Ok(s)
}

fn save_answer(db: &Connection, label: &str, hash: &str, model: &str, text: &str) -> Result<()> {
    let rows=db.execute("UPDATE analysis_results SET model=?,model_conclusion=?,model_at=? WHERE period=? AND input_hash=?",
 params![model,text,Timestamp::now().as_second(),label,hash])?;
    ensure!(
        rows == 1,
        "sample changed during model request; stale answer discarded"
    );
    Ok(())
}

fn reserve(
    db: &Connection,
    label: &str,
    key: &str,
    limit: u32,
    now: i64,
    has_answer: bool,
) -> Result<Option<i64>> {
    use rusqlite::OptionalExtension;
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let previous=tx.query_row("SELECT request_key,status,started FROM model_calls WHERE period=? ORDER BY id DESC LIMIT 1",[label],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).optional()?;
    if let Some((last, state, time)) = previous {
        if has_answer && last == key && state == "ok" {
            return Ok(None);
        }
        ensure!(
            state != "pending" || now - time >= 90,
            "analysis in progress, retry later"
        );
    }
    let start = (now + 28800).div_euclid(86400) * 86400 - 28800;
    let used: i64 = tx.query_row(
        "SELECT count(*) FROM model_calls WHERE started>=? AND started<?",
        [start, start + 86400],
        |r| r.get(0),
    )?;
    ensure!(used < i64::from(limit), "daily model request limit reached");
    tx.execute(
        "UPDATE model_calls SET status='unknown' WHERE status='pending' AND started<=?",
        [now - 90],
    )?;
    tx.execute(
        "INSERT INTO model_calls(started,period,request_key,status) VALUES(?,?,?,'pending')",
        params![now, label, key],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(Some(id))
}

fn safe_facts(f: &Value) -> bool {
    let number = |v: &Value| v.is_number() || v.is_null();
    f.as_object().is_some_and(|o| {
        o.iter().all(|(k, v)| match k.as_str() {
            "cloud_peaks" => v.as_object().is_some_and(|p| {
                p.iter().all(|(k, v)| {
                    matches!(
                        k.as_str(),
                        "CpuUseRate" | "ThreadsConnected" | "ThreadsRunning" | "Qps"
                    ) && number(v)
                })
            }),
            "window_seconds"
            | "count"
            | "groups"
            | "previous_count"
            | "mean_ms"
            | "max_ms"
            | "p95_ms"
            | "p99_ms"
            | "incidents"
            | "expected_rounds"
            | "successful_rounds"
            | "failed_rounds"
            | "total_ms"
            | "top_share_percent"
            | "at_least_30s"
            | "scans_ge_1m"
            | "slow_30s_scans_le_10"
            | "diagnostic_samples"
            | "incomplete_samples"
            | "mdl_waiters_peak"
            | "data_edges_peak" => number(v),
            _ => false,
        })
    })
}

pub async fn enrich(
    db: &Connection,
    client: &reqwest::Client,
    c: &Model,
    label: &str,
) -> Result<()> {
    let (raw, hash, previous): (String, String, Option<String>) = db.query_row(
        "SELECT facts_json,input_hash,model FROM analysis_results WHERE period=?",
        [label],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(c.enabled, "model disabled");
    let facts: Value = serde_json::from_str(&raw)?;
    ensure!(
        cloud::hash(raw.as_bytes()) == hash && safe_facts(&facts),
        "invalid aggregate data"
    );
    let payload = json!({"model":c.model,"max_tokens":800,"messages":[
 {"role":"system","content":"你是 MySQL 运维分析助手。仅根据给定的数值汇总，用中文给出观察、证据局限和最多三项只读排查建议。不要输出 SQL、命令或推断具体阻塞源。缺失数据不等于零，累计时间不是故障时长。"},
 {"role":"user","content":raw}]});
    let token = secret(&c.key_env)?;
    let key = cloud::hash(format!("{}|{}", c.url, payload).as_bytes());
    let Some(id) = reserve(
        db,
        label,
        &key,
        c.max_requests_per_day,
        Timestamp::now().as_second(),
        previous.as_deref() == Some(&c.model),
    )?
    else {
        return Ok(());
    };
    let result: Result<()> = async {
        let res = client
            .post(&c.url)
            .timeout(Duration::from_secs(30))
            .bearer_auth(token)
            .json(&payload)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("model request failed; local analysis retained"))?;
        let v = cloud::response(res).await?;
        let tx =
            rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        ensure!(
            tx.execute(
                "UPDATE model_calls SET status='ok' WHERE id=? AND status='pending'",
                [id]
            )? == 1,
            "model reservation expired"
        );
        save_answer(&tx, label, &hash, &c.model, answer(&v)?)?;
        tx.execute("INSERT INTO model_usage SELECT ?1,model,start_utc,end_utc,model_at,?2,?3 FROM analysis_results WHERE period=?4",params![id,v["usage"]["prompt_tokens"].as_i64(),v["usage"]["completion_tokens"].as_i64(),label])?;
        tx.commit()?;
        Ok(())
    }
    .await;
    if result.is_err() {
        db.execute(
            "UPDATE model_calls SET status='failed' WHERE id=? AND status='pending'",
            [id],
        )?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redaction_and_stale_answer() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute_batch("CREATE TABLE history(t,ms,body);CREATE TABLE frames(t,body);CREATE TABLE cloud_points(t,metric,value);
 INSERT INTO history VALUES(1,50000,'{}')").unwrap();
        db.execute(
            "INSERT INTO frames VALUES(1,'{\"visibility_lost\":true,\"incomplete\":true}')",
            [],
        )
        .unwrap();
        let top = json!({"group":"secret","total_ms":50000,"count":1});
        let summarize = || record(&db, "d", 0, 10, json!({"count":1}), Some(&top)).unwrap();
        assert!(summarize().contains("secret"));
        let (s, h): (String, String) = db
            .query_row(
                "SELECT facts_json,input_hash FROM analysis_results",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(!s.contains("secret"));
        let facts: Value = serde_json::from_str(&s).unwrap();
        assert!(facts["mdl_waiters_peak"].is_null() && facts["data_edges_peak"].is_null());
        let res =
            json!({"choices":[{"finish_reason":"stop","message":{"content":"核对等待时间"}}]});
        save_answer(&db, "d", &h, "mock", answer(&res).unwrap()).unwrap();
        db.execute("UPDATE history SET ms=60000", []).unwrap();
        summarize();
        assert!(save_answer(&db, "d", &h, "mock", "old").is_err());
        assert!(
            db.query_row("SELECT model IS NULL FROM analysis_results", [], |r| r
                .get::<_, bool>(0))
                .unwrap()
        );
        assert!(answer(&json!({"choices":[{"finish_reason":"length"}]})).is_err());
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires binding a loopback test server"]
async fn local_api_roundtrip() {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut input = BufReader::new(&sock);
        let mut size = 0;
        loop {
            let mut line = String::new();
            assert!(input.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                size = n.trim().parse().unwrap();
            }
        }
        let mut buf = vec![0; size];
        input.read_exact(&mut buf).unwrap();
        let request: Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(request["messages"][1]["content"], r#"{"count":8}"#);
        let body = json!({"choices":[{"finish_reason":"stop","message":{"content":"仅测试输出"}}]})
            .to_string();
        write!(
            sock,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let raw = r#"{"count":8}"#;
    db.execute(
        "INSERT INTO analysis_results VALUES('d',0,60,?,?,'private',1,NULL,NULL,NULL)",
        params![raw, cloud::hash(raw.as_bytes())],
    )
    .unwrap();
    let cfg = Model {
        ca: None,
        mtls: None,
        enabled: true,
        url: format!("http://{addr}/v1/chat/completions"),
        model: "fake".into(),
        max_requests_per_day: 1,
        key_env: "CARGO_PKG_NAME".into(),
    };
    let _init = crate::http_client().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    enrich(&db, &client, &cfg, "d").await.unwrap();
    server.join().unwrap();
    enrich(&db, &client, &cfg, "d").await.unwrap();
    assert_eq!(
        db.query_row("SELECT model_conclusion FROM analysis_results", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "仅测试输出"
    );
}

#[cfg(test)]
mod cost_tests {
    use super::*;
    #[test]
    fn aggregate_keys_must_be_known() {
        assert!(!safe_facts(&json!({"employee@email":1})));
        assert!(!safe_facts(&json!({"cloud_peaks":{"production-host":8}})));
        assert!(safe_facts(&json!({"count":4,"cloud_peaks":{"Qps":null}})));
    }
    #[test]
    fn cap_pending_cache_and_beijing_day_boundary() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let id = reserve(&db, "a", "endpoint1", 1, 57580, false)
            .unwrap()
            .unwrap();
        assert!(reserve(&db, "a", "endpoint1", 2, 57581, false).is_err());
        db.execute("UPDATE model_calls SET status='ok' WHERE id=?", [id])
            .unwrap();
        assert!(
            reserve(&db, "a", "endpoint1", 1, 57599, true)
                .unwrap()
                .is_none()
        );
        assert!(reserve(&db, "a", "endpoint2", 1, 57599, true).is_err());
        assert!(
            reserve(&db, "a", "endpoint2", 1, 57600, true)
                .unwrap()
                .is_some()
        );
    }
}

pub fn reviews(db: &Connection) -> Result<Vec<String>> {
    let mut q=db.prepare("SELECT json_object('period',a.period,'input_hash',a.input_hash,'source_start',a.start_utc,'source_end',a.end_utc,'model',a.model,'suggestion',a.model_conclusion,'generated',a.model_at,'input_tokens',u.input_tokens,'output_tokens',u.output_tokens,'decision',r.decision,'cost_micros',r.cost_micros,'reviewed',r.reviewed) FROM analysis_results a LEFT JOIN model_reviews r ON r.period=a.period AND r.input_hash=a.input_hash AND r.model_at=a.model_at LEFT JOIN model_usage u ON u.source_start=a.start_utc AND u.source_end=a.end_utc AND u.generated=a.model_at AND u.model=a.model WHERE a.model_conclusion IS NOT NULL ORDER BY a.model_at DESC LIMIT 100")?;
    Ok(q.query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn review(
    db: &Connection,
    period: &str,
    decision: &str,
    cost: Option<u32>,
    version: Option<(&str, i64)>,
) -> Result<()> {
    ensure!(
        matches!(decision, "accepted" | "rejected" | "uncertain"),
        "invalid decision"
    );
    let (hash, time) = version.unzip();
    ensure!(db.execute("INSERT INTO model_reviews SELECT period,input_hash,model_at,?1,?2,unixepoch() FROM analysis_results WHERE period=?3 AND model_conclusion IS NOT NULL AND (?4 IS NULL OR (input_hash=?4 AND model_at=?5)) ON CONFLICT(period,input_hash,model_at) DO UPDATE SET decision=excluded.decision,reviewed=excluded.reviewed,cost_micros=coalesce(excluded.cost_micros,model_reviews.cost_micros)",params![decision,cost,period,hash,time])?==1,"missing or stale model suggestion");
    Ok(())
}
