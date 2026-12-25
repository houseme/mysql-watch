# 06 · Web 操作与接口契约

[手册目录](README.md) · [页面代码](../web/app.js) · [HTTP 路由](../src/web.rs) · [权限及设置](../src/access.rs)

## 日常操作

首次初始化和角色范围见[账号管理](05-security.md)。独立运行 `mysql-watch web` 仅读取已有监控数据并管理控制库。随 run 启动时在配置中启用 web。两者使用相同地址会冲突，管理界面启动失败时采集可能仍在继续。

选实例后切换 1 小时、24 小时、7 天。详情展示最近 100 条慢查询，页面筛选只过滤已加载的记录。查看全量范围使用 CLI。事故列表取与窗口相交的最近 50 起，详情每页 100 帧。分析页取最近 48 份本地规则结论，模型建议通过 reviews 查看。自动刷新默认 30 秒，隐藏页面、打开详情等情况下可暂停。

## 内置 API

这些接口供随版本发布的 Web 页面使用。自动化接入前先核对部署版本。数据返回 JSON。使用浏览器同源会话，不把 Cookie 写入工单、命令记录或持久配置。

- 所有 /api/ 请求带 `X-MySQL-Watch: local`。Host 必须符合监听地址或 public_host。POST 同时需要匹配实际协议和 Host 的 Origin，JSON 请求使用 application/json。
- 登录成功设置 HTTP 的 mw_local 或 HTTPS 的 __Host-mw_session，包含 HttpOnly、SameSite=Strict 和绝对有效期，HTTPS 另带 Secure。默认 480 分钟，范围 5～1440。每账号保留至多 8 个会话。
- idx 是当前进程的原始配置索引。必须从 nodes 返回值读取，不能用过滤后数组下标或长期缓存跨重启使用。每次请求都按账号授权核对。授权变化后重新登录。

| 方式与路径 | 权限与参数 | 主要结果 |
|---|---|---|
| POST /api/login | username、password | ok 和会话 Cookie |
| POST /api/logout | 有效会话 | 会话撤销，清除 Cookie |
| GET /api/me | 已登录 | name、role、expires，时间为 Unix 秒 |
| GET /api/nodes | 已登录 | 已授权节点的 idx、instance、cluster、status 和可用的复制信息 |
| GET /api/view/{idx}/{secs} | 选中实例权限，secs 取 3600、86400、604800 | buckets、slow、incidents、reports、remote、coverage、gaps、delays 等 |
| GET /api/frames/{idx}/{id} | 选中实例权限及 MW- 编号 | 帧倒序数组，首帧附事故编号与最近通知记录。无对应记录时为空数组 |
| GET /api/frames/{idx}/{id}/{before} | before 为上一页最后一帧的正整数 seq | 严格早于游标的记录 |
| GET /api/users | admin | 用户、可授权实例及审计记录 |
| POST /api/users | admin | 用户创建或变更，reauth 指示当前用户是否需要重新登录 |
| GET /api/settings/{idx} | admin 或获授权 operator | revision、defaults、values、overridden、history、applied |
| POST /api/settings/{idx} | 同上，提交 revision 与 values | 新版本号，写入控制库及变更记录 |

账号写入字段为 username、role、enabled、create、instances 和可选 password。新建时必须提供密码。编辑非管理员要提交完整实例名列表，遗漏 instances 等效于空列表。启用状态、角色和实例授权是独立条件。

## 版本化配置变更

先读取当前版本，保留原值与操作者。以下 JSON 仅展示一次完整请求形状。实际 revision 取自当前 GET，周期为秒，阈值为毫秒。

~~~json
{
  "revision": 3,
  "values": {
    "collection_seconds": 45,
    "probe_seconds": 10,
    "cooldown_seconds": 300,
    "slow_ms": 1000,
    "warning_ms": 3000,
    "critical_ms": 10000,
    "emergency_ms": 30000
  }
}
~~~

七个字段一起提交。阈值严格递增，最高不超过 86400000。保存后先确认 revision 增加，再观察 applied 与采集时间。单独 Web 没有运行中的采集器时不会产生新的读取记录。已读取版本不能证明业务触发了该阈值。

恢复文件值时将 values 设为 null，仍要带当前版本。回到历史值时从最近 20 次变更中选择原值，保存成新版本。在线设置不修改 TOML，不能切换数据源、开放端口、上传证书或变更凭据。

## 错误处理

| 现象 | 优先检查 |
|---|---|
| TLS 握手失败 | 服务域名、CA、证书链、客户端证书和私钥。此时尚无 HTTP 状态码 |
| 400 / 404 | 实例索引、时间窗口、编号和参数类型。配置变更后重取 nodes |
| 401 | 密码、会话过期或被撤销。不要持续自动重登 |
| 403 | Host、Origin、自定义头、角色及实例授权 |
| 409 | 版本冲突、自身管理员保护或账号状态变化。重新读取后人工合并 |
| 429 | 登录限流、口令计算或并发读任务已满。降低刷新频率 |
| 503 | 本地库未初始化、来源不匹配、读锁竞争或控制库不可用。查服务日志和 status |
