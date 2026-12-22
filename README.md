# Jackfield

Jackfield 是一个自托管的桌面 API 中转与模型网关：在单个进程内统一管理多个上游 Provider 与 API Key，
向下游签发受白名单约束的虚拟密钥，并以 OpenAI 兼容的 `/v1` 接口对外提供服务，同时在本地记录用量、重试链与统计。

默认只监听 `127.0.0.1:8402`，不会主动访问任何外部 API——除非你在管理界面或管理 API 中配置了上游 Provider。

## 功能

- **OpenAI 兼容下游接口**：`POST /v1/chat/completions`（非流式 + 字节保真 SSE 流式）与 `GET /v1/models`，
  使用虚拟密钥（`rk-` + 64 位 hex）鉴权。
- **多 Provider / 多上游 Key**：每 Provider 可挂多个 Key，支持 `round_robin` / `weighted` / `failover` 策略、
  并发上限与超时；上游 Key 经 AES-256-GCM 密封存储，接口与日志只暴露脱敏 hint，401/403 触发 Key 冷却。
- **Provider 出站代理**：每个 Provider 可选 `direct`（默认直连，忽略环境变量与系统代理）、
  `clash`（走 Clash Verge 的本地监听）或 `manual`（`http`/`https`/`socks5`/`socks5h` + 可选 Basic 认证，
  密码只写不读）。
- **模型目录与分组**：模型条目映射到单一 Provider + `upstream_name`，同名模型可用 `provider/model` 限定访问；
  模型分组可被虚拟密钥复用，生效白名单 = 分组模型 ∪ 显式白名单。
- **虚拟密钥**：可随时查看/复制明文（本地 SQLite、不加密，满足随时复制的需求）、启用/禁用、过期时间、
  一键刷新（旧密钥立即失效）、实时并发数展示。
- **用量与日志**：请求日志（重试链、TTFT、上游状态、脱敏错误）、用量汇总、按 Provider/模型/密钥/结果拆分统计，
  并提供缓存命中率与输出速度（`output_tps`）等派生指标；不存储请求/响应 body。
- **管理面**：`/api/*` JSON 管理接口（Provider / Key / 模型 / 分组 / 虚拟密钥 / 日志 / 统计 / 设置 / Token 轮换），
  带请求 ID、统一错误信封，默认仅本机可访问。
- **两种交付形态**：无头 CLI（`relay serve`）与 Windows 桌面外壳（Tauri 2，托盘常驻、按需打开面板、
  关闭窗口即隐藏到托盘、单实例、内嵌服务）。
- **可脚本化 Mock 上游**：`relay-mock` 可编排返回非流式 / 流式 / 错误 / 延迟响应，测试与端到端脚本只访问本机 mock。

## 架构

```
apps/desktop-ui (React/Vite) ──HTTP /api──┐
                                         ▼
src-tauri (relay-desktop, Tray+WebView) ─► crates/relay-http (axum 路由/中间件)
                                           │
                                           ▼
                                     crates/relay-core
       配置快照 ArcSwap / 代理管线 / SSE tap / 重试 / 限流 / 用量写线程
                                           │
                         ┌─────────────────┴─────────────────┐
                         ▼                                   ▼
                  上游 Provider (reqwest)              SQLite (WAL, 单写线程+读池)
```

| 路径 | 职责 |
|---|---|
| `crates/relay-core` | 核心库：领域模型、SQLite 存储与迁移、密钥密封与脱敏、SSE framer/tap、代理管线（路由、Key 选择、重试、限流、流式/非流式）、用量估算与批量写入、管理服务层。不依赖 axum 或 Tauri。 |
| `crates/relay-http` | axum 路由与中间件：`/v1/*` 下游接口、`/api/*` 管理接口、请求 ID、管理鉴权、CORS、统一错误信封。 |
| `crates/relay-mock` | 可脚本化 mock 上游（库 + 独立二进制），供集成测试与本地验收使用。 |
| `crates/relay-cli` | 无头入口，二进制名 `relay`（`relay serve`）。 |
| `src-tauri` | 桌面外壳 `relay-desktop`：托盘、按需窗口、单实例、内嵌服务生命周期。 |
| `apps/desktop-ui` | 管理界面前端（React + TypeScript + Vite），构建产物 `dist/` 由 Tauri 加载。 |
| `scripts/` | 质量门、端到端验收与桌面/UI 手动验收清单。 |

