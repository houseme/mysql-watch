# 09 · 健康指标与故障处理

[手册目录](README.md) · [告警与证据](07-incidents.md) · [恢复手册](08-storage.md)

## 先判断是否还有可信数据

以下示例只在本机访问默认示例端口。需要 run 或 Windows 服务启动时设置 health.enabled = true，监听 127.0.0.1:19180。健康接口独立于 Web 权限系统。

~~~sh
curl -fsS http://127.0.0.1:19180/healthz
curl -sS -i http://127.0.0.1:19180/readyz
curl -fsS http://127.0.0.1:19180/metrics
mysql-watch status
mysql-watch gaps
mysql-watch delays
~~~

healthz 返回 ok 只证明进程能响应。readyz 反映本地快照，首次更新前或任一实例未就绪时可返回 503。快照约每 5 秒更新，超过 20 秒的旧值不作有效信号。metrics 从缓存输出数值，无需额外探测 MySQL。缺失指标不能自动填零。

## 值班面板

以下指标加前缀 `mysql_watch_`，按 instance 标签定位。建议先记录正常工作日与高峰基线，再决定何时通知。

| 关注项 | 指标后缀 | 初步判读 |
|---|---|---|
| 就绪 | ready、collection_lag_seconds、circuit_open | 就绪为零时先查最后成功时间、探测失败与磁盘状态 |
| 调度 | probe_lag_ms、slow_lag_ms、skipped_total | 延迟高且写入正常时查主机休眠、时间调整、CPU 或任务预算 |
| 采集 | collection_total、collection_errors_total、collection_gaps_total、collection_duration_seconds | 缺口是连续失败区间，不能换算成丢失 SQL 条数 |
| 现场 | running_queries、lock_waits、blocked_connections | 区分 MDL 等待与数据锁阻塞连接数。仅在样本有效时解释 |
| 本地持久化 | storage_bytes、sqlite_write_ms、flush_ms | 分开看 SQLite 事务、文件刷盘和所在卷剩余空间 |
| 远端 | storage_failed、outbox_records、outbox_bytes、outbox_oldest_seconds、storage_last_success_timestamp | 积压长期增长且最老年龄增加，说明同步落后 |
| 通知 | delivery_blocked、pending_notifications、notification_failures_total、notification_cooldown_seconds | 先区分目的地不匹配、限流和投递失败 |

示例 PromQL 用于看就绪状态和积压的变化。还要由采集系统监控抓取失败，避免进程退出后曲线消失却未告警。

~~~promql
mysql_watch_ready == 0
~~~

~~~promql
(mysql_watch_outbox_records > 0) and (mysql_watch_outbox_oldest_seconds > 300)
~~~

300 秒为值班示例，需按目标恢复时间与退避设置调整。确认积压是条数、字节还是最老年龄异常。估算剩余缓冲时间时，用可用预算减去临时空间预留，再除以实测的目录净增长速率。队列 payload 字节不含 SQLite 索引、WAL 和归档占用。

## 按症状处理

| 症状 | 优先检查 | 处理与复验 |
|---|---|---|
| 新部署看不到历史 | 来源模式、样本日期、实际目录、Web 实例授权 | 用固定日期 slow 查询。仅探测模式没有完成慢日志 |
| source mismatch 或端点变化 | 实例名、配置位置、日志路径、区域、环境变量实际端点 | 恢复原映射，或为新源创建新目录。不要改写内部指纹 |
| 文件停采 | 读取权限、记录是否完整、轮转顺序及旧文件是否被压缩或移除 | 保护现有文件和游标，恢复确切原文件，再观察 gaps 是否关闭 |
| 云端窗口没有推进 | 地域、临时令牌、分页总数变化、窗口过密、时钟异常 | 恢复来源后由下一轮重试。缺失历史已超上游保留时记录不可恢复区间 |
| database is locked | 是否运行第二个写入者、日报和采集并发、磁盘延迟 | 停止重复写入者。报告有有限重试，仍失败则保留日志和本地库，低峰重算 |
| 存储端不可用 | 目标库、CA、证书、权限、存储连接错误分类和网络 | 恢复原目标，观察队列下降。自动追平后停服低峰对账 |
| 无告警 | 是否启用、是否为 --no-notify、重复组冷却、429、目标校验和队列容量 | 恢复原群路由，核对入队、重试和确认。禁止向未知群试发 |
| Web 打不开 | 是否启动 web、管理员是否初始化、端口占用、实际监听地址 | 先检查服务日志，再核查[认证错误表](06-web-api.md)。采集器可能正常运行 |
| 归档一直 pending | 目录权限、磁盘容量、后台维护和导出冲突 | 先读 timeline，排除阻塞后确认 manifest 更新 |
| 模型无新结果 | 日期、保留期、磁盘压力、缓存、调用上限、令牌与 TLS | 先读本地结论，核对复核时段，避免重复计费 |

## 交接模板

~~~text
实例别名与模式 / 版本 / 时区
发现时间 / 最后可信样本 / 观测缺口
事故编号 / 消息编号 / 证据级别 / 未知项
业务影响 / 现场等待 / 远端与通知积压
已执行操作 / 操作时间 / 结果 / 回退点
恢复判据 / 实际恢复时间 / 后续负责人
~~~

对外发出前检查路径、身份、业务表名、网络信息和日志内容。未经许可不包含原始 SQL、私钥、密码、会话或 Webhook。
