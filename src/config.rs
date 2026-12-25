use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub service: Paths,
    pub llm: Option<Model>,
    #[serde(default)]
    pub thresholds: Thresholds,
    #[serde(default)]
    pub rules: Vec<Rule>,
    #[serde(default)]
    pub health: Option<Health>,
    pub web: Option<Web>,
    #[serde(skip)]
    pub access_db: PathBuf,
    pub instances: Vec<Instance>,
    #[serde(default)]
    pub storage: Storage,
    #[serde(default)]
    pub report: Report,
    #[serde(default = "two")]
    pub max_concurrent_instances: usize,
    pub scheduler: Schedule,
    pub probe: Probe,
    pub feishu: Feishu,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub ca: Option<PathBuf>,
    pub mtls: Option<crate::tls::Identity>,
    pub enabled: bool,
    pub url: String,
    pub model: String,
    pub key_env: String,
    #[serde(default = "daily_limit")]
    pub max_requests_per_day: u32,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Web {
    pub enabled: bool,
    pub listen: std::net::SocketAddr,
    pub public_host: Option<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub tls_client_ca: Option<PathBuf>,
    #[serde(default = "session_minutes")]
    pub session_minutes: u32,
}
fn session_minutes() -> u32 {
    480
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub enabled: bool,
    pub listen: std::net::SocketAddr,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub log_dir: PathBuf,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub interval_seconds: u64,
    pub startup_lookback_seconds: i64,
    pub overlap_seconds: i64,
    pub reconcile_interval_seconds: i64,
    pub reconcile_lookback_seconds: i64,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub interval_seconds: u64,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub name: String,
    pub mode: Mode,
    pub cluster: Option<String>,
    pub probe_seconds: Option<u64>,
    pub collection_seconds: Option<u64>,
    pub feishu: Option<Feishu>,
    pub thresholds: Option<Thresholds>,
    pub rules: Option<Vec<Rule>>,
    pub tencent: Option<Tencent>,
    pub region: Option<String>,
    pub instance_id: Option<String>,
    pub slow_file: Option<PathBuf>,
    pub mysql: Option<Mysql>,
    #[serde(default)]
    pub services: Vec<ServiceRule>,
    #[serde(default)]
    pub cloud_metrics: Option<CloudMetrics>,
}
#[derive(Clone, PartialEq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    CloudOnly,
    Hybrid,
    Direct,
    File,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mysql {
    pub mtls: Option<crate::tls::Identity>,
    pub enabled: bool,
    #[serde(default)]
    pub topology: bool,
    #[serde(default = "running_limit")]
    pub running_critical_seconds: u64,
    pub host_env: String,
    pub username_env: String,
    pub password_env: String,
    pub port: u16,
    pub ca: Option<PathBuf>,
    #[serde(default)]
    pub long_transactions: bool,
    #[cfg_attr(feature = "legacy-profile", serde(default = "legacy_tables"))]
    pub critical_tables: Vec<String>,
    #[serde(default)]
    pub data_lock_objects: bool,
    #[serde(default)]
    pub statement_history: bool,
    #[serde(default)]
    pub idle_probe: bool,
    #[serde(skip)]
    pub services: Vec<ServiceRule>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tencent {
    pub secret_id_env: String,
    pub secret_key_env: String,
    pub token_env: Option<String>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Feishu {
    pub enabled: bool,
    #[serde(default = "cooldown")]
    pub cooldown_seconds: u32,
    pub webhook_env: String,
    pub secret_env: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceRule {
    pub name: String,
    pub user: Option<String>,
    pub host: Option<String>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudMetrics {
    pub enabled: bool,
    #[serde(default)]
    pub cluster: bool,
    pub node_id: Option<String>,
    pub metrics: Vec<String>,
}
fn running_limit() -> u64 {
    30
}
fn cooldown() -> u32 {
    300
}
#[cfg(feature = "legacy-profile")]
fn legacy_tables() -> Vec<String> {
    vec!["cwt25_game.user_activity_info".into()]
}
fn daily_limit() -> u32 {
    10
}
fn two() -> usize {
    2
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Storage {
    pub backend: crate::backend::Backend,
    pub remote: Option<crate::backend::Remote>,
    pub rotation_size_mb: u64,
    pub compress: bool,
    pub slow_log_retention_days: u32,
    pub lock_retention_days: u32,
    pub incident_retention_days: u32,
    pub report_retention_days: u32,
    pub max_storage_gb: u64,
    pub disk_warning_percent: u64,
    pub disk_critical_percent: u64,
}
impl Default for Storage {
    fn default() -> Self {
        Self {
            backend: Default::default(),
            remote: None,
            rotation_size_mb: 128,
            compress: true,
            slow_log_retention_days: 90,
            lock_retention_days: 30,
            incident_retention_days: 180,
            report_retention_days: 365,
            max_storage_gb: 20,
            disk_warning_percent: 10,
            disk_critical_percent: 5,
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Report {
    pub hourly_enabled: bool,
    pub daily_enabled: bool,
    pub daily_hour: u32,
    pub daily_feishu: bool,
    pub top_sql: usize,
}
impl Default for Report {
    fn default() -> Self {
        Self {
            hourly_enabled: true,
            daily_enabled: true,
            daily_hour: 9,
            daily_feishu: false,
            top_sql: 20,
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    pub slow_query_ms: u64,
    pub warning_query_ms: u64,
    pub critical_query_ms: u64,
    pub emergency_query_ms: u64,
    pub rows_examined_warning: u64,
    pub slow_burst_per_minute: usize,
    pub critical_burst_per_minute: usize,
    pub same_sql_per_minute: usize,
}
impl Default for Thresholds {
    fn default() -> Self {
        Self {
            slow_query_ms: 1000,
            warning_query_ms: 3000,
            critical_query_ms: 10000,
            emergency_query_ms: 30000,
            rows_examined_warning: 1000000,
            slow_burst_per_minute: 50,
            critical_burst_per_minute: 200,
            same_sql_per_minute: 10,
        }
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub name: String,
    pub database: Option<String>,
    pub procedure: String,
    pub warning_ms: u64,
    pub critical_ms: u64,
}
pub fn secret(name: &str) -> Result<String> {
    env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .context("required environment variable missing")
}
impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut raw: toml::Table =
            toml::from_str(&fs::read_to_string(path)?).map_err(|e: toml::de::Error| {
                anyhow::anyhow!("invalid config at byte {:?}", e.span())
            })?;
        // Only numeric thresholds inherit individual fields. Never mix credential sets.
        if let Some(global) = raw
            .get("thresholds")
            .and_then(toml::Value::as_table)
            .cloned()
            && let Some(items) = raw.get_mut("instances").and_then(toml::Value::as_array_mut)
        {
            for i in items {
                if let Some(local) = i.get_mut("thresholds").and_then(toml::Value::as_table_mut) {
                    for (key, val) in &global {
                        if !local.contains_key(key) {
                            local.insert(key.clone(), val.clone());
                        }
                    }
                }
            }
        }
        let mut c: Self = raw.try_into().map_err(|_: toml::de::Error| {
            anyhow::anyhow!("invalid configuration fields; check names and types")
        })?;
        ensure!(
            c.health
                .as_ref()
                .is_none_or(|h| h.listen.ip().is_loopback() && h.listen.port() != 0),
            "health must bind to a loopback port"
        );
        if let Some(w) = &c.web {
            ensure!(
                w.listen.port() != 0
                    && (5..=1440).contains(&w.session_minutes)
                    && (w.tls_client_ca.is_none() || w.tls_cert.is_some())
                    && w.tls_cert.is_some() == w.tls_key.is_some()
                    && (w.listen.ip().is_loopback()
                        || w.tls_cert.is_some() && w.public_host.is_some()),
                "remote web requires TLS certificate, key and public_host; session_minutes must be 5..1440"
            );
            ensure!(
                !w.enabled
                    || !c
                        .health
                        .as_ref()
                        .is_some_and(|h| h.enabled && h.listen == w.listen),
                "web and health need different ports"
            );
        }
        if let Some(m) = c.llm.as_ref().filter(|m| m.enabled) {
            let url = reqwest::Url::parse(&m.url).context("invalid model URL")?;
            ensure!(
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && !m.model.trim().is_empty()
                    && !m.key_env.trim().is_empty()
                    && (1..=10000).contains(&m.max_requests_per_day),
                "invalid model settings; use HTTPS without credentials or query and daily limit 1..10000"
            );
        }
        let base = path
            .canonicalize()?
            .parent()
            .context("config directory")?
            .to_owned();
        if let Some(m) = &mut c.llm {
            m.ca = m.ca.take().map(|p| base.join(p));
            if let Some(id) = &mut m.mtls {
                id.resolve(&base)?;
            }
        }
        c.service.data_dir = base.join(&c.service.data_dir);
        c.service.log_dir = base.join(&c.service.log_dir);
        c.access_db = c.service.data_dir.join("web-access.sqlite3");
        if let Some(w) = &mut c.web {
            if let Some(h) = &w.public_host {
                ensure!(
                    !h.is_empty()
                        && h.len() <= 253
                        && h.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b)),
                    "invalid public_host"
                );
            }
            w.tls_cert = w.tls_cert.take().map(|p| base.join(p));
            w.tls_client_ca = w.tls_client_ca.take().map(|p| base.join(p));
            w.tls_key = w.tls_key.take().map(|p| base.join(p));
        }
        ensure!(
            (1..=64).contains(&c.instances.len()) && (1..=16).contains(&c.max_concurrent_instances),
            "invalid fleet size or concurrency"
        );
        ensure!(
            c.feishu.cooldown_seconds <= 3600,
            "cooldown exceeds one hour"
        );
        for (t, rules) in
            std::iter::once((&c.thresholds, &c.rules)).chain(c.instances.iter().map(|i| {
                (
                    i.thresholds.as_ref().unwrap_or(&c.thresholds),
                    i.rules.as_ref().unwrap_or(&c.rules),
                )
            }))
        {
            ensure!(
                t.slow_query_ms > 0
                    && t.slow_query_ms < t.warning_query_ms
                    && t.warning_query_ms < t.critical_query_ms
                    && t.critical_query_ms < t.emergency_query_ms
                    && t.rows_examined_warning > 0
                    && t.slow_burst_per_minute > 0
                    && t.slow_burst_per_minute < t.critical_burst_per_minute
                    && t.same_sql_per_minute > 0
                    && t.critical_burst_per_minute <= 1_000_000
                    && t.same_sql_per_minute <= 1_000_000,
                "invalid thresholds"
            );
            let mut rule_names = std::collections::HashSet::new();
            ensure!(
                rules.len() <= 128
                    && rules.iter().all(|r| !r.name.is_empty()
                        && rule_names.insert(&r.name)
                        && r.warning_ms > 0
                        && r.warning_ms < r.critical_ms
                        && !r.procedure.is_empty()
                        && r.procedure.len() <= 64
                        && r.procedure
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')),
                "invalid procedure rules"
            );
        }
        crate::backend::validate(&mut c.storage, &base)?;
        let p = &c.storage;
        ensure!(
            (1..=4096).contains(&p.rotation_size_mb)
                && (1..=65536).contains(&p.max_storage_gb)
                && p.disk_critical_percent > 0
                && p.disk_critical_percent < p.disk_warning_percent
                && p.disk_warning_percent < 100
                && [
                    p.lock_retention_days,
                    p.slow_log_retention_days,
                    p.report_retention_days,
                    p.incident_retention_days
                ]
                .iter()
                .all(|v| (1..=36500).contains(v))
                && c.report.daily_hour < 24
                && (1..=100).contains(&c.report.top_sql),
            "invalid storage or report limits"
        );
        let mut names = std::collections::HashSet::new();
        let mut sources = std::collections::HashSet::new();
        let mut endpoints = std::collections::HashSet::new();
        for i in &mut c.instances {
            ensure!(
                i.cluster.as_ref().is_none_or(|s| !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')),
                "invalid cluster name"
            );
            ensure!(
                i.collection_seconds
                    .is_none_or(|s| (30..=3600).contains(&s))
                    && i.probe_seconds.is_none_or(|s| (10..=300).contains(&s)),
                "invalid instance intervals"
            );
            ensure!(
                i.feishu.as_ref().is_none_or(|f| f.cooldown_seconds <= 3600
                    && !f.webhook_env.is_empty()
                    && !f.secret_env.is_empty()),
                "invalid instance feishu settings"
            );
            ensure!(
                i.tencent.is_none() || i.cloud(),
                "Tencent credentials require a cloud source"
            );
            ensure!(
                names.insert(i.name.to_ascii_lowercase()),
                "duplicate instance name"
            );

            ensure!(
                !i.name.is_empty()
                    && i.name.len() <= 64
                    && i.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "invalid instance name"
            );
            let direct = i.probes();
            let cloud = i.cloud();
            let sql = i.mysql.as_mut().filter(|m| m.enabled);
            ensure!(
                sql.is_some() == direct,
                "direct and hybrid require MySQL; other modes forbid it"
            );
            if let Some(metrics) = &i.cloud_metrics {
                ensure!(
                    cloud || !metrics.enabled,
                    "cloud metrics require a CDB instance"
                );
                ensure!(
                    metrics
                        .node_id
                        .as_ref()
                        .is_none_or(|id| metrics.cluster && !id.is_empty()),
                    "only cluster nodes accept node_id"
                );
                let mut unique = std::collections::HashSet::new();
                ensure!(
                    !metrics.metrics.is_empty()
                        && metrics.metrics.iter().all(|m| matches!(
                            m.as_str(),
                            "CpuUseRate" | "Qps" | "ThreadsConnected" | "ThreadsRunning"
                        ) && unique.insert(m)),
                    "invalid or duplicate monitor metric"
                );
            }
            if let Some(m) = sql {
                ensure!(
                    (5..=86400).contains(&m.running_critical_seconds)
                        && m.port != 0
                        && [&m.host_env, &m.username_env, &m.password_env]
                            .iter()
                            .all(|s| !s.is_empty()
                                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
                    "invalid MySQL connection or running threshold"
                );
                let host = env::var(&m.host_env)
                    .map(|s| s.trim().trim_end_matches('.').to_ascii_lowercase())
                    .unwrap_or_else(|_| format!("env:{}", m.host_env));
                if let Some(remote) = &c.storage.remote
                    && c.storage.backend == crate::backend::Backend::Mysql
                {
                    ensure!(
                        m.port != remote.port
                            || !host.eq_ignore_ascii_case(remote.host.trim_end_matches('.')),
                        "use an independent MySQL storage endpoint"
                    );
                }
                ensure!(endpoints.insert((host, m.port)), "duplicate MySQL endpoint");
                ensure!(
                    !m.idle_probe || m.long_transactions,
                    "idle_probe requires long_transactions"
                );
                ensure!(
                    m.critical_tables.len() <= 128
                        && m.critical_tables
                            .iter()
                            .all(|t| t.split_once('.').is_some_and(|(db, table)| [db, table]
                                .iter()
                                .all(|v| !v.is_empty()
                                    && v.len() <= 64
                                    && v.chars().all(|c| c.is_alphanumeric() || c == '_')))),
                    "critical_tables expects database.table"
                );
                m.ca = m.ca.take().map(|p| base.join(p));
                if let Some(id) = &mut m.mtls {
                    id.resolve(&base)?;
                }
                m.services = i.services.clone();
            }
            ensure!(i.services.len() <= 128, "too many service mappings");
            for rule in &i.services {
                ensure!(
                    !rule.name.is_empty()
                        && rule.name.len() <= 64
                        && rule
                            .name
                            .chars()
                            .all(|x| x.is_alphanumeric() || x == '-' || x == '_'),
                    "invalid service label"
                );
                ensure!(
                    rule.user.is_some() || rule.host.is_some(),
                    "service mapping requires user or host"
                );
                ensure!(
                    rule.user
                        .iter()
                        .chain(rule.host.iter())
                        .all(|v| !v.trim().is_empty() && !v.contains('*')),
                    "only exact service mappings supported"
                );
            }
            match i.mode {
                Mode::Direct => {
                    ensure!(
                        i.instance_id.is_none() && i.region.is_none(),
                        "direct mode does not use cloud identifiers"
                    );
                    i.slow_file = i.slow_file.take().map(|p| base.join(p));
                }
                Mode::File => {
                    let p = i.slow_file.as_mut().context("missing slow_file")?;
                    *p = base.join(&*p);
                }
                _ => ensure!(
                    i.region.as_ref().is_some_and(|s| !s.is_empty())
                        && i.instance_id
                            .as_ref()
                            .is_some_and(|s| s.starts_with("cdb-"))
                        && i.slow_file.is_none(),
                    "invalid cloud source"
                ),
            }
            let source = if let Some(p) = i.slow_file.as_ref() {
                format!("file:{:?}", p.canonicalize().unwrap_or_else(|_| p.clone()))
            } else if i.mode == Mode::Direct {
                format!("direct:{}", i.name)
            } else {
                format!("cloud:{:?}:{:?}", i.region, i.instance_id)
            };
            ensure!(sources.insert(source), "duplicate monitored source");
        }
        let s = &c.scheduler;
        ensure!(
            (30..=3600).contains(&s.interval_seconds)
                && (10..=300).contains(&c.probe.interval_seconds)
                && (1..=86400).contains(&s.startup_lookback_seconds)
                && (1..=3600).contains(&s.overlap_seconds)
                && (60..=86400).contains(&s.reconcile_interval_seconds)
                && (s.overlap_seconds..=86400).contains(&s.reconcile_lookback_seconds),
            "invalid intervals"
        );
        Ok(c)
    }
    pub fn split(mut self) -> Result<Vec<Self>> {
        let instances = std::mem::take(&mut self.instances);
        let multi = instances.len() > 1;
        let mut out = Vec::new();
        for i in instances {
            let mut single = self.clone();
            let sub = format!("instance-{}", i.name);
            let scoped = self.service.data_dir.join(&sub);
            let legacy = self.service.data_dir.join("state.sqlite3");
            let mut keep_root = false;
            if legacy.is_file() {
                let db = rusqlite::Connection::open_with_flags(
                    &legacy,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                let source: String =
                    db.query_row("SELECT v FROM state WHERE k='source'", [], |r| r.get(0))?;
                keep_root = source == i.source(&self.service.log_dir);
            }
            if !keep_root && (multi || scoped.exists()) {
                single.service.data_dir = scoped;
                single.service.log_dir = self.service.log_dir.join(sub);
            }
            if let Some(v) = i.feishu.clone() {
                single.feishu = v;
            }
            if let Some(v) = i.thresholds.clone() {
                single.thresholds = v;
            }
            if let Some(v) = i.rules.clone() {
                single.rules = v;
            }
            if let Some(v) = i.collection_seconds {
                single.scheduler.interval_seconds = v;
            }
            if let Some(v) = i.probe_seconds {
                single.probe.interval_seconds = v;
            }
            single.instances.push(i);
            out.push(single);
        }
        Ok(out)
    }
    pub fn coverage_interval(&self) -> u64 {
        if self.instances[0].probe_only() {
            self.probe.interval_seconds
        } else {
            self.scheduler.interval_seconds
        }
    }
    pub fn credentials(&self, notify: bool) -> Result<()> {
        let i = &self.instances[0];
        if i.cloud() {
            ensure!(
                i.instance_id.as_deref() != Some("cdb-example"),
                "replace example instance ID"
            );
            let (id, key, token) = i.cloud_keys();
            secret(id)?;
            secret(key)?;
            if i.tencent.is_some()
                && let Some(k) = token
            {
                secret(k)?;
            }
        }
        if let Some(m) = i.mysql.as_ref().filter(|m| m.enabled) {
            for key in [&m.host_env, &m.username_env, &m.password_env] {
                secret(key)?;
            }
        }
        if notify && self.feishu.enabled {
            secret(&self.feishu.secret_env)?;
            secret(&self.feishu.webhook_env)?;
        }
        Ok(())
    }
}

impl Instance {
    pub fn probes(&self) -> bool {
        matches!(self.mode, Mode::Hybrid | Mode::Direct)
    }
    pub fn cloud(&self) -> bool {
        matches!(self.mode, Mode::Hybrid | Mode::CloudOnly)
    }
    pub fn probe_only(&self) -> bool {
        self.mode == Mode::Direct && self.slow_file.is_none()
    }
    pub fn cloud_keys(&self) -> (&str, &str, Option<&str>) {
        match &self.tencent {
            Some(t) => (&t.secret_id_env, &t.secret_key_env, t.token_env.as_deref()),
            None => (
                "MYSQL_WATCH_TENCENT_SECRET_ID",
                "MYSQL_WATCH_TENCENT_SECRET_KEY",
                Some("MYSQL_WATCH_TENCENT_TOKEN"),
            ),
        }
    }
    pub fn source(&self, dir: &Path) -> String {
        if self.mode == Mode::Direct
            && let Some(m) = &self.mysql
        {
            return crate::cloud::hash(
                format!(
                    "direct|{}|{}|{}|{:?}|{:?}",
                    self.name, m.host_env, m.port, self.slow_file, dir
                )
                .as_bytes(),
            );
        }
        crate::cloud::hash(
            format!(
                "{}|{:?}|{:?}|{:?}|{:?}",
                self.name, self.region, self.instance_id, self.slow_file, dir
            )
            .as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(text: &str) -> Result<Config> {
        let tmp = tempfile::tempdir()?;
        let p = tmp.path().join("fleet.toml");
        fs::write(&p, text)?;
        Config::load(&p)
    }
    #[test]
    fn direct_fleet_overrides() {
        let s = format!(
            "{}\n[thresholds]\nrows_examined_warning=555\n[instances.feishu]\nenabled=true\nwebhook_env='WEB_B'\nsecret_env='SIGN_B'\n",
            include_str!("../config/direct.example.toml")
        );
        let v = config(&s).unwrap().split().unwrap();
        assert!(
            v.iter()
                .all(|c| c.instances[0].probe_only() && !c.instances[0].cloud())
        );
        assert_eq!(
            (v[0].coverage_interval(), v[1].coverage_interval()),
            (10, 15)
        );
        assert_eq!(v[1].thresholds.rows_examined_warning, 555);
        assert_eq!(v[1].thresholds.critical_query_ms, 5000);
        assert_eq!(v[0].thresholds.critical_query_ms, 10000);
        assert!(!v[0].feishu.enabled && v[1].feishu.enabled);
        assert_ne!(v[0].service.data_dir, v[1].service.data_dir);
        assert!(config(&s.replace("MW_B_HOST", "MW_A_HOST")).is_err());
        assert!(config(&s.replace("probe_seconds = 15", "probe_seconds = 2")).is_err());
    }
    #[test]
    fn credentials_never_mix_accounts() {
        let c = config(&format!(
            "{}\n[instances.tencent]\nsecret_id_env='B_ID'\nsecret_key_env='B_KEY'\n",
            include_str!("../config/mysql-watch.example.toml")
        ))
        .unwrap();
        assert_eq!(c.instances[0].cloud_keys(), ("B_ID", "B_KEY", None));
    }
}