请求进入 `relay-http` 后，代理管线读取 `ArcSwap` 中的不可变配置快照（校验虚拟密钥 → 模型路由与白名单 →
并发许可 → 按策略选 Key 并解封上游请求）；流式响应按原始字节转发，旁路解析 usage；请求结束提交到有界队列，
由专属写线程批量写入 `requests` 并原子更新 `usage_rollup`。配置写操作落库后立即重建快照热加载。

## 环境要求

- **Windows 10/11**（桌面外壳依赖 WebView2 Runtime，Windows 11 通常自带）。
- **Rust 1.100+**（含 `rustfmt`、`clippy` 组件；`rust-toolchain.toml` 固定 `stable`）。
- **MSVC Build Tools** 与 Windows SDK（`x86_64-pc-windows-msvc` 工具链）。
- **Node.js 24+ 与 npm**（构建管理界面；端到端脚本用 Node 做 JSON 断言）。
- **curl**；Windows 下运行端到端脚本还需要 **Python 3**（用于向子进程发送真实 `CTRL_C_EVENT`，
  Git Bash 的 `kill -INT` 对原生 Windows 进程无效）。

所有命令建议在 Git Bash（或任意 POSIX shell）中执行。

## 构建与运行

### 无头 CLI

```bash
cargo build -p relay-cli
cargo run -p relay-cli -- serve --data-dir /tmp/jackfield-data --bind 127.0.0.1:8402
```

启动后 stdout 打印 `listening on http://127.0.0.1:8402` 与 admin token 文件路径（不打印 token 明文）。
`--data-dir` 必填；`--bind` 省略时使用设置中的 `server.bind`。首次启动会自动生成 64 位 hex 管理 token
写入 `<data-dir>/admin-token.txt`，SQLite 文件为 `<data-dir>/relay.db`。

```bash
TOKEN=$(tr -d '\r\n' < /tmp/jackfield-data/admin-token.txt)
curl -s http://127.0.0.1:8402/api/health
curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8402/api/providers
```

### 桌面外壳（Tauri）

```bash
cd apps/desktop-ui
npm ci
npm run build            # 产出 dist/，Tauri 编译时需要

cd ../..
cargo run -p relay-desktop
```

外壳启动时不创建窗口，仅托盘常驻并内嵌启动服务；左键托盘或菜单「打开面板」按需创建面板窗口，
关闭窗口即隐藏到托盘（进程与服务继续运行）；「退出」会优雅关闭服务并释放端口。

数据目录默认为 `%APPDATA%\local.relay.desktop\relay`（由 bundle identifier `local.relay.desktop` 决定，
为兼容已有安装保持不变），可用 `RELAY_DATA_DIR` 覆盖。目录内包含 `relay.db`、`admin-token.txt`、
`last-error.log` 与 `models-dev-cache.json`。

### 管理界面开发

```bash
cd apps/desktop-ui
npm ci
npx tsc --noEmit        # 类型检查
npm run build           # 生产构建
npm run dev             # Vite 开发服务器，/api 代理到 127.0.0.1:8402
```

### 本地 Mock 上游

```bash
cargo run -p relay-mock -- --port 18403 --script path/to/script.json
```

把 Provider 的 `base_url` 设为 `http://127.0.0.1:18403/v1` 即可联调。脚本格式与完整管理流程见
`scripts/ui_acceptance.md`。

## 配置

