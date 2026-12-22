# 管理界面手动验收清单（scripts/ui_acceptance.md）

本清单验证 `apps/desktop-ui` 通过真实管理 API（`/api/*`）完成整套管理流程。自动化门禁为 `npx tsc --noEmit` + `npm run build`；本文件覆盖浏览器交互路径与桌面 Tauri 命令路径。界面为浅色极简风格（浅暖灰侧栏 256px + 右侧近白圆角主面板 + 52px 面包屑顶栏），页面标题由顶栏面包屑（`Jackfield / 页面`）与右侧副标题承担。

## 0. 前置准备

1. 构建前端（在仓库根目录，bash）：

   ```bash
   cd apps/desktop-ui
   npm install
   npx tsc --noEmit
   npm run build
   ```

   预期：`tsc` 退出码 0 无输出；`dist/index.html` 与 `dist/assets/*.js`、`dist/assets/*.css` 生成。

2. 启动 mock 上游（动作队列按请求顺序消费：测试连接 → 发现模型 → chat）：

   ```bash
   cat > /tmp/relay-ui-mock.json <<'EOF'
   {
     "expected_key": "sk-mock-123456",
     "actions": [
       {"action": "models", "status": 200, "ids": ["mock-gpt-4o", "mock-gpt-4o-mini"]},
       {"action": "models", "status": 200, "ids": ["mock-gpt-4o", "mock-gpt-4o-mini", "mock-new-model"]},
       {"action": "chat_non_stream", "status": 200, "body": {
         "id": "chatcmpl-mock",
         "object": "chat.completion",
         "model": "mock-gpt-4o",
         "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello from mock"}, "finish_reason": "stop"}],
         "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
       }}
     ]
   }
   EOF
   cargo run -p relay-mock -- --port 18403 --script /tmp/relay-ui-mock.json
   ```

   预期：打印 `relay-mock listening on http://127.0.0.1:18403`（单次校正测试/发现顺序时注意 mock 队列会被消耗；重复验收请重启 relay-mock）。

3. 启动中转服务（新终端；使用独立临时数据目录）：

   ```bash
   export DATA_DIR=$(mktemp -d "${TMPDIR:-/tmp}/relay-ui-XXXXXX")
   RELAY_MEMORY_SECRET=1 cargo run -p relay-cli -- serve --data-dir "$DATA_DIR" --bind 127.0.0.1:8402
   ```

   预期：输出 `listening on http://127.0.0.1:8402`；`curl -s http://127.0.0.1:8402/api/health` 返回 `{"ok":true,"version":"..."}`；`cat "$DATA_DIR/admin-token.txt"` 取得 admin token（64 位 hex）。

4. 启动前端（新终端）：

   ```bash
   cd apps/desktop-ui
   npm run dev
   ```

   浏览器打开 `http://localhost:5173`（Vite 已将 `/api` 代理到 `127.0.0.1:8402`）。

   或验证构建产物：`npm run preview -- --port 4173` 后打开 `http://localhost:4173`（非 DEV 模式请求绝对地址 `http://127.0.0.1:8402`，后端 CORS 允许 localhost 端口）。

5. 桌面路径（可选，需 Tauri 外壳已构建）：`cargo tauri dev` → 托盘「打开面板」→ WebView 加载 `dist/index.html`，`invoke("get_server_info")` 返回 `{base_url, admin_token_file, version}`。

## 1. 登录（Login）

- [ ] 打开页面看到「Jackfield 管理面板」登录卡片；服务状态显示「已连接」与版本号。
- [ ] **错误 token**：粘贴错误值点击「登录」→ 红色提示「Token 无效，请检查后重试」；地址栏/页面仍停留在登录页；`localStorage` 中不存在 `relay_admin_token`。
- [ ] **正确 token**：粘贴 `$DATA_DIR/admin-token.txt` 内容点击「登录」→ 进入「概览」页面。
  - DevTools → Application → Local Storage：`relay_admin_token` 等于输入 token。
  - DevTools → Network：`POST /api/auth/login` 请求体 `{"token":"..."}`，响应 200 `{"ok":true}`；后续 `/api/*` 请求头包含 `Authorization: Bearer <token>`。
