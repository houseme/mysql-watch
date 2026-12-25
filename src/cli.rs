use crate::overview;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
#[derive(Parser)]
#[command(
    version,
    about = "MySQL Watch · 本地慢查询分析、锁等待取证与运营报告",
    after_help = "离线试用  mysql-watch --config config/fleet.example.toml once --no-notify\n客户回顾  mysql-watch --config config/fleet.example.toml overview --days 7 --html review.html"
)]
pub(crate) struct Cli {
    #[arg(long, global = true, default_value = "config/mysql-watch.toml")]
    pub(crate) config: PathBuf,
    #[command(subcommand)]
    pub(crate) command: Cmd,
    #[arg(long, global = true)]
    pub(crate) instance: Option<String>,
}
#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// 校验配置，不访问数据库或发送通知
    CheckConfig,
    /// 离线校验 A1/B1/B2/A2 四阶段性能数据
    PerfCheck { path: PathBuf },
    /// 查看采集缺口
    Gaps,
    /// 查看常驻采集和探测跳过的调度周期
    Delays,
    /// 对完整部署执行离线备份
    Backup { directory: PathBuf },
    /// 检查备份校验值和数据库完整性
    VerifyBackup { directory: PathBuf },
    /// 恢复至原配置指定的空目录，恢复后默认隔离
    Restore { directory: PathBuf },
    /// 核实恢复目标后显式解除隔离
    ResumeRestored,
    /// 查看模型用量、来源时间与人工评估
    Reviews,
    /// 人工复核模型建议
    Review {
        period: String,
        #[arg(value_parser=["accepted","rejected","uncertain"])]
        decision: String,
        #[arg(long)]
        cost_micros: Option<u32>,
    },
    /// 逐键核对保留的监控数据和远端内容
    StorageVerify,
    /// 同步本地积压，可显式补写已保留的历史
    StorageSync {
        #[arg(long)]
        backfill: bool,
        /// 本次最多回填多少页，停止后可续传
        #[arg(long,requires="backfill",value_parser=clap::value_parser!(u32).range(1..))]
        pages: Option<u32>,
    },
    /// 从配置的存储后端读取最新记录
    StorageRead {
        #[arg(long, default_value = "slow")]
        kind: String,
        #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=100))]
        limit: u32,
    },
    /// 本机初始化管理员，重置已有账号需显式 --reset
    WebAdmin {
        username: String,
        #[arg(long)]
        reset: bool,
    },
    /// 单独启动 Web 管理界面，不启动采集或外部通知
    Web {
        #[arg(long)]
        listen: Option<std::net::SocketAddr>,
    },
    /// 从本地状态汇总运营数据，默认输出 JSON，可导出脱敏 HTML
    Overview(overview::Overview),
    /// 检查本地存储并实际读取配置的数据源，不推进采集游标
    Doctor,
    /// 启动常驻监控，按配置发送通知
    Run,
    /// 采集一轮，首次验证建议指定 --no-notify
    Once {
        #[arg(long)]
        no_notify: bool,
    },
    /// 查看本地采集状态及通知积压
    Status,
    /// 查看各实例最近一次只读角色及复制来源观测
    Topology,
    /// 查询脱敏慢日志
    Slow(Filter),
    /// 按累计耗时查看慢查询分组
    Top(Filter),
    /// 生成日报或小时报，仅 --llm 可调用已启用的模型
    Report {
        #[arg(long)]
        llm: bool,
        #[arg(long,requires="date",value_parser=clap::value_parser!(u32).range(0..24))]
        hour: Option<u32>,
        #[arg(long)]
        date: Option<jiff::civil::Date>,
    },
    /// 列出近期事故与待归档状态
    Incidents {
        #[arg(long)]
        id: Option<String>,
    },
    /// 展开事故时间线
    Timeline {
        #[arg(long)]
        incident: String,
    },
    /// 查看数据锁证据及 MDL 候选关系
    Blockers {
        #[arg(long)]
        incident: String,
    },
    /// 清理已过期的受管文件，--dry-run 仅预览
    Cleanup {
        #[arg(long)]
        dry_run: bool,
    },
    /// 离线回放脱敏线程样本
    Replay { path: PathBuf },
    /// 向已配置的飞书群发送真实测试消息
    TestAlert,
    #[cfg(windows)]
    /// Windows 服务管理器入口
    Service,
}
#[derive(clap::Args)]
pub(crate) struct Filter {
    #[arg(long,default_value="24h",value_parser=duration)]
    pub(crate) since: i64,
    #[arg(long)]
    pub(crate) date: Option<jiff::civil::Date>,
    #[arg(long)]
    pub(crate) procedure: Option<String>,
    #[arg(long, default_value_t = 0.)]
    pub(crate) min_ms: f64,
    #[arg(long,value_parser=duration,conflicts_with="min_ms")]
    pub(crate) min_duration: Option<i64>,
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: usize,
}
fn duration(s: &str) -> Result<i64, String> {
    let (n, unit) = s
        .split_at_checked(s.len().saturating_sub(1))
        .ok_or("invalid duration")?;
    let scale = match unit {
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        "s" => 1,
        _ => return Err("use s/m/h/d".into()),
    };
    n.parse::<i64>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|n| (1..=315360000).contains(n))
        .ok_or_else(|| "invalid duration".into())
}
impl Cmd {
    pub(crate) fn daemon(&self) -> bool {
        match self {
            Self::Run => true,
            #[cfg(windows)]
            Self::Service => true,
            _ => false,
        }
    }
}
