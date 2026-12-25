mod access;
mod analysis;
mod archive;
mod backend;
mod cloud;
mod coverage;
mod evidence;
mod graph;
mod health;
mod history;
mod monitor;
mod overview;
mod performance;
mod recovery;
mod storage;
mod tls;
mod topology;
mod web;
use futures_util::{StreamExt, stream};
mod worker;
use tokio::sync::{Mutex, Semaphore};
use worker::worker;
mod config;
mod probe;
mod slow;
mod store;
#[cfg(windows)]
mod windows;

use anyhow::{Result, ensure};
mod cli;
use clap::Parser;
use cli::{Cli, Cmd};
use config::Config;

use reqwest::Client;

use std::{fs, time::Duration};

use tokio::time;

fn main() -> Result<()> {
    let args = Cli::parse();
    #[cfg(windows)]
    if matches!(args.command, Cmd::Service) {
        return windows::serve();
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(start(args, shutdown()))
}
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM");
        tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
fn http_client() -> Result<Client> {
    http_builder().build().map_err(Into::into)
}
fn http_builder() -> reqwest::ClientBuilder {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        #[expect(
            deprecated,
            reason = "match the existing SQLx ring provider on all deployment targets"
        )]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .https_only(true)
}
async fn start(args: Cli, stop: impl Future<Output = ()>) -> Result<()> {
    if let Cmd::PerfCheck { path } = &args.command {
        return performance::run(path);
    }
    if let Cmd::Replay { path } = args.command {
        ensure!(fs::metadata(&path)?.len() <= 1048576, "replay too large");
        let rows: Vec<probe::Thread> = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| anyhow::anyhow!("invalid thread replay"))?;
        println!("{}", probe::analyze(&rows));
        return Ok(());
    }
    let cfg = Config::load(&args.config)?;
    ensure!(
        args.instance
            .as_ref()
            .is_none_or(|name| cfg.instances.iter().any(|i| &i.name == name)),
        "unknown instance"
    );
    if recovery::handle(&args.command, &cfg, args.instance.is_some())? {
        return Ok(());
    }
    if let Cmd::WebAdmin { username, reset } = args.command {
        return access::bootstrap(&cfg, &username, reset);
    }
    if matches!(args.command, Cmd::CheckConfig) {
        tls::check(&cfg)?;
        println!("configuration valid");
        return Ok(());
    }
    if let Cmd::Overview(ref opts) = args.command {
        let mut configs = cfg.split()?;
        configs.retain(|c| {
            args.instance
                .as_ref()
                .is_none_or(|name| *name == c.instances[0].name)
        });
        ensure!(!configs.is_empty(), "unknown instance");
        return overview::run(opts, &configs);
    }
    let web_addr = cfg
        .web
        .as_ref()
        .filter(|w| w.enabled && args.command.daemon())
        .map(|w| w.listen);
    if let Cmd::Web { listen } = args.command {
        let addr = listen
            .or_else(|| cfg.web.as_ref().map(|w| w.listen))
            .unwrap_or("127.0.0.1:19181".parse()?);
        let mut configs = cfg.split()?;
        configs.retain(|c| {
            args.instance
                .as_ref()
                .is_none_or(|n| n == &c.instances[0].name)
        });
        tokio::select! {_=stop=>return Ok(()),r=web::serve(Some(addr),&configs)=>return r}
    }

    let listen = cfg
        .health
        .as_ref()
        .filter(|h| h.enabled && args.command.daemon())
        .map(|h| h.listen);
    let fleet = std::sync::Arc::new(Fleet {
        health: health::Health::default(),
        http: Default::default(),
        slots: Semaphore::new(cfg.max_concurrent_instances),
        jobs: Semaphore::new(2),
        writers: Semaphore::new(2),
        sender: Mutex::new(None),
    });
    let mut configs = cfg.split()?;
    configs.retain(|c| {
        args.instance
            .as_ref()
            .is_none_or(|name| *name == c.instances[0].name)
    });
    ensure!(!configs.is_empty(), "unknown instance");
    ensure!(
        configs.len() == 1 || !matches!(args.command, Cmd::Report { llm: true, .. }),
        "select one instance for model analysis"
    );
    ensure!(
        configs.len() == 1 || !matches!(args.command, Cmd::Review { .. }),
        "select one instance for review"
    );
    if matches!(args.command, Cmd::TestAlert) {
        ensure!(
            configs.len() == 1,
            "test-alert needs --instance in fleet mode"
        );
        let c = &configs[0];
        ensure!(c.feishu.enabled, "feishu disabled");
        return cloud::send(
            fleet.http()?,
            &c.feishu,
            &format!("mysql-watch {} 测试通知", c.instances[0].name),
        )
        .await;
    }
    if matches!(args.command, Cmd::Topology) {
        return topology::show(&configs);
    }
    for c in &configs {
        fleet.health.register(c);
    }
    let ui = async {
        if let Err(e) = web::serve(web_addr, &configs).await {
            eprintln!("Web UI unavailable: {e}");
        }
        std::future::pending::<Result<()>>().await
    };
    tokio::pin!(ui);
    let server = health::serve(listen, fleet.health.clone());
    tokio::pin!(server);
    let (shutdown, stop_workers) = tokio::sync::watch::channel(());
    let mut tasks = stream::iter(configs.iter().map(|cfg| async {
        let name = &cfg.instances[0].name;
        let result=if args.command.daemon(){
         let cfg=cfg.clone();let fleet=fleet.clone();let mut close=stop_workers.clone();
         // One serial runtime per configured instance. Keep blocking SQLite/fsync
         // off the control loop and other instances; share the fleet budgets.
         tokio::task::spawn_blocking(move||->Result<()>{
          let runtime=tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(3).build()?;
          runtime.block_on(async{tokio::select!{_=close.changed()=>Ok(()),result=worker(&cfg,&Cmd::Run,&fleet)=>result}})
         }).await.unwrap_or_else(|e|Err(e.into()))
        }else{worker(cfg,&args.command,&fleet).await};
        if let Err(e) = &result {
            eprintln!("[{name}] {e:#}");
        }
        result
    }))
    .buffer_unordered(configs.len());
    let mut failed = false;
    tokio::pin!(stop);
    loop {
        tokio::select! {
        _=&mut stop=>{
            if args.command.daemon() {
                let _ = shutdown.send(());
                while let Some(result) = tasks.next().await {
                    failed |= result.is_err();
                }
            }
            break
        },
        result=&mut server=>return result,
        result=&mut ui=>return result,
        item=tasks.next()=>match item{Some(result)=>failed|=result.is_err(),None=>break}
        }
    }
    ensure!(!failed, "one or more instances failed");
    Ok(())
}
struct Fleet {
    health: health::Health,
    http: std::sync::OnceLock<Result<Client>>,
    slots: Semaphore,
    jobs: Semaphore,
    writers: Semaphore,
    sender: Mutex<Option<time::Instant>>,
}

impl Fleet {
    fn http(&self) -> Result<&Client> {
        self.http.get_or_init(http_client).as_ref().map_err(|e| {
            anyhow::anyhow!("HTTPS client unavailable, check system CA certificates: {e}")
        })
    }
}