- [ ] **Tauri 一键读取**：在桌面应用中点击「从本机读取」→ `invoke("read_admin_token")` 读取 token 并自动调用 `POST /api/auth/login` 登录成功；登录页显示 `base_url` 与 `admin_token_file`。
- [ ] 控制台无任何 token 明文输出。

## 2. Providers：创建 Provider、添加 Key、测试连接、发现并导入模型

### 2.1 创建 Provider

- [ ] 左侧导航点击「Providers」→ 空状态提示；点击右上「新建 Provider」。
- [ ] 填写：
  - 名称：`mock`
  - Base URL：`http://127.0.0.1:18403/v1`
  - Key 策略：`round_robin`
  - timeout_ms：`5000`
  - max_retries：`2`
  - max_concurrency：留空
  - 勾选启用
- [ ] 出网方式 / VPN 默认「直连」；可切换「走 Clash Verge」（弹窗打开时请求 `GET /api/network/clash` 并显示状态提示：已开启显示当前节点与 `127.0.0.1:<port>`，未开启/未检测到显示警告与监听端口、运行模式）或「手动代理」。
- [ ] 手动代理：代理地址必填且以 `http://`/`https://`/`socks5://`/`socks5h://` 开头，用户名/密码不得含控制字符；创建时仅在手动模式提交 `proxy_url`、`proxy_username`、`proxy_password`。
- [ ] 点击「创建」→ `POST /api/providers` 返回 201；列表出现 `mock` 行：启用徽标、出网徽标（`直连` / `Clash` / `手动`）、策略 `round_robin（轮询）`、`5000 ms / 重试 2`、并发上限「全局限制」、`Keys (0)`。
- [ ] 编辑 Provider：回填 `proxy_mode`、`proxy_url`、`proxy_username`（密码不回显）；手动模式 `PATCH /api/providers/:id` 发送 `proxy_url`/`proxy_username`（空串清除用户名）、`proxy_password` 留空省略或勾选「清除已保存的代理密码」发送 `null`；切回直连/Clash 仅发送 `proxy_mode`（后端清空 URL/凭证）。
- [ ] 负向校验：再新建同名/同 `base_url` → 409 提示 `conflict` 文案；非法 URL / timeout 越界时按钮提交被前端校验拦截并显示字段错误。

### 2.2 添加 Key（只显示 hint）

- [ ] 点击该行 `Keys (0)` 展开子表 → 显示「上游 Keys（0）」与添加表单。
- [ ] 填写标签 `k1`、API Key `sk-mock-123456`、权重 `1` → 点击「添加 Key」。
  - `POST /api/providers/:id/keys` 返回 201，响应含 `key_hint`（形如 `sk-***3456`）、无 `sealed_key` 与明文。
  - 子表新增一行：标签 `k1`、hint（脱敏）、权重 1、启用勾选。
  - 表单中 API Key 输入框已清空；成功提示显示新 hint，不显示明文。
- [ ] 启用开关：取消勾选 → `PATCH /api/providers/:id/keys/:key_id` 请求体 `{"enabled":false}`，刷新后保持禁用；重新勾选恢复启用。
- [ ] 冷却列：未冷却时显示 `—`；若 key 处于冷却（`cooldown_until > now`），显示「冷却中 Ns」徽标与「重置冷却」按钮，点击触发 `POST /api/providers/:id/keys/:key_id/reset-cooldown` 并刷新为 `—`。
- [ ] 可选：点击 Key 行「删除」→ 确认后 `DELETE /api/providers/:id/keys/:key_id` 返回 204，子表行消失。

### 2.3 测试连接

