# 08 · 存储、迁移、备份和恢复

[手册目录](README.md) · [存储实现](../src/backend.rs) · [恢复实现](../src/recovery.rs)

## 数据放在哪里

| 位置 | 内容 | 运维要求 |
|---|---|---|
| data_dir 下 web-access.sqlite3 | 账号、会话、授权、在线版本和审计 | 全部署共用，恢复后重新登录 |
| 每实例 state.sqlite3 | 来源、游标、历史、现场、分析、待发与存储队列 | 必须持久化，不能只保留远端投影 |
| 每实例 reports、incidents | 报告及事故导出 | 先查受管状态，再决定归档 |
| log_dir | 按 UTC 日和大小切段的 JSONL 与压缩段 | 不是原始慢日志所在目录 |
| 远端 mysql_watch_records | 六类结果的键、时间与内容 | 单独备份、权限控制及保留策略 |

多实例一般使用 instance-名称 子目录。旧单实例可能继续使用根目录，先核对真实落点。每个实例由一个采集进程持有写锁。不要同时运行 run 和同实例的 once、doctor、实际清理或补写任务。

## 切换远端存储

为监控结果准备独立数据库和账号，确认与被监控业务库不同，尤其核实指向相同服务器的 DNS 别名和代理。配置作用于同一部署内所有实例。远端需要连接、建表及索引、读取和写入相应对象的能力。以下为配置片段，已有 storage 段只修改 backend。

~~~toml
[storage]
backend = "postgresql"

[storage.remote]
namespace = "team-prod"
host = "storage.example.org"
port = 5432
database = "observations"
username_env = "MW_STORAGE_USER"
password_env = "MW_STORAGE_PASSWORD"
ca = "certs/storage-ca.pem"
mtls = { cert = "certs/storage.pem", key = "certs/storage.key" }
~~~

MySQL 改为 mysql 并指定实际端口。若服务不要求客户端证书则省略 mtls。回到 SQLite 时删除整个 storage.remote 段。启用前先完成旧目标积压和未完成的回填，停服备份后再切换。不同客户或环境应隔离数据库与 namespace。

1. 用原配置检查 status，核对上次成功、积压和目标。未清空时在原配置执行 storage-sync。若有未完成回填，继续使用 --backfill。
2. 停止写入，完成备份。变更配置后执行 check-config 与 doctor，后者并不证明能建表。
3. 执行 storage-sync 初始化目标。新结果会自动入队，历史需要显式请求回填。低峰先试一页。
4. storage-verify 成功后再恢复 run。逐实例记录对账数量、类别、内容差异数和最老积压时间。

~~~sh
mysql-watch --instance east storage-sync --backfill --pages 1
mysql-watch --instance east status
mysql-watch --instance east storage-sync --backfill
mysql-watch --instance east storage-verify
mysql-watch --instance east storage-read --kind incident --limit 5
~~~

回填按表和 rowid 保存位置，每页最多 128 条。未结束时重复 --backfill 继续。完成后再次调用会重新遍历。常驻上传每批至多 128 条，累计约 1 MiB 后结束批次。远端写入超时 15 秒，失败退避最长 300 秒。

远端联合键为 scope、instance_name、kind、record_id。六类为 slow、incident、frame、metric、analysis、tick。对账检查本地尚保留的数据，不验证远端独有行，也不恢复用户、会话、游标或通知。核对时须检查各类别样本量，零差异但样本为空不能证明对应链路已验证。

## 容量与清理

默认每实例预算 20 GiB，128 MiB 轮转并使用 Zstandard 压缩。慢日志、锁记录、已结束且导出成功的事故、报告默认分别保留 90、30、180、365 天。阈值每约 30 秒检查，临时文件、WAL、压缩与回填需要额外空间。

剩余空间低于 10% 或预算已用达到 90% 时进入预警，自动日报暂停。低于 5% 或预算用尽时采集暂停。优先释放与监控无关的可安全回收空间。先执行 cleanup --dry-run，停服备份后再执行 cleanup。禁止手工删除 state.sqlite3、未确认记录、WAL 或当前写入段。

## 离线恢复演练

下面的命令只用于[离线入门](01-quickstart.md)建立的临时目录。沿用其 bin、lab、cfg 变量，先停止 Web 和采集器。真实生产操作必须另行核实路径和外发目标。

~~~bash
test -f "$lab/fleet-data/instance-east/state.sqlite3"
test ! -e "$lab/original-data"
test ! -e "$lab/original-logs"
"$bin" --config "$cfg" backup "$lab/snapshot"
"$bin" --config "$cfg" verify-backup "$lab/snapshot"
mv "$lab/fleet-data" "$lab/original-data"
mv "$lab/fleet-logs" "$lab/original-logs"
"$bin" --config "$cfg" restore "$lab/snapshot"
"$bin" --config "$cfg" status
if "$bin" --config "$cfg" once --no-notify; then
  echo "恢复隔离未生效，停止演练" >&2
  exit 1
fi
"$bin" --config "$cfg" resume-restored
"$bin" --config "$cfg" once --no-notify
~~~

隔离期第一次 once 应非零退出。解除后两个实例均应新增 0 条。演练保留原目录和备份供核对。

**生产恢复检查单**

- 备份整套部署，目标不能位于数据或归档根目录内。使用全新目录，父目录须存在。符号链接、写锁和未完成回填可能阻止备份。
- 单独保管程序版本、配置、凭据、证书、原始慢日志及远端库。备份会清除 Web 会话，仍含账号及敏感业务元数据。校验和与 SQLite 完整性不能证明备份来源可信。
- 停止旧进程并移走原数据和日志目录。用相同路径、来源及配置恢复，两处目标均不能已存在。中断时保留现场，移走残留目标后重新恢复。
- 隔离期间对照历史、来源、告警目的地、实例列表及积压。确认接管前旧写入者已退出，再执行 resume-restored。不得手工删除隔离标记。
- 恢复服务后逐实例核对新增数量、账号授权、远端队列和告警。旧备份可能含已投递的历史消息，允许外发前先排除重复发送风险。
