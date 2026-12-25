# 05 · TLS、mTLS 与账号管理

[手册目录](README.md) · [TLS 实现](../src/tls.rs) · [Web 接口](06-web-api.md)

## 先选信任方向

| 链路 | 验证谁 | 配置位置 |
|---|---|---|
| 浏览器 → Web | 浏览器验证站点。可加 Web 对访问者证书的验证 | [web] 下 tls_cert、tls_key、tls_client_ca |
| 采集器 → MySQL | 每个实例核验服务端身份，按需出示探测账号证书 | [instances.mysql] 下 ca、mtls |
| 采集器 → 远端结果库 | 独立核验存储端，独立出示存储账号证书 | [storage.remote] 下 ca、mtls |
| 报告 → 私有模型 | 默认系统信任库，设置 ca 后只使用提供的根证书 | [llm] 下 ca、mtls，仍需令牌 |
| 腾讯云、飞书 | 系统信任的 HTTPS，分别使用平台凭据和签名 | 不复用模型、探测或存储客户端私钥 |
| 健康接口、SQLite | 本机回环 HTTP 或本地文件 | 不受 Web 账号和 TLS 保护，限制主机访问 |

## Web 配置

把示例合并到已有的 web 段。下面只在本机监听，远程部署换成受管网络地址及证书覆盖的公共主机名。public_host 不含协议、端口或路径。

~~~toml
[web]
enabled = true
listen = "127.0.0.1:19481"
public_host = "localhost"
tls_cert = "certs/server-chain.pem"
tls_key = "certs/server.key"
tls_client_ca = "certs/web-clients-ca.pem"
session_minutes = 480
~~~

- 仅单向 HTTPS 时移除 tls_client_ca，保留服务器证书和密钥。只配置客户端 CA 不合法。回环 HTTP 只用于可信本机。
- 配置客户端 CA 后，浏览器必须持有可被该 CA 验证的客户端身份。握手成功后仍需登录，程序不会自动把证书中的用户名映射为管理账号。
- 非回环 Web 的监听地址必须与配置一致。服务直接终止 TLS，部署代理前需单独核对 Host、Origin、证书验证位置和 Cookie，不能靠转发头替代现有检查。

## 出站连接

按目标分别将这两行加入对应的表，修改文件名，不能在多个目标之间共享同一组凭据。

~~~toml
ca = "certs/endpoint-ca.pem"
mtls = { cert = "certs/client-chain.pem", key = "certs/client.key" }
~~~

ca 用于验证对端。mtls 是客户端的身份。证书和密钥需要成对提供。远端数据库应独立要求客户端证书，否则成功连接不能证明双向认证已强制执行。不要给生产存储启用 insecure_loopback，该选项与 mTLS 互斥。

## 交付和换证

1. 使用 PEM 证书链，叶证书在前。私钥使用程序可直接读取的未加密 PEM。为每个身份单独控制读取权限。不要把密钥放在监控数据、日志、演练样本或可公开下载的位置。
2. 用服务身份执行 check-config，检查相对路径、解析、证书与密钥匹配。此命令无法证明线上握手成功。检查主机时钟、证书有效期和实际访问主机的 SAN。
3. 用 doctor 验证数据库。用浏览器分别验证可信身份、无客户端证书及不受信任证书。有效证书未登录访问数据接口应返回 401，客户端证书不可信时应在 HTTP 之前失败。
4. 更换 CA 时先在验证端部署包含新旧 CA 的信任集合，再分批更换叶证书与密钥。检查、重启、复测后移除旧 CA 并重测。证书没有热加载或在线吊销检查。失败时恢复原先可用的整套文件，不能临时关闭验证。
5. 在源码根目录运行 `bash deploy/verify-tls.sh` 验证本地 TLS。加 `--docker` 会启动临时 MySQL 和 PostgreSQL。所需依赖见[测试手册](11-validation.md)。

## 账号生命周期

| 角色 | 可见范围 | 在线设置 | 账号和审计 |
|---|---|---|---|
| viewer | 明确授权的实例 | 不可读写设置接口 | 无 |
| operator | 明确授权的实例 | 可读写已授权实例 | 无 |
| admin | 当前部署全部实例 | 可读写 | 可管理 |

首次在受控终端执行 `mysql-watch web-admin admin`。自动化可单次注入 MYSQL_WATCH_ADMIN_PASSWORD，完成后撤除。用户名 3～48 个 ASCII 字母、数字、点、下划线或连字符。密码至少 12 字符，最多 256 字节。管理员重置用 `mysql-watch web-admin admin --reset`，目标需已存在且是管理员。

修改角色、授权、密码或启用状态会撤销目标账号会话，管理员不能自行降级或停用。来源标识变化后重新核对授权。Web 权限不限制已有主机文件访问权的命令行用户。独立客户应隔离部署和数据目录。