- [ ] 点击该行「测试连接」→ 行内显示「连接成功 HTTP 200 · N ms」绿色徽标（`POST /api/providers/:id/test` 请求体 `{}`，mock 消耗第 1 个 `models` 动作）。
- [ ] （可选负向）停掉 mock 再测试 → 显示「连接失败」与错误原因；重启 mock 后恢复正常。

### 2.4 发现并导入模型

- [ ] 点击该行「发现模型」→ 弹窗先显示加载中，随后 `POST /api/providers/:id/discover` 返回 `{models:[...], details:[...], imported:[]}`（消耗 mock 第 2 个 `models` 动作），列出 `mock-gpt-4o`、`mock-gpt-4o-mini`、`mock-new-model`，默认全选。每行 note 展示发现元数据（如 `上下文 256k (默认 256k) · 输出 —`），来源非上游时带来源提示；搜索同时匹配模型名与 note。
- [ ] 取消勾选 `mock-gpt-4o-mini`，保持勾选其余两个，「导入所选（2）」→ 前端对每个选中项调用 `POST /api/models`，请求体含 `public_name`、`provider_id`、`upstream_name`、`enabled`、`source:"discovered"`，并带入该模型的 `context_window`（始终为数字，缺失回退 256000）、`max_output_tokens`（非 null 时）与 `discovered_meta`。
- [ ] 弹窗关闭，顶部提示「已从「mock」导入 2 个模型」。
- [ ] 再次打开「发现模型」：当前 Provider 已导入的两个模型显示「当前 Provider 已有」且复选框禁用/勾选；仅剩 `mock-gpt-4o-mini` 可勾选。再导入它 → 成功提示导入 1 个。（再次打开会再消耗一次 mock `models` 动作；若队列耗尽 mock 默认返回 200 空 chat，不符合 models 结构会报错，验收时重启 mock 或调整脚本。）
- [ ] 跨 Provider 同名：若另一个 Provider 的上游也返回相同 public 模型名，该行在当前 Provider 的「发现模型」弹窗中仍应可勾选（锁定只针对当前 Provider 已存在的模型）；导入后两个 Provider 可拥有同名模型。

## 3. Models：目录表格与编辑元数据

- [ ] 左侧导航点击「模型」→ 表格列出刚导入的 3 个模型：`public_name`、provider 名 `mock`、`upstream_name`、上下文（如 `1M`，悬停 title 显示精确整数）、最大输出（缺失时 `—`）、模态 `text → text`、能力 `—`、价格 `—`、启用徽标、来源 `discovered`。`public_name` 下方以弱化等宽文本显示限定访问名 `<provider_name>/<public_name>`；当多个目录行共享同一 `public_name` 时，该访问名以强调胶囊展示并附「同名 · 使用 供应商/模型 访问」徽标（悬停提示同名模型跨供应商时使用 供应商/模型 访问）。
- [ ] 顶部筛选：按 Provider 选 `mock`、启用状态选「已启用」→ 请求 `GET /api/models?provider_id=...&enabled=true`，结果正确；切换「已禁用」为空。
- [ ] 页面操作区提供「自动补全上下文」按钮：点击调用 `POST /api/models/enrich`，成功后提示「已补全 X / 扫描 Y 个模型」并刷新列表（缺失的上下文/输出按 上游 → models.dev → 默认 256k 补齐，不覆盖已有非空值）。
- [ ] 点击 `mock-gpt-4o` 行「编辑」→ 弹窗回填当前值（上下文/输出以精确整数回填，不丢失精度）。修改：
  - context_window：输入 `128k`（文本框支持 k/m 单位、小数、逗号/下划线分组，如 1.5m；下方实时预览 `= 128,000 tokens`）；非法输入（如负数、`1.5` 裸小数、乱码）保存时提示单位格式错误
  - max_output_tokens：输入 `8k`
  - 输入模态：勾选 `text`、`image`；输出模态：勾选 `text`
  - 能力：勾选 `tools`、`reasoning`、`json_mode`
  - pricing：currency `USD`，input_per_mtok `1.5`，output_per_mtok `3`，cache_read_per_mtok `0.75`，cache_write_per_mtok 留空
