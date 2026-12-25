# 04 · 跨平台部署与升级

[手册目录](README.md) · [配置](03-config.md) · [灾备](08-storage.md)

## 安装前

1. 选目标架构。当前包为 Linux x86_64 musl、Windows x86_64 GNU、macOS Apple Silicon。Windows 包不等于 MSVC 构建。
2. 在同一目录校验压缩包与可信来源提供的摘要。Unix 使用 `shasum -a 256 -c SHA256SUMS`，只有单个 ZIP 时按该行人工比对。Windows 使用 `Get-FileHash -Algorithm SHA256 文件名.zip`。摘要不证明发行者身份。0.10.2 未签名。
3. 将程序、只读配置和证书放在不可由普通用户改写的位置。数据和归档放在独立持久目录，单独授予服务身份写权限。不要在解压临时目录或版本子目录内保存生产状态。
4. 先完成 [离线验收](01-quickstart.md)。准备好来源及受限账号后，用同一服务身份验证 check-config、doctor、once --no-notify、status。启动前退出临时采集进程。
5. 需要随服务启动 Web 时先对实际配置执行 web-admin，并设置 web.enabled。健康端口与 Web 端口必须不同。证书和环境变量均从服务身份的角度检查。

## Linux systemd

对应[服务模板](../deploy/mysql-watch.service)。准备 mysql-watch 专用用户和组，二进制放在 /opt/mysql-watch/mysql-watch，配置为 /etc/mysql-watch/mysql-watch.toml，环境文件为 /etc/mysql-watch/credentials.env。配置中的 data_dir 和 log_dir 应改为 /var/lib/mysql-watch 与 /var/log/mysql-watch。systemd 管理这两个目录，首次手工初始化前须确保它们可写。

~~~sh
sudo install -m 0644 deploy/mysql-watch.service /etc/systemd/system/mysql-watch.service
sudo systemctl daemon-reload
sudo systemctl enable --now mysql-watch.service
systemctl status mysql-watch.service
journalctl -u mysql-watch.service -n 50 --no-pager
~~~

模板使用 ProtectSystem=strict、ProtectHome=yes 和 PrivateTmp=yes。终端能读而服务无法读取时，先核对路径与权限，再检查服务隔离。配置或密钥轮换后执行 `sudo systemctl restart mysql-watch.service`。卸载先 `sudo systemctl disable --now mysql-watch.service`，确认停止后移除所安装的单位文件，重新加载 systemd，保留数据目录。

## Windows 服务

把程序与 deploy 目录一起解压到固定路径。在管理员 PowerShell 中从解压根目录执行。模板使用 LocalService，安装成功后保持手动启动。当前用户会话的临时环境变量不能作为服务凭据来源。

~~~powershell
.\mysql-watch.exe --config .\config\mysql-watch.toml check-config
.\deploy\install-service.ps1 -Config .\config\mysql-watch.toml
Get-Service -Name MySQLWatch
~~~

确认服务身份可读取程序、配置、证书、慢日志和专用环境变量，只有状态及日志目录需要修改权限。再执行以下操作。

~~~powershell
Start-Service -Name MySQLWatch
Get-Service -Name MySQLWatch
.\mysql-watch.exe --config .\config\mysql-watch.toml status
~~~

换证后用 `Restart-Service -Name MySQLWatch`。卸载时先执行 `Stop-Service -Name MySQLWatch`，确认备份后执行 `sc.exe delete MySQLWatch`。不要清除状态目录。[安装脚本](../deploy/install-service.ps1)要求一次安装一个同名服务，多实例通过同一配置管理。

## macOS LaunchAgent

源码使用 [plist 模板](../deploy/com.longyou.mysql-watch.plist)，通用包中的文件名与 Label 已替换为 com.example.mysql-watch。按实际文件调整二进制、配置及 WorkingDirectory。使用用户级 LaunchAgent 需要对应 GUI 用户会话，重启后核对登录环境。不要把私钥或密码正文写入 plist。

~~~sh
plist=$(find deploy -name '*.plist' -print -quit)
plutil -lint "$plist"
label=$(/usr/libexec/PlistBuddy -c 'Print :Label' "$plist")
mkdir -p "$HOME/Library/LaunchAgents"
dest="$HOME/Library/LaunchAgents/$label.plist"
cp "$plist" "$dest"
launchctl bootstrap "gui/$(id -u)" "$dest"
launchctl print "gui/$(id -u)/$label"
~~~

变更后先 `launchctl bootout "gui/$(id -u)/$label"`，再用新文件 bootstrap。卸载只移除已卸载的 LaunchAgent 描述文件，保留状态、证书及归档。

## 每次部署的验收与回退

- 记录旧版本、构建类型、摘要、路径、实例清单和配置覆盖。检查待发通知与存储队列。升级前按[灾备步骤](08-storage.md)离线备份。
- 服务启动后至少跨过两个实际采集周期，检查 status、delays、Web 最近时间、健康端口及日志。单独验证通知和模型的授权范围。进程存在不能代替每实例就绪。
- 重启一次确认游标延续。换证复查合法与非法证书，撤销测试用户权限。每个操作系统分开记录结果。
- 发生来源错配、异常外发、业务开销异常或升级失败，停止新版，保留失败现场。回退到旧程序、原配置及升级前完整副本，避免旧版本直接读取新库。恢复前核查积压目标与重复通知风险。
