# 11 · 测试、发布与试点验收

[手册目录](README.md) · [路线图](../ROADMAP.md) · [当前版本验收](../validation/0.11.0/README.md)

## 常规开发检查

在源码根目录执行。需要当前 stable 与锁定依赖。已有本地缓存时可额外传入 --offline。通用包不含旧业务配置默认值，必须分别验证两个构建配置。

~~~sh
cargo +stable fmt --all --check
cargo +stable test --locked
cargo +stable test --locked --no-default-features
cargo +stable clippy --locked --all-targets --all-features -- -D warnings
node --check web/app.js
~~~

重点回归入口为[文件采集](../tests/file.rs)、[多实例](../tests/fleet.rs)、[线程回放](../tests/replay.rs)和[恢复与复核](../tests/roadmap.rs)。按过滤器执行时确认 running 数及目标测试名。0 项通过只能证明没有匹配到执行用例。

## 独立演练

| 场景 | 依赖和执行方式 | 需要留下的证据 |
|---|---|---|
| 模型接口 | `cargo +stable test --locked local_api_roundtrip -- --ignored`，仅绑定回环地址 | 输入白名单、返回解析、缓存复用 |
| 飞书失败 | `cargo +stable test --locked local_webhook_failures -- --ignored`，模拟服务 | 429、超时、业务拒绝、成功确认 |
| TLS 与账号 | `bash deploy/verify-tls.sh`，需要 OpenSSL、Bash、离线 Cargo 缓存及本机端口 | 单向 TLS、强制客户端证书、无证书拒绝、有效证书未登录返回 401 |
| 存储及探测 mTLS | `bash deploy/verify-tls.sh --docker`，临时 MySQL 8.4.13 和 PostgreSQL 17 Alpine | 合法身份成功、缺客户端证书和错误 CA 被拒、数据对账 |
| 存储中断 | `cargo +stable build --locked --release` 后运行 `bash deploy/verify-outage.sh 1800` | 先连通、冻结两个远端、中途重启、自然追平、六类非空对账 |
| 锁等待与历史 | 仅在可销毁 TLS MySQL 构造等待后执行 `cargo +stable test --locked isolated_mdl -- --ignored` | 明确数据库版本、权限、跨表场景和历史开启状态，检查未知项 |

仅有 MySQL 8.4.13 镜像时，可执行 `bash deploy/verify-tls.sh --mysql-only`，该模式不验证 PostgreSQL。

脚本见 [TLS 演练](../deploy/verify-tls.sh) 和 [中断演练](../deploy/verify-outage.sh)。容器测试需要 Docker 及脚本指定的本机镜像。中断演练还依赖 sqlite3、shasum、openssl，复制当前 release 二进制，连续运行超过半小时。不要指向生产库。样本日期超出保留期时同步调整模拟日志的时间字段与脚本中的报告日期。锁演练的 MW_LAB_* 变量见 [README](../README.md) 末尾及 [probe 测试](../src/probe.rs)。

## 性能对照

先用 `mysql-watch perf-check examples/performance.json` 验证[合成输入](../examples/performance.json)的格式。实际验收保留原始负载脚本、系统与数据库版本、实例规模、并发、数据量、构建摘要、配置和原始指标。固定其他变量，每种接入模式分别测量。

| 阶段 | 监控 | 要求 |
|---|---|---|
| A1 | 关闭 | 记录初始基线 |
| B1 | 开启 | 与 A1 比较 |
| B2 | 开启 | 与 A2 比较 |
| A2 | 关闭 | 先与 A1 检查绝对漂移 |

四段有序、等长、互不重叠，每段至少 1800 秒。CPU 容差为 0.5 个百分点，TPS 1%，P95 1%，P99 2%。基线超限返回 retest，不能归因于监控。两段开启样本分别检查退化和额外副作用。监控连接峰值至多 1，新增业务表读写、错误、锁等待和配置变更均需为零。仅 pass 为成功退出。工具不校验采样真实性。缺少实测指标时保持未验收。

## 打包和升级放行

[打包脚本](../deploy/package-release.sh)当前要求 macOS Apple Silicon 构建主机，读取 Cargo.toml 版本、Cargo.lock、当前版本 validation 目录及本机缓存。确认 jq、zip、unzip、shasum、cargo portable 和目标工具链可用。已有同版本发行物时先保留原件及其摘要，脚本会写入 dist/版本号。

~~~sh
cargo +stable portable --version
cargo +stable portable targets
bash deploy/package-release.sh
~~~

脚本构建不带默认特性的 macOS ARM64、Linux x64 musl 和 Windows x64 GNU，交叉目标执行审计。检查 ZIP 和 SHA256SUMS，同时检查 THIRD-PARTY.tsv、licenses、REVIEW.txt 及示例与二进制中的业务标识。指定 SIGNING_KEY 后可签名摘要，可信公钥需要单独分发。未签名不得作为正式商业发行包。文档的源码链接指向 crate，ZIP 不包含完整源码树。

## 验收记录模板

~~~text
版本、目标平台、构建特性、程序摘要
环境与数据来源、样本数量、测试时间和时区
测试步骤、预期结果、实际结果、原始证据路径
失败原因、修复版本、复测状态、未覆盖条件
上线负责人、回退版本、回退触发条件及恢复负责人
~~~

历史结果可查 [0.10.0 迁移与复制](../validation/0.10.0/README.md)、[0.10.1 断连与对账](../validation/0.10.1/README.md)和[0.10.2 证书与功能核查](../validation/0.10.2/README.md)。历史验证不能直接视为新版本验收。

试点从 1～2 个已授权实例开始，先核对文件或云来源，按需逐步开放直连与专项取证。至少连续 7 天覆盖高峰和维护窗口。记录有效覆盖、缺口、首次告警延迟、定位时间、误报漏报与支持工时。参考[试点方案](../business/试点与盈利验证.md)、[试点台账](../business/pilot-ledger.csv)和[经营测算](../business/unit-economics.html)。没有可比基线时不承诺效率或收入提升。
