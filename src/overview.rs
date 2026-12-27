//! Read-only, bounded fleet review. Only typed aggregates cross the export boundary.
use crate::{config::Config, history};
use anyhow::{Result, ensure};
use jiff::{Timestamp, civil::Date};

use serde::Serialize;
use std::{fmt::Write, io::Write as _, path::PathBuf};

#[derive(clap::Args)]
pub struct Overview {
    /// Last included date in Beijing time. Defaults to yesterday.
    #[arg(long)]
    end: Option<Date>,
    #[arg(long,default_value_t=7,value_parser=clap::value_parser!(u32).range(1..=31))]
    days: u32,
    /// Create a new offline HTML file. Otherwise write JSON to stdout.
    #[arg(long)]
    html: Option<PathBuf>,
}
#[derive(Serialize)]
struct Sample {
    slot: u32,
    probe_only: bool,
    slow: i64,
    over_30s: i64,
    scan_million: i64,
    max_ms: Option<f64>,
    prior_slow: i64,
    completed_slots: i64,
    expected_slots: i64,
    failed_rounds: i64,
    incidents: i64,
    waiting_export: i64,
    lock_samples: i64,
    delivered: Option<i64>,
    retries: Option<i64>,
    suppressed: Option<i64>,
    model_attempts: Option<i64>,
}
#[derive(Serialize)]
struct Review {
    start: String,
    end: String,
    instances: Vec<Sample>,
}

