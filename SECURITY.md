# 安全策略（Security Policy）

## 报告漏洞

请**私下**报告安全问题，不要创建公开 issue：

- 使用 GitHub 仓库的 **Security → Report a vulnerability**（私密安全公告），或
- 若仓库尚未开启该功能，请通过维护者的 GitHub 主页所列联系方式私下联系。

我们会在确认后尽快回复，并在修复发布后与你协商披露方式。

## 请不要在公开渠道附带以下内容

- 管理 token（`admin-token.txt` 内容）或任何虚拟密钥（`rk-...`）
- 上游 Provider 的 API Key、代理用户名/密码
- `relay.db`、`last-error.log`、`models-dev-cache.json` 等本地数据文件
- 订阅链接、Clash 配置原文（可能包含节点与控制器 secret）

如需复现信息，请提供脱敏后的请求/响应片段与版本号（`GET /api/health` 返回的 `version`）。

## 安全模型与部署边界

- 服务默认只监听 `127.0.0.1:8402`；管理接口 `/api/*` 面向本机使用，管理 token 明文只写入本机
  `<data-dir>/admin-token.txt`，数据库仅存哈希。
- 虚拟密钥以明文存于本地 SQLite（产品设计：允许随时查看/复制），因此数据库文件本身即敏感数据。
- 上游 Provider Key 与手动代理密码使用 AES-256-GCM 密封，主密钥存放于 Windows Credential Manager；
  设置 `RELAY_MEMORY_SECRET=1` 时主密钥仅存在于进程内存，仅限测试。
- 对外暴露时只通过反向代理暴露 `/v1/`，不要直接暴露 `8402` 或 `/api`；SSE 需要关闭代理缓冲。
- 本项目不内置 TLS。明文 HTTP 仅适用于可信内网或本机隧道，公网部署请自行在前面加 HTTPS。
- 日志不记录请求/响应 body；密钥与代理密码在日志和接口响应中统一脱敏。

## 支持范围

仅对默认分支的最新代码提供安全修复。桌面端仅支持 Windows 10/11。
