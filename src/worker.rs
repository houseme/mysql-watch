//! Per-instance command execution, collection, notifications and maintenance.
use crate::{
    Cmd, Fleet, access, analysis, archive, backend, cloud, config, config::Config, coverage,
    history, monitor, probe, slow, storage, storage::Pressure, store::Store,
};
#[cfg(test)]
use crate::{Mutex, Semaphore, health};
use anyhow::{Result, ensure};
use jiff::Timestamp;

use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    time::Duration,
};
use tokio::time::{self, MissedTickBehavior};
pub(crate) async fn worker(cfg: &Config, command: &Cmd, fleet: &Fleet) -> Result<()> {
    let name = &cfg.instances[0].name;
    println!("[{name}]");
    match command {
        Cmd::StorageVerify => return backend::compare(cfg).await,
        Cmd::StorageRead { kind, limit } => {
            return time::timeout(Duration::from_secs(15), backend::read(cfg, kind, *limit))
                .await?
                .map_err(|_| {
                    anyhow::anyhow!("storage read failed; check record type, schema and connection")
                });
        }
        Cmd::StorageSync { backfill, pages } => {
            ensure!(cfg.storage.remote.is_some(), "SQLite is already local");
            let s = Store::open(cfg)?;
            if *backfill {
                ensure!(
                    storage::pressure(cfg)? == Pressure::Normal,
                    "insufficient storage"
                );
                return backend::backfill(cfg, &s, *pages).await;
            }
            return backend::drain(cfg, &s).await;
        }
        _ => {}
    }
    if matches!(
        command,
        Cmd::Status
            | Cmd::Reviews
            | Cmd::Delays
            | Cmd::Gaps
            | Cmd::Review { .. }
            | Cmd::Slow(_)
            | Cmd::Top(_)
            | Cmd::Report { .. }
            | Cmd::Incidents { .. }
            | Cmd::Timeline { .. }
            | Cmd::Blockers { .. }
    ) {
        let db = Store::open_existing(
            cfg,
            matches!(command, Cmd::Report { .. } | Cmd::Review { .. }),
        )?;
        if matches!(command, Cmd::Reviews) {
            let mut q=db.prepare("SELECT json_object('period',a.period,'source_start',a.start_utc,'source_end',a.end_utc,'model',a.model,'suggestion',a.model_conclusion,'generated',a.model_at,'input_tokens',u.input_tokens,'output_tokens',u.output_tokens,'decision',r.decision,'cost_micros',r.cost_micros,'reviewed',r.reviewed) FROM analysis_results a LEFT JOIN model_reviews r ON r.period=a.period AND r.input_hash=a.input_hash AND r.model_at=a.model_at LEFT JOIN model_usage u ON u.source_start=a.start_utc AND u.source_end=a.end_utc AND u.generated=a.model_at AND u.model=a.model WHERE a.model_conclusion IS NOT NULL ORDER BY a.model_at DESC LIMIT 100")?;
            for r in q.query_map([], |r| r.get::<_, String>(0))? {
                println!("{}", r?);
            }
            return Ok(());
        }
        if matches!(command, Cmd::Delays) {
            println!("{}", coverage::delays(&db)?);
            return Ok(());
        }
        if matches!(command, Cmd::Gaps) {
            println!("{}", coverage::gaps(&db)?);
            return Ok(());
        }
        if let Cmd::Review {
            period,
            decision,
            cost_micros,
        } = command
        {
            ensure!(db.execute("INSERT INTO model_reviews SELECT period,input_hash,model_at,?1,?2,unixepoch() FROM analysis_results WHERE period=?3 AND model_conclusion IS NOT NULL ON CONFLICT(period,input_hash,model_at) DO UPDATE SET decision=excluded.decision,reviewed=excluded.reviewed,cost_micros=coalesce(excluded.cost_micros,model_reviews.cost_micros)",rusqlite::params![decision,cost_micros,period])?==1,"no model suggestion for period");
            return Ok(());
        }
        if let Cmd::Report { date, hour, llm } = command {
            let today = Timestamp::now().to_zoned_datetime(history::local()).date();
            let date = date.unwrap_or(today.yesterday().unwrap());
            let save = storage::pressure(cfg)? == Pressure::Normal
                && date
                    >= today.checked_sub(
                        jiff::Span::new().days(i64::from(cfg.storage.slow_log_retention_days)),
                    )?;
            if !save {
                eprintln!("preview only: disk pressure or outside history retention");
            }
            if save {
                db.execute_batch(analysis::SCHEMA)?;
            }
            let text = history::retry_busy(|| {
                let tx = db.unchecked_transaction()?;
                let text = history::report(cfg, &tx, date, *hour, save, false)?;
                tx.commit()?;
                Ok(text)
            })?;
            println!("{text}");
            if *llm {
                ensure!(save, "preview mode prevents model analysis");
                let m = cfg
                    .llm
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("configure llm first"))?;
                let label = hour.map_or_else(|| date.to_string(), |h| format!("{date}-{h:02}"));
                let model_client = crate::tls::model_client(m)?;
                analysis::enrich(&db, &model_client, m, &label).await?;
                let result: String = db.query_row(
                    "SELECT model_conclusion FROM analysis_results WHERE period=?",
                    [label],
                    |r| r.get(0),
                )?;
                println!("模型建议（待人工复核）\n{result}");
            }
            return Ok(());
        }
        if !matches!(command, Cmd::Status) {
            return history::list(&db, command);
        }
        let mut q=db.prepare("SELECT k,v FROM state WHERE k IN ('last_success','probe','error','probe_error','incident','disk','maintenance','monitor','probe_time','delivery_blocked','storage_sync')")?;
        for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (k, v) = row?;
            println!("{k}: {v}");
        }
        println!("backend: {:?}", cfg.storage.backend);
        println!("remote: {}", backend::stats(&db)?);
        if db.table_exists(None, "storage_outbox")? {
            println!(
                "pending records: {}",
                db.query_row("SELECT count(*) FROM storage_outbox", [], |r| r
                    .get::<_, i64>(0))?
            );
        }
        println!(
            "pending alerts: {}",
            db.query_row("SELECT count(*) FROM alerts", [], |r| r.get::<_, i64>(0))?
        );
        return Ok(());
    }
    let notify =
        cfg.feishu.enabled && !matches!(command, Cmd::Once { no_notify: true } | Cmd::Doctor);
    if let Cmd::Cleanup { dry_run } = command {
        if *dry_run {
            let db = Store::open_existing(cfg, false)?;
            return storage::maintain(cfg, &db, true);
        }
        let s = Store::open(cfg)?;
        return storage::maintain(cfg, &s.db, false);
    }
    cfg.credentials(notify)?;
    let db = RefCell::new(Store::open(cfg)?);
    if cfg.instances[0].mode == config::Mode::Direct
        && let Some(m) = &cfg.instances[0].mysql
    {
        let endpoint = cloud::hash(
            format!(
                "{}:{}",
                config::secret(&m.host_env)?
                    .trim()
                    .trim_end_matches('.')
                    .to_ascii_lowercase(),
                m.port
            )
            .as_bytes(),
        );
        let store = db.borrow();
        if let Some(saved) = store.get("direct_endpoint")? {
            ensure!(
                saved == endpoint,
                "direct endpoint changed; choose a new data directory"
            );
        } else {
            store.set("direct_endpoint", &endpoint)?;
        }
    }
    let notify = if notify {
        let store = db.borrow();
        let matched = store.verify_destination(&config::secret(&cfg.feishu.webhook_env)?)?;
        if !matched {
            eprintln!(
                "[{name}] delivery paused: pending queue destination differs or is unknown; review status"
            );
        }
        matched
    } else {
        false
    };
    let ctx = App {
        cfg,

        db: &db,
        notify,
        fleet,
        pressure: Cell::new(storage::pressure(cfg)?),
    };
    if matches!(command, Cmd::Doctor) {
        backend::verify(cfg).await?;
        println!(
            "storage connection: {:?} (schema not tested)",
            cfg.storage.backend
        );
        if !cfg.instances[0].probe_only() {
            let b = ctx.collect().await?;
            println!(
                "slow source accessible; {} candidate records, no cursor change",
                b.events.len()
            );
        } else {
            println!("direct probe only; completed slow log unavailable");
        }
        if let Some(c) = cfg.instances[0].mysql.as_ref().filter(|c| c.enabled) {
            let _slot = fleet.slots.acquire().await?;
            probe::Probe::default()
                .sample(c)
                .await
                .map_err(|_| anyhow::anyhow!("probe failed"))?;
            println!("probe connected");
        }
        return Ok(());
    }
    if matches!(command, Cmd::Once { .. }) {
        ctx.check_disk(ctx.pressure.get())?;
        ensure!(ctx.pressure.get() != Pressure::Critical, "disk pressure");
        let slow = if cfg.instances[0].probe_only() {
            Ok(())
        } else {
            ctx.round().await
        };
        let probe = if cfg.instances[0].probes() {
            ctx.probe_once(&mut probe::Probe::default(), &mut ctx.incident()?)
                .await
        } else {
            Ok(())
        };
        if cfg.instances[0].probe_only() && probe.is_ok() {
            println!("[{name}] live probe completed; no slow log configured");
        }
        if slow.is_err() {
            ctx.db.borrow().set("error", "failed")?;
        } else {
            ctx.db.borrow().set("error", "")?;
        }
        if probe.is_err() {
            ctx.lost_probe()?;
        }
        let metrics = ctx.monitor_once().await;
        ctx.maintain().await?;
        if notify {
            ctx.deliver().await?;
        }
        if cfg.storage.remote.is_some() {
            let s = db.into_inner();
            backend::drain(cfg, &s).await?;
        }
        slow?;
        probe?;
        metrics?;
        return Ok(());
    }
    tokio::select! {
    r=ctx.backend_loop()=>r,
    r=ctx.monitor_loop()=>r,
    r=ctx.health_loop()=>r,
    r=ctx.maintenance_loop()=>r,
    r=ctx.slow_loop()=>r,
    r=ctx.probe_loop()=>r,
    r=ctx.notifications()=>r,
    }
}