- [ ] 点击「保存」→ `PATCH /api/models/:id` 请求体字段名与后端 `UpdateModelInput` 一致：`public_name`、`provider_id`、`upstream_name`、`enabled`、`row context_window`、`max_output_tokens`、`input_modalities`（JSON 数组 `["text","image"]`）、`output_modalities`、`capabilities`（对象 `{"tools":true,"vision":false,"reasoning":true,"json_mode":true}`）、`pricing`（对象含 `currency`/`input_per_mtok`/`output_per_mtok`/`cache_read_per_mtok`）。
- [ ] 保存成功提示；表格该行显示上下文 `128k`、最大输出 `8.19k`（悬停 title 为精确值 `128000` / `8192`）、模态 `text, image → text`、能力 `tools, reasoning, json_mode`、价格 `USD · 入 1.5 / 出 3 / 缓存读 0.75 / Mtok`。
- [ ] 再次编辑清空价格字段并保存 → `pricing` 变为 `{}`，表格价格显示 `—`（空对象可清空；注意：`context_window`/`max_output_tokens` 后端将 null 视为未修改，因此留空不会清除已有值，界面有提示）。
- [ ] 可选：取消勾选全部输入/输出模态并保存 → 发送空数组 `[]`，表格模态显示 `—`。
- [ ] 可选：新建模型（`public_name` = `mock-local`、provider `mock`、`upstream_name` = `mock-gpt-4o`）→ 默认上下文预填 `256k`（256000）、最大输出留空；弹窗提示同名模型跨供应商使用 供应商/模型 限定访问；201 创建成功、来源 `manual`；删除它确认后 204，列表刷新。

## 4. VirtualKeys：一次性明文 Key + 白名单

- [ ] 点击左侧「虚拟 Keys」→ 空列表；点击「新建虚拟 Key」。
- [ ] 填写名称 `cli-test`，过期时间留空，初始白名单勾选 `mock-gpt-4o` → 点击「创建并生成 Key」。
  - `POST /api/virtual-keys` 请求体 `{"name":"cli-test","allowed_model_ids":["<mock-gpt-4o id>"]}`，返回 201 且响应含 `key`（`rk-` + 64 hex）。
  - 弹窗显示一次性明文 Key（深色等宽框）与「复制」按钮；点击「复制」按钮变为「已复制」；警告文案提示关闭后无法再次查看。
