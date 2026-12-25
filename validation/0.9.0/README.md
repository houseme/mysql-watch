# 多后端验证

macOS arm64 原生 Rust 程序，临时 MySQL 8.4.13 与 PostgreSQL 17.12 容器，独立数据库 observations。容器端口仅绑定回环，使用开发连接选项。SQLite 为本地对照。使用合成 FILE 慢日志，向本地 cloud_points 写入一条合成 QPS 作为触发器测试，未请求真实云 API。

| 记录 | SQLite | MySQL | PostgreSQL |
|---|---:|---:|---:|
| slow | 3 | 3 | 3 |
| incident | 1 | 1 | 1 |
| frame | 1 | 1 | 1 |
| metric | 1 | 1 | 1 |
| analysis | 4 | 4 | 4 |
| tick | 3 | 3 | 3 |

先插入两条，再追加一条。错误密码时两个远端各积压 5 条，once 返回非零。恢复凭据后 storage-sync 分别发送 5 条。随后各执行两轮 --backfill，原生 SQL 与 storage-read 查询确认总数仍为各 13 条，积压均为 0。排除各次运行独立的 collected_at 后，慢日志和指标内容跨三个后端一致。MySQL 初版开发连接在冷认证时失败，已改为要求 TLS 并复测。常规测试 50 项通过，覆盖本地队列事务回滚、并发改写、目的地保护与禁止非回环降级。未验证正式 CA、长期压力、生产数据库或 Windows 服务实机运行。
