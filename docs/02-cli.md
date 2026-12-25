# 02 · 命令行参考

[手册目录](README.md) · [参数定义](../src/cli.rs) · [命令分发](../src/main.rs)

通用格式为 `mysql-watch --config PATH [--instance NAME] COMMAND [OPTIONS]`。默认配置为当前目录的 `config/mysql-watch.toml`。查看具体参数用 `mysql-watch COMMAND --help`。以下按命令列出关键副作用，方括号表示可选部分。

| 命令 | 行为与限制 |
|---|---|
| `check-config` | 检查配置、证书和密钥匹配，不验证在线权限 |
| `doctor` | 实际检查存储连接与已配置来源，可能初始化本地库。不会验证所有按需查询 |
| `once [--no-notify]` | 采集一轮并持久化，可写远端。不带开关且启用通知时可能投递一条到期消息 |
| `run` | 常驻采集，按配置启动 Web、健康接口、维护任务、同步与通知 |
| `service` | 仅 Windows 服务管理器入口，交互运行使用 run |
| `status` | 本地状态、最近采集、待写和待发数量 |
| `gaps` | 最近 100 条未完成或异常慢日志窗口，含重试次数和关闭时间 |
| `delays` | 最近 100 次常驻进程内跳轮估计，区分 probe 和 slow |
| `topology` | 读取本地复制拓扑缓存，不主动查询实例 |
| `slow`、`top` | 过滤脱敏记录或累计耗时分组。参数见下文 |
| `report [--date DATE] [--hour H] [--llm]` | 默认昨日。小时 0～23，须提供日期。手动报告不发群消息，显式 --llm 可能产生费用 |
| `reviews` | 查看最近模型结果、来源时段、用量、复核和人工费用 |
| `review PERIOD DECISION [--cost-micros N]` | 写本地复核，取值 accepted、rejected、uncertain。时段取自 reviews |
| `incidents [--id ID]` | 查询事故及导出状态。按完整事故编号定位 |
| `timeline --incident ID` | 查看按时间排列的采样帧，支持有关联的消息编号 |
| `blockers --incident ID` | 提取阻塞关系，区分直接证据和候选 |
| `storage-read [--kind KIND] [--limit N]` | 从选定后端读取。默认 slow、10 条，范围 1～100 |
| `storage-sync [--backfill [--pages N]]` | 写远端，默认处理积压。补写模式可按正整数页数暂停 |
| `storage-verify` | 核对本地保留的六类记录与远端，低峰执行 |
| `cleanup [--dry-run]` | 预览或清理受管过期项。实际清理前停服备份 |
| `backup DIR` | 停服后备份全套部署，指定未存在的目标目录 |
| `verify-backup DIR` | 复核校验清单和数据库完整性 |
| `restore DIR` | 从备份恢复，原配置的两处目标目录必须不存在 |
| `resume-restored` | 核对后解除隔离，重新允许后续采集和外发 |
| `web-admin USER [--reset]` | 本机初始化首位管理员或重置已有管理员密码 |
| `web [--listen IP:PORT]` | 独立 Web 进程，登录和配置操作会写控制库 |
| `overview [--end DATE] [--days N] [--html PATH]` | 默认截至昨日的 7 天，1～31 天。默认输出 JSON，HTML 仅写新文件 |
| `test-alert` | **真实发群**。只能使用已授权测试群，确认目标后执行 |
| `replay PATH` | 离线读取不超过 1 MiB 的线程 JSON，无需部署配置 |
| `perf-check PATH` | 离线读取不超过 64 KiB 的性能 JSON，只有 pass 返回成功 |

## 查询与输出

~~~sh
mysql-watch --instance east slow --since 6h --min-ms 2500 --limit 50
mysql-watch --instance east top --date 2026-12-23 --min-duration 3s
mysql-watch --instance east report --date 2026-12-23 --hour 8
mysql-watch --instance east incidents
~~~

日期按北京时间。慢日志默认最近 24 小时，`--since` 使用正整数和 s、m、h、d。`--procedure` 过滤已识别过程名。`--min-ms` 和 `--min-duration` 二选一。默认 20 条，最多 1000 条。固定日期与滚动窗口建议分开使用。存储类型为 slow、incident、frame、metric、analysis、tick。

多实例默认分别执行，输出可能交错。模型分析、写复核及测试通知须明确选定一个实例。备份、恢复与解除隔离使用全部署。命令非零退出时检查标准错误和各实例的 status，某个实例失败不会撤销其他实例已完成的写入。自动化读取时使用明确的实例和输出格式，普通控制台输出可能带实例标题。
