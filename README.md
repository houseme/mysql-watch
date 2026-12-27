# mysql-watch 0.11.0

源码仓库的[中文手册](docs/README.md)按使用场景组织。首次使用可从[离线验收](docs/01-quickstart.md)开始。上线前请核对[证书与账号](docs/05-security.md)、[备份恢复](docs/08-storage.md)和[放行条件](docs/11-validation.md)。值班时可直接查阅[命令速查](docs/02-cli.md)与[故障处理](docs/09-operations.md)。

[产品与技术路线图](ROADMAP.md) · 查看当前能力、迭代优先级、验收条件与试点计划。

## 0.11.0 值班监控台

登录后顶部列出已授权实例的最新采集状态、正在处理的事故和待发消息。选择北京时间的已结束自然日，可与同日期的 report 和 overview --days 1 --end 对照。趋势及覆盖率按窗口计算，当前锁、队列、容量和拓扑仍为最近样本。

慢查询支持每页追加 100 条，同秒按本地行号区分。筛选和排序针对已加载范围。管理员和已授权运维员可以在模型复核页查看建议、用量和费用。保存复核不会发起模型调用，结果已变化时须刷新后复核。详见[接口说明](docs/06-web-api.md)。

## 0.10.2 TLS 与双向认证

按需把以下字段合并到已有配置段。不要重复声明同一个 TOML 表。路径相对配置文件目录解析。示例见 [完整配置](config/mysql-watch.example.toml) 和 [双实例直连配置](config/direct.example.toml)。

| 配置位置 | 单向 TLS | 双向 TLS |
|---|---|---|
| [web] | 配置 tls_cert、tls_key。非回环监听另需 public_host | 增加 tls_client_ca，握手必须提供受信任的客户端证书，之后仍需账号登录与实例授权 |
| [instances.mysql] | 默认核验服务器身份，可通过 ca 指定 CA | 每个实例单独填写 mtls 的 cert 与 key |
| [storage.remote] | MySQL 和 PostgreSQL 默认核验服务器身份，可通过 ca 指定 CA | 配置独立 mtls。禁止与 insecure_loopback 同用 |
| [llm] | 仅 HTTPS。未配置 ca 时使用系统信任库，配置后只使用指定 CA | 私有模型可设置独立 mtls，仍需 API 令牌 |

~~~toml
[web]
enabled = true
listen = "127.0.0.1:19481"
public_host = "localhost"
tls_cert = "certs/server-chain.pem"
tls_key = "certs/server.key"
tls_client_ca = "certs/web-clients-ca.pem"
~~~

只需单向 HTTPS 时省略 tls_client_ca。仅本机 Web 可不配置证书使用 HTTP。健康端口保持独立，仅监听回环地址。飞书和腾讯云继续使用系统信任的 HTTPS，不会加载数据库或模型身份。SQLite 是本地文件，以上 TLS 配置不提供静态文件加密。

数据库和模型客户端在对应配置段使用如下格式，每个目标分别设置文件路径。远端服务也须配置为强制验证客户端证书，只有客户端提供身份无法保证对方要求双向认证。原有用户名和密码、令牌配置保留。

~~~toml
ca = "certs/endpoint-ca.pem"
mtls = { cert = "certs/client-chain.pem", key = "certs/client.key" }
~~~

1. 证书使用 PEM，证书链从叶证书开始，私钥使用未加密的 PEM 文件。服务端证书需与实际连接域名或 IP 匹配。私钥只允许服务身份读取，放在数据目录和日志目录之外。各服务分别使用独立身份。
2. 用运行服务的账号执行 `mysql-watch --config config/mysql-watch.toml check-config`。此步骤在本地解析证书、检查密钥匹配和 CA 文件，不连接数据库。实际信任链、有效期、身份及权限由握手和应用访问验证。
3. 用 `doctor` 实测数据库。启动 Web 后分别验证可信证书登录、无证书拒绝及授权外实例拒绝。模型只在显式请求分析时访问。mTLS 不提供证书到账户的自动映射。
4. 更换 CA 时先部署包含新旧 CA 的信任包，分批更新证书与私钥，逐个执行检查、重启和握手验证，最后移除旧 CA 并复测。没有热重载或在线吊销检查。验证失败时恢复上一个有效版本的证书、私钥和信任包。

### 调度与事故定位

运行 `mysql-watch delays` 或进入 Web 运维页查看最近 100 次调度跳轮，记录上次与本次启动时间、任务类型、周期和估算跳过轮数。使用单调时钟和系统时间的较大间隔，时钟前跳也可能产生记录。仅记录进程内连续两轮的间隔，停机时段另结合覆盖率检查。已跳过的轮次不会瞬时补发 MySQL 查询。仅探测模式的失败、截断及不完整样本不计入成功轮次。

事故页面和 timeline、blockers 支持当前实例的 MW-消息序号及完整事故编号。只有具备事故关联的告警才可反查。历史 SQL 关联要求同帧线程、唯一连接、可用节点与探测代次，无法确认时保留未知。关联不能直接证明根因。

## 0.10 升级与恢复

[本轮验收记录与未通过项](validation/0.11.0/README.md) · 当前为内部候选版。

1. 停止采集器、独立 Web 及其他写进程。保留旧二进制、配置、密钥、证书、原始慢日志以及数据和日志目录的完整离线副本。记录各实例游标、待发数量和目标。不要用旧程序直接打开已升级数据库。
2. 仓库默认构建保留历史业务规则。通用发行脚本使用 `--no-default-features`，升级前逐个显式填写 MySQL 的 critical_tables，并把需要保留的旧内置过程名及阈值迁入业务规则，核对分组与告警。通用包中的示例均为模拟数据。先在隔离副本运行 check-config 和 doctor，再核对 status、slow、incidents 和账号授权。doctor 会读取真实来源。once --no-notify 仍可能写远端存储。
3. **运维员和查看员须重新授权**。由管理员在账号管理中勾选各自可见实例。修改授权后旧会话失效。确认飞书、云端、模型和远端目标后再启动。回退时停服，移走新目录，恢复原版本及升级前的全套副本，先核对待发消息，避免重复外发。

以下命令使用默认配置。其他部署在子命令前传 --config。备份目录应在受限、加密且独立的位置，父目录须已存在。备份整套部署，先完成进行中的回填。不要将密钥或配置放在被备份的数据目录内。

~~~sh
mysql-watch backup /secure/mw-snapshot
mysql-watch verify-backup /secure/mw-snapshot
# 仅在恢复时执行。原 data_dir 和 log_dir 均已移走，两个父目录存在，配置及原路径保持一致
mysql-watch restore /secure/mw-snapshot
mysql-watch status
mysql-watch gaps
# 人工核实来源、目标和积压后解除恢复隔离
mysql-watch resume-restored
~~~

