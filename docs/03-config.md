# 03 · 数据源、配置与权限

[手册目录](README.md) · [完整模板](../config/mysql-watch.example.toml) · [配置校验](../src/config.rs)

## 选哪种模式

| mode | 已完成慢 SQL | 实时线程及锁 | 最小接入方式 |
|---|---|---|---|
| file | 本机可见的 MySQL FILE 慢日志 | 无 | 复制[文件模板](../config/file.example.toml)，修改 slow_file |
| cloud-only | 腾讯云 CDB 接口 | 无 | 配置 region、cdb- 开头的 instance_id 和云凭据 |
| direct | 可选 slow_file，省略时只有现场 | 有 | 参考[双实例直连](../config/direct.example.toml)，启用各自的 mysql 段 |
| hybrid | 腾讯云 CDB 接口 | 有 | 配置云来源并启用同实例的 mysql 段 |

直连和混合模式必须开启 MySQL，另两种模式不允许开启。云来源不填 slow_file。纯文件来源不需要业务库账号。文件目录应能读取轮转前后的文件。旧文件保留原文件身份，推荐连续数字后缀，避免 copytruncate。读取到不足一条的尾部时等待补齐，不能把文件暂时没有新增视为采集失败。

## 从双实例模板接入

1. 复制模板并保留原目录层次。为每个来源分配唯一、稳定的实例名。cluster 仅用于展示分组。配置调整前检查 data_dir、log_dir、slow_file、证书路径的实际位置。
2. 在每个 `[[instances]]` 后紧跟专属 `[instances.mysql]`、`[instances.feishu]` 等子表。TOML 后续字段属于最近声明的表。全局 max_concurrent_instances 必须放在第一个表之前。
3. 直连模板分别读取 MW_A_HOST、MW_A_USER、MW_A_PASS 和对应 MW_B_*。host_env 填环境变量名，变量内容填可验证证书身份的主机名或 IP，端口单独配置。生产密钥由实际服务身份获取。
4. 从一台开始执行 `mysql-watch --instance orders-a doctor`，验证后运行 `mysql-watch --instance orders-a once --no-notify` 和 `mysql-watch --instance orders-a status`。对第二台重复上述检查，最后用整份配置启动 run。
5. 新增或移动实例时保留旧目录与原配置。来源标识与实例名、源信息、日志路径有关。不能通过复制旧数据库或修改内部状态实现换源。主机环境变量内容变化也需人工复核实际端点。

## 采集参数

以下数值取自随附模板。实例周期覆盖全局周期。Web 的在线覆盖整组优先，见[配置版本](06-web-api.md)。

| 字段 | 模板值 | 可用范围与含义 |
|---|---:|---|
| max_concurrent_instances | 2 | 1～16，同时采集的并发预算。实例数 1～64 不代表已测容量 |
| scheduler.interval_seconds | 30 | 30～3600 秒，实例用 collection_seconds |
| probe.interval_seconds | 10 | 10～300 秒，实例用 probe_seconds |
| scheduler.startup_lookback_seconds | 600 | 1～86400 秒，首次云端回看 |
| scheduler.overlap_seconds | 120 | 1～3600 秒，云端重叠窗口 |
| scheduler.reconcile_interval_seconds | 300 | 60～86400 秒，周期性回查 |
| scheduler.reconcile_lookback_seconds | 900 | 至少为重叠窗口，最多 86400 秒 |
| instances.mysql.running_critical_seconds | 30 | 5～86400 秒，线程当前状态持续时间 |
| feishu.cooldown_seconds | 300 | 0～3600 秒，低级别可识别重复组的冷却 |
| report.daily_hour / top_sql | 9 / 20 | 北京时间 0～23 时，榜单 1～100 条 |

## 直连权限按功能拆分

下表按代码使用的对象列出排查范围。让 DBA 在目标版本、隔离库和对应账号下验证可见性。不要直接套用管理员权限。程序不负责开启 Performance Schema 消费者。

| 功能 | 需核对的对象与限制 |
|---|---|
| 基础线程与锁 | performance_schema.threads、metadata_locks、data_lock_waits 的只读访问 |
| data_lock_objects | 另查 performance_schema.data_locks，用于定位数据锁对象 |
| long_transactions | information_schema.innodb_trx，跨会话可见性需单独评估 PROCESS |
| idle_probe | 要求 long_transactions，空闲时按预算补查长期事务 |
| statement_history | performance_schema.events_statements_history 及相应消费者。只取最近有限事件 |
| topology | performance_schema.replication_connection_status、replication_applier_status、replication_applier_status_by_worker。非所有目标都支持相同字段 |

建议逐项启用，每次记录新增查询量和时延。doctor 未触发的场景需用独立演练验证。常规与专项探测各有每滚动分钟 6 条预算，诊断可能顺延。SQL 返回行数限制不能保证扫描成本。

## 告警、业务映射和云接口

- 四档阈值 slow_query_ms、warning_query_ms、critical_query_ms、emergency_query_ms 默认依次为 1000、3000、10000、30000，必须为正且严格递增。扫描行数和分钟突增有独立规则。`[[rules]]` 按已知过程名和可选数据库收紧阈值，实例级规则列表替换全局列表。
- 通用构建显式填写 critical_tables，例如 `["shop.orders"]`，无重点表时填空数组。交付前把需要保留的内置过程名迁移成显式规则。自定义 `[[instances.services]]` 使用 name 及 user、host 中至少一项，精确匹配，歧义时不要推断责任方。
- 腾讯云默认读取 MYSQL_WATCH_TENCENT_SECRET_ID、MYSQL_WATCH_TENCENT_SECRET_KEY，临时凭据另配 MYSQL_WATCH_TENCENT_TOKEN。不同实例可在 instances.tencent 配置 secret_id_env、secret_key_env、token_env。标识必须匹配实例地域与实际访问范围。
- 云指标仅用于云来源。metrics 支持 CpuUseRate、Qps、ThreadsConnected、ThreadsRunning，不重复。cluster 开启时可指定 node_id。无值、权限不足和真实零值应分别处理。
- 飞书、在线管理、私有模型及远端存储默认不需要同时启用。先运行本地规则与历史查询，再分别接入[告警和模型](07-incidents.md)、[证书](05-security.md)和[存储](08-storage.md)。