- [ ] 复制该 `rk-...` 明文保存到变量 `VKEY`；关闭弹窗。
- [ ] 列表出现 `cli-test`：Key hint（形如 `rk-xxxx***yyyy`）、状态「启用」、实时并发 `0`（中性徽标，悬停提示「当前进行中的对话请求数」）、最近使用「从未使用」、白名单 `1 个模型 · mock-gpt-4o`、过期「永久」。
- [ ] **实时并发列与轮询**：表头「实时并发」不换行；空闲时显示中性徽标 `0`，有进行中的对话请求时显示绿色徽标（数量为当前持有并发槽位的请求数）。`GET /api/virtual-keys` 响应每项含运行时字段 `active_concurrency`（`/v1/models`、401、参数校验失败、限流 503 不计入；重启归零）。「虚拟 Keys」页面每 3 秒静默轮询列表（`document.hidden` 时跳过，窗口 focus 时也刷新，不显示错误提示闪烁，不重置已打开的编辑/白名单/密钥弹窗）；可用一条挂起/慢速的流式 chat 请求观察徽标由 `0` 变为 `1`，请求结束或断开后恢复 `0`。
- [ ] **不可再次获取明文**：刷新页面 / DevTools 查看 `GET /api/virtual-keys` 响应 → 仅含 `key_hint`、`key_prefix`，无 `key` 字段；界面无任何查看明文入口。
- [ ] 点击该行「白名单」→ 弹窗勾选状态回填；再勾选 `mock-new-model` → 保存 → `PUT /api/virtual-keys/:id/models` 请求体 `{"model_ids":[...]}`；列表白名单变为 `2 个模型`。
- [ ] 点击「禁用」→ `PATCH /api/virtual-keys/:id` 请求体 `{"enabled":false}`，状态变「已禁用」；再点击「启用」恢复「启用」。
- [ ] 刷新密钥：点击该行「刷新密钥」（位于「复制密钥」与「编辑」之间，按钮 title 为「生成新的密钥并立即作废旧密钥」）→ 弹出确认框「确认刷新虚拟密钥「cli-test」？旧密钥将立即失效，使用旧密钥的客户端需改用新密钥。」→ 确认后面板发出无请求体的 `POST /api/virtual-keys/:id/rotate`，返回 200，响应含新 `key`（`rk-` + 64 hex，与旧值不同）、`id` 不变、分组/白名单/启用状态/过期时间不变、`has_plaintext:true` 且无 `key_hash`。
  - 弹窗标题「虚拟密钥已刷新 · cli-test」，深色等宽框显示新密钥，警告文案为「旧密钥已立即失效。请复制保存新密钥；之后也可随时在列表中点击“复制密钥”查看/复制完整密钥。」；顶部成功提示「已刷新虚拟密钥「cli-test」，旧密钥已失效」；列表 key hint/prefix 更新且不显示明文。
  - 用旧密钥请求 `GET /v1/models` → 401 `invalid_api_key`；用新密钥请求 → 200；`GET /api/virtual-keys/:id/key` 返回新密钥。控制台不输出任何密钥明文。
  - 旧版本 `has_plaintext=false` 的行「刷新密钥」按钮仍可点击，刷新后该行变为可「复制密钥」。
- [ ] 可选：新建一个用于删除测试的 Key，点「删除」→ 确认后 `DELETE /api/virtual-keys/:id` 204，列表移除。

## 4.1 模型分组（Groups）与虚拟 Key 分组绑定

- [ ] 左侧导航在「模型」与「虚拟 Keys」之间出现「分组」；进入后空状态提示「尚未创建模型分组，点击右上角“新建分组”。」。
- [ ] 点击「新建分组」→ 弹窗包含名称 name、描述 description（可选，最多 2000 字符）与「分组模型」清单：
  - 清单工具栏提供搜索框、「全选」「取消全选」、主复选框（部分选中时呈 indeterminate）与「已选 X / Y」计数；
  - 搜索关键字（如 `gpt`）仅过滤可见行；「全选」勾选全部可选模型，「取消全选」清空选择；
  - 已禁用模型带「已禁用」徽标，仍可被选择。
- [ ] 填写名称 `日常对话`、描述与若干模型后点击「创建」→ `POST /api/model-groups` 返回 201，请求体 `{name, description, model_ids}` 中的 `model_ids` 为模型目录条目的 `id`（不是 `public_name`）；列表新增一行：名称、描述、`N 个模型` 徽标与前 3 个模型 public_name 预览、更新时间。
- [ ] 点击该行「编辑」→ 名称/描述/模型勾选状态回填（计数与主复选框状态一致）；修改名称并增减模型后保存 → `PATCH /api/model-groups/:id` 返回 200，列表与 model_count 更新。
- [ ] 点击「删除」→ 确认后 `DELETE /api/model-groups/:id` 返回 204，列表移除该分组；已绑定该分组的虚拟 Key 的 `group_name` 变为 `null`。
- [ ] 进入「虚拟 Keys」→「新建虚拟 Key」：出现「模型分组」下拉（默认「不绑定分组」+ 各分组「名称（N 个模型）」）与「附加白名单（可选）」清单（同样带搜索/全选/取消全选/计数）。
  - 选择分组 `日常对话`、不勾选任何附加白名单 → 创建后列表「模型分组」列显示 `日常对话`（副标题「分组模型自动授权」）；`POST /api/virtual-keys` 请求体含 `group_id: <id>`。
  - 使用该 Key 调用分组内模型（如 `gpt-4o`）→ 200；调用不在分组内的模型 → 403 `model_not_allowed`。