备份包含数据、日志和控制库，删除 Web 会话。校验包括 SHA-256 和 SQLite 完整性，不证明备份来源可信。配置、外部密钥、源日志和远端库另行备份。中断恢复后保留现场，将残留目录移走后重新恢复，不要删除隔离标志绕过检查。

文件模式仅在需要 HTTPS 时加载系统信任库。启用云端、飞书或模型接口前安装系统 CA 证书，修复或轮换信任库后重启进程。未启用任何外发通道的文件采集无需配置 HTTPS 证书。

## 0.10.1 新增操作

- 飞书返回 HTTP 429 时，当前实例的通知暂停。Retry-After 为整数秒时按 5～3600 秒取值，缺失或格式不支持时使用 60 秒。失败消息同时遵循原退避下限。冷却时间写入本地库，重启后继续生效。通过 mysql_watch_notification_cooldown_seconds 查看剩余秒数。共用一个机器人的其他实例仍有各自独立的冷却时间。
- 事故时间线区分 MDL 等待消失、活跃请求消化及连续三轮正常后的恢复。查询失败、等待数量缺失、仍有锁边或截断的样本中断连续计数。活跃请求清空仅代表探测所见，业务恢复需要独立验证。
- 健康数据超过 20 秒未更新时，/readyz 中对应实例标记为 stale，旧指标从响应中撤下。恢复备份后，resume-restored 会再次按当前配置核验各实例的来源。

### 离线性能对照

执行 `mysql-watch perf-check examples/performance.json` 验证模拟输入。此命令不读取部署配置、不连接数据库。实际测量时复制示例，填入隔离环境标识、固定工作负载、程序版本和四段实测数据，原始测量文件单独保存。严禁把示例的通过结果用于上线审批。

A1 和 A2 关闭监控，B1 和 B2 开启。start 为 Unix 秒，四段按顺序、等长、互不重叠，每段至少 1800 秒。cpu_percent 为数据库平均 CPU 百分比，tps 为业务每秒事务数，p95_ms 和 p99_ms 为业务延迟，monitor_connections 为监控连接峰值。其余五项为归因于监控的业务表读取、写入、错误、锁等待和配置修改次数。缺失测量值不能填零。

默认用同一组预算判断两次基线的绝对漂移及开启后的单向退化。CPU 0.5 个百分点，TPS 1%，P95 1%，P99 2%。基线不稳返回 retest，不输出归因结果。稳定时分别对比 B1/A1、B2/A2，两段均须满足预算、监控连接至多一个且上述五项为零。只有 pass 返回退出码 0。工具只核对输入数据，无法验证样本真伪、环境可比性或尾延迟统计方法。

## 值班操作

- `mysql-watch gaps` 查看最近 100 条未完成或异常采集记录。修复权限、网络或轮转文件后，由下一轮从原断点重试。无法恢复已被上游删除的记录。Web 运维页可查看缺口与积压。
- 低峰停服后执行 `mysql-watch storage-sync --backfill --pages 1` 试补一页，再执行 `mysql-watch storage-sync --backfill` 从保存位置继续。用 `mysql-watch storage-verify` 逐键核对本地保留的六类数据，远端独有记录不在检查范围。请预留查询负载，避免在高峰期全量对账。
- 事故深链使用 `#instance=east&incident=MW-实际编号`。可按页向前查看，单帧图最多绘制 32 条边，下方表格列出该帧返回的全部关系。引擎直接证据与 MDL 推断分开。复制应用时长不是主从时间差，不可见时保持未知。
- `mysql-watch --instance east reviews` 查看建议、时间和用量。对已有模型结果执行 `mysql-watch --instance east review 2026-12-23 accepted --cost-micros 510`。可选 accepted、rejected、uncertain。金额为人工录入的百万分之一货币单位，部署内统一币种，不能替代供应商账单。

## 监控数据存储后端

[storage] 的 backend 默认 sqlite。也支持 postgresql（别名 postgres）或 mysql。后端选择适用于整份配置的全部实例，与被监控数据库的类型和采集方式分开。使用远端时仍需持久化本机 data_dir。SQLite 保存本地工作副本、离线待写队列和采集状态，Web、分析及原有历史命令继续读取本地副本。Web 账号、会话、密钥和通知正文不进入远端。该功能不提供无本地磁盘运行或跨主机自动恢复。

保留现有 [storage] 的其他字段，修改 backend 后添加一份 [storage.remote]。不得将存储端指向被监控业务库。请使用独立数据库、独立账号和唯一 namespace。应用检查能直接识别的同地址 MySQL 冲突，别名或代理需人工核实。

~~~toml
[storage]
backend = "postgresql"

[storage.remote]
namespace = "team-prod"
host = "store.example.org"
port = 5432
database = "observations"
username_env = "MW_STORAGE_USER"
password_env = "MW_STORAGE_PASSWORD"
# ca = "certs/ca.pem"
~~~

MySQL 改为 backend = "mysql"、port = 3306，并使用 MySQL 8.0.19+ 支持的行别名语法。默认校验 TLS 证书和主机名，私有 CA 路径相对配置文件。仅隔离本地实验可对数字回环地址设 insecure_loopback = true，PostgreSQL 此时关闭 TLS，MySQL 仍加密但不校验证书。不要在部署配置中采用该选项。

1. 停止旧采集服务并备份 data_dir。先创建空数据库，配置环境变量。账号需允许在专用库创建表和索引以及 SELECT、INSERT、UPDATE，PostgreSQL 使用默认可写 schema。每个 namespace 和实例名只运行一个写入端。
2. 运行 check-config，再运行 doctor 校验连接。storage-sync 负责初始化存储表并发送积压，--backfill 显式补写当前本地仍保留的全量历史。补写前预留队列空间，低峰停服执行。不要与 run 并行抢占同一个实例锁。
3. 执行 once --no-notify 后检查 status 中的 storage_sync 和 pending records，使用 storage-read 从选定后端直接读回。持续运行使用 run。
4. 切换存储目标之前，在原配置下排空队列。切回 SQLite 需要删除 [storage.remote]。变更后旧远端记录不会被清理，需单独制定远端备份、保留和删除策略。

~~~sh
mysql-watch check-config
mysql-watch doctor
mysql-watch storage-sync --backfill
mysql-watch once --no-notify
mysql-watch status
mysql-watch storage-read --kind slow --limit 10
mysql-watch storage-read --kind analysis
~~~

