use crate::{cloud::hash, config::Config};
use anyhow::{Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{StatusCode as Code, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}
fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("randomness unavailable"))?;
    Ok(bytes)
}
fn username(name: &str) -> bool {
    (3..=48).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}
fn password_ok(s: &str) -> bool {
    s.chars().count() >= 12 && s.len() <= 256 && !s.trim().is_empty()
}
fn encode(s: &str) -> Result<String> {
    ensure!(
        password_ok(s),
        "password requires at least 12 characters, max 256 bytes"
    );
    let salt = SaltString::encode_b64(&random()?)
        .map_err(|_| anyhow::anyhow!("salt generation failed"))?;
    Argon2::default()
        .hash_password(s.as_bytes(), &salt)
        .map(|v| v.to_string())
        .map_err(|_| anyhow::anyhow!("password hashing failed"))
}
fn verify(s: &str, h: &str) -> bool {
    PasswordHash::new(h).is_ok_and(|v| Argon2::default().verify_password(s.as_bytes(), &v).is_ok())
}
fn audit(db: &Connection, actor: &str, action: &str, target: &str) -> Result<()> {
    db.execute(
        "INSERT INTO audit VALUES(unixepoch(),?,?,?)",
        params![actor, action, target],
    )?;
    db.execute("DELETE FROM audit WHERE rowid IN (SELECT rowid FROM audit ORDER BY rowid DESC LIMIT -1 OFFSET 5000)",[])?;
    Ok(())
}
pub fn bootstrap(c: &Config, user: &str, reset: bool) -> Result<()> {
    ensure!(
        username(user),
        "use 3–48 letters, digits, dot, underscore or dash"
    );
    let password = match std::env::var("MYSQL_WATCH_ADMIN_PASSWORD") {
        Ok(s) => s,
        Err(_) => {
            let p = rpassword::prompt_password("管理员密码（至少 12 个字符）: ")?;
            ensure!(
                p == rpassword::prompt_password("再次输入: ")?,
                "passwords differ"
            );
            p
        }
    };
    initialize(c, user, reset, &password)
}
fn initialize(c: &Config, user: &str, reset: bool, password: &str) -> Result<()> {
    let digest = encode(password)?;
    std::fs::create_dir_all(&c.service.data_dir)?;
    ensure!(!c.access_db.is_symlink(), "invalid account database path");
    let mut db = Connection::open(&c.access_db)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&c.access_db, std::fs::Permissions::from_mode(0o600))?;
    }
    db.execute_batch("CREATE TABLE IF NOT EXISTS users(name TEXT PRIMARY KEY,digest TEXT NOT NULL,role TEXT NOT NULL,enabled INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS sessions(token TEXT PRIMARY KEY,name TEXT NOT NULL,expires INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS audit(t INTEGER,actor TEXT,action TEXT,target TEXT);
 CREATE TABLE IF NOT EXISTS settings(source TEXT PRIMARY KEY, revision INTEGER NOT NULL,body TEXT);")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let count: i64 = tx.query_row("SELECT count(*) FROM users", [], |r| r.get(0))?;
    if reset {
        ensure!(
            tx.execute(
                "UPDATE users SET digest=?,enabled=1 WHERE role='admin' AND name=?",
                params![digest, user]
            )? == 1,
            "administrator not found"
        );
        tx.execute("DELETE FROM sessions WHERE name=?", [user])?;
    } else {
        ensure!(
            count == 0,
            "already initialized; use --reset for an existing administrator"
        );
        tx.execute(
            "INSERT INTO users VALUES(?,?,'admin',1)",
            params![user, digest],
        )?;
    }
    audit(
        &tx,
        "local",
        if reset { "reset" } else { "initialize" },
        user,
    )?;
    tx.commit()?;
    println!("Web administrator ready: {user}");
    Ok(())
}