fn read(c: &Config, slot: u32, a: i64, b: i64) -> Result<Sample> {
    let mut db = crate::store::Store::open_existing(c, false)?;
    let tx = db.transaction()?;
    let count = |sql: &str| tx.query_row(sql, [a, b], |r| r.get::<_, i64>(0));
    let (slow,over_30s,scan_million,max_ms)=tx.query_row("SELECT count(*),count(*) FILTER(WHERE ms>=30000),
 count(*) FILTER(WHERE json_extract(body,'$.rows_examined')>=1000000),max(ms) FROM history WHERE t>=? AND t<?",
 [a,b],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let prior_slow = tx.query_row(
        "SELECT count(*) FROM history WHERE t>=? AND t<?",
        [a - (b - a), a],
        |r| r.get(0),
    )?;
    let (completed_slots, expected_slots) =
        crate::coverage::slots(&tx, a, b, c.coverage_interval())?;
    let telemetry:bool=tx.query_row("SELECT count(*)=2 FROM sqlite_master WHERE type='table' AND name IN ('model_calls','notification_log')",[],|r|r.get(0))?;
    let measured: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM state WHERE k='ops_since' AND CAST(v AS INTEGER)<?)",
        [b],
        |r| r.get(0),
    )?;
    let optional = |sql| {
        if telemetry && measured {
            count(sql).map(Some)
        } else {
            Ok(None)
        }
    };
    Ok(Sample {
        slot,
        probe_only: c.instances[0].probe_only(),
        slow,
        over_30s,
        scan_million,
        max_ms,
        prior_slow,
        completed_slots,
        expected_slots,
        failed_rounds: count("SELECT count(*) FROM ticks WHERE t>=? AND t<? AND ok=0")?,
        incidents: count("SELECT count(*) FROM incidents WHERE started>=? AND started<?")?,
        waiting_export: count(
            "SELECT count(*) FROM incidents WHERE started>=? AND started<? AND dirty>0",
        )?,
        lock_samples: count(
            "SELECT count(*) FROM frames WHERE t>=? AND t<? AND (json_extract(body,'$.waiting')>0 OR json_array_length(body,'$.data_lock_edges')>0)",
        )?,
        delivered: optional(
            "SELECT count(*) FROM notification_log WHERE t>=? AND t<? AND kind='delivered'",
        )?,
        retries: optional(
            "SELECT count(*) FROM notification_log WHERE t>=? AND t<? AND kind='retry'",
        )?,
        suppressed: optional(
            "SELECT count(*) FROM notification_log WHERE t>=? AND t<? AND kind='suppressed'",
        )?,
        model_attempts: optional(
            "SELECT count(*) FROM model_calls WHERE started>=? AND started<?",
        )?,
    })
}
pub fn run(opts: &Overview, configs: &[Config]) -> Result<()> {
    let today = Timestamp::now().to_zoned_datetime(history::local()).date();
    let end = opts.end.unwrap_or(today.yesterday()?);
    ensure!(end < today, "overview requires completed Beijing dates");
    let start = end.checked_sub(jiff::Span::new().days(i64::from(opts.days) - 1))?;
    let a = history::bounds(start)?.0;
    let b = history::bounds(end)?.1;
    let mut instances = vec![];
    for (idx, c) in configs.iter().enumerate() {
        instances.push(read(c, idx as u32 + 1, a, b)?);
    }
    let review = Review {
        start: start.to_string(),
        end: end.to_string(),
        instances,
    };
    if let Some(path) = &opts.html {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        f.write_all(render(&review).as_bytes())?;
        f.as_file().sync_all()?;
        f.persist_noclobber(path)?;
    } else {
        println!("{}", serde_json::to_string_pretty(&review)?);
    }
    Ok(())
}
fn render(r: &Review) -> String {
    let all = &r.instances;
    let total = |f: fn(&Sample) -> i64| all.iter().map(f).sum::<i64>();
    let mut cards = String::new();
    for (label, n) in [
        ("监控实例", all.len() as i64),
        ("已收录慢查询", total(|v| v.slow)),
        ("至少 30 秒", total(|v| v.over_30s)),
        ("有锁等待的快照", total(|v| v.lock_samples)),
    ] {
        write!(cards, "<div><strong>{n}</strong>{label}</div>").unwrap();
    }
    let mut rows = String::new();
    let mut ops = String::new();
    for s in all {
        let coverage = s.completed_slots as f64 * 100. / s.expected_slots as f64;
        let action =
            if s.probe_only && s.lock_samples == 0 && s.completed_slots > 0 && s.failed_rounds == 0
            {
                "仅现场采样"
            } else if s.waiting_export > 0 {
                "检查归档积压"
            } else if s.failed_rounds > 0 {
                "定位采集失败"
            } else if s.completed_slots == 0 {
                "补齐采集记录"
            } else if s.lock_samples > 0 {
                "复核等待链"
            } else if s.over_30s > 0 {
                "对照长查询现场"
            } else if s.scan_million > 0 {
                "复核大扫描"
            } else if coverage < 99. {
                "核对采集覆盖"
            } else {
                "持续观察"
            };
        let max = s
            .max_ms
            .map(|v| format!("{:.2} s", v / 1000.))
            .unwrap_or_else(|| "—".into());
        let number = |n: Option<i64>| n.map(|v| v.to_string()).unwrap_or_else(|| "—".into());
        write!(rows,"<tr><th>#{:02}</th><td>{}</td><td>{}</td><td>{max}</td><td>{}</td><td>{}</td><td>{}</td><td><meter min='0' max='100' value='{coverage}'></meter> {coverage:.2}%</td><td>{action}</td></tr>",s.slot,s.slow,s.prior_slow,s.over_30s,s.scan_million,s.lock_samples).unwrap();
        write!(ops,"<tr><th>#{:02}</th><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",s.slot,s.failed_rounds,s.incidents,s.waiting_export,number(s.delivered),number(s.retries),number(s.suppressed),number(s.model_attempts)).unwrap();
    }
    let warning = if all.iter().any(|s| s.completed_slots < s.expected_slots) {
        "采集记录不完整。请先核对覆盖情况，再比较慢查询数量。"
    } else {
        "所有预期时段均有成功采集记录。仍需核对来源日志阈值和延迟。"
    };
    include_str!("overview.html")
        .replace("@START@", &r.start)
        .replace("@END@", &r.end)
        .replace("@CARDS@", &cards)
        .replace("@ROWS@", &rows)
        .replace("@OPS@", &ops)
        .replace("@NOTE@", warning)
}

#[test]
fn report_dashboard_and_overview_agree_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let mut cfg = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
    cfg.service.data_dir = temp.path().join("data");
    cfg.service.log_dir = temp.path().join("logs");
    let day = "2026-12-23".parse().unwrap();
    let (a, b) = history::bounds(day).unwrap();
    let store = crate::store::Store::open(&cfg).unwrap();
    crate::coverage::period(&store.db, a - 30, 30).unwrap();
    crate::coverage::period(&store.db, a + 43200, 45).unwrap();
    for t in [a, a + 30, a + 43200, b - 1, b] {
        store
            .db
            .execute("INSERT INTO ticks VALUES(?,1)", [t])
            .unwrap();
    }
    drop(store);
    let summary = read(&cfg, 1, a, b).unwrap();
    assert_eq!((summary.completed_slots, summary.expected_slots), (4, 2400));
    let ui = crate::web::window(&cfg, 86400, b - 1).unwrap();
    assert_eq!(ui["coverage"], serde_json::json!([4, 2400]));
    let db = crate::store::Store::open_existing(&cfg, false).unwrap();
    let report = history::report(&cfg, &db, day, None, false, false).unwrap();
    assert!(report.contains("采集成功 4 轮，失败 0 轮，预计 2400 轮"));
}
