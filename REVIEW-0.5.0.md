# MySQL Watch 0.5.0 架构、运营与商业交付审查

**适合受控私有化试点。公开售卖仍需完成真实环境联调、正式包去内部标识及授权检查。** 本轮没有上线服务、触达客户、购买广告或启用收费。基准版本 0.4.0，Rust 2024，未声明 MSRV。

## 1. 已处理的风险

| 位置 | 严重度 | 条件、影响与处理 | 证据 |
|---|---|---|---|
| src/store.rs:269 | Major | 旧队列只记录正文，换群后重试会发往当前 Webhook。按实例绑定目标摘要，发现遗留队列目标未知或不同时暂停通知，保留数据并显示未就绪。 | isolated_destination_priority_and_cooldown |
| src/analysis.rs:148 | Major | 并发请求可重复计费，旧缓存只比较模型名。改为短事务预留、北京时间日限额和按端点及有效请求内容区分缓存。网络等待期间不持有 SQLite 写锁。 | cap_pending_cache_and_beijing_day_boundary、local_api_roundtrip |
| src/analysis.rs:188 | Major | 只校验值是数值，新增的任意字段名也可能随请求发出。固定字段及云指标白名单，拒绝未知键。 | aggregate_keys_must_be_known |
| src/analysis.rs:24 | Minor | 只有可见性丢失记录时，缺少的等待数据曾显示为零。聚合保留空值。 | redaction_and_stale_answer |
| src/health.rs:25、90 | Minor | 探测中断或缓存过期后仍可暴露旧计数。过期时取消旧指标，保留 mysql_watch_ready=0。 | cache_staleness_is_not_a_healthy_signal |
| src/store.rs:452、474 | Minor | 同类普通慢查询每轮都能通知，严重消息会排在普通积压之后。新增冷却、升级放行、到期优先级与本地投递计量。 | 队列测试覆盖重复、升级和紧急优先 |
| src/graph.rs:120 | Minor | 重点对象仅匹配原项目表。支持每实例精确库表配置，旧配置保留原选择。 | priority_is_schema_specific |
| src/history.rs:96、Cargo.toml | Informational | 本地审计库提示 chrono 停止维护。替换为 jiff，UTC 写入与北京时间报表分别验证。 | 旧版数据库升级、跨日及迟到重算测试 |

## 2. 模块边界与下一阶段风险

- 启动与调度。src/cli.rs 管理命令，src/main.rs 负责进程生命周期。src/store.rs:23 统一查询来源核验。配置和来源标识一致才读取历史。多实例共享进程、资源和网络出口，不能作为互不信任客户之间的隔离措施。
- 来源与证据。src/slow.rs:120 负责文件和云日志，src/probe.rs:147、346 约束 SQL 预算。跨表候选关系、队列推断和直接引擎证据仍需区分。源文件复制截断、同秒分页漂移、超出回查窗口仍需外部核对。
- 事故和存储。src/archive.rs:89 与 src/storage.rs:110 采用脏版本及已确认文件清单。持续大事故的重复导出和同步 SQLite I/O 仍可能拖慢本地调度，软配额只按检查时刻生效。下一轮应对高事件量、慢磁盘和异常关机做独立压测。
- 产品运营。src/overview.rs:108 按实例只读快照汇总，仅导出数字。缺数据时不以慢查询减少判定优化有效。跨实例没有全局一致读时点。实例别名、客户 SQL、模型内容不进入客户回顾，聚合数据仍应由客户确认后分享。
- 商业使用。订阅计量只用于试点运营，不能直接充当可审计账单。模型调用由客户主动发起，成本上限是请求次数。历史通知在目标不明时需要人工确认。不能承诺通知绝对不重复或模型结论一定正确。

## 3. 验证

- cargo fmt --all --check、严格 Clippy、41 项常规测试通过。另行运行 2 项隔离测试通过，覆盖 MySQL 8.4.13 TLS、事务、MDL、历史脱敏，以及本机模型接口模拟。没有发送真实飞书、模型或生产数据库请求。
- macOS 从解压包运行并验证双实例、就绪接口、Prometheus、本地分析与匿名 HTML。Linux musl 从解压包在无网络容器验证首次采集 2+1 条，重复采集 0+0 条和匿名报告。Windows GNU 交叉构建和二进制审计通过，未实机运行。0.4.0 文件样本升级后新增 0 条，历史仍有 2 条，SQLite integrity_check 通过。
- cargo audit --no-fetch 使用本地 1673 条公告，检查 256 个锁定依赖，替换时间依赖后未报告问题。没有刷新在线公告库。[声明许可清单](validation/0.5.0/) 基于 cargo tree 的平台普通依赖，三平台去重 196 项，不涵盖完整源代码和分发许可审查。
- [匿名演示](business/demo.html) 和 [内部经营测算](business/unit-economics.html) 已在本机 Chrome 渲染，测算函数覆盖示例、零成交和无正贡献的边界。

## 4. 发布判断

试点前先确认业务负责人、授权数据源、性能预算及退出流程。正式对外发布前需验收真实腾讯云和飞书、目标平台服务管理器、代码签名、第三方许可和回滚，按原方案做性能对照。具体方案见 [试点与盈利验证](business/试点与盈利验证.md)。
