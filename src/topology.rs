use crate::{config::Config, store::Store};
use anyhow::Result;
use jiff::Timestamp;
use serde_json::{Value, json};
use std::collections::BTreeMap;

// Resolve only unambiguous UUIDs seen in this fleet. Read-only alone does not imply replication.
pub fn show(configs: &[Config]) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&snapshot(configs)?)?);
    Ok(())
}
pub fn snapshot(configs: &[Config]) -> Result<Vec<Value>> {
    let now = Timestamp::now().as_second();
    let mut rows = Vec::new();
    let mut nodes = BTreeMap::<String, Vec<String>>::new();
    for c in configs {
        let i = &c.instances[0];
        let mut v = json!({"instance":i.name,"cluster":i.cluster,"status":"disabled"});
        if i.mysql.as_ref().is_some_and(|m| m.enabled && m.topology) {
            v["status"] = json!("unavailable");
            if let Ok(db) = Store::open_existing(c, false)
                && let Ok(raw) = db.query_row("SELECT v FROM state WHERE k='topology'", [], |r| {
                    r.get::<_, String>(0)
                })
            {
                let failed: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM state WHERE k='probe_error' AND v='failed')",
                    [],
                    |r| r.get(0),
                )?;
                if failed {
                    rows.push(v);
                    continue;
                }
                let data: Value = serde_json::from_str(&raw)?;
                let age = now - data["time"].as_i64().unwrap_or_default();
                v["age_seconds"] = json!(age);
                if !(0..=(c.probe.interval_seconds * 3).max(180) as i64).contains(&age) {
                    v["status"] = json!("stale");
                } else if let Some(id) = data["node"].as_str() {
                    nodes.entry(id.into()).or_default().push(i.name.clone());
                    v["status"] = json!("observed");
                    v["read_only"] = data["read_only"].clone();
                    v["channels"] = data["channels"].clone();
                    v["truncated"] = data["truncated"].clone();
                }
            }
        }
        rows.push(v);
    }
    for v in &mut rows {
        if let Some(channels) = v["channels"].as_array_mut() {
            for ch in channels {
                let resolved = ch["source"]
                    .as_str()
                    .and_then(|s| nodes.get(s))
                    .filter(|n| n.len() == 1)
                    .map(|n| n[0].clone());
                ch["source"] = json!(resolved);
            }
        }
    }
    Ok(rows)
}

#[test]
fn switching_source_obeys_scope_and_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::load(std::path::Path::new("config/direct.example.toml")).unwrap();
    cfg.service.data_dir = dir.path().join("db");
    cfg.service.log_dir = dir.path().join("logs");
    let nodes = cfg.split().unwrap();
    let a = Store::open(&nodes[0]).unwrap();
    let b = Store::open(&nodes[1]).unwrap();
    let sample = |node: &str, source: &str| {
        json!({"node":node,"time":Timestamp::now().as_second(),"channels":[{"source":source,"receiver":"ON","applier":null}]}).to_string()
    };
    a.set("topology", &sample("one", "")).unwrap();
    b.set("topology", &sample("two", "one")).unwrap();
    let source = |configs: &[Config]| {
        snapshot(configs).unwrap().last().unwrap()["channels"][0]["source"].clone()
    };
    assert_eq!(source(&nodes), "orders-a");
    assert!(source(&nodes[1..]).is_null());
    b.set("topology", &sample("two", "three")).unwrap();
    assert!(source(&nodes).is_null());
    a.set("topology", &sample("three", "")).unwrap();
    assert_eq!(source(&nodes), "orders-a");
    b.set("topology", &sample("three", "three")).unwrap();
    assert!(source(&nodes).is_null());
}
