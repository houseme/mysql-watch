use crate::{config::Config, storage::atomic};
use anyhow::{Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
};

pub const FILES: &[&str] = &[
    "summary.md",
    "cloud-metrics.json",
    "affected-services.json",
    "statement-history.jsonl",
    "manifest.json",
    "timeline.jsonl",
    "pre-incident.jsonl",
    "processlist.jsonl",
    "statements.jsonl",
    "metadata-locks.jsonl",
    "data-lock-waits.jsonl",
    "transactions.jsonl",
    "idle-transactions.jsonl",
    "affected-tables.json",
    "recovery.jsonl",
    "blocking-tree.txt",
    "blocking-graph.json",
    "evidence-levels.json",
    "ddl-candidates.jsonl",
];
pub fn valid(id: &str) -> bool {
    id.starts_with("MW-")
        && id.len() < 96
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn resolve_id(db: &Connection, id: &str) -> Result<String> {
    if let Some(alert) = id
        .strip_prefix("MW-")
        .and_then(|digits| digits.parse::<u64>().ok())
        .and_then(|n| i64::try_from(n).ok())
        && let Some(incident) = db
            .query_row(
                "SELECT incident FROM incident_delivery WHERE alert=?",
                [alert],
                |r| r.get::<_, String>(0),
            )
            .optional()?
    {
        return Ok(incident);
    }
    Ok(id.to_owned())
}
fn active(db: &Connection) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT id FROM incidents WHERE ended IS NULL ORDER BY started DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
}
pub fn lost(db: &Connection) -> Result<()> {
    if let Some(id) = active(db)? {
        let t = Timestamp::now().as_second();
        db.execute(
            "INSERT INTO frames(incident,t,body) VALUES(?,?,?)",
            params![id, t, r#"{"visibility_lost":true,"incomplete":true}"#],
        )?;
        db.execute("UPDATE incidents SET dirty=dirty+1 WHERE id=?", [id])?;
    }
    Ok(())
}
pub fn frame(db: &Connection, v: &Value, t: i64) -> Result<Option<String>> {
    let mut closed = v["recovered"] == true;
    let id = match active(db)? {
        Some(id) => id,
        _ if matches!(
            v["severity"].as_str(),
            Some("Warning" | "Critical" | "Emergency")
        ) || v["waiting"].as_u64().unwrap_or(0) > 0 =>
        {
            closed |= v["batch"] == true;
            let id = format!("MW-{}-{}", t, Timestamp::now().as_microsecond());
            db.execute(
                "INSERT INTO incidents(id,started) VALUES(?,?)",
                params![id, t],
            )?;
            id
        }
        _ => return Ok(None),
    };
    db.execute(
        "INSERT INTO frames(incident,t,body) VALUES(?,?,?)",
        params![id, t, v.to_string()],
    )?;
    db.execute(
        "UPDATE incidents SET dirty=dirty+1,ended=? WHERE id=?",
        params![closed.then_some(t), id],
    )?;
    Ok(Some(id))
}

pub fn export(c: &Config, db: &Connection) -> Result<()> {
    let mut q = db.prepare(
        "SELECT id,started,ended,(SELECT max(seq) FROM frames WHERE incident=id),dirty FROM incidents WHERE dirty>0 ORDER BY started LIMIT 20",
    )?;
    let pending = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(q);
    for (id, started, ended, through, revision) in pending {
        ensure!(valid(&id), "invalid archive id");
        let root = c.service.data_dir.join("incidents");
        let dir = root.join(&id);
        ensure!(
            !root.is_symlink() && !dir.is_symlink(),
            "invalid archive path"
        );
        fs::create_dir_all(&dir)?;
        let mut files = BTreeMap::new();
        for &name in FILES.iter().filter(|s| {
            s.ends_with(".jsonl") || **s == "blocking-tree.txt" || **s == "blocking-graph.json"
        }) {
            files.insert(name, tempfile::NamedTempFile::new_in(&dir)?);
        }
        write!(files.get_mut("blocking-graph.json").unwrap(), "[")?;
        let mut service_counts = BTreeMap::<String, u64>::new();
        let mut service_events = BTreeMap::<String, u64>::new();
        let mut service_states = BTreeSet::new();
        let mut history_states = BTreeSet::new();
        let mut history_rows = 0;
        let mut last = started;
        let mut seq = 0;
        let mut frames = 0;
        let mut peak = 0;
        let mut longest = 0;
        let mut gaps = 0;
        let mut truncated = 0;
        let mut tables = BTreeSet::new();
        let mut kinds = BTreeSet::new();
        let mut max_ms = 0f64;
        let mut entries = 0;
        let mut stmt =
            db.prepare("SELECT seq,t,body FROM frames WHERE incident=? AND seq<=? ORDER BY seq")?;
        let mut rows = stmt.query(params![id, through])?;
        while let Some(r) = rows.next()? {
            seq = r.get::<_, i64>(0)?;
            last = r.get(1)?;
            let v: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
            peak = peak.max(v["active"].as_u64().unwrap_or(0));
            longest = longest.max(v["longest"].as_u64().unwrap_or(0));
            gaps += usize::from(v["incomplete"] == true);
            truncated += usize::from(v["truncated"] == true);
            let mut line = |name: &str, item: Value| -> Result<()> {
                writeln!(
                    files.get_mut(name).unwrap(),
                    "{}",
                    json!({"at":last,"data":item})
                )?;
                Ok(())
            };
            line("timeline.jsonl", v.clone())?;
            if let Some(status) = v["history_status"].as_str() {
                history_states.insert(status.to_owned());
            }
            if let Some(status) = v["service_mapping"]["status"].as_str() {
                service_states.insert(status.to_owned());
            }
            if let Some(counts) = v["service_mapping"]["counts"].as_object() {
                for (name, n) in counts {
                    let value = service_counts.entry(name.clone()).or_default();
                    *value = (*value).max(n.as_u64().unwrap_or_default());
                }
            }
            if let Some(records) = v["statement_history"].as_array() {
                for event in records {
                    let mut item = event.clone();
                    if item.is_object() {
                        item["instance"] = json!(c.instances[0].name);
                        item["frame"] = json!(seq);
                        item["context"] = v["history_context"].clone();
                    }
                    line("statement-history.jsonl", item)?;
                    history_rows += 1;
                }
            }
            for (k, file) in [
                ("pre_incident", "pre-incident.jsonl"),
                ("connections", "processlist.jsonl"),
                ("data_lock_edges", "data-lock-waits.jsonl"),
                ("transactions", "transactions.jsonl"),
                ("statements", "statements.jsonl"),
            ] {
                if let Some(items) = v[k].as_array() {
                    for item in items {
                        line(file, item.clone())?;
                        if k == "transactions" && item[2] == 1 {
                            line("idle-transactions.jsonl", item.clone())?;
                        }
                        if k == "statements" {
                            entries += 1;
                            if let Some(label) = item["service"].as_str() {
                                *service_events.entry(label.to_string()).or_default() += 1;
                            }
                            max_ms = max_ms.max(item["query_time_ms"].as_f64().unwrap_or(0.));
                            if kinds.len() < 20 {
                                kinds.insert(crate::history::kind(item));
                            }
                        }
                    }
                }
            }
            for k in ["pending", "granted"] {
                if let Some(locks) = v[k].as_array() {
                    for lock in locks {
                        line("metadata-locks.jsonl", json!({"status":k,"lock":lock}))?;
                        if k == "pending" && lock["mode"] == "EXCLUSIVE" {
                            line("ddl-candidates.jsonl", lock.clone())?;
                        }
                        if tables.len() < 100 {
                            tables.insert(format!(
                                "{}.{}",
                                lock["schema"].as_str().unwrap_or("?"),
                                lock["table"].as_str().unwrap_or("?")
                            ));
                        }
                    }
                }
            }
            if let Some(objects) = v["graph"]["data_objects"].as_array() {
                for obj in objects {
                    if let (Some(db), Some(table)) = (obj["schema"].as_str(), obj["table"].as_str())
                        && tables.len() < 100
                    {
                        tables.insert(format!("{db}.{table}"));
                    }
                }
            }
            if v["active"] == 0 || v["visibility_lost"] == true || v["phase"].is_string() {
                line("recovery.jsonl", v.clone())?;
            }
            if frames > 0 {
                write!(files.get_mut("blocking-graph.json").unwrap(), ",")?;
            }
            write!(
                files.get_mut("blocking-graph.json").unwrap(),
                "{}",
                json!({"at":last,"graph":v["graph"]})
            )?;
            let tree = files.get_mut("blocking-tree.txt").unwrap();
            writeln!(
                tree,
                "{last}  candidate roots: {}  cycles: {}",
                v["graph"]["candidate_roots"], v["graph"]["cycles"]
            )?;
            if let Some(edges) = v["graph"]["mdl_candidates"].as_array() {
                for e in edges {
                    writeln!(
                        tree,
                        "  {} -> {} [MDL candidate {}.{}]",
                        e["waiter"], e["holder"], e["schema"], e["table"]
                    )?;
                }
            }
            if let Some(edges) = v["graph"]["queue_hypotheses"].as_array() {
                for e in edges {
                    writeln!(
                        tree,
                        "  {} -> {} [queue hypothesis {}.{}]",
                        e["waiter"], e["prior_request"], e["schema"], e["table"]
                    )?;
                }
            }
            if let Some(edges) = v["data_lock_edges"].as_array() {
                for e in edges {
                    writeln!(tree, "  {} -> {} [InnoDB]", e[0], e[1])?;
                }
            }
            frames += 1;
        }
        drop(rows);
        drop(stmt);
        write!(files.get_mut("blocking-graph.json").unwrap(), "]")?;
        for (name, temp) in files {
            temp.as_file().sync_all()?;
            temp.persist(dir.join(name))?;
        }
        let inst = &c.instances[0];
        let mysql = inst.mysql.as_ref().filter(|m| m.enabled);
        let cloud = crate::monitor::evidence(
            db,
            started,
            last,
            inst.cloud_metrics.as_ref().is_some_and(|m| m.enabled),
        )?;
        if history_states.is_empty() {
            history_states.insert(
                if mysql.is_some_and(|m| m.statement_history) {
                    "not_sampled"
                } else {
                    "disabled"
                }
                .into(),
            );
        }
        if !service_events.is_empty() {
            service_states.insert("slow_log_match".into());
        }
        if service_states.is_empty() {
            service_states.insert(
                if !inst.services.is_empty() {
                    "not_sampled"
                } else {
                    "disabled"
                }
                .into(),
            );
        }
        let mut missing = Vec::new();
        if service_counts.is_empty() && service_events.is_empty() {
            missing.push("service_mapping");
        }
        if history_rows == 0 {
            missing.push("statement_history");
        }
        if cloud["series"].as_object().is_none_or(|o| o.is_empty()) {
            missing.push("cloud_metrics");
        }
        atomic(
            &dir.join("affected-services.json"),
            &serde_json::to_vec_pretty(
                &json!({"slow_events":service_events,"peak_connections":service_counts,"states":service_states}),
            )?,
        )?;
        atomic(
            &dir.join("cloud-metrics.json"),
            &serde_json::to_vec_pretty(&cloud)?,
        )?;
        let manifest = json!({"id":id,"instance":c.instances[0].name,"started":started,"last":last,"ended":ended,"frames":frames,"seq":seq,"incomplete":gaps,"truncated":truncated,"peak_active":peak,"max_mdl_seconds":longest,"statements":entries,"max_query_ms":max_ms,"tables":tables,"groups":kinds,"root":"unknown","unavailable":missing,"history_rows":history_rows,"history_states":history_states,"service_states":service_states,"service_events":service_events,"services":service_counts,"cloud_status":cloud["status"],"files":FILES});
        atomic(
            &dir.join("affected-tables.json"),
            &serde_json::to_vec(&tables)?,
        )?;
        atomic(
            &dir.join("evidence-levels.json"),
            br#"{"granted":"L2","mdl_candidates":"L3","data_edges":"L4","queue_hypotheses":"unconfirmed","root":"unknown"}"#,
        )?;
        let summary = format!(
            "# {id}\n\n实例 {}，首次采集 {started}，最后采集 {last}，结束时间 {}（Unix 秒）。\n\n共 {frames} 个样本，活跃连接峰值 {peak}，最长 MDL 状态 {longest} 秒。慢日志 {entries} 条，最长 {max_ms:.2} ms。\n\n涉及对象 {}。语句分组 {}。\n\n有 {gaps} 个不完整样本、{truncated} 个截断样本。数据锁边由引擎提供，MDL 边仅为候选，根因未确认。慢日志批次结束不表示业务恢复。详见 timeline.jsonl。\n",
            c.instances[0].name, manifest["ended"], manifest["tables"], manifest["groups"]
        );
        let summary = format!(
            "{summary}\n服务连接峰值 {}。历史语句样本 {history_rows} 条，采集状态 {}。云监控 {}，按事故观测时间关联，详见 cloud-metrics.json。缺失项 {}。\n",
            manifest["services"],
            manifest["history_states"],
            manifest["cloud_status"],
            manifest["unavailable"]
        );
        atomic(&dir.join("summary.md"), summary.as_bytes())?;
        atomic(
            &dir.join("manifest.json"),
            &serde_json::to_vec_pretty(&manifest)?,
        )?;
        acknowledge(db, &id, revision, seq)?;
    }
    Ok(())
}

// Late cloud points can change evidence without appending a frame.
fn acknowledge(db: &Connection, id: &str, revision: i64, seq: i64) -> Result<()> {
    db.execute("UPDATE incidents SET dirty=0 WHERE id=?1 AND dirty=?2 AND (SELECT max(seq) FROM frames WHERE incident=?1)=?3",params![id,revision,seq])?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_export_cannot_ack_late_metric() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = tmp.path().join("data");
        c.service.log_dir = tmp.path().join("logs");
        let s = crate::store::Store::open(&c).unwrap();
        let id = frame(&s.db, &json!({"severity":"Critical","batch":true}), 1000)
            .unwrap()
            .unwrap();
        let revision = || {
            s.db.query_row("SELECT dirty FROM incidents WHERE id=?", [&id], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        let prior = revision();
        crate::monitor::save(
            &s,
            &[crate::monitor::Sample {
                name: "Qps".into(),
                status: "available",
                values: BTreeMap::from([(960, 9.)]),
            }],
            1200,
        )
        .unwrap();
        acknowledge(&s.db, &id, prior, 1).unwrap();
        assert!(revision() > 0);
        export(&c, &s.db).unwrap();
        assert_eq!(revision(), 0);
    }
    #[test]
    fn retain_active_and_recover_across_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = tmp.path().join("state");
        c.service.log_dir = tmp.path().join("logs");
        let mut store = crate::store::Store::open(&c).unwrap();
        let v = json!({"active":2,"waiting":2,"severity":"Critical","longest":32,
 "pre_incident":[{"time":1}],"transactions":[[1,34,1]],"connections":[[2,32]],"data_lock_edges":[[2,1]]});
        store.snapshot(&v, None, "{}").unwrap();
        let id = active(&store.db).unwrap().unwrap();
        store.failure("probe_error", false).unwrap();
        export(&c, &store.db).unwrap();
        let dir = c.service.data_dir.join("incidents").join(&id);
        assert!(FILES.iter().all(|f| dir.join(f).exists()));
        drop(store);
        let mut store = crate::store::Store::open(&c).unwrap();
        assert_eq!(active(&store.db).unwrap(), Some(id.clone()));
        store
            .snapshot(&json!({"active":0,"recovered":true}), None, "{}")
            .unwrap();
        export(&c, &store.db).unwrap();
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["frames"], 3);
        assert_eq!(manifest["incomplete"], 1);
        assert!(manifest["ended"].is_number());
        store
            .db
            .execute("UPDATE incidents SET ended=0", [])
            .unwrap();
        crate::storage::maintain(&c, &store.db, true).unwrap();
        assert!(dir.exists());
        crate::storage::maintain(&c, &store.db, false).unwrap();
        assert!(!dir.exists());
    }
}