- [ ] 附加白名单取并集：编辑该 Key 的「白名单」，勾选分组之外的模型（如 `text-embedding-3-small`）保存 → `PUT /api/virtual-keys/:id/models`；`GET /api/virtual-keys` 中 `allowed_models` 仅返回显式附加白名单，而分组模型与白名单模型均可成功调用。
- [ ] 点击该行「编辑」→ 将「模型分组」改为「不绑定分组」并保存 → `PATCH /api/virtual-keys/:id` 请求体含 `group_id: null`；列表「模型分组」列显示「未绑定」，此后调用原分组内模型改为 403（仅显式附加白名单仍可用）。
- [ ] 再次编辑选择回原分组 → 请求体含 `group_id: <id>`，分组授权恢复。
- [ ] 错误路径：名称留空提交被前端拦截；对已删除的分组提交绑定/创建含非法模型 ID 的分组时，后端 422 错误以红色 notice 展示，弹窗不关闭且可修正重试。

## 5. 产生请求记录（curl 调中转）

在终端执行（`VKEY` 为第 4 步复制的明文）：

```bash
curl -s http://127.0.0.1:8402/v1/chat/completions \
  -H "Authorization: Bearer $VKEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"mock-gpt-4o","messages":[{"role":"user","content":"hi"}]}'
```

- [ ] 预期返回 200 JSON，内容来自 mock（`hello from mock`），usage 为 `prompt_tokens=11, completion_tokens=7, total_tokens=18`；mock 消耗第 3 个动作 `chat_non_stream`。
- [ ] 负向请求（不在白名单的模型，例如未导入 `mock-gpt-4o-mini` 前调用它，或禁用某模型后调用）：

  ```bash
  curl -s -o /dev/null -w "%{http_code}\n" http://127.0.0.1:8402/v1/chat/completions \
    -H "Authorization: Bearer $VKEY" -H "Content-Type: application/json" \
    -d '{"model":"mock-gpt-4o-mini","messages":[{"role":"user","content":"hi"}]}'
  ```

  预期 `403`，错误信封 `error.code = model_not_allowed`，且不访问上游。
- [ ] 可选：多发送几条 curl 请求以便验证日志分页（例如 3 条以上并设 `limit=20` 不够翻页时可临时改 limit 或发 25 条）。

## 6. Overview：指标卡、SVG 图表与拆分表

- [ ] 点击左侧「概览」→ 默认 24 小时范围。
  - 指标卡：请求数 ≥ 1（或多条），成功率显示百分比，Token 总量 ≥ 18，平均延迟/平均 TTFT 有数值或 `—`，副标题显示成功/错误/重试与输入/输出/缓存/推理 token 拆分。
  - 请求路径：`GET /api/stats/overview?from=...&to=...&bucket=15m` 与 `GET /api/stats/breakdown?...&group_by=provider`。
- [ ] 图表区域渲染 SVG 折线与坐标轴；切换指标「请求数 / Tokens / 平均延迟 / 平均 TTFT」与「折线 / 柱状」→ 图表重绘；无数据指标显示空提示。
- [ ] 切换时间范围「1 小时 / 24 小时 / 7 天」→ 重新请求（bucket 分别为 `1m` / `15m` / `1h`），数据刷新；点击「刷新」重新拉取。
- [ ] 维度拆分表默认按 `provider` 分组，至少出现 `mock` 行；依次切换「模型 / 虚拟 Key / 结果 / 错误码」→ `GET /api/stats/breakdown?...&group_by=model|virtual_key|outcome|error_code`，表格展示分组 key/label、请求数、成功、错误、输入/输出 tokens、重试、平均延迟、最大延迟。
  - `outcome` 维度应能看到 `success` 与（若执行了负向请求）`error`。
  - `error_code` 维度应能看到 `model_not_allowed` 行（若有 403 请求）。

