use crate::{
    cloud,
    config::{CloudMetrics, Instance},
    store::Store,
};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub fn body(i: &Instance, m: &CloudMetrics, name: &str, end: i64) -> Value {
    let mut dims =
        vec![json!({"Name":if m.cluster{"InstanceId"}else{"instanceid"},"Value":i.instance_id})];
    if let Some(node) = &m.node_id {
        dims.push(json!({"Name":"NodeId","Value":node}));
    }
    let time = |t| Timestamp::from_second(t).unwrap().to_string();
    json!({"Namespace":"QCE/CDB","MetricName":if m.cluster{format!("Cluster{name}")}else{name.to_string()},
 "Period":60,"StartTime":time(end-600),"EndTime":time(end),"Instances":[{"Dimensions":dims}]})
}
fn parse(req: &Value, r: &Value, end: i64) -> Result<BTreeMap<i64, f64>> {
    ensure!(
        r["MetricName"] == req["MetricName"] && r["Period"] == 60,
        "wrong metric or period"
    );
    let points = r["DataPoints"].as_array().context("missing series")?;
    let mut out = BTreeMap::new();
    for series in points {
        let dims = series["Dimensions"]
            .as_array()
            .context("missing dimensions")?;
        for d in req["Instances"][0]["Dimensions"]
            .as_array()
            .context("no request dimensions")?
        {
            ensure!(
                dims.iter().any(|p| p["Name"].as_str().is_some_and(
                    |s| s.eq_ignore_ascii_case(d["Name"].as_str().unwrap_or_default())
                ) && p["Value"] == d["Value"]),
                "wrong instance"
            );
        }
        let times = series["Timestamps"]
            .as_array()
            .context("missing timestamps")?;
        let values = series["Values"].as_array().context("missing values")?;
        ensure!(
            times.len() == values.len() && times.len() <= 12,
            "invalid series"
        );
        for (t, v) in times.iter().zip(values) {
            let t = t.as_i64().context("bad timestamp")?;
            if (end - 600..=end).contains(&t) && !v.is_null() {
                let n = v.as_f64().context("invalid metric")?;
                ensure!(n >= 0. && out.insert(t, n).is_none(), "ambiguous metric");
            }
        }
    }
    Ok(out)
}
pub struct Sample {
    pub name: String,
    pub values: BTreeMap<i64, f64>,
    pub status: &'static str,
}
pub async fn fetch(http: &reqwest::Client, i: &Instance, m: &CloudMetrics) -> Vec<Sample> {
    let end = Timestamp::now().as_second() / 60 * 60;
    let mut result = vec![];
    for name in &m.metrics {
        let req = body(i, m, name, end);
        let response = cloud::request(
            http,
            i,
            "monitor",
            "GetMonitorData",
            "2018-07-24",
            req.to_string(),
        )
        .await;
        let (values, status) = match response {
            Ok(r) => match parse(&req, &r, end) {
                Ok(v) if v.is_empty() => (v, "no_data"),
                Ok(v) if v.last_key_value().is_some_and(|(t, _)| end - t > 180) => (v, "delayed"),
                Ok(v) => (v, "available"),
                Err(_) => (BTreeMap::new(), "invalid_response"),
            },
            Err(e) => (
                BTreeMap::new(),
                match e.to_string().as_str() {
                    "access_denied" => "access_denied",
                    "rate_limited" => "rate_limited",
                    _ => "request_failed",
                },
            ),
        };
        result.push(Sample {
            name: name.clone(),
            values,
            status,
        });
    }
    result
}
pub fn save(s: &Store, samples: &[Sample], now: i64) -> Result<()> {
    let tx = s.db.unchecked_transaction()?;
    let mut states = BTreeMap::new();
    for sample in samples {
        states.insert(
            &sample.name,
            json!({"status":sample.status,"latest":sample.values.keys().next_back()}),
        );
        for (time, value) in &sample.values {
            let changed=tx.execute("INSERT INTO cloud_points(metric,t,value) VALUES(?,?,?) ON CONFLICT(metric,t) DO UPDATE SET value=excluded.value WHERE value<>excluded.value",params![sample.name,time,value])?;
            if changed > 0 {
                tx.execute("UPDATE incidents SET dirty=dirty+1 WHERE started<=?1+300 AND (ended IS NULL OR ended>=?1-60)",[time])?;
            }
        }
    }
    let status = json!({"at":now,"metrics":states}).to_string();
    s.set("monitor", &status)?;
    tx.execute(
        "INSERT OR REPLACE INTO cloud_checks VALUES(?,?)",
        params![now, status],
    )?;
    tx.execute(
        "UPDATE incidents SET dirty=dirty+1 WHERE ended IS NULL OR ended>=?",
        [now - 60],
    )?;
    tx.commit()?;
    Ok(())
}
pub fn evidence(db: &Connection, start: i64, end: i64, enabled: bool) -> Result<Value> {
    let mut series = BTreeMap::<String, Vec<Value>>::new();
    let mut q = db.prepare(
        "SELECT metric,t,value FROM cloud_points WHERE t>=? AND t<=? ORDER BY t DESC LIMIT 5760",
    )?;
    let mut rows = q.query([start - 300, end + 60])?;
    let mut count = 0;
    while let Some(r) = rows.next()? {
        let name = r.get::<_, String>(0)?;
        let t = r.get::<_, i64>(1)?;
        let value = r.get::<_, f64>(2)?;
        series.entry(name).or_default().push(json!([t, value]));
        count += 1;
    }
    for points in series.values_mut() {
        points.reverse();
    }
    let mut checks = Vec::new();
    let mut q =
        db.prepare("SELECT body FROM cloud_checks WHERE t>=? AND t<=? ORDER BY t DESC LIMIT 60")?;
    for row in q.query_map([start - 120, end + 60], |r| r.get::<_, String>(0))? {
        checks.push(serde_json::from_str::<Value>(&row?)?);
    }
    let missing = checks
        .first()
        .and_then(|v| v["metrics"].as_object())
        .into_iter()
        .flat_map(|o| o.keys())
        .filter(|k| !series.contains_key(*k))
        .collect::<Vec<_>>();
    let status = if !series.is_empty() && !missing.is_empty() {
        "partial"
    } else if !series.is_empty() {
        "available"
    } else if !checks.is_empty() {
        "missing_points"
    } else if enabled {
        "not_sampled"
    } else {
        "disabled"
    };
    Ok(
        json!({"status":status,"period":60,"window":[start-300,end+60],"missing_metrics":missing,"series":series,"checks":checks,"truncated":count==5760||checks.len()==60}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dimensions_and_points() {
        let m = CloudMetrics {
            enabled: true,
            cluster: true,
            node_id: Some("n".into()),
            metrics: vec!["Qps".into()],
        };
        let c =
            crate::config::Config::load(std::path::Path::new("config/mysql-watch.example.toml"))
                .unwrap();
        let req = body(&c.instances[0], &m, "Qps", 1200);
        let mut r = json!({"MetricName":"ClusterQps","Period":60,"DataPoints":[{"Dimensions":req["Instances"][0]["Dimensions"],"Timestamps":[540,600,660,720],"Values":[9,0,null,8]}]});
        assert_eq!(
            parse(&req, &r, 1200).unwrap(),
            BTreeMap::from([(600, 0.), (720, 8.)])
        );
        r["DataPoints"][0]["Dimensions"][1]["Value"] = json!("other");
        assert!(parse(&req, &r, 1200).is_err());
    }
}

#[cfg(test)]
mod delayed {
    use super::*;
    #[test]
    fn late_metric_reexports_finished_incident() {
        let temp = tempfile::tempdir().unwrap();
        let mut c =
            crate::config::Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = temp.path().join("state");
        c.service.log_dir = temp.path().join("out");
        let s = Store::open(&c).unwrap();
        let id = crate::archive::frame(&s.db, &json!({"batch":true,"severity":"Critical"}), 1000)
            .unwrap()
            .unwrap();
        let dir = c.service.data_dir.join("incidents").join(&id);
        save(
            &s,
            &[Sample {
                name: "Qps".into(),
                values: BTreeMap::new(),
                status: "access_denied",
            }],
            1000,
        )
        .unwrap();
        crate::archive::export(&c, &s.db).unwrap();
        let read = |path: &str| {
            serde_json::from_slice::<Value>(&std::fs::read(dir.join(path)).unwrap()).unwrap()
        };
        assert_eq!(read("cloud-metrics.json")["status"], "missing_points");
        save(
            &s,
            &[Sample {
                name: "Qps".into(),
                values: BTreeMap::from([(540, 12.), (960, 0.)]),
                status: "delayed",
            }],
            1300,
        )
        .unwrap();
        crate::archive::export(&c, &s.db).unwrap();
        assert_eq!(
            read("cloud-metrics.json")["series"]["Qps"],
            json!([[960, 0.]])
        );
        assert_eq!(
            read("manifest.json")["unavailable"],
            json!(["service_mapping", "statement_history"])
        );
    }
}
