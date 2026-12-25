# 07 · 值班取证、飞书和分析

[手册目录](README.md) · [故障处理](09-operations.md) · [样本回放](../examples/storm.json)

## 收到一条告警后

1. 记录实例名、群消息编号、事故编号、发现时间和时区。编号只在所属实例内查询。打开 Web 事故页或用下面的命令。将示例 MW-7 换成实际有关联的消息编号。
2. 先查 status、gaps、delays 和拓扑。记录最后成功时间、缺口、实例代次与采集权限。如果监控不可见，优先恢复可见性。
3. 从第一帧到最近帧查看等待增长、涉及对象、空闲事务、数据锁边和历史语句。在同一帧内比较线程与连接，跨帧以节点和代次为边界。
4. 核对业务高峰、发布、DDL 或异常批处理时间。将引擎确认、候选、推断和未知分开记录。工具不自动终止连接、执行优化语句或切换主库。
5. 恢复后核对业务延迟、吞吐、错误率和积压。最后保存事故编号、处理动作和证据缺口。

~~~sh
mysql-watch --instance east status
mysql-watch --instance east topology
mysql-watch --instance east incidents
mysql-watch --instance east timeline --incident MW-7
mysql-watch --instance east blockers --incident MW-7
~~~

## 证据如何判断

| 观测 | 可以写入结论 | 尚需补证 |
|---|---|---|
| 同表 granted，L2 | 观察到已授予的锁 | 锁是否与该请求冲突 |
| mdl_candidates，L3 | 模式和对象符合候选冲突 | 时序、事务及独立证据 |
| queue_hypotheses | 强锁请求可能影响后续请求 | 精确排队顺序无法由状态持续时间证明 |
| data_edges，L4 | 引擎报告了直接数据锁等待边 | 上游业务调用及完整根因 |
| candidate_roots、cycles | 当前样本的候选根和环路 | 采样截断、缺失边和多次查询之间的变化 |
| history_context 为 unknown | 不能可靠绑定到某个连接 | 节点、代次、线程标识及同帧连接冲突 |

跨表场景按库名和表名区分对象。一个线程可能持有 A 表锁并等待 B 表锁。沿等待方到关联方追踪，根据每条边的级别分别判断。多次采集同一个历史事件不能累加成 SQL 执行次数。线程处于 Sleep 或历史中没有 COMMIT 都不足以判定事务泄漏。

离线执行 `mysql-watch replay examples/storm.json`。样本有 23 个等待、6 个空闲，最长等待 460 秒。只凭这些数据应保持根因未知。该命令不连接数据库，不会构造真实的锁图或触发群通知。

## 事故文件与恢复

每实例状态目录下的 incidents/MW-*/ 是导出副本。优先打开 summary.md 和 manifest.json。待归档时查 SQLite 时间线。manifest 最后写入，检查数据缺失、截断和导出时间后再共享。

- timeline.jsonl、pre-incident.jsonl 和 recovery.jsonl 用于还原过程。进程内事故前缓存最多 30 组、300 秒。
- metadata-locks.jsonl、data-lock-waits.jsonl、blocking-graph.json、blocking-tree.txt 和 evidence-levels.json 用于复核锁边。
- transactions.jsonl、idle-transactions.jsonl 和 statement-history.jsonl 用于核对事务与语句。结合服务别名和云指标，未启用的来源没有历史补录能力。

等待消失、活跃请求清空和恢复是不同时间点。连续三轮有效正常样本才确认探测侧恢复。失败、截断、信息不全及残余数据锁边应中断正常计数。独立慢日志批次结束只表示该批次归档完毕。

## 飞书通知

默认关闭。全局 feishu 或实例 feishu 指定 enabled、webhook_env、secret_env 和 cooldown_seconds。凭据保存在服务环境，不把 Webhook 本身写入命令。启用前核对群、签名和来源允许范围。**test-alert 会真实发送**，仅在明确获准的测试群验证。

- 发现、入队、平台确认、人工接手分开记录。平台确认不表示已读。重试沿用同一消息编号，超时后可能重复送达。
- 进程共享发送间隔，失败按 5、15、30、60、300 秒退避。HTTP 429 使用整数 Retry-After，范围 5～3600 秒，否则用 60 秒。同一实例冷却状态跨重启保留，多个实例共用群时仍需关注总流量。
- 目的地摘要与存量队列不一致时发送被阻止。恢复原配置处理积压，禁止修改数据库摘要强制换群。队列上限 10000，满时部分写入事务会失败，应同时检查游标与采集错误。

## 日报、模型和客户回顾

默认按北京时间生成上一小时和上一日的本地报告。日报默认 09:00，只有 daily_feishu 和 feishu.enabled 同时开启才会推送。CLI 手工报告不群发。定时任务不会自动请求模型。

规则结论保存在 analysis_results，关注累计耗时集中、长耗时低扫描、高扫描、锁等待、指标峰值及覆盖缺口。按操作类型粗分组时，不能把不同语句当成同一 SQL。没有足够样本时不应据此直接建议加索引。

模型仅在配置 llm.enabled 并显式传入 --llm 时请求兼容 Chat Completions 的 HTTPS 端点。提交前确认服务授权和预算，使用专用 API 密钥环境变量。程序向模型传递白名单数值汇总。规则结论在请求前落库，模型请求失败后先查本地报告，避免盲目重试消耗额度。

~~~sh
mysql-watch --instance east reviews
mysql-watch --instance east review 2026-12-23 accepted --cost-micros 510
mysql-watch overview --days 7 --html weekly-review.html
~~~

写复核时使用 reviews 返回的真实时段，示例决策可换 rejected 或 uncertain。费用为人工录入的百万分之一货币单位，使用同一币种。缓存命中、请求上限、Token 用量和实际账单需分别统计。新结果不应沿用旧结论的审核。对外只共享经过审核的汇总，核对范围、缺失时段和测试数据。
