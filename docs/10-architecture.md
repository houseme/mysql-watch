# 10 · 架构、数据流与开发索引

[手册目录](README.md) · [测试与放行](11-validation.md)

## 运行模型

单个 Rust 二进制按命令运行。主进程加载配置、处理恢复隔离和选择实例。常驻模式为各实例创建独立的 Tokio 单线程运行时，使用共享并发预算。实例内存在顺序写入和周期任务，耗时的本地 I/O 仍可能延迟该实例。多个实例共享主机资源，线程隔离不等于磁盘或 CPU 隔离。

~~~mermaid
flowchart LR
  F[文件或云慢日志] --> W[实例采集器]
  P[MySQL 只读探测] --> W
  M[云指标] --> W
  W --> S[(实例 SQLite)]
  S --> O[本地 JSONL 与事故归档]
  S --> Q[远端同步队列]
  Q --> D[(MySQL 或 PostgreSQL)]
  S --> N[通知队列]
  N --> L[飞书]
  S --> R[历史与报告]
  R -->|显式请求数值摘要| A[模型 API]
  A -->|建议| S
  S --> U[Web 监控台]
  C[(Web 控制库)] --> U
  U -->|授权及配置变更| C
  C -->|读取运行参数| W
  W --> H[本机健康快照]
~~~

图中两类队列是实例 SQLite 中的持久化表。两种远端库为配置选项，同一部署选用一个结果后端。SQLite 作为本地状态与恢复基础始终保留。

## 沿请求查代码

| 需求 | 入口与责任 |
|---|---|
| 命令、退出和共享资源 | [main](../src/main.rs)、[cli](../src/cli.rs)、[Windows 服务](../src/windows.rs) |
| 配置、拆分和身份 | [config](../src/config.rs)、[TLS](../src/tls.rs) |
| 实例生命周期 | [worker](../src/worker.rs) 调度、降级、持久化、维护和通知 |
| 文件与云接口 | [slow](../src/slow.rs) 解析与去重，[cloud](../src/cloud.rs) API、签名与飞书，[monitor](../src/monitor.rs) 云指标 |
| 实时取证 | [probe](../src/probe.rs) 查询预算，[graph](../src/graph.rs) 锁关系，[evidence](../src/evidence.rs) 语句与关联，[topology](../src/topology.rs) 来源解析 |
| 落盘及恢复 | [store](../src/store.rs) 表与事务，[backend](../src/backend.rs) 投影及同步，[storage](../src/storage.rs) 文件和容量，[recovery](../src/recovery.rs) 备份与隔离 |
| 历史和分析 | [archive](../src/archive.rs)、[history](../src/history.rs)、[analysis](../src/analysis.rs)、[coverage](../src/coverage.rs)、[overview](../src/overview.rs) |
| 用户及 API | [access](../src/access.rs)、[web](../src/web.rs)、[浏览器逻辑](../web/app.js)、[页面模板](../web/index.html) |
| 自监控与验收 | [health](../src/health.rs)、[performance](../src/performance.rs) |

## 持久化边界

| 表或表组 | 用途 | 修改时需要守住的条件 |
|---|---|---|
| state、seen、history | 来源、游标、去重、已采集记录 | 保留同一秒内确实重复执行的事件。失败不能推进未提交窗口 |
| export、segments | 待导出行、分段与文件进度 | 重新启动能处理已有文件尾部，不能覆盖不明内容 |
| gaps、ticks、schedule、schedule_delays | 异常窗口、有效轮次、周期变更、跳轮 | 业务事件时间和采集时间分开，迟到事件不代表原轮次成功 |
| incidents、frames | 事故范围、采样帧、待导出状态 | 保留未知与截断。过时的导出不能确认后续帧 |
| alerts、cooldowns、incident_delivery、notification_log | 发送、抑制、确认、复盘 | 待发目标不能静默变更。重试序号和事件关联需保留 |
| storage_outbox、queued_at、queue_stats | 待同步投影、年龄、条数和字节 | 旧批次成功后只能确认原序列范围，保留并发产生的新版本 |
| cloud_points、cloud_checks | 指标与可用性 | 未采集、缺权、真实零值要可区分 |
| reports、hourly_queue、report_queue | 报告及补算 | 重算保留时段语义，不能重复推送历史日报 |
| analysis_results、model_calls、model_usage、model_reviews | 本地分析、调用预算、用量、人工复核 | 输入变化应使旧建议失效。网络调用在事务外执行 |

控制库单独保存用户、会话、实例授权、配置版本和审计。Web 读取监控明细时先限定实例范围，再打开对应数据库。主机命令通过操作系统权限保护。

## 修改建议

- 增加采集字段时检查查询权限、行数、时间预算、缺失和截断表示。核对 Web、归档、远端和模型各自允许出现的字段。
- 调整存储时在旧库副本测试首次启动，模拟中途失败、重复运行和回退。SQLite 新字段还需检查远端投影、对账和清理。
- 增加 Web 路由要覆盖未登录、错误来源、账号降权、直接指定无权 idx 和历史分页。前端资源编入二进制，页面文件修改后要重新构建。
- 变更模型输出或规则时复测缓存、输入指纹、拒绝和费用。本地分析与模型建议必须能单独解释。
- 新增日志要检查实际内容。URL、环境变量、证书和 SQL 错误可能包含敏感信息，测试使用合成数据。