struct App<'a> {
    cfg: &'a Config,
    fleet: &'a Fleet,
    pressure: Cell<Pressure>,

    db: &'a RefCell<Store>,
    notify: bool,
}
fn interval(seconds: u64) -> time::Interval {
    let mut t = time::interval(Duration::from_secs(seconds));
    t.set_missed_tick_behavior(MissedTickBehavior::Skip);
    t
}
#[derive(Default, serde::Deserialize, serde::Serialize)]
struct Incident {
    rank: usize,
    #[serde(default)]
    normal: u8,
    #[serde(default)]
    idle_open: bool,
    #[serde(default)]
    observing: bool,
    #[serde(skip)]
    history: std::collections::VecDeque<Value>,
    last: i64,
}
impl Incident {
    fn update(&mut self, v: &Value, now: i64) -> Option<String> {
        let rank = match v["severity"].as_str() {
            Some("Emergency") => 3,
            Some("Critical") => 2,
            Some("Warning") => 1,
            _ => 0,
        };
        if v["transactions"].is_array() {
            self.idle_open = v["transactions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row[2] == 1);
        }
        if v["waiting"].as_u64().unwrap_or(0) > 0 {
            self.observing = true;
        }
        if rank > 0 {
            self.normal = 0;
            if rank > self.rank || now - self.last >= 600 {
                self.rank = self.rank.max(rank);
                self.last = now;
                return Some(format!(
                    "[{}] 活跃样本 {}，MDL 等待 {}，最长 MDL 状态 {} 秒，数据锁边 {}，服务 {}，根阻塞源未确认 · {now}",
                    v["severity"].as_str().unwrap_or("Unknown"),
                    v["active"],
                    v["waiting"],
                    v["longest"],
                    v["data_lock_edges"]
                        .as_array()
                        .map_or_else(|| "未知".to_string(), |a| a.len().to_string()),
                    v["service_mapping"]["counts"]
                ));
            }
        } else if !self.idle_open
            && v["active"] == 0
            && v["waiting"] == 0
            && v["query_failed"] != true
            && v["data_lock_edges"].as_array().is_none_or(Vec::is_empty)
            && (self.rank > 0 || self.observing)
            && v["incomplete"] != true
            && v["truncated"] != true
        {
            self.normal += 1;
            if self.normal >= 3 {
                let announce = self.rank > 0;
                *self = Self::default();
                return announce.then_some("连续三次线程探测未见原异常，业务恢复情况待核实".into());
            }
        } else {
            self.normal = 0;
        }
        None
    }
}
fn recovery_phase(v: &mut Value, prior: Option<&Value>) {
    if v["waiting"] != 0
        || v["incomplete"] == true
        || v["truncated"] == true
        || v["query_failed"] == true
    {
        return;
    }
    if prior.is_some_and(|p| p["waiting"].as_u64().is_some_and(|n| n > 0)) {
        v["mdl_cleared"] = true.into();
    }
    v["phase"] = if v["active"] != 0 {
        "draining"
    } else if prior.is_some_and(|p| p["phase"] == "draining") {
        "drained"
    } else if v["mdl_cleared"] == true {
        "mdl_cleared"
    } else {
        "observing"
    }
    .into();
}
impl App<'_> {
    fn check_disk(&self, p: Pressure) -> Result<()> {
        self.pressure.set(p);
        let db = self.db.borrow();
        if p == Pressure::Normal {
            if db.get("disk")?.as_deref() != Some("Normal") {
                db.set("disk", "Normal")?;
            }
        } else {
            let text = format!("{p:?}");
            if db.get("disk")?.as_deref() != Some(&text) {
                eprintln!("{} disk {text}", self.cfg.instances[0].name);
                if self.notify && db.queue_available()? {
                    db.db.execute(
                        "INSERT INTO alerts(body) VALUES (?)",
                        [format!("{} disk {text}", self.cfg.instances[0].name)],
                    )?;
                }
                db.set("disk", &text)?;
            }
        }
        Ok(())
    }
    async fn maintain(&self) -> Result<()> {
        let c = self.runtime();
        let _slot = self.fleet.jobs.acquire().await?;
        let notify = self.notify;
        let guard = self.db.borrow().guard.clone();
        let p = tokio::task::spawn_blocking(move || -> Result<Pressure> {
            let _guard = guard;
            let db = rusqlite::Connection::open(c.service.data_dir.join("state.sqlite3"))?;
            db.busy_timeout(Duration::from_millis(500))?;
            storage::maintain(&c, &db, false)?;
            let (p, bytes) = storage::usage(&c)?;
            db.execute(
                "INSERT OR REPLACE INTO state VALUES('storage_bytes',?)",
                [bytes.to_string()],
            )?;
            if p != Pressure::Critical {
                archive::export(&c, &db)?;
            }
            if p == Pressure::Normal {
                history::scheduled(&c, &db, notify)?;
            }
            Ok(p)
        })
        .await??;
        self.check_disk(p)
    }
    async fn health_loop(&self) -> Result<()> {
        if !self.cfg.health.as_ref().is_some_and(|h| h.enabled) {
            return std::future::pending().await;
        }
        let mut tick = interval(5);
        loop {
            tick.tick().await;
            if self
                .fleet
                .health
                .update(&self.runtime(), &self.db.borrow())
                .is_err()
            {
                eprintln!("health snapshot unavailable");
            }
        }
    }
    async fn backend_loop(&self) -> Result<()> {
        if self.cfg.storage.remote.is_none() {
            return std::future::pending().await;
        }
        let db = rusqlite::Connection::open(self.cfg.service.data_dir.join("state.sqlite3"))?;
        db.busy_timeout(Duration::from_millis(500))?;
        let mut delay = 2;
        let mut connection = None;
        loop {
            time::sleep(Duration::from_secs(delay)).await;
            let _slot = self.fleet.writers.acquire().await?;
            match backend::sync(self.cfg, &db, false, &mut connection).await {
                Ok(n) => {
                    delay = if n == 0 { 5 } else { 1 };
                    if n > 0 {
                        self.db.borrow().set("storage_sync", "ok")?;
                    }
                }
                Err(e) => {
                    delay = (delay * 2).min(300);
                    eprintln!("storage: {e}");
                    self.db.borrow().set("storage_sync", "failed")?;
                }
            }
        }
    }
    async fn monitor_once(&self) -> Result<()> {
        let i = &self.cfg.instances[0];
        if let Some(m) = i.cloud_metrics.as_ref().filter(|m| m.enabled) {
            let _permit = self.fleet.jobs.acquire().await?;
            let samples = monitor::fetch(self.fleet.http()?, i, m).await;
            monitor::save(&self.db.borrow(), &samples, Timestamp::now().as_second())?;
        }
        Ok(())
    }
    async fn monitor_loop(&self) -> Result<()> {
        let mut tick = interval(60);
        loop {
            tick.tick().await;
            if self.pressure.get() != Pressure::Critical && self.monitor_once().await.is_err() {
                eprintln!("cloud metric storage unavailable");
            }
        }
    }
    async fn maintenance_loop(&self) -> Result<()> {
        let mut tick = interval(30);
        loop {
            tick.tick().await;
            let result = self.maintain().await;
            if let Err(e) = result {
                eprintln!("maintenance: {e}");
                self.db.borrow().set("maintenance", "failed")?;
                self.check_disk(storage::pressure(self.cfg)?)?;
            } else {
                self.db.borrow().set("maintenance", "ok")?;
            }
        }
    }
    fn incident(&self) -> Result<Incident> {
        Ok(self
            .db
            .borrow()
            .get("incident")?
            .map(|v| serde_json::from_str(&v))
            .transpose()?
            .unwrap_or_default())
    }
    fn runtime(&self) -> Config {
        let mut c = self.cfg.clone();
        if let Ok((version, s)) = access::versioned(self.cfg) {
            s.apply(&mut c);
            if version > 0
                && let Ok(db) = self.db.try_borrow()
                && db
                    .get("applied_revision")
                    .ok()
                    .flatten()
                    .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                    .is_none_or(|v| v["revision"] != version)
            {
                let _ = db.set(
                    "applied_revision",
                    &serde_json::json!({"revision":version,"time":Timestamp::now().as_second()})
                        .to_string(),
                );
            }
        }
        c
    }
    async fn tick(&self, last: &mut Option<(time::Instant, i64)>, probe: bool) {
        while let Some((t, previous)) = *last {
            let c = self.runtime();
            let interval = if probe {
                c.probe.interval_seconds
            } else {
                c.scheduler.interval_seconds
            };
            let elapsed = Timestamp::now().as_second().saturating_sub(previous);
            if elapsed >= 2 * interval as i64 {
                break;
            }
            let remaining = Duration::from_secs(interval).saturating_sub(t.elapsed());
            if remaining.is_zero() {
                break;
            }
            time::sleep(remaining.min(Duration::from_secs(5))).await;
        }
        let wall = Timestamp::now().as_second();
        if let Some((t, previous)) = *last {
            let c = self.runtime();
            let seconds = if probe {
                c.probe.interval_seconds
            } else {
                c.scheduler.interval_seconds
            };
            let late = t
                .elapsed()
                .max(Duration::from_secs(
                    wall.saturating_sub(previous).max(0) as u64
                ))
                .saturating_sub(Duration::from_secs(seconds));
            let s = self.db.borrow();
            let _ = s.set(
                if probe { "probe_lag_ms" } else { "slow_lag_ms" },
                &late.as_millis().to_string(),
            );
            if late.as_secs() >= seconds {
                let skipped = (late.as_secs() / seconds) as i64;
                let _ = s.increment("skipped", skipped);
                let _=s.db.execute("INSERT INTO schedule_delays(t,previous,source,period,missed) VALUES(?,?,?,?,?)",rusqlite::params![wall,previous,if probe{"probe"}else{"slow"},seconds as i64,skipped]);
            }
        }
        *last = Some((time::Instant::now(), wall));
    }
    async fn collect(&self) -> Result<slow::Batch> {
        let _slot = self.fleet.slots.acquire().await?;
        let cursor = self.db.borrow().get("cursor")?;
        let until = self.db.borrow().db.query_row(
            "SELECT min(started) FROM gaps WHERE closed IS NULL",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )?;
        time::timeout(
            Duration::from_secs(15),
            slow::collect(&self.runtime(), cursor, self.fleet, until),
        )
        .await?
    }
    async fn round(&self) -> Result<()> {
        let runtime = self.runtime();
        let start = Timestamp::now().as_second();
        {
            let s = self.db.borrow();
            coverage::period(&s.db, start, runtime.coverage_interval())?;
            if runtime.instances[0].cloud() && s.get("cursor")?.is_none() {
                s.set(
                    "cursor",
                    &serde_json::json!([
                        start - runtime.scheduler.startup_lookback_seconds,
                        start,
                        null
                    ])
                    .to_string(),
                )?;
            }
            coverage::begin(&s, start)?;
        }
        let result = self.persist_round().await;
        if let Err(e) = &result {
            coverage::failed(&self.db.borrow(), e)?;
        }
        result
    }
    async fn persist_round(&self) -> Result<()> {
        ensure!(self.pressure.get() != Pressure::Critical, "disk critical");
        self.db.borrow().flush()?;
        let b = self.collect().await?;
        self.db.borrow_mut().refresh(&self.runtime());
        let n = self.db.borrow_mut().save(b, self.notify)?;
        println!(
            "[{}] {} new slow events: {n}",
            self.cfg.instances[0].name,
            Timestamp::now()
        );
        Ok(())
    }
    async fn slow_loop(&self) -> Result<()> {
        if self.cfg.instances[0].probe_only() {
            return std::future::pending().await;
        }
        let mut last = None;
        let mut fails = 0;
        loop {
            self.tick(&mut last, false).await;
            let started = std::time::Instant::now();
            let result = self.round().await;
            self.db
                .borrow()
                .set("duration_ms", &started.elapsed().as_millis().to_string())?;
            if let Err(e) = result {
                self.db.borrow().increment("collection_errors", 1)?;
                if fails == 0 {
                    self.db.borrow().increment("gaps", 1)?;
                }
                eprintln!("slow collection failed: {e}");
                fails += 1;
                self.db.borrow().db.execute(
                    "INSERT OR REPLACE INTO ticks VALUES(?,0)",
                    [Timestamp::now().as_second()],
                )?;
                if fails >= 3 {
                    self.db.borrow().failure("error", self.notify)?;
                } else {
                    self.db.borrow().set("error", "retrying")?;
                }
            } else {
                fails = 0;
                self.db.borrow().set("error", "")?;
            }
        }
    }
    async fn probe_once(&self, p: &mut probe::Probe, incident: &mut Incident) -> Result<()> {
        let c = self.cfg.instances[0]
            .mysql
            .as_ref()
            .filter(|c| c.enabled)
            .ok_or_else(|| anyhow::anyhow!("probe disabled"))?;
        let slot = self.fleet.slots.acquire().await?;
        let mut v = p
            .sample(c)
            .await
            .map_err(|_| anyhow::anyhow!("probe unavailable"))?;
        drop(slot);
        let now = Timestamp::now().as_second();

        let first = incident.rank == 0 && !incident.observing;
        let prior = self
            .db
            .borrow()
            .get("probe")?
            .and_then(|v| serde_json::from_str::<Value>(&v).ok());
        if !first
            && prior.as_ref().is_some_and(|p| {
                p["generation"] != v["generation"]
                    || (p["node"].is_string() && v["node"].is_string() && p["node"] != v["node"])
            })
        {
            incident.normal = 0;
            v["incomplete"] = true.into();
            v["generation_changed"] = true.into();
        }
        if !first {
            recovery_phase(&mut v, prior.as_ref());
        }
        if !c.idle_probe {
            incident.idle_open = false;
        }
        if v["history_thread"].is_number() {
            v["history_context"] = crate::evidence::history_context(&v);
        }
        let msg = incident.update(&v, now);
        if !c.idle_probe {
            incident.idle_open = false;
        }
        incident
            .history
            .retain(|row| row["time"].as_i64().is_some_and(|t| now - t <= 300));
        if first && (incident.rank > 0 || incident.observing) {
            v["pre_incident"] = serde_json::to_value(&incident.history)?;
        }
        if incident.history.len() >= 30 {
            incident.history.pop_front();
        }
        incident.history.push_back(serde_json::json!({"time":now,"active":v["active"],"waiting":v["waiting"],"connections":v["connections"]}));
        let mut db = self.db.borrow_mut();
        if !first && incident.rank == 0 && !incident.observing {
            v["recovered"] = true.into();
            v["phase"] = "recovered".into();
        }

        if let Some(topology) = v.get("topology") {
            db.set("topology", &topology.to_string())?;
        }
        if v["active"] != 0
            || msg.is_some()
            || !first
            || v["transactions"][0].is_array()
            || v["query_failed"] == true
        {
            db.snapshot(
                &v,
                msg.as_deref().filter(|_| self.notify),
                &serde_json::to_string(incident)?,
            )?;
        } else {
            db.set("probe", &v.to_string())?;
        }
        if self.cfg.instances[0].probe_only() {
            coverage::period(&db.db, now, self.runtime().coverage_interval())?;
            let valid =
                v["query_failed"] != true && v["truncated"] != true && v["incomplete"] != true;
            db.db.execute(
                "INSERT OR REPLACE INTO ticks VALUES(?,?)",
                rusqlite::params![now, valid],
            )?;
            if valid {
                db.set("last_success", &now.to_string())?;
                db.increment("collections", 1)?;
            } else {
                db.increment("collection_errors", 1)?;
            }
        }
        db.set("probe_time", &now.to_string())?;
        if v["query_failed"] == true {
            db.failure("probe_error", self.notify)?;
        } else {
            db.set("probe_error", "")?;
        }
        Ok(())
    }
    fn lost_probe(&self) -> Result<Incident> {
        let mut state = self.incident()?;
        state.normal = 0;
        self.db
            .borrow()
            .set("incident", &serde_json::to_string(&state)?)?;
        if self.cfg.instances[0].probe_only() {
            self.db.borrow().db.execute(
                "INSERT OR REPLACE INTO ticks VALUES(?,0)",
                [Timestamp::now().as_second()],
            )?;
            self.db.borrow().increment("collection_errors", 1)?;
        }
        self.db.borrow().failure("probe_error", self.notify)?;
        Ok(state)
    }
    async fn probe_loop(&self) -> Result<()> {
        if !self.cfg.instances[0].probes() {
            return std::future::pending().await;
        }
        let mut p = probe::Probe::default();
        let mut incident = self.incident()?;
        let mut last = None;
        loop {
            self.tick(&mut last, true).await;
            if self.pressure.get() == Pressure::Critical {
                incident.normal = 0;
                self.db
                    .borrow()
                    .set("incident", &serde_json::to_string(&incident)?)?;
                continue;
            }
            if self.probe_once(&mut p, &mut incident).await.is_err() {
                // Only the committed state survives failed snapshot writes.
                incident = self.lost_probe()?;
                eprintln!("probe unavailable");
            }
        }
    }
    async fn deliver(&self) -> Result<()> {
        let item = self.db.borrow().next_alert()?;
        if let Some((id, body, n)) = item {
            let mut last = self.fleet.sender.lock().await;
            if let Some(t) = *last {
                time::sleep_until(t + Duration::from_secs(3)).await;
            }
            *last = Some(time::Instant::now());
            drop(last);
            let result = match self.fleet.http() {
                Ok(client) => {
                    cloud::send(client, &self.cfg.feishu, &format!("MW-{id} {body}")).await
                }
                Err(e) => Err(e),
            };
            let cooldown = result
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<cloud::RateLimit>())
                .map(|r| r.0);
            self.db.borrow().delivery(id, n, result.is_ok(), cooldown)?;
            if result.is_err() {
                eprintln!("notification queued for retry");
            }
        }
        Ok(())
    }
    async fn notifications(&self) -> Result<()> {
        if !self.notify {
            return std::future::pending().await;
        }
        loop {
            self.deliver().await?;
            time::sleep(Duration::from_secs(3)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn wall_gap_and_failed_snapshot_recovery() {
        let t = tempfile::tempdir().unwrap();
        let mut cfg = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        cfg.service.data_dir = t.path().join("data");
        cfg.service.log_dir = t.path().join("logs");
        let db = RefCell::new(Store::open(&cfg).unwrap());
        let fleet = Fleet {
            http: Default::default(),
            health: health::Health::default(),
            slots: Semaphore::new(1),
            jobs: Semaphore::new(1),
            writers: Semaphore::new(1),
            sender: Mutex::new(None),
        };
        let app = App {
            cfg: &cfg,

            fleet: &fleet,
            db: &db,
            notify: false,
            pressure: Cell::new(Pressure::Normal),
        };
        let mut last = Some((time::Instant::now(), Timestamp::now().as_second() - 133));
        app.tick(&mut last, false).await;
        let rows = coverage::delays(&db.borrow().db).unwrap();
        assert_eq!(rows[0]["missed"], 3);
        assert_eq!(rows[0]["source"], "slow");
        let mut state = Incident {
            rank: 2,
            normal: 2,
            ..Default::default()
        };
        db.borrow()
            .set("incident", &serde_json::to_string(&state).unwrap())
            .unwrap();
        db.borrow().db.execute_batch("CREATE TRIGGER reject BEFORE INSERT ON export BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap();
        let normal = serde_json::json!({"active":0,"waiting":0});
        assert!(state.update(&normal, 1).is_some());
        assert!(
            db.borrow_mut()
                .snapshot(&normal, None, &serde_json::to_string(&state).unwrap())
                .is_err()
        );
        app.lost_probe().unwrap();
        let mut resumed = app.incident().unwrap();
        assert_eq!((resumed.rank, resumed.normal), (2, 0));
        assert!(resumed.update(&normal, 2).is_none());
    }
    #[test]
    fn uncertain_samples_break_recovery_streak() {
        let mut state = Incident {
            rank: 2,
            ..Default::default()
        };
        let prior = serde_json::json!({"waiting":1});
        let mut busy = serde_json::json!({"waiting":0,"active":4});
        recovery_phase(&mut busy, Some(&prior));
        assert_eq!(busy["mdl_cleared"], true);
        assert_eq!(busy["phase"], "draining");
        let mut normal = serde_json::json!({"waiting":0,"active":0});
        recovery_phase(&mut normal, Some(&busy));
        assert_eq!(normal["phase"], "drained");
        for bad in [
            serde_json::json!({"active":0}),
            serde_json::json!({"active":0,"waiting":1}),
            serde_json::json!({"active":0,"waiting":0,"query_failed":true}),
            serde_json::json!({"active":0,"waiting":0,"data_lock_edges":[[1,2]]}),
        ] {
            assert!(state.update(&normal, 1).is_none());
            assert!(state.update(&normal, 2).is_none());
            assert!(state.update(&bad, 3).is_none());
            assert_eq!(state.normal, 0);
        }
    }
    #[test]
    fn merge_and_recover() {
        let mut s = Incident::default();
        let mut v = serde_json::json!({"active":2,"severity":"Warning","waiting":2,"longest":6});
        assert!(s.update(&v, 1).is_some());
        assert!(s.update(&v, 2).is_none());
        v["severity"] = "Emergency".into();
        assert!(s.update(&v, 3).is_some());
        let normal = serde_json::json!({"active":0,"waiting":0});
        assert!(s.update(&normal, 4).is_none());
        assert!(s.update(&normal, 5).is_none());
        assert!(s.update(&normal, 6).is_some());
        assert!(s.update(&normal, 7).is_none());
    }
}
