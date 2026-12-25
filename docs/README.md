# MySQL Watch 0.10.2 中文手册

这套手册对应 [crate 版本](../Cargo.toml) 和 [当前验收记录](../validation/0.10.2/README.md)。面向在自有网络内运行 MySQL 的开发、DBA、值班和交付人员。当前为未签名内部候选版。长期设计目标见 [Roadmap](../ROADMAP.md)，历次升级细节保留在 [原有 README](../README.md)。

## 从任务进入

| 任务 | 阅读顺序 | 做完后应能确认 |
|---|---|---|
| 首次试用 | [离线验收](01-quickstart.md) → [命令速查](02-cli.md) | 两个实例各自推进游标，重复执行不增加记录 |
| 接入数据库 | [配置与权限](03-config.md) → [部署手册](04-deployment.md) | 来源和监控存储隔离，服务账号能读源、写本地状态 |
| 开放管理界面 | [TLS 与账号](05-security.md) → [Web 接口](06-web-api.md) | 合法用户只看到授权实例，未授权访问受阻 |
| 值班与复盘 | [告警、取证和分析](07-incidents.md) → [故障处理](09-operations.md) | 能解释证据等级、缺失区间和通知结果 |
| 换库、扩容、升级 | [存储与灾备](08-storage.md) → [故障处理](09-operations.md) | 能验证积压、恢复、回退及外发目标 |
| 参与开发和交付 | [架构与数据流](10-architecture.md) → [测试与放行](11-validation.md) | 能找到改动入口，区分代码验证和环境验收 |

## 三个最容易混淆的边界

1. **监控对象是 MySQL**。SQLite、MySQL、PostgreSQL 是保存监控结果的选项。远端存储模式仍依赖本地 SQLite 和日志目录。
2. **慢日志与现场探测回答不同问题**。慢日志可记录已结束查询。直连探测只能看到采样瞬间的现场。只有探测的实例无法补出两轮之间已经结束的慢查询。
3. **关通知和离线运行不同**。`once --no-notify` 仍按配置访问数据源和远端存储。离线演示应使用随附的文件配置，不接入真实服务。

下文的 `mysql-watch` 表示当前版本可执行文件。源码构建可用 `./target/release/mysql-watch`，解压包可用 `./mysql-watch`，Windows PowerShell 使用 `.\mysql-watch.exe`。示例命令默认从 crate 根目录执行。