远端表 mysql_watch_records 以 scope、instance_name、kind、record_id 为联合主键，event_time 为 Unix 秒，payload 为 JSON 文本。kind 支持 slow、incident、frame、metric、analysis、tick。包含脱敏的监控记录、现场对象和模型结论，接入前核对数据传输边界。只同步新增及变更，历史回填需显式指定。手动生成的报告结论由运行中服务或下次 storage-sync 发送。

本地事件与待写项在同一 SQLite 事务内提交。常驻服务每批最多 128 条，累计约 1 MiB 即切批。单次参数化写入超时 15 秒，失败退避最长 300 秒，恢复后通过联合主键幂等更新。远端失败时保留队列并将 readyz 置为未就绪，其他健康条件满足后随补写恢复。once 失败返回非零。关注本地磁盘压力，持续积压达到容量限制会暂停采集。远端数据不包含账号和采集游标，不能用于替代完整本地备份。

## Web 账号、远程访问与在线配置

**升级前先停止旧版免认证 Web 进程。** 使用运行服务的系统账号和实际配置初始化第一个管理员。首次操作会提示两次输入密码，终端不回显。密码至少 12 个字符、最多 256 字节。用户名 3～48 个 ASCII 字母、数字、点、下划线或连字符。无默认账户或公网注册入口。

~~~sh
./mysql-watch --config config/mysql-watch.toml web-admin admin
./mysql-watch --config config/mysql-watch.toml web
~~~

首次离线演示请把两条命令的配置改为 config/fleet.example.toml，先执行同配置 once --no-notify 初始化采集数据。web-admin admin --reset 可从主机重置已有管理员并撤销该账号全部会话。自动部署可单次注入 MYSQL_WATCH_ADMIN_PASSWORD，完成后立即移除，不要放入常驻环境、脚本、命令行或 TOML。管理员初始化失败时 Web 拒绝启动，监控服务可独立运行。

| 角色 | 数据查看 | 修改在线运行参数 | 账号和审计管理 |
|---|---|---|---|
| viewer 查看员 | 允许 | 禁止 | 禁止 |
| operator 运维员 | 允许 | 允许 | 禁止 |
| admin 管理员 | 允许 | 允许 | 允许 |

管理员可创建、修改角色、停用、重新启用和重置密码，修改会撤销目标账号全部会话。禁止管理员自行停用或降级。编辑自己的密码后需重新登录。管理员可见全部实例。查看员和运维员仅能访问管理员勾选的实例，旧账号升级后默认无授权，实例来源改变后需重新核对授权。每个独立客户应使用独立部署、系统权限与数据目录。

**远程 HTTPS**　用下列配置替换已有 [web]，地址、域名与证书均为示例。先配置与域名匹配的证书链及 PEM 私钥，私钥限服务身份读取。public_host 只填主机名或 IP，不含协议、端口或路径。证书路径相对配置文件解析。建议仅绑定管理网卡或 VPN，防火墙只允许授权来源。启用后重启服务并通过 https://monitor.example.org:19481/ 登录。不得跳过证书验证。此实现直接终止 TLS，未配置反向代理信任。

~~~toml
[web]
enabled = true
listen = "10.0.0.20:19481"
public_host = "monitor.example.org"
tls_cert = "certs/fullchain.pem"
tls_key = "certs/privkey.pem"
session_minutes = 480
~~~

非回环地址必须显式配置上述 TLS 参数，不能仅凭 --listen 绕过限制。纯 HTTP 仅允许可信本机回环访问。Web 与健康端口分离，健康端口仍仅限回环地址，不使用 Web 账号。Web 不允许跨来源写请求。密码存为带随机盐的 Argon2id 摘要，服务端只存会话令牌摘要。Cookie 使用 HttpOnly、SameSite=Strict，HTTPS 额外设置 Secure。绝对有效期可设 5～1440 分钟，默认 480 分钟。每账户最多 8 个会话。单来源连续失败限流，60 秒内最多 10 次，单进程最多并发 2 个密码计算。未提供 MFA、SSO 或跨租户控制。

**在线配置**　选择实例后打开在线配置，可修改慢日志周期（30～3600 秒）、探测周期（10～300 秒）、重复告警冷却（0～3600 秒）及四档慢日志阈值（毫秒，严格递增）。保存时校验版本，遇到冲突请重新打开再编辑。采集服务约每 5 秒检查调度周期，阈值在后续批次生效。单独 web 只写入配置，不启动采集；须与采集进程共用同一份配置和数据根目录。恢复按钮会清除该实例的覆盖值。覆盖值整组优先于 TOML，已关闭的数据源不会被开启。历史覆盖率按记录的生效周期分段计算，没有周期记录的区间使用默认值估算。可查看最近 20 次变更与采集器最后读取的版本，恢复旧值会创建新版本。