## 7. Logs：筛选、游标分页与详情抽屉

- [ ] 点击左侧「日志」→ 默认加载最新 50 条，按时间倒序。
  - 成功请求行：时间、模型 `mock-gpt-4o`、Provider `mock`、虚拟 Key `cli-test`、状态 `200`、结果徽标「成功」、Tokens `18`（入 11 / 出 7）、缓存命中（如 `0.0%`，悬停显示 `cache_read_tokens / input_tokens`）、输出速度（如 `7.0 tok/s`，悬停显示计算公式）、延迟、重试 `0`。表格横向可滚动。
  - 负向请求行（如有）：状态 `403`、结果「错误」、错误码 `model_not_allowed`。
- [ ] 筛选栏：选择 `outcome=success` → 查询，仅剩成功行；再分别测试 Provider=`mock`、虚拟 Key=`cli-test`、模型 `mock-gpt-4o`、错误码 `model_not_allowed`、开始/结束时间（快捷「近 1 小时」填充后点查询）→ 每次点击「查询」会重置到第 1 页并携带对应查询参数（`outcome`、`provider_id`、`virtual_key_id`、`model`、`error_code`、`from`、`to`、`limit`、`before_seq`）。
- [ ] 「重置」清空筛选并重新加载全部记录。
- [ ] 游标翻页：多条记录且每页 limit 较小时，点击「下一页」→ 请求携带 `before_seq=<上一页响应 next_before_seq>`，返回更旧的记录且与上一页无重复；显示当前游标与下一页游标；点击「上一页」返回上一页。`next_before_seq=null` 时「下一页」禁用并提示已到最后一页。
- [ ] **详情抽屉**：点击成功请求行 → 右侧抽屉滑出并调用 `GET /api/logs/:id`，展示：
  - 基本信息：id、seq、endpoint、stream、outcome、http_status、upstream_status、retry_count、started_at/finished_at、total_latency_ms、upstream_headers_ms、ttft_ms、retry_chain_count。
  - 路由：provider 名与 id、public_model、upstream_model、model_id、虚拟 Key 名与 id。
  - 用量：input/output/cache_read/cache_write/reasoning_tokens、`cache_hit_rate`（百分比，副提示「缓存读取 / 输入」）、`output_tps`（tok/s，副提示「流式：输出 /（总延迟 − 首字延迟）；非流式：输出 / 总延迟」）、usage_source、usage_estimated 徽标。
  - 错误：error_code 与 error_message（无错误时显示「无错误」）。
  - **retry_chain 时间线**：至少一条「第 1 次尝试」节点，含 HTTP 状态徽标、错误码（如有）、`latency_ms`、`provider_id`、`key_hint`（仅 hint，无明文）、`key_id`（如有）。
- [ ] 点击负向请求行 → 抽屉显示 `error_code=model_not_allowed` 与 `error_message`；`retry_chain` 仍记录尝试信息（如有）。
- [ ] 点击遮罩或右上 × 或按 Esc 关闭抽屉。
- [ ] 可选重试链验证：用脚本让上游前两次返回 500/429 再返回 200（调整 relay-mock 动作队列后重启 mock 并再发一条 curl），日志详情 `retry_chain` 显示多条尝试节点与最终成功记录（`retry_count = 尝试次数 - 1`）。

## 8. Settings：设置保存、重启标记、Token 轮换、版本/数据目录信息

