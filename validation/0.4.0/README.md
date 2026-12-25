# mysql-watch 0.4.0 验证记录

## 升级

首次解析失败，原清单已指定 reqwest 0.13 但仍要求 rustls-tls。替换为 rustls-no-provider，显式沿用 SQLx 使用的 ring 提供者后，依次完整执行两轮以下命令。

~~~sh
cargo update --verbose && cargo upgrade --verbose && cargo upgrade --verbose --incompatible
~~~

[首次失败](initial-failure.log)、[第一轮](round1.log)、[第二轮](round2.log)。第一轮锁定 26 个包，第二轮 0 个。两轮 Cargo.toml 和 Cargo.lock 分别 cmp 一致，之后才改应用代码和项目版本。直接依赖解析包含 reqwest 0.13.5、hmac 0.13.0、sha2 0.11.3、base64 0.23.1、zstd 0.14.6。更新索引中没有比已解析直接依赖更新的可用 RC/Beta。smallvec 2.0.0-rc.2 超出现有上游约束，getrandom 0.2 与 0.4.4 并存。rustls 0.23.49 对 ring 默认提供者标记了弃用，当前保留与 SQLx 一致的后端以维持跨平台构建，后续升级需重新评估。

## 历史脱敏回放

取自项目 docs/慢查询与user_activity_info-20261218/01-逐条SQL与WHERE.csv。SQLite 在内存读取，仅投影 SET_timestamp、Query_time_s、Lock_time_s、Rows_sent、Rows_examined 和固定操作类别。保留 A1、A2 两个过程名，其他过程归并为 CALL，其他查询归并为 SELECT，不执行历史 SQL。不包含当时的探测、连接和云端指标。日报中的采集轮数及事故数反映回放库记录，不能据此断言当日没有事故。

- 114 条，最长 364.013 秒。A1～A5 共 76 条，占累计耗时 98.63%，按原表日志时间在 22:07 和 22:18 分别集中出现 40 和 36 条。
- sp_activity_add_byid 共 56 条，扫描行数最大 5，占累计耗时 71.71%。应核对等待链、事务边界和提交低谷，现有记录无法确认 MDL 根因。
- 78 条耗时至少 30 秒，其中 65 条扫描不超过 10 行。28 条扫描至少百万行，全在 B 组。B1 单条扫描 88,344,927 行，耗时 124.761 秒，宜独立核查过滤、排序、分页和索引执行计划。
- [脱敏报告](replay-2026-12-18.md) 和 结论数据库 `analysis.sqlite3`（仅本地保留） 仅包含汇总。未调用外部模型。库中仅导出 2026-12-18 一条 analysis_results，完整性检查通过。

## 本地报表实验

原 0.3.1 和新 0.4.0 release 使用同一 SQLite 库，2 条示例加 100,000 条合成数据（300 个合成分组）。依次运行旧新新旧 3 组，每次启动一次进程生成日报。旧版平均墙钟 0.473 秒，新版 0.313 秒，含新版第一轮 0.58 秒。平均进程 CPU 时间分别为 0.448、0.240 秒。新增分析章节前的文本逐字节相同。单机小样本，不作为生产数据库性能结论。[原始计时](times.csv)

常规测试 35 项通过，单独执行本地模拟 API 往返测试通过。Rustfmt 和严格 Clippy 通过。另行启动隔离 MySQL 8.4.13，TLS、MDL 等待、历史采集与脱敏回归通过。macOS 和断网 Linux 发布包回放通过，Windows GNU 通过编译及二进制审计。真实腾讯云、飞书、模型服务、生产 MySQL 和 Windows 服务尚未联调。