#[derive(Clone, Serialize, Debug, PartialEq)]
pub struct Principal {
    pub name: String,
    pub role: String,
    #[serde(skip)]
    grants: Vec<String>,
    expires: i64,
    #[serde(skip)]
    token: String,
}
fn lookup(db: &Connection, key: &str) -> Result<Option<Principal>> {
    let mut user=db.query_row("SELECT u.name,u.role,s.expires FROM sessions s JOIN users u ON s.name=u.name WHERE u.enabled=1 AND s.expires>unixepoch() AND s.token=?",[key],|r|Ok(Principal{grants:vec![],name:r.get(0)?,role:r.get(1)?,expires:r.get(2)?,token:key.to_string()})).optional()?;
    if let Some(p) = &mut user {
        p.grants = db
            .prepare("SELECT source FROM grants WHERE name=? ORDER BY source")?
            .query_map([&p.name], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(user)
}
impl Principal {
    pub fn allows(&self, c: &Config) -> bool {
        self.role == "admin"
            || self
                .grants
                .contains(&c.instances[0].source(&c.service.log_dir))
    }
}
fn writable(path: &PathBuf) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(500))?;
    Ok(db)
}
pub struct Access {
    pub configs: Vec<Config>,
    file: PathBuf,
    https: bool,
    ttl: i64,
    attempts: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    hashes: Arc<Semaphore>,
}
type Auth = Arc<Access>;
type Reply = std::result::Result<Response, Code>;
impl Access {
    pub fn new(configs: &[Config], https: bool) -> Result<Auth> {
        let c = &configs[0];
        let file = c.access_db.clone();
        ensure!(
            file.is_file() && !file.is_symlink(),
            "initialize an administrator with web-admin first"
        );
        ensure!(
            writable(&file)?.query_row(
                "SELECT EXISTS(SELECT 1 FROM users WHERE role='admin' AND enabled=1)",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "no active admin"
        );
        writable(&file)?.execute_batch("CREATE TABLE IF NOT EXISTS grants(name TEXT,source TEXT,PRIMARY KEY(name,source));
 CREATE TABLE IF NOT EXISTS revisions(source TEXT,version INTEGER,at INTEGER,actor TEXT,previous TEXT,body TEXT,PRIMARY KEY(source,version));")?;
        Ok(Arc::new(Self {
            configs: configs.to_vec(),
            file,
            https,
            ttl: c.web.as_ref().map_or(480, |w| w.session_minutes) as i64 * 60,
            attempts: Mutex::default(),
            hashes: Arc::new(Semaphore::new(2)),
        }))
    }
    pub fn cookie(&self) -> &str {
        if self.https {
            "__Host-mw_session"
        } else {
            "mw_local"
        }
    }
    fn header(&self, token: &str, seconds: i64) -> String {
        format!(
            "{}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={seconds}{}",
            self.cookie(),
            if self.https { "; Secure" } else { "" }
        )
    }
    pub async fn authenticate(&self, raw: &str) -> Option<Principal> {
        if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let key = hash(raw.as_bytes());
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || lookup(&writable(&file).ok()?, &key).ok().flatten())
            .await
            .ok()
            .flatten()
    }
    fn permit(&self, ip: IpAddr) -> bool {
        let mut map = self.attempts.lock().unwrap();
        map.retain(|_, (start, _)| start.elapsed() < Duration::from_secs(60));
        if map.len() >= 4096 && !map.contains_key(&ip) {
            return false;
        }
        let value = map.entry(ip).or_insert((Instant::now(), 0));
        if value.1 >= 10 {
            return false;
        }
        value.1 += 1;
        true
    }
}
#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}
async fn login(
    State(a): State<Auth>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(l): Json<Login>,
) -> Reply {
    if !a.permit(addr.ip()) {
        return Err(Code::TOO_MANY_REQUESTS);
    }
    let permit = a
        .hashes
        .clone()
        .try_acquire_owned()
        .map_err(|_| Code::TOO_MANY_REQUESTS)?;
    let auth = a.clone();
    let raw=tokio::task::spawn_blocking(move||->Result<Option<String>>{
 let _permit=permit;
 let mut db=writable(&auth.file)?;
 let digest:String=db.query_row("SELECT coalesce((SELECT digest FROM users WHERE name=? AND enabled=1),(SELECT digest FROM users WHERE enabled=1 LIMIT 1))",[&l.username],|r|r.get(0))?;
 let valid=verify(&l.password,&digest);
 let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
 if !valid||!tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE name=? AND digest=? AND enabled=1)",params![l.username,digest],|r|r.get::<_,bool>(0))?{
 audit(&tx,"anonymous","login_failed","-")?;tx.commit()?;return Ok(None)
 }
 let raw=hash(&random()?);
 tx.execute("DELETE FROM sessions WHERE expires<=unixepoch()",[])?;
 tx.execute("DELETE FROM sessions WHERE token IN (SELECT token FROM sessions WHERE name=? ORDER BY rowid DESC LIMIT -1 OFFSET 7)",[&l.username])?;
 tx.execute("INSERT INTO sessions VALUES(?,?,?)",params![hash(raw.as_bytes()),l.username,now()+auth.ttl])?;
 audit(&tx,&l.username,"login","-")?;tx.commit()?;Ok(Some(raw))
 }).await.map_err(|_|Code::INTERNAL_SERVER_ERROR)?.map_err(|_|Code::SERVICE_UNAVAILABLE)?.ok_or(Code::UNAUTHORIZED)?;
    a.attempts.lock().unwrap().remove(&addr.ip());
    Ok((
        [(header::SET_COOKIE, a.header(&raw, a.ttl))],
        Json(json!({"ok":true})),
    )
        .into_response())
}
async fn change<F>(a: Auth, p: Principal, work: F) -> Reply
where
    F: FnOnce(&Connection, &Principal) -> Result<Value> + Send + 'static,
{
    let value = tokio::task::spawn_blocking(move || -> Result<Value> {
        let mut db = writable(&a.file)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(lookup(&tx, &p.token)?.as_ref() == Some(&p), "expired");
        let result = work(&tx, &p)?;
        tx.commit()?;
        Ok(result)
    })
    .await
    .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
    .map_err(|_| Code::CONFLICT)?;
    Ok(Json(value).into_response())
}
async fn logout(State(a): State<Auth>, Extension(p): Extension<Principal>) -> Reply {
    let mut r = change(a.clone(), p, |db, p| {
        db.execute("DELETE FROM sessions WHERE token=?", [&p.token])?;
        audit(db, &p.name, "logout", "-")?;
        Ok(json!({}))
    })
    .await?;
    r.headers_mut()
        .insert(header::SET_COOKIE, a.header("", 0).parse().unwrap());
    Ok(r)
}
async fn users(State(a): State<Auth>, Extension(p): Extension<Principal>) -> Reply {
    if p.role != "admin" {
        return Err(Code::FORBIDDEN);
    }
    let v=tokio::task::spawn_blocking(move||->Result<Value>{
 let db=writable(&a.file)?;
 let mut q=db.prepare("SELECT name,role,enabled FROM users ORDER BY name")?;
 let mut users=q.query_map([],|r|Ok(json!({"name":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,"enabled":r.get::<_,bool>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
 let mut q=db.prepare("SELECT t,actor,action,target FROM audit ORDER BY rowid DESC LIMIT 50")?;
 let audit=q.query_map([],|r|Ok(json!([r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?])))?.collect::<rusqlite::Result<Vec<_>>>()?;
 for u in &mut users{
 let assigned=db.prepare("SELECT source FROM grants WHERE name=?")?.query_map([u["name"].as_str().unwrap_or("")],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
 u["instances"]=json!(a.configs.iter().filter(|c|assigned.contains(&c.instances[0].source(&c.service.log_dir))).map(|c|&c.instances[0].name).collect::<Vec<_>>());
 }
 Ok(json!({"users":users,"audit":audit,"instances":a.configs.iter().map(|c|&c.instances[0].name).collect::<Vec<_>>() }))
 }).await.map_err(|_|Code::INTERNAL_SERVER_ERROR)?.map_err(|_|Code::SERVICE_UNAVAILABLE)?;
    Ok(Json(v).into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    username: String,
    role: String,
    enabled: bool,
    password: Option<String>,
    create: bool,
    #[serde(default)]
    instances: Vec<String>,
}
async fn edit(
    State(a): State<Auth>,
    Extension(p): Extension<Principal>,
    Json(u): Json<Edit>,
) -> Reply {
    if p.role != "admin" {
        return Err(Code::FORBIDDEN);
    }
    if !username(&u.username)
        || !matches!(u.role.as_str(), "admin" | "operator" | "viewer")
        || u.create && u.password.is_none()
        || u.password.as_ref().is_some_and(|s| !password_ok(s))
    {
        return Err(Code::BAD_REQUEST);
    }
    if u.username == p.name && (!u.enabled || u.role != "admin") {
        return Err(Code::CONFLICT);
    }
    let mut grants = vec![];
    if u.role != "admin" {
        for name in &u.instances {
            let c = a
                .configs
                .iter()
                .find(|c| c.instances[0].name == *name)
                .ok_or(Code::BAD_REQUEST)?;
            grants.push(c.instances[0].source(&c.service.log_dir));
        }
    }
    let digest = if let Some(pass) = u.password {
        let permit = a
            .hashes
            .clone()
            .try_acquire_owned()
            .map_err(|_| Code::TOO_MANY_REQUESTS)?;
        Some(
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                encode(&pass)
            })
            .await
            .map_err(|_| Code::INTERNAL_SERVER_ERROR)?
            .map_err(|_| Code::BAD_REQUEST)?,
        )
    } else {
        None
    };
    change(a, p, move |db, p| {
        let action = if u.create {
            "create"
        } else if digest.is_some() {
            "reset_password"
        } else if u.enabled {
            "update"
        } else {
            "disable"
        };
        if u.create {
            db.execute(
                "INSERT INTO users VALUES(?,?,?,?)",
                params![u.username, digest, u.role, u.enabled],
            )?;
        } else {
            ensure!(
                db.execute(
                    "UPDATE users SET role=?,enabled=?,digest=coalesce(?,digest) WHERE name=?",
                    params![u.role, u.enabled, digest, u.username]
                )? == 1,
                "missing user"
            );
        }
        db.execute("DELETE FROM grants WHERE name=?", [&u.username])?;
        for source in grants {
            db.execute(
                "INSERT OR IGNORE INTO grants VALUES(?,?)",
                params![u.username, source],
            )?;
        }
        db.execute("DELETE FROM sessions WHERE name=?", [&u.username])?;
        audit(
            db,
            &p.name,
            action,
            &format!(
                "{} {} enabled={} {:?}",
                u.username, u.role, u.enabled, u.instances
            ),
        )?;
        Ok(json!({"reauth":u.username==p.name}))
    })
    .await
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub collection_seconds: u64,
    pub probe_seconds: u64,
    pub cooldown_seconds: u32,
    pub slow_ms: u64,
    pub warning_ms: u64,
    pub critical_ms: u64,
    pub emergency_ms: u64,
}
impl Settings {
    fn validate(&self) -> Result<()> {
        ensure!(
            (30..=3600).contains(&self.collection_seconds)
                && (10..=300).contains(&self.probe_seconds)
                && self.cooldown_seconds <= 3600
                && self.slow_ms > 0
                && self.slow_ms < self.warning_ms
                && self.warning_ms < self.critical_ms
                && self.critical_ms < self.emergency_ms
                && self.emergency_ms <= 86400000,
            "invalid settings"
        );
        Ok(())
    }
    pub fn apply(&self, c: &mut Config) {
        c.scheduler.interval_seconds = self.collection_seconds;
        c.probe.interval_seconds = self.probe_seconds;
        c.feishu.cooldown_seconds = self.cooldown_seconds;
        let t = &mut c.thresholds;
        t.slow_query_ms = self.slow_ms;
        t.warning_query_ms = self.warning_ms;
        t.critical_query_ms = self.critical_ms;
        t.emergency_query_ms = self.emergency_ms;
    }
    pub fn defaults(c: &Config) -> Self {
        let t = &c.thresholds;
        Self {
            collection_seconds: c.scheduler.interval_seconds,
            probe_seconds: c.probe.interval_seconds,
            cooldown_seconds: c.feishu.cooldown_seconds,
            slow_ms: t.slow_query_ms,
            warning_ms: t.warning_query_ms,
            critical_ms: t.critical_query_ms,
            emergency_ms: t.emergency_query_ms,
        }
    }
}
fn settings(db: &Connection, c: &Config) -> Result<(i64, Option<Settings>)> {
    let row = db
        .query_row(
            "SELECT revision,body FROM settings WHERE source=?",
            [c.instances[0].source(&c.service.log_dir)],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    let values = row
        .1
        .map(|v| serde_json::from_str::<Settings>(&v))
        .transpose()?;
    if let Some(v) = &values {
        v.validate()?;
    }
    Ok((row.0, values))
}
pub fn versioned(c: &Config) -> Result<(i64, Settings)> {
    if !c.access_db.try_exists()? {
        return Ok((0, Settings::defaults(c)));
    }
    let db = Connection::open_with_flags(&c.access_db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(100))?;
    let (version, value) = settings(&db, c)?;
    Ok((version, value.unwrap_or_else(|| Settings::defaults(c))))
}
pub fn effective(c: &Config) -> Result<Settings> {
    Ok(versioned(c)?.1)
}
async fn current(
    State(a): State<Auth>,
    Extension(p): Extension<Principal>,
    Path(idx): Path<usize>,
) -> Reply {
    if p.role == "viewer" {
        return Err(Code::FORBIDDEN);
    }
    let c = a.configs.get(idx).ok_or(Code::NOT_FOUND)?;
    if !p.allows(c) {
        return Err(Code::FORBIDDEN);
    }
    let (revision, body) = settings(
        &writable(&a.file).map_err(|_| Code::SERVICE_UNAVAILABLE)?,
        c,
    )
    .map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let db = writable(&a.file).map_err(|_| Code::SERVICE_UNAVAILABLE)?;
    let history=db.prepare("SELECT version,at,actor,previous,body FROM revisions WHERE source=? ORDER BY version DESC LIMIT 20").and_then(|mut q|q.query_map([c.instances[0].source(&c.service.log_dir)],|r|Ok(json!({"version":r.get::<_,i64>(0)?,"time":r.get::<_,i64>(1)?,"actor":r.get::<_,String>(2)?,"previous":r.get::<_,Option<String>>(3)?,"body":r.get::<_,Option<String>>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()).map_err(|_|Code::SERVICE_UNAVAILABLE)?;
    let applied = crate::store::Store::open_existing(c, false)
        .ok()
        .and_then(|s| {
            s.query_row("SELECT v FROM state WHERE k='applied_revision'", [], |r| {
                r.get::<_, String>(0)
            })
            .ok()
        })
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(Json(json!({"applied":applied,"history":history,"defaults":Settings::defaults(c),"revision":revision,"overridden":body.is_some(),"values":body.unwrap_or_else(||Settings::defaults(c))})).into_response())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    revision: i64,
    values: Value,
}
async fn update(
    State(a): State<Auth>,
    Extension(p): Extension<Principal>,
    Path(idx): Path<usize>,
    Json(input): Json<Update>,
) -> Reply {
    if !matches!(p.role.as_str(), "admin" | "operator") {
        return Err(Code::FORBIDDEN);
    }
    let c = a.configs.get(idx).ok_or(Code::NOT_FOUND)?.clone();
    if !p.allows(&c) {
        return Err(Code::FORBIDDEN);
    }
    let values: Option<Settings> =
        serde_json::from_value(input.values).map_err(|_| Code::BAD_REQUEST)?;
    if let Some(v) = &values {
        v.validate().map_err(|_| Code::BAD_REQUEST)?;
    }
    change(a, p, move |db, p| {
        let (revision, previous) = settings(db, &c)?;
        ensure!(input.revision == revision, "stale");
        let body = values.map(|v| serde_json::to_string(&v)).transpose()?;
        db.execute(
            "INSERT INTO revisions VALUES(?,?,unixepoch(),?,?,?)",
            params![
                c.instances[0].source(&c.service.log_dir),
                revision + 1,
                p.name,
                previous.map(|v| serde_json::to_string(&v)).transpose()?,
                body
            ],
        )?;
        db.execute(
            "INSERT OR REPLACE INTO settings VALUES(?,?,?)",
            params![
                c.instances[0].source(&c.service.log_dir),
                revision + 1,
                body
            ],
        )?;
        audit(
            db,
            &p.name,
            if body.is_some() {
                "settings"
            } else {
                "restore"
            },
            &format!("{} v{}", c.instances[0].name, revision + 1),
        )?;
        Ok(json!({"revision":revision+1}))
    })
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    period: String,
    input_hash: String,
    generated: i64,
    decision: String,
    cost_micros: Option<u32>,
}
async fn review(
    State(a): State<Auth>,
    Extension(p): Extension<Principal>,
    Path(idx): Path<usize>,
    Json(input): Json<Review>,
) -> Reply {
    let cfg = a.configs.get(idx).ok_or(Code::NOT_FOUND)?.clone();
    if !matches!(p.role.as_str(), "admin" | "operator") || !p.allows(&cfg) {
        return Err(Code::FORBIDDEN);
    }
    if !matches!(
        input.decision.as_str(),
        "accepted" | "rejected" | "uncertain"
    ) {
        return Err(Code::BAD_REQUEST);
    }
    change(a, p, move |control, p| {
        let db = crate::store::Store::open_existing(&cfg, true)?;
        db.busy_timeout(std::time::Duration::from_millis(200))?;
        crate::analysis::review(
            &db,
            &input.period,
            &input.decision,
            input.cost_micros,
            Some((&input.input_hash, input.generated)),
        )?;
        audit(
            control,
            &p.name,
            "review",
            &format!(
                "{} {} {}",
                cfg.instances[0].name, input.period, input.decision
            ),
        )?;
        Ok(json!({"ok":true}))
    })
    .await
}
pub fn routes(a: Auth) -> Router {
    Router::new()
        .route("/api/login", post(login))
        .route("/api/review/{idx}", post(review))
        .route("/api/logout", post(logout))
        .route(
            "/api/me",
            get(|Extension(p): Extension<Principal>| async move { Json(p) }),
        )
        .route("/api/users", get(users).post(edit))
        .route("/api/settings/{idx}", get(current).post(update))
        .with_state(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Auth) {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Config::load(std::path::Path::new("config/file.example.toml")).unwrap();
        c.service.data_dir = tmp.path().to_owned();
        c.access_db = tmp.path().join("web-access.sqlite3");
        initialize(&c, "owner", false, "testing password 1").unwrap();
        let access = Access::new(&[c], true).unwrap();
        (tmp, access)
    }
    async fn sign(a: &Auth) -> (String, Principal) {
        let r = login(
            State(a.clone()),
            ConnectInfo("127.0.0.1:45321".parse().unwrap()),
            Json(Login {
                username: "owner".into(),
                password: "testing password 1".into(),
            }),
        )
        .await
        .unwrap();
        let cookie = r.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(
            cookie.contains("HttpOnly")
                && cookie.contains("SameSite=Strict")
                && cookie.contains("Secure")
        );
        let raw = cookie
            .split_once('=')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let p = a.authenticate(&raw).await.unwrap();
        (raw, p)
    }
    #[tokio::test]
    async fn revoke_and_expire() {
        let (_tmp, a) = fixture();
        let (raw, p) = sign(&a).await;
        let db = writable(&a.file).unwrap();
        assert!(lookup(&db, &raw).unwrap().is_none());
        let _ = logout(State(a.clone()), Extension(p)).await.unwrap();
        assert!(a.authenticate(&raw).await.is_none());
        let (raw, _) = sign(&a).await;
        db.execute("UPDATE sessions SET expires=0", []).unwrap();
        assert!(a.authenticate(&raw).await.is_none());
        let (raw, _) = sign(&a).await;
        initialize(&a.configs[0], "owner", true, "replacement password 2").unwrap();
        assert!(a.authenticate(&raw).await.is_none());
    }
    #[tokio::test]
    async fn roles_revision_and_restore() {
        let (_tmp, a) = fixture();
        let (_, admin) = sign(&a).await;
        let mut viewer = admin.clone();
        viewer.role = "viewer".into();
        assert_eq!(
            users(State(a.clone()), Extension(viewer.clone()))
                .await
                .unwrap_err(),
            Code::FORBIDDEN
        );
        assert_eq!(
            current(State(a.clone()), Extension(viewer), Path(0))
                .await
                .unwrap_err(),
            Code::FORBIDDEN
        );
        let cfg = &a.configs[0];
        let mut v = effective(cfg).unwrap();
        let apply = |revision, values| {
            update(
                State(a.clone()),
                Extension(admin.clone()),
                Path(0),
                Json(Update { revision, values }),
            )
        };
        v.probe_seconds = 1;
        assert_eq!(apply(0, json!(v)).await.unwrap_err(), Code::BAD_REQUEST);
        v.probe_seconds = 20;
        let _ = apply(0, json!(v)).await.unwrap();
        assert_eq!(effective(cfg).unwrap(), v);
        assert_eq!(apply(0, Value::Null).await.unwrap_err(), Code::CONFLICT);
        let _ = apply(1, Value::Null).await.unwrap();
        assert_eq!(effective(cfg).unwrap(), Settings::defaults(cfg));
        let self_edit = Edit {
            username: "owner".into(),
            role: "viewer".into(),
            enabled: false,
            create: false,
            instances: vec![],
            password: None,
        };
        assert_eq!(
            edit(State(a.clone()), Extension(admin), Json(self_edit))
                .await
                .unwrap_err(),
            Code::CONFLICT
        );
    }
    #[tokio::test]
    async fn scoped_grants_revoke_sessions() {
        let (_tmp, a) = fixture();
        let (_, p) = sign(&a).await;
        let name = a.configs[0].instances[0].name.clone();
        let make = |instances: Vec<String>, create| Edit {
            username: "ops".into(),
            role: "operator".into(),
            enabled: true,
            create,
            password: create.then(|| "sample testing only".into()),
            instances,
        };
        let _ = edit(
            State(a.clone()),
            Extension(p.clone()),
            Json(make(vec![name], true)),
        )
        .await
        .unwrap();
        let db = writable(&a.file).unwrap();
        db.execute(
            "INSERT INTO sessions VALUES('testkey','ops',unixepoch()+80)",
            [],
        )
        .unwrap();
        let who = lookup(&db, "testkey").unwrap().unwrap();
        assert!(who.allows(&a.configs[0]));
        let mut other = a.configs[0].clone();
        other.instances[0].name = "unrelated".into();
        assert!(!who.allows(&other));
        let _ = edit(State(a.clone()), Extension(p), Json(make(vec![], false)))
            .await
            .unwrap();
        assert!(lookup(&db, "testkey").unwrap().is_none());
    }
    #[tokio::test]
    async fn review_requires_current_model_and_grant() {
        let (t, a) = fixture();
        let (_, p) = sign(&a).await;
        let call = |user, version| {
            review(
                State(a.clone()),
                Extension(user),
                Path(0),
                Json(Review {
                    period: "d".into(),
                    input_hash: "hash".into(),
                    generated: version,
                    decision: "accepted".into(),
                    cost_micros: Some(42),
                }),
            )
        };
        let mut viewer = p.clone();
        viewer.role = "viewer".into();
        assert_eq!(call(viewer.clone(), 5).await.unwrap_err(), Code::FORBIDDEN);
        viewer.role = "operator".into();
        assert_eq!(call(viewer, 5).await.unwrap_err(), Code::FORBIDDEN);
        // Use a separate fixture store bound to the configured source.
        let db = Connection::open(t.path().join("state.sqlite3")).unwrap();
        db.execute_batch("CREATE TABLE state(k TEXT PRIMARY KEY,v TEXT);CREATE TABLE model_reviews(period,input_hash,model_at,decision,cost_micros,reviewed,PRIMARY KEY(period,input_hash,model_at));").unwrap();
        db.execute_batch(crate::analysis::SCHEMA).unwrap();
        db.execute(
            "INSERT INTO state VALUES('source',?)",
            [a.configs[0].instances[0].source(&a.configs[0].service.log_dir)],
        )
        .unwrap();
        db.execute("INSERT INTO analysis_results VALUES('d',0,10,'{}','hash','note',1,'test','suggestion',5)",[]).unwrap();
        assert_eq!(call(p.clone(), 4).await.unwrap_err(), Code::CONFLICT);
        let _ = call(p, 5).await.unwrap();
        assert_eq!(
            db.query_row("SELECT cost_micros FROM model_reviews", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            42
        );
    }
    #[test]
    fn rate_limit_and_validation() {
        let (_tmp, a) = fixture();
        let ip = "127.0.0.1".parse().unwrap();
        for _ in 0..10 {
            assert!(a.permit(ip));
        }
        assert!(!a.permit(ip));
        assert!(!username(".. /"));
        assert!(!password_ok("short"));
    }
}