- [ ] 点击左侧「设置」→ 加载 `GET /api/settings`：bind、log_retention_days、max_concurrency、queue_timeout_ms、usage_batch_size 回填。
- [ ] `bind` 字段旁显示 `restart_required` 徽标与提示。
- [ ] **VPN / Clash Verge** 卡片（位于服务设置与管理 Token 之间）：进入页面请求 `GET /api/network/clash`；点击「刷新检测」调用 `?refresh=true` 并显示加载态。展示状态徽标（未检测到 / 已开启 / 未开启（走 Clash 的供应商会自动直连））、本地代理入口 `127.0.0.1:<port>` 与监听健康、代理组、当前节点、运行模式（规则/全局/直连）、TUN、系统代理、Mihomo 版本、配置目录（截断 + title 全文）、error（如有）及行为说明。该卡片只读，不影响设置表单 PATCH 行为。
- [ ] 修改 `log_retention_days` 为 `30` → 保存 → `PATCH /api/settings` 请求体包含全部字段且数值类型正确；提示「设置已保存」；刷新后仍为 30。
- [ ] 修改 `bind` 为 `127.0.0.1:8403` 并保存 → 响应 `restart_required:["bind"]`，页面顶部出现黄色提示「需要重启才能生效：bind」；把 bind 改回 `127.0.0.1:8402` 并保存（或重启服务），消除待生效状态。
- [ ] 非法输入校验：`log_retention_days=-1`、`bind=0.0.0.0:8402`（后端会拒绝，页面显示错误信息）。
- [ ] **轮换 Admin Token**：点击「轮换 Admin Token」→ 确认对话框 → `POST /api/auth/rotate-token` 返回 `{token}`；弹窗显示新 token 明文一次与「复制」按钮；关闭后无法再次查看。
  - 轮换后旧 token 调用 `curl -H "Authorization: Bearer <旧token>" http://127.0.0.1:8402/api/providers` → 401 `invalid_admin_token`。
  - 新 token 调用同一接口 → 200；页面继续正常操作（localStorage `relay_admin_token` 已更新为新值）；`$DATA_DIR/admin-token.txt` 内容已重写为新 token。
- [ ] 本机信息：浏览器模式下显示版本（来自 `GET /api/health`）、服务状态徽标「服务正常」；Tauri 桌面模式下额外显示 `base_url`、`admin_token_file` 与由 token 文件路径推导的数据目录。
- [ ] 控制台无 token 明文输出。

## 9. 401 自动回登录与退出登录

- [ ] 保持面板打开，在外部轮换 token（例如 `curl -X POST -H "Authorization: Bearer <当前token>" http://127.0.0.1:8402/api/auth/rotate-token`），随后在面板点击任意页面操作或刷新 → 收到 401 后自动清除 `localStorage.relay_admin_token` 并回到登录页。
- [ ] 重新登录后：「退出登录」→ 调用 `POST /api/auth/logout`（200），清除本地 token，返回登录页；刷新页面仍停留在登录页。

## 10. 验收记录

| 检查项 | 结果（通过/失败） | 备注/截图 |
|---|---|---|
| npm install / tsc / build | | |
| 登录与 401 行为 | | |
| Provider + Key + 测试连接 | | |
| 发现模型与勾选导入 | | |
| Models 元数据编辑 | | |
| VirtualKey 一次性明文与白名单 | | |
| VirtualKey 实时并发列与 3s 轮询 | | |
| VirtualKey 刷新密钥（旧密钥失效、新密钥生效） | | |
| curl 请求与 Overview 图表/拆分 | | |
| Logs 筛选/分页/详情抽屉 retry_chain | | |
| Settings 保存/重启标记/Token 轮换 | | |
| 控制台无明文 key/token | | |

> 说明：后端 `PATCH /api/models/:id`、`PATCH /api/providers/:id`、`PATCH /api/virtual-keys/:id` 的可空字段使用 `Option<Option<T>>` 派生反序列化；当前 serde 实现会把 JSON `null` 反序列化为外层 `None`（等同于未修改），因此前端对 `context_window`、`max_output_tokens`、`max_concurrency` 留空时按「不修改」处理并在表单提示；`input_modalities`/`output_modalities` 通过发送空数组 `[]`、`pricing` 通过发送空对象 `{}` 仍可清空。`discover` 接口实际返回 `{models, imported}`，`import=true` 会导入全部未存在的上游模型；前端勾选导入采用 `discover`（`import=false`）列出上游模型后，对选中项逐一 `POST /api/models`（`source:"discovered"`）实现按勾选导入。