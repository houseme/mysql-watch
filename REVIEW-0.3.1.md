# mysql-watch 0.3.1 全功能审查记录

范围包括 Rust 2024 独立应用（未声明最低 Rust 版本）、配置、采集、归档、通知、健康、报告、服务和发布包。基准为 0.3.0。下列位置指向修复后的代码。严重度按修复前影响评估。

## 主要发现及处理

| 严重度 | 位置 | 触发条件、影响及修复 | 验证 |
|---|---|---|---|
| Major | src/archive.rs:358、src/monitor.rs:120 | 导出期间迟到的指标不改变帧号，旧导出可误清新任务。改为同时核对内容修订号和帧号。 | stale_export_cannot_ack_late_metric |
| Major | src/main.rs:646 | 快照持久化失败后仍沿用内存里的恢复计数，可能提前关闭事件。重新读取已提交状态并清零连续正常次数。 | failed_snapshot_resets_recovery_even_after_restart |
| Major | src/store.rs:240、src/health.rs:41 | 队列已满时再插入故障通知会使工作循环退出，重试也会停止。保留失败状态并让队列继续排空，就绪接口报告不可用。 | full_queue_keeps_failure_state_and_cursor |
| Major | src/main.rs:243、283 | 旧目录换实例后只读命令可能展示其他实例历史。查询和清理预览核对来源。 | old_history_not_returned_under_new_instance |
| Major | src/storage.rs:146 | 过期时若原文和同名压缩文件并存，可能同时删掉不匹配文件。先限量解压比对，失败保留两份。 | expiry_does_not_delete_conflicting_compressed_file |
| Major | src/main.rs:460 | 后台维护在调度取消后仍可能继续，新进程此前能提前取得写锁。维护线程持有同一文件锁直至结束。 | background_writer_holds_lock |
| Minor | src/store.rs:125 | 去重缓存到期后相同历史 ID 可能重复导出和告警。历史保留期间二次核对。 | expired_dedup_cache_does_not_duplicate_history |
| Minor | src/slow.rs:127、302、350 | 文件读取阻塞事件循环、未知格式可能长期显示成功、文件标识复用可能撞键。转到阻塞线程，无法识别时保留游标，键加入记录摘要。 | malformed_file_never_reports_success、文件续采及轮转测试 |
| Minor | src/main.rs:114、317 | Windows 服务未走健康监听分支。单轮采集失败会提前跳过其他取证。统一服务入口，按独立任务收集结果后返回错误。 | 静态核对及交叉构建，Windows SCM 未实测 |
| Minor | src/probe.rs:195 | 截断哨兵曾进入等待和服务统计。先剔除第 101 条再统计，显式报告截断。 | 静态核对及隔离探测回归 |

## 验证与仍需关注的边界

- cargo test --offline --locked 通过 34 项。默认忽略的 isolated_mdl 另在一次性 MySQL 8.4.13 容器中通过，开启 TLS、跨库 MDL、行锁、服务关联和历史语句。cargo fmt --all --check 和严格 Clippy 通过。
- 存储侧验证半行恢复、游标和告警事务、磁盘阈值、保留清理、压缩冲突。报表验证时区、迟到数据和重复通知。云端只验证本地解析、维度和迟到归档，未用真实凭据请求腾讯云或飞书。
- 同一秒云分页内容变化但总数不变时，不能单靠数量证明完整性。页变动或接口延迟超过回看窗口时须对照控制台。飞书发送后未确认即断电仍可能重复投递，按实例和消息编号识别。
- 归档逐文件原子替换，manifest 最后提交。长事故反复导出和同步 SQLite 写入仍有成本。磁盘软限额不能代替分区保护。生产前须按设计的 A1/B1/B2/A2 负载对照实测，未做生产性能承诺。
- Windows GNU 已编译审计，未在 Windows 主机启动。Linux 容器直接运行不等于 systemd 安装验收，macOS 命令行运行不等于 launchd 常驻验收。
- 隔离场景在等待期间完成断言。释放长事务后，一条夹具事务返回 MySQL 1412（表定义已变化），未验证业务重试和完整恢复。
