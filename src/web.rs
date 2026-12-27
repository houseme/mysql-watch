use crate::{access, config::Config, store::Store, topology};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

struct Ui {
    configs: Vec<Config>,
    slots: Arc<Semaphore>,
}
type Reply = std::result::Result<Json<Value>, StatusCode>;

fn slow_rows(
    db: &rusqlite::Connection,
    start: i64,
    end: i64,
    before: (i64, i64),
) -> Result<Vec<Value>> {
    let mut q=db.prepare("SELECT t,ms,kind,json_extract(body,'$.rows_examined'),json_extract(body,'$.lock_time_ms'),rowid FROM history WHERE t BETWEEN ?1 AND ?2 AND (t,rowid)<(?3,?4) ORDER BY t DESC,rowid DESC LIMIT 100")?;
    Ok(
        q.query_map(params![start, end.min(before.0), before.0, before.1], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, Option<f64>>(4)?,
                r.get::<_, i64>(5)?.to_string()
            ]))
        })?
        .collect::<rusqlite::Result<_>>()?,
    )
}
fn data(c: &Config, seconds: i64) -> Result<Value> {
    window(c, seconds, Timestamp::now().as_second())
}
pub(crate) fn window(c: &Config, seconds: i64, end: i64) -> Result<Value> {
    let base_interval = c.coverage_interval();
    let mut runtime = c.clone();
    if let Ok(v) = access::effective(c) {
        v.apply(&mut runtime);
    }
    let c = &runtime;
    let mut db = Store::open_existing(c, false)?;
    db.busy_timeout(Duration::from_millis(200))?;
    let tx = db.transaction()?;
    let now = Timestamp::now().as_second();
    let start = end + 1 - seconds;
    let width = seconds / 24;
    let mut buckets = vec![0i64; 24];
    let mut stmt =
        tx.prepare("SELECT (t-?1)/?3,count(*) FROM history WHERE t BETWEEN ?1 AND ?2 GROUP BY 1")?;
    for pair in stmt.query_map([start, end, width], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (i, n) = pair?;
        buckets[i as usize] = n;
    }
    let (max, avg): (Option<f64>, Option<f64>) = tx.query_row(
        "SELECT max(ms),avg(ms) FROM history WHERE t BETWEEN ? AND ?",
        [start, end],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let slow = slow_rows(&tx, start, end, (i64::MAX, i64::MAX))?;
    let mut stmt=tx.prepare("SELECT id,started,ended,dirty FROM incidents WHERE started<=?2 AND (ended IS NULL OR ended>=?1) ORDER BY started DESC LIMIT 50")?;
    let incidents = stmt
        .query_map([start, end], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, bool>(3)?
            ]))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let state = |key: &str| {
        tx.query_row("SELECT v FROM state WHERE k=?", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()
    };
    let stamp = |key: &str| -> Result<Option<i64>> { Ok(state(key)?.and_then(|v| v.parse().ok())) };
    let recent = |t: Option<i64>, interval: u64| {
        t.is_some_and(|ts| (0..=3 * interval as i64).contains(&now.saturating_sub(ts)))
    };
    let i = &c.instances[0];
    let last = stamp("last_success")?;
    let probe_time = stamp("probe_time")?;
    let visible = i.probes()
        && recent(probe_time, c.probe.interval_seconds)
        && state("probe_error")?.as_deref() != Some("failed");
    let probe: Value = if visible {
        serde_json::from_str(state("probe")?.as_deref().unwrap_or("{}"))?
    } else {
        Value::Null
    };
    let remote = crate::backend::stats(&tx)?;
    let coverage = crate::coverage::slots(&tx, start, end + 1, base_interval)?;
    let gaps = crate::coverage::gaps(&tx)?;
    let pending: i64 = tx.query_row("SELECT count(*) FROM alerts", [], |r| r.get(0))?;
    let mut q=tx.prepare("SELECT period,substr(conclusion,1,2048) FROM analysis_results ORDER BY start_utc DESC LIMIT 48")?;
    let reports = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let current = recent(last, c.coverage_interval())
        && (!i.probes() || visible)
        && state("error")?.unwrap_or_default().is_empty()
        && state("maintenance")?.as_deref() != Some("failed")
        && state("disk")?.as_deref() != Some("Critical");
    Ok(
        json!({"end":end,"backend":format!("{:?}",c.storage.backend),"disk":state("disk")?,"cooldown":stamp("notify_after")?.map(|t|(t-now).max(0)),"write_ms":stamp("write_ms")?,"flush_ms":stamp("flush_ms")?,"skipped":stamp("skipped")?,"delays":crate::coverage::delays(&tx)?,"remote":remote,"coverage":coverage,"gaps":gaps,"now":now,"start":start,"last":last,"current":current,"pending":pending,"blocked":c.feishu.enabled&&state("delivery_blocked")?.as_deref()==Some("1"),
 "probe_time":probe_time,"probes":i.probes(),"logs":!i.probe_only(),"waiting":probe["waiting"],"active":probe["active"],"edges":probe["data_lock_edges"],"tables":probe["tables"],"incomplete":probe["incomplete"]==true||probe["truncated"]==true,
 "reports":reports,"max":max,"avg":avg,"buckets":buckets,"slow":slow,"incidents":incidents}),
    )
}
fn timeline(c: &Config, id: &str, before: i64) -> Result<Value> {
    let db = Store::open_existing(c, false)?;
    db.busy_timeout(Duration::from_millis(200))?;
    let resolved = crate::archive::resolve_id(&db, id)?;
    let id = resolved.as_str();
    let mut q = db.prepare(
        "SELECT t,body,seq FROM frames WHERE incident=? AND seq<? ORDER BY seq DESC LIMIT 100",
    )?;
    let mut rows = q.query(params![id, before])?;
    let mut out = vec![];
    let delivery=db.prepare("SELECT alert,queued,confirmed,retries FROM incident_delivery WHERE incident=? ORDER BY alert DESC LIMIT 50")?.query_map([id],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"queued":r.get::<_,i64>(1)?,"confirmed":r.get::<_,Option<i64>>(2)?,"retries":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    while let Some(r) = rows.next()? {
        let v: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
        out.push(json!({"seq":r.get::<_,i64>(2)?,"at":r.get::<_,i64>(0)?,"severity":v["severity"],"active":v["active"],"waiting":v["waiting"],"longest":v["longest"],"lost":v["visibility_lost"],"recovered":v["recovered"],"batch":v["batch"],"statements":v["statements"].as_array().map(Vec::len),"graph":v["graph"],"tables":v["tables"],"history_context":v["history_context"],"history_status":v["history_status"],"generation":v["generation"],"generation_changed":v["generation_changed"],"query_failed":v["query_failed"],"transaction_status":v["transaction_status"],"truncated":v["truncated"],"phase":v["phase"],"mdl_cleared":v["mdl_cleared"],"roots":v["graph"]["candidate_roots"],"edges":v["data_lock_edges"],"incomplete":v["incomplete"]==true||v["truncated"]==true}));
    }
    if let Some(first) = out.first_mut() {
        first["incident"] = json!(id);
        first["delivery"] = json!(delivery);
    }
    Ok(json!(out))
}
async fn read(
    ui: Arc<Ui>,
    work: impl FnOnce(&[Config]) -> Result<Value> + Send + 'static,
) -> Reply {
    let slot = ui
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        work(&ui.configs)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map(Json)
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}
async fn snapshot(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path((idx, secs)): Path<(usize, i64)>,
) -> Reply {
    if idx >= ui.configs.len() || !matches!(secs, 3600 | 86400 | 604800) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !p.allows(&ui.configs[idx]) {
        return Err(StatusCode::FORBIDDEN);
    }
    read(ui, move |c| data(&c[idx], secs)).await
}
async fn day(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path((idx, date)): Path<(usize, String)>,
) -> Reply {
    let c = ui.configs.get(idx).ok_or(StatusCode::BAD_REQUEST)?;
    if !p.allows(c) {
        return Err(StatusCode::FORBIDDEN);
    }
    let (_, end) = crate::history::bounds(date.parse().map_err(|_| StatusCode::BAD_REQUEST)?)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if end > Timestamp::now().as_second() {
        return Err(StatusCode::BAD_REQUEST);
    }
    read(ui, move |c| window(&c[idx], 86400, end - 1)).await
}
async fn older_slow(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path((idx, start, end, t, id)): Path<(usize, i64, i64, i64, i64)>,
) -> Reply {
    let c = ui.configs.get(idx).ok_or(StatusCode::BAD_REQUEST)?;
    if !p.allows(c) {
        return Err(StatusCode::FORBIDDEN);
    }
    if !matches!(end.checked_sub(start), Some(3599 | 86399 | 604799))
        || !(start..=end).contains(&t)
        || id <= 0
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    read(ui, move |c| {
        Ok(json!(slow_rows(
            &Store::open_existing(&c[idx], false)?,
            start,
            end,
            (t, id)
        )?))
    })
    .await
}
async fn frames(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path((idx, id)): Path<(usize, String)>,
) -> Reply {
    if idx >= ui.configs.len() || !crate::archive::valid(&id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !p.allows(&ui.configs[idx]) {
        return Err(StatusCode::FORBIDDEN);
    }
    read(ui, move |c| timeline(&c[idx], &id, i64::MAX)).await
}
async fn earlier(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path((idx, id, before)): Path<(usize, String, i64)>,
) -> Reply {
    if idx >= ui.configs.len() || !crate::archive::valid(&id) || before <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !p.allows(&ui.configs[idx]) {
        return Err(StatusCode::FORBIDDEN);
    }
    read(ui, move |c| timeline(&c[idx], &id, before)).await
}
fn brief(c: &Config) -> Result<Value> {
    let db = Store::open_existing(c, false)?;
    db.busy_timeout(Duration::from_millis(50))?;
    let (last, probe, alerts, open, failed): (Option<i64>, Option<i64>, i64, bool, bool) = db
        .query_row(
            "SELECT (SELECT CAST(v AS INTEGER) FROM state WHERE k='last_success'),
                (SELECT CAST(v AS INTEGER) FROM state WHERE k='probe_time'),
                (SELECT count(*) FROM alerts),
                EXISTS(SELECT 1 FROM incidents WHERE ended IS NULL),
                EXISTS(SELECT 1 FROM state WHERE
                  (k IN ('error','maintenance') AND v='failed')
                  OR (?1 AND k='probe_error' AND v='failed')
                  OR (?2 AND k='storage_sync' AND v='failed')
                  OR (k='disk' AND v='Critical')
                  OR (?3 AND k='delivery_blocked' AND v='1'))",
            params![
                c.instances[0].probes(),
                c.storage.remote.is_some(),
                c.feishu.enabled
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let mut effective = c.clone();
    if let Ok(s) = access::effective(c) {
        s.apply(&mut effective);
    }
    let now = Timestamp::now().as_second();
    let fresh = last.is_some_and(|t| {
        (0..=3 * effective.coverage_interval() as i64).contains(&now.saturating_sub(t))
    }) && (!c.instances[0].probes()
        || probe.is_some_and(|t| {
            (0..=3 * effective.probe.interval_seconds as i64).contains(&now.saturating_sub(t))
        }));
    Ok(json!({"last":last,"alerts":alerts,"open":open,"fresh":fresh,"failed":failed}))
}
async fn reviews(
    Extension(p): Extension<access::Principal>,
    State(ui): State<Arc<Ui>>,
    Path(idx): Path<usize>,
) -> Reply {
    let cfg = ui.configs.get(idx).ok_or(StatusCode::NOT_FOUND)?;
    if !matches!(p.role.as_str(), "admin" | "operator") || !p.allows(cfg) {
        return Err(StatusCode::FORBIDDEN);
    }
    read(ui, move |c| {
        let rows = crate::analysis::reviews(&Store::open_existing(&c[idx], false)?)?;
        Ok(Value::Array(
            rows.iter()
                .map(|v| serde_json::from_str(v))
                .collect::<serde_json::Result<_>>()?,
        ))
    })
    .await
}
async fn nodes(Extension(p): Extension<access::Principal>, State(ui): State<Arc<Ui>>) -> Reply {
    read(ui, move |c| {
        let ids: Vec<_> = c
            .iter()
            .enumerate()
            .filter_map(|(i, c)| p.allows(c).then_some(i))
            .collect();
        let scoped = ids.iter().map(|i| c[*i].clone()).collect::<Vec<_>>();
        let mut rows = topology::snapshot(&scoped)?;
        for (v, id) in rows.iter_mut().zip(ids) {
            v["idx"] = json!(id);
            v["health"] = brief(&c[id]).unwrap_or(Value::Null);
        }
        Ok(json!(rows))
    })
    .await
}
pub async fn serve(addr: Option<SocketAddr>, configs: &[Config]) -> Result<()> {
    let Some(addr) = addr else {
        return std::future::pending().await;
    };
    let web = configs.first().and_then(|c| c.web.as_ref());
    let tls = web.and_then(|w| w.tls_cert.as_ref().zip(w.tls_key.as_ref()));
    let advertised = web.and_then(|w| w.public_host.as_deref());
    ensure!(
        addr.port() != 0
            && (addr.ip().is_loopback()
                || tls.is_some() && advertised.is_some() && web.is_some_and(|w| w.listen == addr)),
        "remote access requires configured TLS and public_host"
    );
    let https = tls.is_some();
    let authority = if let Some(host) = advertised {
        if (https && addr.port() == 443) || (!https && addr.port() == 80) {
            host.to_owned()
        } else {
            format!("{host}:{}", addr.port())
        }
    } else {
        addr.to_string()
    };
    let scheme = if https { "https" } else { "http" };
    let auth = access::Access::new(configs, https)?;
    let app = router(addr, authority.clone(), auth, https);
    let url = format!("{scheme}://{authority}/");
    if let Some((cert, key)) = tls {
        let cfg = axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(crate::tls::server(
            cert,
            key,
            web.and_then(|w| w.tls_client_ca.as_deref()),
        )?));
        println!("MySQL Watch Web {url}");
        axum_server::tls_rustls::bind_rustls(addr, cfg)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await?;
    } else {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        println!("MySQL Watch Web {url}");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await?;
    }
    Ok(())
}
fn router(addr: SocketAddr, authority: String, auth: Arc<access::Access>, https: bool) -> Router {
    Router::new()
    .route("/",get(||async{Html(include_str!("../web/index.html"))}))
    .route("/login",get(||async{Html(include_str!("../web/login.html"))}))
    .route("/login.js",get(||async{([(header::CONTENT_TYPE,"text/javascript; charset=utf-8")],include_str!("../web/login.js"))}))
    .route("/app.js",get(||async{([(header::CONTENT_TYPE,"text/javascript; charset=utf-8")],include_str!("../web/app.js"))}))
    .route("/api/nodes",get(nodes))
    .route("/api/reviews/{idx}",get(reviews))
    .route("/api/day/{idx}/{date}",get(day))
    .route("/api/slow/{idx}/{start}/{end}/{time}/{row}",get(older_slow))
    .route("/api/view/{idx}/{secs}",get(snapshot))
    .route("/api/frames/{idx}/{id}",get(frames))
    .route("/api/frames/{idx}/{id}/{before}",get(earlier))
    .with_state(Arc::new(Ui{configs:auth.configs.clone(),slots:Arc::new(Semaphore::new(2))}))
    .merge(access::routes(auth.clone()))
    .layer(axum::extract::DefaultBodyLimit::max(8192))
    .layer(middleware::from_fn(move|mut req:Request,next:Next|{
      let auth=auth.clone();let authority=authority.clone();
      async move{
        let host=req.headers().get(header::HOST).and_then(|v|v.to_str().ok()).or_else(||req.uri().authority().map(|a|a.as_str())).unwrap_or_default();
        let path=req.uri().path();
        if !(host.eq_ignore_ascii_case(&authority)||addr.ip().is_loopback()&&host==format!("localhost:{}",addr.port()))||
         (path.starts_with("/api/")&&req.headers().get("x-mysql-watch").and_then(|v|v.to_str().ok())!=Some("local")){
         return StatusCode::FORBIDDEN.into_response()
        }
        if req.method()!=axum::http::Method::GET && req.method()!=axum::http::Method::HEAD{
          let origin=format!("{}://{host}",if https{"https"}else{"http"});
          if req.headers().get(header::ORIGIN).and_then(|h|h.to_str().ok())!=Some(&origin){return StatusCode::FORBIDDEN.into_response()}
        }
        if !matches!(path,"/login"|"/login.js"|"/api/login"){
          let raw=req.headers().get(header::COOKIE).and_then(|v|v.to_str().ok()).unwrap_or("").split(';').filter_map(|s|s.trim().split_once('=')).find(|(k,_)|*k==auth.cookie()).map(|(_,v)|v).unwrap_or("");
          let Some(p)=auth.authenticate(raw).await else{
            return if path=="/"{axum::response::Redirect::to("/login").into_response()}else{StatusCode::UNAUTHORIZED.into_response()}
          };
          req.extensions_mut().insert(p);
        }
        let mut response:Response=next.run(req).await;
        let h=response.headers_mut();
        h.insert(header::CACHE_CONTROL,"no-store".parse().unwrap());
        h.insert(header::CONTENT_SECURITY_POLICY,"default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'".parse().unwrap());
        h.insert(header::X_CONTENT_TYPE_OPTIONS,"nosniff".parse().unwrap());
        response
      }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_window_and_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        cfg.service.data_dir = dir.path().join("state");
        cfg.service.log_dir = dir.path().join("logs");
        assert!(data(&cfg, 3600).is_err());
        assert!(!cfg.service.data_dir.exists());
        let db = Store::open(&cfg).unwrap();
        let now = Timestamp::now().as_second();
        for (id, t) in [("old", now - 4000), ("recent", now - 15)] {
            db.db
                .execute(
                    "INSERT INTO history VALUES(?,?,2000,'SELECT',?,?)",
                    params![id, t, r#"{"sql":"NEVER_SHOW","rows_examined":1}"#, now],
                )
                .unwrap();
        }
        let id=crate::archive::frame(&db.db,&json!({"severity":"Critical","active":3,"waiting":2,"statement_history":["NEVER_SHOW"]}),now).unwrap().unwrap();
        let v = data(&cfg, 3600).unwrap();
        assert_eq!(v["slow"].as_array().unwrap().len(), 1);
        assert_eq!(
            data(&cfg, 86400).unwrap()["slow"].as_array().unwrap().len(),
            2
        );
        assert_eq!(v["incidents"][0][0], id);
        let rows = timeline(&cfg, &id, i64::MAX).unwrap();
        assert_eq!(rows[0]["waiting"], 2);
        db.db
            .execute(
                "INSERT INTO incident_delivery(alert,incident,queued) VALUES(7,?,unixepoch())",
                [&id],
            )
            .unwrap();
        assert_eq!(timeline(&cfg, "MW-7", i64::MAX).unwrap()[0]["incident"], id);
        assert_eq!(timeline(&cfg, "MW-8", i64::MAX).unwrap(), json!([]));
        assert!(!format!("{v}{rows}").contains("NEVER_SHOW"));
        for i in 0..105 {
            db.db
                .execute(
                    "INSERT INTO history VALUES(?,?,2000,'UPDATE','{}',?)",
                    params![format!("sim{i}"), now, now],
                )
                .unwrap();
        }
        let first = slow_rows(&db.db, now, now, (i64::MAX, i64::MAX)).unwrap();
        assert_eq!(first.len(), 100);
        let cursor = first[99][5].as_str().unwrap().parse().unwrap();
        let next = slow_rows(&db.db, now, now, (now, cursor)).unwrap();
        assert_eq!(next.len(), 5);
        assert_eq!(brief(&cfg).unwrap()["open"], true);
        cfg.instances[0].name = "other".into();
        assert!(data(&cfg, 86400).is_err());
    }
    #[tokio::test]
    async fn no_public_listener() {
        assert!(
            serve(Some("0.0.0.0:19181".parse().unwrap()), &[])
                .await
                .is_err()
        );
    }
}