| 环境变量 | 作用 |
|---|---|
| `RELAY_DATA_DIR` | 桌面外壳的数据目录覆盖（CLI 使用 `--data-dir`）。 |
| `RELAY_MEMORY_SECRET=1` | 用进程内密钥盒替代 Windows Credential Manager，仅用于测试/CI/冒烟；重启后已密封的上游 Key 无法解封。 |
| `RELAY_CLASH_CONFIG_DIR` | 覆盖 Clash Verge 配置目录（默认 `%APPDATA%\io.github.clash-verge-rev.clash-verge-rev`）。 |
| `RELAY_MODELS_DEV_URL` | 覆盖 models.dev 元数据目录 URL（逗号分隔多个，按顺序尝试）。 |
| `RELAY_DISABLE_MODELS_METADATA=1` | 完全禁用 models.dev 元数据目录（不读磁盘、不联网）。 |
| `RELAY_E2E_TMP_ROOT` | 端到端脚本的临时目录根（默认 `$TMPDIR` 或 `/tmp`）。 |

### 出站代理

| `proxy_mode` | 行为 |
|---|---|
| `direct`（默认） | 不使用任何代理，显式忽略 `HTTP_PROXY`/系统代理。 |
| `clash` | 读取 Clash Verge 配置检测本地监听；监听健康且 Clash 代理处于激活状态时经 `http://127.0.0.1:<port>` 出站，否则自动回退直连。 |
| `manual` | 使用显式 `proxy_url` 与可选用户名/密码（密码只写不读，经 AES-256-GCM 密封）。 |

Clash 集成使用以下**产品默认值**（可被 Clash 侧配置覆盖，但与既有部署保持兼容）：监听名 `relay-vpn-main`、
默认端口 `127.0.0.1:17891`、由 Clash Verge 全局扩展脚本维护的动态选择组 `relay-vpn`。
`GET /api/network/clash` 只读取白名单配置键（监听、控制器、代理组当前节点），不读取或返回订阅节点列表。

## 安全说明

- 管理接口 `/api/*` 仅面向本机：服务默认只绑定 `127.0.0.1`，管理 token 保存在本机 `admin-token.txt`
  （数据库只存哈希），桌面登录页「从本机读取」通过 IPC 命令读取。
- `/v1/*` 需要虚拟密钥；对外暴露时**只**通过反向代理暴露 `/v1/`，不要直接暴露 `8402` 端口或 `/api`。
  反向代理需保留 SSE（关闭响应缓冲）。
- 仓库与文档不包含 TLS 终结：明文 HTTP 暴露只适合可信内网/本机隧道，公网部署请自行加上 HTTPS。
- 主密封密钥保存在 Windows Credential Manager；丢失后已存上游 Key 无法解封，需重新录入。
- 日志不记录请求/响应 body，密钥、代理密码在日志与接口响应中统一脱敏。
- 发现安全问题请按 `SECURITY.md` 私下报告，不要在公开 issue 中附带 token、密钥或数据库文件。

## 测试

```bash
# 质量门：cargo fmt --check + clippy(-D warnings) + workspace 测试 + 前端 tsc/build
bash scripts/check.sh

# 端到端验收：构建 relay/relay-mock，在临时目录运行 11 条断言并自动清理
bash scripts/e2e_acceptance.sh

# 指定线程数运行全 workspace 测试
cargo test --workspace -- --test-threads=4
```

端到端脚本覆盖健康检查、管理鉴权、Provider/Key/模型/虚拟密钥/白名单创建、非流式与流式字节保真、
白名单 403、重试链、统计一致性、密钥不泄漏以及重启后数据保留。桌面托盘与 GUI 交互无法自动化，
按 `scripts/smoke_desktop.md` 与 `scripts/ui_acceptance.md` 手动验收。

## 截图

> 截图占位：欢迎提交管理界面（概览、供应商、日志）的真实截图，替换本节。

## 许可证

本项目以 [MIT License](LICENSE) 发布，版权归 Jackfield contributors 所有。
