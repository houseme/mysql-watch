# 01 · 首次运行与离线验收

[手册目录](README.md) · [完整命令表](02-cli.md)

本流程不需要 MySQL、Docker、云密钥、飞书或模型账号。使用独立临时目录，避免改动已有配置、演示状态和生产数据。源码构建需要 Rust stable，首次构建可能下载依赖。已有解压包时跳过编译，把下文的程序路径换成包内文件。

## 1. 构建并复制样本

在 macOS 或 Linux 的同一个 Bash 会话执行。保留打印出的目录供后续检查。

~~~bash
set -eu
umask 077
cargo +stable build --release --locked
bin="$PWD/target/release/mysql-watch"
lab=$(mktemp -d)
mkdir -p "$lab/config" "$lab/examples"
cp config/fleet.example.toml "$lab/config/"
cp examples/slow.log examples/second.log examples/storm.json "$lab/examples/"
cfg="$lab/config/fleet.example.toml"
printf '%s\n' "$lab"
"$bin" --version
"$bin" --config "$cfg" check-config
"$bin" --config "$cfg" doctor
~~~

配置文件中的相对路径从 TOML 所在目录计算。保持 `config` 与 `examples` 同级。doctor 会检查真实来源和本地存储，可创建工作目录，不推进慢查询游标。

## 2. 验证持久化与去重

~~~bash
"$bin" --config "$cfg" once --no-notify
"$bin" --config "$cfg" once --no-notify
"$bin" --config "$cfg" status
"$bin" --config "$cfg" --instance east slow --date 2026-12-23
"$bin" --config "$cfg" --instance east top --date 2026-12-23
"$bin" --config "$cfg" --instance east report --date 2026-12-23
"$bin" --config "$cfg" overview --end 2026-12-23 --days 1 --html "$lab/review.html"
"$bin" replay "$lab/examples/storm.json"
~~~

| 检查 | 预期 |
|---|---|
| 首轮 / 次轮新增 | east 2 / 0，west 1 / 0。两实例输出顺序可能不同 |
| 本地数据 | `$lab/fleet-data/instance-east/state.sqlite3` 和对应 west 库分别存在 |
| 归档日志 | 在 `$lab/fleet-logs` 下分实例存放 |
| 线程回放 | 23 个等待、6 个空闲、最长 460 秒，根因为 unknown |
| 报告 | 终端显示摘要。超出历史保留期或存在容量压力时可能只预览。HTML 导出拒绝覆盖已有文件 |

样本使用固定事件日期，Web 最近七天内可能没有这些事件。先用指定日期的 CLI 查询。若执行环境日期早于样本日期，改用已过去的日期和匹配的测试样本。

## 3. 浏览 Web

~~~bash
"$bin" --config "$cfg" web-admin demo-admin
"$bin" --config "$cfg" web --listen 127.0.0.1:19181
~~~

在终端按提示输入新密码，打开 [本机登录页](http://127.0.0.1:19181/login)。进入账号管理创建查看员，仅勾选 west。用独立浏览器会话登录，确认没有 east。单独执行 web 不会自动采集。按 Ctrl+C 停止。

## 4. 演练下一步

在另一个全新目录重新试用时应再次看到首轮新增。要在已有目录继续采集，保留原配置路径及状态。用 [存储手册](08-storage.md) 的隔离演练检查恢复。生产接入前先选择 [数据源模式](03-config.md)，不要把示例目录直接用作生产状态目录。
