# MySQL Watch v0.5.0 本地容器模拟验证

2026-12-24。Docker 本地 mysql:8.4.13，数据目录 tmpfs，临时 CA、随机凭据、仅 127.0.0.1 随机端口。监控通过 TLS 校验服务器身份。测试使用独立只读账号，对 threads、metadata_locks、data_locks、data_lock_waits、events_statements_history 授予 SELECT，额外授予 PROCESS 用于长事务。只有测试夹具使用容器管理员构造数据。没有生产业务数据。

## 实验与结果

1. 开启 FILE 慢日志，阈值 0.5 秒。执行 0.7、1.2、2.1 秒的合成慢查询。通过 docker exec 读取容器文件到本地，release 版 once --no-notify 首轮新增 3 条，重复新增 0 条。
2. 开启一个长事务，读活动表并锁定 other.items 的记录，随后空闲。在活动表排队 ALTER，另一事务先读 other.task 再读活动表。随后在 other.task 排队 ALTER 和普通读，同时另一事务请求 other.items 的行锁。监控程序的 isolated_mdl 在真实 MySQL 上读取 4 个 MDL 等待、1 条数据锁边、2 个候选冲突及 2 个排队推断。6 个连接映射到合成服务 fixture。该测试还断言历史语句脱敏、查询预算、事故导出和受影响对象。见 [基础快照](test.json)。
3. 撤销历史表 SELECT 权限。4 个等待仍然可见，history_status 标识权限或配置问题，incomplete 为 true。见 [降级快照](denied.json)。
4. 追加 19 个普通读连接。数据库侧独立计数为 23 个表元数据锁等待。监控采样 24 个活跃连接，21 个等待活动表、2 个等待 other.task，另有 1 个行锁等待。严重度 Emergency。根因字段保持 unknown，候选关系不作为已确认根因。见 [高并发快照](storm.json)。
5. 约 65 秒后夹具主动 ROLLBACK。等待中的 DDL 和业务查询结束。复查 PENDING 元数据锁及 data_lock_waits 均为 0，三张夹具表各有 1 行。此结果仅证明本次数据库侧恢复，未验证游戏服务积压消化或飞书恢复消息。
6. 停止慢日志写入后重新读取同一文件。新增 22 条，再读新增 0 条。慢日志和 SQLite 各 25 条，事件 ID 去重后仍为 25，最长耗时 60.926633 秒。原始文件与 SQLite 的时间戳、执行耗时、锁耗时、扫描行数四列，以多重集比较相同。SQLite integrity_check 为 ok。敏感测试标记未出现在导出日志与本地数据目录。
7. [文件模式报告](file-report.md) 统计 25 条，[已完成批次事故](file-manifest.json) 收录第二批 22 条。该测试通过两次文件快照验证增量，不测试实时挂载。MySQL 只读现场探测在独立测试进程运行，未与文件库合并。因此文件报告缺少直接锁证据是预期行为。慢日志行数不能用来推导阻塞连接数。

## 复核

source.tsv 与 stored.tsv 为竖线分隔的脱敏数据，字段依次为 Unix 秒、执行毫秒、锁毫秒、扫描行数。执行 diff -u source.tsv stored.tsv 应无差异。测试容器随退出自动删除，凭据已清理。未向飞书、云监控或模型服务发出请求。没有执行持续压测、生产环境性能对照或全链路混合模式联调。