账号、会话、最近 5000 条操作日志和配置覆盖保存在根 data_dir/web-access.sqlite3。该控制库不存入业务 MySQL。停服备份时将其与状态库一并保护，Windows 需单独核对目录 ACL。不可从网页读取或修改数据库密码、Webhook、模型密钥、证书、路径、监听地址及采集权限。参考 [OWASP 密码存储指南](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html) 和 [会话管理指南](https://cheatsheetseries.owasp.org/cheatsheets/Session_Management_Cheat_Sheet.html)。

## 本地 Web 监控台

前端资源内置于程序，无需 Node.js、浏览器插件、外部 CDN 或独立 Web 服务。页面不连接 MySQL，不发送通知，不触发模型分析。监控数据只从本地 SQLite 读取，账号和设置写入独立控制库，模型复核写入对应实例状态库。

**单独查看**　已有采集数据时，在安装目录执行以下命令，然后访问 http://127.0.0.1:19181/ 。没有数据时先执行一次采集。Windows 将 ./mysql-watch 换成 .\\mysql-watch.exe。

~~~sh
./mysql-watch --config config/mysql-watch.toml web
./mysql-watch --config config/mysql-watch.toml --instance orders-a web --listen 127.0.0.1:19182
~~~

以上是两种启动示例，按需选一条。单独 web 模式无需 MySQL、云或机器人密钥。显式执行 web 可在未启用随服务启动时使用。Ctrl+C 可停止。离线体验可先运行 ./mysql-watch --config config/fleet.example.toml once --no-notify，再使用同一配置启动 web。示例慢日志日期固定，超出最近 7 天时请查看事故批次或已有分析。

**随监控启动**　配置文件中添加以下独立小节并重启 run 或 Windows 服务。不要与健康端口 19180 共用端口。若 Web 端口被占用，常驻采集继续，需排查日志并重启 Web。

~~~toml
[web]
enabled = true
listen = "127.0.0.1:19181"
~~~

支持 1 小时、24 小时及 7 天的慢查询总量和趋势。明细默认 100 条，可继续加载更早记录。实时等待使用最新有效样本，失效后显示未知。最近 50 起事故按时段交集筛选，每起显示最近 100 帧。复制拓扑使用已选择实例的本地缓存。分析报告展示最近 48 份规则结论，不展示模型回复。默认每 30 秒刷新，可暂停；隐藏页、筛选输入和打开事故详情时暂停自动刷新。

**访问边界**　默认不开启 Web。所有数据页和数据 API 需要登录。选择可信的回环 HTTP 或配置 HTTPS 的远程模式，避免将本机健康端口对外暴露。每次最多两个并发 Web 数据读取任务。

## 无腾讯云依赖的多 MySQL 实例监控

从 config/direct.example.toml 复制为 config/mysql-watch.toml。示例中的 orders-a 与 orders-b 可以位于不同主机，也可以使用同一 IP 的不同端口。只支持 MySQL 8 系列已验证的 Performance Schema 语义。其他兼容服务、RDS 和代理端点应先核实表结构、权限和证书。没有实测的服务不作兼容保证。

| 模式 | 慢日志来源 | MySQL 直连 | 腾讯云凭据 |
|---|---|---|---|
| direct | 可选 slow_file | 必需，TLS 验证证书与主机名 | 无 |
| file | 本地可读文件 | 禁止 | 无 |
| cloud-only | 腾讯云 API | 禁止 | 必需 |
| hybrid | 腾讯云 API | 必需，TLS | 必需 |

在服务环境提供 MW_A_HOST、MW_A_USER、MW_A_PASS 以及 MW_B_HOST、MW_B_USER、MW_B_PASS。端口直接填入各自的 instances.mysql.port。使用私有证书时分别指定 ca 文件。不要把密码写进 TOML 或启动命令。配置中的 host_env 等是变量名。direct 模式对主机和端口的摘要进行绑定，变更实际目标后请改用独立实例名和数据目录。同一地址端口不允许重复探测，DNS 别名及代理后端是否相同仍需人工核实。

~~~sh
./mysql-watch check-config
./mysql-watch doctor
./mysql-watch once --no-notify
./mysql-watch topology
./mysql-watch --instance orders-b status
./mysql-watch run
~~~

仅直连时，成功轮次和覆盖表示现场探测，无法得到两次采样间已结束的慢 SQL。需要已完成语句明细时，给该实例添加 slow_file 指向监控机上可读的对应 MySQL 慢日志，并验证轮转。文件和实时诊断使用同一事故库。首次启用、增删 slow_file 或切换模式时请为新来源准备独立数据目录。慢日志按采集批次归档，未证明同一事故中所有语句都有因果关系。

每个实例可配置 probe_seconds（10～300 秒）、collection_seconds（30～3600 秒），只覆盖自身周期。instances.mysql.running_critical_seconds 控制普通长状态的严重告警门槛，默认 30 秒，范围 5～86400 秒。当前状态持续时间不等于整条 SQL 耗时。MDL 仍遵循独立锁等待规则，critical_tables 可按实例配置。

### 独立凭据与告警路由

以下均紧跟所属 [[instances]]。未指定覆盖项沿用全局设置。实例阈值按字段覆盖，实例规则列表整组替换。每个飞书和腾讯云凭据块必须完整提供自己的变量名，不混用不同账号的临时令牌。独立机器人仍受进程共享限速。多实例下 test-alert 必须明确 --instance，只有在已授权的群上测试。

~~~toml
[instances.feishu]
enabled = true
webhook_env = "ORDER_NOTIFY_URL"
secret_env = "ORDER_NOTIFY_SECRET"
cooldown_seconds = 180

[instances.thresholds]
warning_query_ms = 2000
critical_query_ms = 5000

[[instances.rules]]
name = "orders"
procedure = "sp_update_order"
warning_ms = 1000
critical_ms = 3000

# 仅 cloud-only 或 hybrid 使用
# [instances.tencent]
# secret_id_env = "ORDER_TENCENT_ID"
# secret_key_env = "ORDER_TENCENT_KEY"
# token_env = "ORDER_TENCENT_TOKEN"
~~~

### 查看复制来源

cluster 是实例的人工分组。开启 instances.mysql.topology 后，需额外允许只读访问 performance_schema.replication_connection_status。每实例仅在无异常且有专项预算时尝试，每 60 秒最多一次，最多展示 16 条通道。对复制空闲线程按线程名和状态共同过滤。持续故障期间拓扑可能过期，不会提高轮询频率。

topology 读取本地缓存，不触发新连接。通过实例 UUID 摘要和通道 SOURCE_UUID 摘要匹配所选范围内的唯一来源，展示别名、只读标志和接收线程状态。source 为 null 表示来源不在范围内、未提供或无法唯一对应。接收线程 ON 不代表 SQL 应用线程正常、没有复制延迟或主从一致。只读标志不能证明主从关系。无法访问、探测失败、超时或从未采样时显示 unavailable 或 stale。未开启该能力的实例标为 disabled。没有自动主从切换或修改复制配置。

## 0.5.0 升级说明

内部试点候选版本。部署前先阅读下面的队列迁移注意事项。之前的配置可继续解析。安装包保留兼容性示例，正式对外分发还需要品牌、许可和平台验收。

## 0.5.0 试点流程

在独立临时目录解压，不用生产账号或飞书凭据即可运行。Windows 使用 .\mysql-watch.exe。overview 采用北京时间，默认查看昨天及之前 6 天，--days 接受 1 到 31，--end 为最后一个已结束自然日。内置样本时间为 2026-12-23。

~~~sh
./mysql-watch --config config/fleet.example.toml check-config
./mysql-watch --config config/fleet.example.toml once --no-notify
./mysql-watch --config config/fleet.example.toml overview --days 1 --end 2026-12-23
./mysql-watch --config config/fleet.example.toml overview --days 1 --end 2026-12-23 --html review.html
~~~

输出 JSON 或可打印的离线 HTML，已有文件不会覆盖。仅从各实例本地 SQLite 读取数字，不调用模型，不读取密钥内容，不连接 MySQL。按所选实例顺序临时编号，每个实例独立读事务。时间窗口内的覆盖率依据当前配置的轮次时长估算，重复轮次不会补足缺口。更改间隔和历史清理会影响比较，前期零条可能代表没有留存。通知和模型请求是计量启用后的本地统计，不作为收费凭证。仅分享经客户确认的汇总，原始事故目录和普通明细报告不能当作匿名文件。

## 从 0.4.0 升级

1. 停服并备份状态目录、日志和配置。先用原版 status 核对 pending alerts。升级前用原飞书目标排空队列。旧版有未确认消息时，不要让新版本把它们发到另一个群。
2. 新版启用飞书时按实例绑定 Webhook 摘要。目标变更且仍有积压，或旧版队列无目标记录时，delivery_blocked=1，暂停该实例的通知及新通知入队，本地采集继续，健康检查返回未就绪。恢复原配置后重启；旧版遗留队列应由升级前备份配合原版本与原目标处理。不要手工篡改目标摘要。
3. feishu.cooldown_seconds 默认 300，设 0 可关闭。仅针对能确认过程名或指纹的同库同服务普通重复批次。等级升级、严重告警和未识别的 SQL 仍会入队。抑制不删除日志。到期消息优先处理紧急和严重级别，投递成功、失败尝试和被抑制批次有本地记录。
4. instances.mysql.critical_tables 使用精确的库名.表名列表，例如 ["shop.orders"]。仅兼容构建省略字段沿用旧活动表策略，通用包必须显式填写，新模板显式 [] 只使用通用规则。重点对象按 3/10/30 秒及 3/5 个等待者分级。
5. llm.max_requests_per_day 按实例当地业务日（UTC+8）限制请求，默认 10，范围 1～10000。发起前事务预留，失败也计入，缓存命中不计入。同周期请求正在执行时 90 秒内拒绝重复请求。修改端点、模型、提示或输入将重新计算缓存键。额度是请求次数保护，不是账单金额上限。历史模型缓存首次升级可能重新请求。
6. 新增本地表通过启动迁移。使用旧版数据执行 overview 但尚未开始新版采集时，缺失的计量值显示为 —。Prometheus 新增 mysql_watch_ready、mysql_watch_delivery_blocked，过期快照不继续输出旧数值。

## 0.4.0 分析能力

## 本地分析与可选大模型

小时报和日报保存时会将规则结论、汇总数字和样本指纹同步写入每个实例本地 state.sqlite3 的 analysis_results 表。保留期沿用 report_retention_days。生产 MySQL 始终只读。配置不变即可运行本地分析。旧版升级前请停服并备份 data_dir、log_dir 和配置。升级后先运行 doctor、once --no-notify，再核对来源及游标。

~~~sh
./mysql-watch --config config/fleet.example.toml once --no-notify
./mysql-watch --config config/fleet.example.toml --instance east report --date 2026-12-23
~~~

~~~sql
SELECT period, conclusion, facts_json, model, model_conclusion, model_at
FROM analysis_results ORDER BY start_utc DESC LIMIT 10;
~~~

规则分析区分累计耗时集中、超 30 秒且扫描很少、扫描百万行、现场等待和云指标峰值。30 秒及百万行是固定诊断口径，独立于告警阈值。缺失样本不表示零等待。SQLite 只记录已生成报表时的证据，云指标或现场迟到后可手动重算。过期窗口或磁盘压力下预览不写库。

可选模型使用兼容 Chat Completions 的 HTTPS 端点。仅在配置 llm.enabled=true 且显式传入 --llm 时发起请求，多实例须指定 --instance。将模板中的占位地址与模型名换成获准使用的服务，密钥只通过配置指定的环境变量传入。禁止在 URL 里放凭据或查询参数。常驻服务、日报任务及飞书均不自动调用模型。

~~~sh
./mysql-watch --config config/mysql-watch.toml --instance game-primary report --date 2026-12-18 --llm
~~~

模型只收到固定提示词和数值汇总，不包含 SQL、参数、库表名、实例、服务、主机或连接标识。汇总指标也可能反映业务规模，开启前核实数据边界。接口需返回 choices[0].finish_reason=stop 及文本 message.content。模型结果按周期、端点、模型和输入内容缓存，输入变化时清除旧建议。失败返回非零状态，已提交的本地结论保留。模型输出只作为待复核文本存储和展示，不作为命令执行，不写入业务库或转发飞书。HTTPS 使用系统信任根，Linux 最小镜像须提供根证书。

## 0.3.1 维护说明

V1.1 的多实例版本，供离线验证及隔离环境试运行。Windows x64、Linux x64、macOS Apple Silicon 使用同一配置结构。发布包内只含合成样本，示例默认关闭飞书。尚未通过生产性能验收。

## 三分钟离线验收

在解压目录运行以下命令。Windows 将 ./mysql-watch 换为 .\mysql-watch.exe。建议在临时目录验证，不与真实运行状态混用。

~~~sh
./mysql-watch --version
./mysql-watch replay examples/storm.json
./mysql-watch --config config/file.example.toml check-config
./mysql-watch --config config/file.example.toml doctor
./mysql-watch --config config/file.example.toml once --no-notify
./mysql-watch --config config/file.example.toml once --no-notify
./mysql-watch --config config/file.example.toml status
~~~

预期回放 waiting=23、idle=6、longest=460、severity=Emergency、root=unknown。首次采集 2 条，再次 0 条。doctor 会检查状态目录、补完既有待导出记录并读取来源，不推进采集游标。run 启动循环，服务运行中可使用 status 和本地历史查询，不能并行运行第二个采集器。Ctrl+C 或 SIGTERM 停止。Windows 的 service 子命令仅由服务管理器调用。

## 配置与试运行

从 config/mysql-watch.example.toml 复制到 config/mysql-watch.toml。路径相对配置文件目录解析。未知字段、重名和重复来源会被拒绝。禁止多个进程重复监控同一数据库。数据目录绑定来源和输出路径。演示后请为实际实例选用新目录。

- cloud-only 使用 [腾讯云 DescribeSlowLogData](https://cloud.tencent.com/document/api/236/43060)。替换地域和实例 ID，使用只读 cdb:DescribeSlowLogData 权限。凭据从 MYSQL_WATCH_TENCENT_SECRET_ID、MYSQL_WATCH_TENCENT_SECRET_KEY 读取。临时凭据还需 MYSQL_WATCH_TENCENT_TOKEN，由部署方负责刷新。此模式禁止启用 MySQL 连接。
- hybrid 同时启用 instances.mysql.enabled。通过 MYSQL_WATCH_GAME_HOST、MYSQL_WATCH_GAME_USER、MYSQL_WATCH_GAME_PASSWORD 注入独立只读账号，主机须与证书身份匹配。私有 CA 通过 ca 指定 PEM 文件。需要 performance_schema.threads、metadata_locks、data_lock_waits 的 SELECT 权限。可选 long_transactions 使用 information_schema.innodb_trx，单独评估 PROCESS。不会自动授予权限或终止会话。仅在隔离测试通过后启用。
- file 使用 config/file.example.toml，修改 slow_file 指向已启用的只读 MySQL FILE 慢日志。支持带 # Time、# Query_time、SET timestamp 及结尾分号换行的格式。首次从文件开头读，每轮最多 4 MiB、1000 条。保留未完成尾记录。当前检测到截断或已消费末尾 256 字节不匹配会停采报错。支持同目录追加后缀的重命名轮转，使用文件身份和尾部摘要续采。旧文件连续两轮读到末尾后切换。多次轮转请使用 .2、.1、当前文件这样的连续编号，不要提前删除或压缩旧文件。目录查找限 4096 项。缺失、截断或半条记录无法补齐时保留游标，先检查源文件。copytruncate 和多轮非数字后缀轮转无法保证无损。
- 飞书按[机器人指南](https://open.feishu.cn/document/client-docs/bot-v3/add-custom-bot?lang=zh-CN)开启签名并限制出口地址，配置 feishu.enabled 与 MYSQL_WATCH_FEISHU_WEBHOOK、MYSQL_WATCH_FEISHU_SECRET。仅在已授权测试群执行 test-alert。运行时每 3 秒最多取 1 条，失败后按 5、15、30、60、300 秒重试，消息带本地编号。队列上限 10000，满时拒绝新增告警事务，检查本地错误与积压。恢复发送前核对历史队列。once --no-notify 不发送也不新建通知。once 不带该选项且启用飞书时会尝试投递一条到期消息，持续重试需要 run。

执行 check-config、doctor、once --no-notify，先核对数量、权限及脱敏，再运行 run。无外部密钥时使用离线样本。凭据通过服务账号可见的安全环境注入，不放在命令参数、源码、模板或提交记录中。运行账号只需读取程序及配置，写入独立状态与日志目录。Unix 建议 umask 077。

## 数据和运行边界

- 30 秒拉取慢日志，默认从 10 分钟前的游标再回退 120 秒，5 分钟一次回看 15 分钟。云端单请求超时 5 秒，单轮 15 秒，单页 100 条，失败后 50 条重试一次，超过千条缩小窗口。超过 28 天断点、过密窗口、页数异常或超时时保留原游标。需人工核对缺口。事件按来源记录摘要及同窗口出现次数去重，缓存 48 小时，云端分页变动仍可能产生偏差。
- data/state.sqlite3 保存续采、去重、待导出记录和通知。按采集日 UTC 追加 logs/YYYY-MM-DD.jsonl，锁快照写入 logs/locks-YYYY-MM-DD.jsonl。崩溃后核验已提交偏移及未确认尾部。不修改正在使用的文件。SQL 仅保留操作类型、白名单活动过程名、云模板摘要和数值，不写原文。文件源 event_time 为 SET timestamp，云源为 Timestamp，均为秒，勿直接当作结束时间。
- 目前慢日志通知按新增批次汇总，最高耗时达到 1、3、10、30 秒分别为 Slow、Warning、Critical、Emergency。按事件时间统计自然分钟，默认 50、200 条升级，已知过程或指纹每分钟达到 10 次、单次扫描达到 100 万行也可预警。补采和首次历史采集均建议使用 --no-notify。
- 混合模式每 10 秒采样一次，常规和专项各最多 6 条 SQL/滚动分钟，每实例 1 个连接，服务端时间提示 100/200 ms，客户端 500 ms，连接超时 2 秒，专项总计 1 秒。失败退避 30～300 秒。限制仅针对本进程，多进程或反复重启无法共享预算。SQL LIMIT 不保证扫描成本。定时器跳过积压周期，SQLite 和文件 I/O 同步执行，慢磁盘仍可能推迟采样。
- 本版通过 status 查看最近采集状态和队列，可选启用本机 HTTP 端点。外部守护应检查 last_success 新鲜度、error、probe_error、incomplete、truncated、pending alerts 及磁盘余量。持续检查磁盘压力和过期清理是否正常。告警失败也应独立监控。

## 0.3.1 升级注意事项

本地历史查询、status 和清理预览也会核对来源标识。出现 source mismatch 时请核对原实例名、源路径、地域和输出目录，不要修改 SQLite 绕过检查。对超过慢日志保留窗口的日期，report 只预览，不覆盖旧报告。文件事件键增加记录摘要，已有文件游标保持兼容。队列满时暂停产生新通知的批次并保留断点，检查 /readyz 与 pending alerts，恢复投递后自动重试。Windows 服务和控制台使用同一健康接口开关。

## 取证能力与升级

保留原配置、数据与日志目录。升级前停止原服务并备份 SQLite、日志和配置。单独添加下面的字段，不要重复声明已有 TOML 表。先运行 check-config，再用 doctor 检查来源。doctor 只验证当次实际走到的链路，不能证明尚未触发的历史查询或云监控授权可用。once --no-notify 可采集一轮云指标。新建的表和可选功能不要求改动业务库。原有事故按原始证据保留，无法补出过去未采集的语句或映射。

### 语句历史与空闲事务

在 hybrid 实例的 [instances.mysql] 中设置 statement_history = true。数据库需已开启相应语句事件采集，账号需有 performance_schema.events_statements_history 的 SELECT 权限。程序不自动启用采集器。long_transactions = true 且 idle_probe = true 时，在轻量探测没有活跃查询时，每 60 秒最多补查一次已持续至少 30 秒的事务。PROCESS 权限单独评估。两项均默认关闭。

每次现场最多选一个候选根线程、空闲持锁线程或活跃线程，读取最近 10 个事件。只读取截断的 DIGEST_TEXT、摘要及统计字段，不读取 SQL_TEXT。模板仅保留白名单 SQL 词和操作符，其他标识符及参数被替换为问号。事件号与内部线程号共同定位，重复采样会重复记录，不能按样本行数推算 SQL 执行次数。无 COMMIT 记录不代表事务泄漏。发生 MDL 时，等待对象、同表锁、数据锁和语句历史可占满本轮 4 条诊断预算，事务详情顺延至下一次有预算的探测。常规和专项仍各限每滚动分钟 6 条。

### 业务服务映射

在目标 [[instances]] 下追加规则。推荐使用独立业务账号，只有确认来源主机唯一时才单独使用 host。以下名称均为占位符。

~~~toml
[[instances.services]]
name = "DBAgent"
user = "example_game_user"
host = "example-host"

[[instances.services]]
name = "LoginServer"
user = "example_login_user"
~~~

同一规则内字段全部精确匹配。多个不同服务同时命中、共享账号无法区分或来源缺失时保留未知。不会用 IP 数量推算服务数。hybrid 使用线程账号与主机，云慢日志使用 UserName 和 UserHost，文件使用 # User@Host。三种来源格式可能不同。只输出服务标签，原始账号与主机不落盘。配置文件本身需限制读取权限。同一对象存在多个已映射等待服务时至少提升至 Critical。

### 腾讯云监控

[MySQL 监控指标](https://cloud.tencent.com/document/product/248/45147) 与 [GetMonitorData](https://cloud.tencent.com/document/product/248/31014) 使用独立的 monitor:GetMonitorData 只读权限。cloud-only 和 hybrid 可用。沿用实例的地域、实例 ID 和腾讯云凭据。

~~~toml
[instances.cloud_metrics]
enabled = true
cluster = false
metrics = ["CpuUseRate", "Qps", "ThreadsConnected", "ThreadsRunning"]
~~~

普通实例使用默认主机维度。云盘版设置 cluster = true，程序自动添加 Cluster 指标前缀，按需设置 node_id。切换节点需独立状态目录，避免混用历史数据。每分钟按实例串行请求，每个指标一条请求，周期 60 秒，回读最近 10 分钟。约定时间戳为 Unix 秒。校验返回实例、节点、指标名、周期和点值数组。零值保留，null 跳过，权限、限流、延迟、响应错误分别记录，不触发额外 MySQL 查询。

事故按监控发现前 5 分钟至最后一次观测后 1 分钟关联。慢日志补采的发现时间可能晚于 SQL 实际执行时间，不能据此断言资源尖峰导致慢查询。迟到点更新已结束事故，保留最近 5760 个点和 60 轮相关采集状态，超出标明截断。云监控异常不影响慢日志采集。用 status 中的 monitor 检查状态。

### 新增归档文件

| 文件 | 内容 |
|---|---|
| statement-history.jsonl | 脱敏语句形状、摘要、线程和事件 ID、耗时及行数 |
| affected-services.json | 各服务连接峰值、同期慢日志次数、映射状态 |
| cloud-metrics.json | 采样区间、指标序列、每项请求状态和缺项 |
| manifest.json | history_states、service_states、cloud_status、unavailable |
| summary.md | 面向值班人员的摘要及证据局限 |

disabled 表示未开启，not_sampled 表示未采样，budget_or_prior_query 表示预算或前置查询限制，empty_or_consumer_disabled 表示历史为空或采集器未开启，access_or_configuration_error 表示访问或配置问题。部分指标缺失请核对 missing_metrics 和 checks。关闭某项能力不影响其他证据。

### 本机健康接口与告警规则

~~~toml
[health]
enabled = true
listen = "127.0.0.1:19180"
~~~

仅 run 和 Windows 服务模式监听。只允许回环地址，不提供远程管理。/healthz 检查进程，/readyz 返回实例状态并在必要来源或存储不可用时返回 HTTP 503，/metrics 用于 Prometheus。每 5 秒刷新本地快照，无数据库服务器额外请求。首次刷新前可能短暂未就绪。云指标、语句历史和服务映射为可选能力，单项降级需另查。collection_gaps_total 记录连续失败区间次数，不代表已确认丢失的 SQL 数量。指标标签只使用实例别名。

[thresholds] 可配置慢日志分级、扫描行数和分钟风暴。[[rules]] 可按已知过程名和可选库名收紧门槛。只允许明确配置的过程名进入日志，数据库字段缺失时不套用指定库规则。规则不能降低全局严重度。完整可用字段以 config/mysql-watch.example.toml 为准。

## 多实例、历史与日报

~~~sh
./mysql-watch --config config/fleet.example.toml once --no-notify
./mysql-watch --config config/fleet.example.toml status
./mysql-watch --config config/fleet.example.toml slow --date 2026-12-23 --min-duration 10s
./mysql-watch --config config/fleet.example.toml top --date 2026-12-23
./mysql-watch --config config/fleet.example.toml --instance east report --date 2026-12-23
./mysql-watch --config config/fleet.example.toml incidents
./mysql-watch --config config/fleet.example.toml --instance east timeline --incident MW-示例编号
./mysql-watch --config config/fleet.example.toml --instance east blockers --incident MW-示例编号
./mysql-watch --config config/fleet.example.toml cleanup --dry-run
~~~

首次运行 east 新增 2 条、west 新增 1 条。再次运行两实例均新增 0 条。使用 incidents 的实际编号替换示例。slow 和 top 可改用 --since 24h、--procedure sp_activity_info、--min-ms 1000 和 --limit 20。支持 s、m、h、d。默认最近 24 小时，单次上限 1000。按事件时间过滤，top 按累计耗时排序。分组优先已知过程名、云端模板摘要，最后回退到操作类型。同类操作聚合不代表语句完全相同。

配置可重复 1～64 个 [[instances]]，每个 direct 或 hybrid 实例紧接自己的 [instances.mysql]，可指定各自的凭据环境变量名。云 API 默认使用同一组凭据，允许按实例覆盖。全局 max_concurrent_instances 默认 2，限制并发采集轮次，每个直连实例最多保留一个连接。单进程共享飞书发送限速。--instance 可限制一条命令的处理范围，默认处理全部实例。某个实例失败不会回滚其他实例的成功记录，once 最终返回非零状态。服务启动错误须核对每个实例的 status，修复后重启。

新多实例部署会在两个根目录下分别建立 instance-名称 子目录，各有自己的游标、告警状态、报告和日志。原单实例升级时，来源和路径一致的实例保留原根目录。升级前请停服并备份完整状态与日志，保持原有配置及相对路径不变。首次打开写入模式时导入旧版检查点对应的已确认、未压缩日文件，不重新发送历史告警。旧文件未登记在新分段表时不会被自动清理。回退旧版使用升级前备份，旧版不认识新文件游标。

默认每个整点后生成上一小时的本地报告。report.hourly_enabled 可关闭，手动使用 report --date 2026-12-23 --hour 8。日报按北京时间 09:00 汇总上一日，写入每个实例的 data_dir/reports/YYYY-MM-DD.md。可修改 report.daily_hour、top_sql、daily_enabled。daily_feishu 与 feishu.enabled 同时启用才发送自动日报。补采后重算原日期的本地报告，避免重复群发。手动 report 不通知。包含采集成功和失败轮数、预计覆盖、P95/P99、环比、次数、耗时、扫描、锁时间、库及小时分布和对比前七日。采样缺失不能解释为零慢查询。文件来源未提供库名时显示未知。

## 阻塞证据与事故目录

同一采样内按库名和表名区分对象。每次最多 100 条待授予记录，按等待数及最长状态时间优先查 5 个对象的最多 32 条持锁记录。保留空闲和跨库连接。data_lock_objects 默认关闭，仅在评估开销并授予 performance_schema.data_locks 的 SELECT 后启用，按引擎与请求锁 ID 关联对象，不读取行内容。数据锁边在关闭该选项时仍可采集。

- pending、granted 分开记录。已持有的锁为 L2，明显不兼容的候选冲突为 L3。queue_hypotheses 根据等待状态持续时间和强锁请求推断，不能证明先后顺序。data_edges 为引擎直接报告的 L4 数据锁边。
- candidate_roots 及 affected 使用同一采样的候选关系和引擎边计算，受影响线程去重，cycles 单独标记。不会跨采样拼接复用的线程编号。没有足够证据时不指定根因。不同 SQL 查询间现场可能变化。
- 首次 MDL 等待或告警开启事故。连续三次有效探测未见活跃样本才结束现场事件。独立严重慢日志批次作为已结束批次归档，活动事故期间收到的慢日志作为同期线索，不能据此判定因果关系。
- data_dir/incidents/MW-*/ 下包含 summary.md、manifest.json、事故前缓冲、时间线、连接、语句、事务与空闲事务、MDL、数据锁、DDL 候选、阻塞树、关系图、受影响对象、证据等级与恢复记录。SQLite 先提交，后台每 30 秒导出，manifest 最后写入。incidents 显示 pending 时优先查询 SQLite 时间线。首次缓冲最多 30 组、300 秒，重启后不会恢复进程内的事故前缓存。无可用历史语句、云指标和服务映射时明确标注缺失。

## 轮转与容量保护

- 每实例默认 20 GiB 监控目录预算，单个 JSONL 按 UTC 日或 128 MiB 切割。关闭的段使用 Zstandard 压缩，校验解压内容摘要一致后才移除未压缩副本。单条记录保持完整，可能超过目标段大小。
- 默认慢日志及本地历史 90 天，锁快照 30 天，结束且完成导出的事故 180 天，生成的报告 365 天。清理只处理程序登记的文件。在线可用 cleanup --dry-run 预览，停服后可执行 cleanup。不要直接编辑、移动或共用归档目录。
- 每 30 秒检查两个目录所在卷的剩余空间及本实例目录用量。剩余低于 10% 或预算使用率达到 90% 时告警并暂停自动日报。剩余低于 5% 或达到预算时暂停采集，保留游标及队列，继续尝试释放过期数据。释放外部空间后自动恢复。容量门槛为周期检查的软限制，批次、压缩暂存与 SQLite 文件会占用额外空间。多个实例共用卷时要按合计容量预留空间。

## 跨平台部署

### Linux x86_64

解压后将程序安放在 /opt/mysql-watch/mysql-watch。创建专用 mysql-watch 用户和组。配置放在 /etc/mysql-watch/mysql-watch.toml，将 data_dir 和 log_dir 改为 /var/lib/mysql-watch 和 /var/log/mysql-watch。systemd 模板通过 StateDirectory 和 LogsDirectory 管理这两个目录。密钥通过受限的 /etc/mysql-watch/credentials.env 注入，文件仅允许管理员读取。file 模式需单独核对服务账号可见的只读源路径，避免 PrivateTmp 和 ProtectHome 隔离的目录。

~~~sh
sudo install -m 0644 deploy/mysql-watch.service /etc/systemd/system/mysql-watch.service
sudo systemctl daemon-reload
sudo systemctl enable --now mysql-watch
systemctl status mysql-watch
journalctl -u mysql-watch -n 50
sudo systemctl stop mysql-watch
~~~

### Windows x86_64

使用 GNU 构建的原生 Windows 服务程序。解压到受保护的固定目录，例如 D:\server\mysql-watch。以管理员身份运行安装脚本，服务以 LocalService 手动启动。限制程序、配置与凭据的 ACL，仅授予服务身份必要的读权限，data 和 logs 目录单独授予修改权限。服务不会继承当前 PowerShell 会话的临时变量，先配置服务专用凭据环境。安装脚本不会启动服务。

~~~powershell
.\deploy\install-service.ps1 -Config .\config\mysql-watch.toml
Start-Service MySQLWatch
Get-Service MySQLWatch
.\mysql-watch.exe --config .\config\mysql-watch.toml status
Stop-Service MySQLWatch
~~~

确认服务可用后按需启用延迟启动和有限次重启。卸载前先停止服务，使用 sc.exe delete MySQLWatch，保留状态与归档。尚未在 Windows 实机验证安装及启动。

### macOS Apple Silicon

可直接从终端运行。后台使用用户级 LaunchAgent，按实际路径调整 deploy/com.longyou.mysql-watch.plist，示例指向 /opt/mysql-watch。提前准备可写目录并为该用户的服务提供所需环境。勿把密钥明文写入 plist。

~~~sh
mkdir -p ~/Library/LaunchAgents
cp deploy/com.longyou.mysql-watch.plist ~/Library/LaunchAgents/
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/com.longyou.mysql-watch.plist
launchctl bootout "gui/$(id -u)/com.longyou.mysql-watch"
~~~

## 源码验证与发布

~~~sh
cargo +stable fmt --all --check
cargo +stable test --locked
cargo +stable clippy --locked --all-targets -- -D warnings
cargo +stable build --release --locked
cargo +stable portable build --target x86_64-unknown-linux-musl --release --locked --audit
cargo +stable portable build --target x86_64-pc-windows-gnu --release --locked --audit
~~~

若需要 MSVC，先准备获许可的 Windows SDK/CRT，使用 cargo +stable portable doctor --target x86_64-pc-windows-msvc 核对，再将 Windows 构建目标改为 x86_64-pc-windows-msvc。没有 MSVC 工具链时不能把 GNU 包标成 MSVC。

隔离测试 isolated_mdl 默认忽略。只在可丢弃 TLS MySQL 中建上述活动表，连接 A 开事务读取后空闲超过 30 秒，B 请求排他 DDL，C 再读取并排队。监控账号需具备上述只读权限和 PROCESS。提供 MW_LAB_HOST、MW_LAB_PORT、MW_LAB_USER、MW_LAB_PASS、MW_LAB_CA，执行 cargo test --locked isolated_mdl -- --ignored。测试只读取现场。MW_LAB_CROSS=1 时要求另一库的 other.task 也形成排队，第一张表的等待者已持有该表共享锁。MW_LAB_HISTORY=1 时断言历史脱敏、映射和跨轮预算，MW_LAB_DENIED=1 用于移除历史表权限后的降级测试。MW_LAB_ROW=1 时要求另有 other.items 行锁等待同一事务，并授权读取 data_locks。结束后在隔离环境释放测试事务并销毁容器。

## 上线限制与回退

现场探测及 MDL 分级仍有固定阈值，尚未实现设计稿中的全部可调规则。腾讯云与飞书需要真实测试环境核验。生产前依 V1.1 第 28 章进行关闭、开启、开启、关闭的性能对照，基线漂移时不做归因。试运行先 cloud-only，发现数据库负担过大时停止服务、将 mode 改回 cloud-only 并关闭 mysql.enabled，重启后核实直连归零。必要时完全停服并保存本地状态。
