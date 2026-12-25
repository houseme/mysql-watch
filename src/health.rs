use crate::{
    config::{Config, Mode},
    store::Store,
};
use anyhow::Result;
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use jiff::Timestamp;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write,
    net::SocketAddr,
    sync::{Arc, RwLock},
};

#[derive(Default, Clone)]
pub struct Health(Arc<RwLock<BTreeMap<String, Value>>>);
impl Health {
    pub fn register(&self, c: &Config) {
        self.0
            .write()
            .unwrap()
            .insert(c.instances[0].name.clone(), json!({"ready":false}));
    }
    pub fn update(&self, c: &Config, s: &Store) -> Result<()> {
        let now = Timestamp::now().as_second();
        let number =
            |k| -> Result<i64> { Ok(s.get(k)?.and_then(|s| s.parse().ok()).unwrap_or_default()) };
        let probe: Value = serde_json::from_str(s.get("probe")?.as_deref().unwrap_or("{}"))?;
        let card = &c.instances[0];
        let monitor: Value = serde_json::from_str(s.get("monitor")?.as_deref().unwrap_or("{}"))?;
        let last = number("last_success")?;
        let disk = s.get("disk")?;
        let backlog =
            s.db.query_row("SELECT count(*) FROM alerts", [], |r| r.get::<_, i64>(0))?;
        let circuit = s.get("probe_error")?.as_deref() == Some("failed");
        let active = card.probes();
        let probe_age = now - number("probe_time")?;
        let blocked = c.feishu.enabled && number("delivery_blocked")? == 1;
        let storage_failed =
            c.storage.remote.is_some() && s.get("storage_sync")?.as_deref() == Some("failed");
        let ready = !storage_failed
            && !blocked
            && last > 0
            && now >= last
            && backlog < 10000
            && now - last <= 3 * c.coverage_interval() as i64
            && s.get("error")?.as_deref() != Some("failed")
            && disk.as_deref() != Some("Critical")
            && s.get("maintenance")?.as_deref() != Some("failed")
            && (!active
                || (!circuit && (0..=3 * c.probe.interval_seconds as i64).contains(&probe_age)));
        let visible =
            active && !circuit && (0..=3 * c.probe.interval_seconds as i64).contains(&probe_age);
        let remote = crate::backend::stats(&s.db)?;
        let signals = json!({"storage_last_success_timestamp":remote["success"].as_str().and_then(|s|s.parse::<i64>().ok()),"outbox_records":remote["items"],"outbox_bytes":remote["bytes"],"outbox_oldest_seconds":remote["oldest_seconds"],"sqlite_write_ms":number("write_ms")?,"flush_ms":number("flush_ms")?,"skipped_total":number("skipped")?,"probe_lag_ms":number("probe_lag_ms")?,"slow_lag_ms":number("slow_lag_ms")?,"collection_total":number("collections")?,"collection_errors_total":number("collection_errors")?,
 "collection_duration_seconds":number("duration_ms")? as f64/1000.,
 "collection_lag_seconds":if last==0{-1}else{now-last},"slow_queries_total":number("slow_total")?,
 "notification_cooldown_seconds":(number("notify_after")?-now).max(0),"delivery_blocked":i32::from(blocked),"pending_notifications":backlog,"notification_failures_total":number("notify_errors")?,
 "circuit_open":i32::from(circuit&&active),"running_queries":if visible{probe["active"].as_u64()}else{None},
 "lock_waits":if visible{probe["waiting"].as_u64()}else{None},
 "blocked_connections":if visible{probe["data_lock_edges"].as_array().map(|edges|edges.iter().filter_map(|e|e[0].as_u64()).collect::<std::collections::BTreeSet<_>>().len())}else{None},
 "storage_failed":i32::from(storage_failed),"storage_bytes":number("storage_bytes")?,"collection_gaps_total":number("gaps")?});
        let metrics_enabled = card.cloud_metrics.as_ref().is_some_and(|m| m.enabled);
        let mode = match card.mode {
            Mode::CloudOnly => "cloud-only",
            Mode::File => "file",
            Mode::Hybrid => "hybrid",
            Mode::Direct => "direct",
        };
        let data = json!({"remote":remote,"ready":ready,"time":now,"mode":mode,"disk":disk,"signals":signals,
 "monitor":if metrics_enabled{monitor}else{Value::Null},
 "history_status":if visible{probe["history_status"].clone()}else{Value::Null},
 "service_mapping":if visible{probe["service_mapping"]["status"].clone()}else{Value::Null}});
        self.0.write().unwrap().insert(card.name.clone(), data);
        Ok(())
    }
}
async fn ready(State(h): State<Health>) -> (StatusCode, Json<Value>) {
    let mut entries = h.0.read().unwrap().clone();
    let now = Timestamp::now().as_second();
    for entry in entries.values_mut() {
        let fresh = entry["time"]
            .as_i64()
            .is_some_and(|ts| (0..=20).contains(&(now - ts)));
        if !fresh {
            *entry = json!({"ready":false,"stale":true,"time":entry["time"]});
        }
    }
    let ok = !entries.is_empty() && entries.values().all(|v| v["ready"] == true);
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(json!({"ready":ok,"instances":entries})),
    )
}
async fn metrics(State(h): State<Health>) -> String {
    let mut text = String::new();
    for (name, v) in h.0.read().unwrap().iter() {
        let fresh = v["time"]
            .as_i64()
            .is_some_and(|t| (0..=20).contains(&(Timestamp::now().as_second() - t)));
        writeln!(
            text,
            "mysql_watch_ready{{instance=\"{name}\"}} {}",
            u8::from(fresh && v["ready"] == true)
        )
        .unwrap();
        if !fresh {
            continue;
        }
        if let Some(entries) = v["signals"].as_object() {
            for (k, value) in entries {
                if value.is_number() {
                    writeln!(text, "mysql_watch_{k}{{instance=\"{name}\"}} {value}").unwrap();
                }
            }
        }
    }
    text
}
pub async fn serve(address: Option<SocketAddr>, h: Health) -> Result<()> {
    let Some(address) = address else {
        return std::future::pending().await;
    };
    let listener = tokio::net::TcpListener::bind(address).await?;
    let router = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/readyz", get(ready))
        .route("/metrics", get(metrics))
        .with_state(h);
    axum::serve(listener, router).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cache_staleness_is_not_a_healthy_signal() {
        let h = Health::default();
        h.0.write().unwrap().insert(
            "a".to_owned(),
            json!({"ready":true,"time":1,"signals":{"slow_queries_total":9}}),
        );
        let data = metrics(State(h.clone())).await;
        assert!(data.contains("mysql_watch_ready{instance=\"a\"} 0"));
        assert!(!data.contains("slow_queries_total"));
        let (status, Json(report)) = ready(State(h)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(report["instances"]["a"]["ready"], false);
        assert_eq!(report["instances"]["a"]["stale"], true);
        assert!(report["instances"]["a"]["signals"].is_null());
    }
}
