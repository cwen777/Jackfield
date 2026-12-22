# 参与贡献（Contributing）

感谢你关注 Jackfield。本项目目前主要面向 Windows 桌面场景，欢迎提交 issue 与 pull request。

## 开发环境

1. 安装 **Rust 1.100+**（rustup，默认 `stable` 工具链，包含 `rustfmt` 与 `clippy` 组件）。
2. 安装 **MSVC Build Tools** 与 Windows SDK（`x86_64-pc-windows-msvc` target）。
3. 安装 **Node.js 24+**（含 npm）。
4. 桌面外壳需要 **WebView2 Runtime**（Windows 11 自带）。
5. Windows 下运行端到端脚本还需要 **Python 3**；所有命令建议在 Git Bash 中执行。

工具链版本由 `rust-toolchain.toml` 固定；`cargo`、`node`、`npm` 需在 `PATH` 中，
仓库不假设任何固定的安装路径。

## 构建与自检

```bash
# 后端
cargo build --workspace

# 管理界面
cd apps/desktop-ui
npm ci
npm run build
cd ../..

# 质量门（fmt + clippy -D warnings + workspace 测试 + 前端 tsc/build）
bash scripts/check.sh

# 端到端验收（需要 curl、node，Windows 下还需要 python）
bash scripts/e2e_acceptance.sh
```

提交 PR 前请确保 `bash scripts/check.sh` 通过。GUI 托盘与窗口交互无法自动化，若改动涉及桌面外壳，
请按 `scripts/smoke_desktop.md` 与 `scripts/ui_acceptance.md` 手动验收并在 PR 描述里说明结果。

## 代码风格

- 提交前运行 `cargo fmt --all`；CI 会校验 `cargo fmt --all -- --check`。
- clippy 在 CI 中以 `-D warnings` 运行，请勿用 `#[allow(...)]` 掩盖真实问题。
- 前端使用 TypeScript 严格模式，`npx tsc --noEmit` 必须通过。
- 保持现有模块边界：`relay-core` 不依赖 axum 或 Tauri；`relay-http` 只负责 HTTP 层。

## 测试

- 新行为请补充对应测试，优先放在 `crates/*/tests/` 或模块内的 `#[cfg(test)]`。
- 涉及网络的上游调用一律使用 `relay-mock`，测试与 CI 不访问真实外部 API。
- 不要删除或弱化既有断言来换取绿灯。

## 提交与 PR

- 一个 PR 聚焦一件事；说明动机、行为变化与验证方式（命令与结果）。
- 不要提交数据库文件（`*.db*`）、`admin-token.txt`、日志、`node_modules/`、`dist/`、`target/`。
- 不要在代码、测试、示例或 issue 中使用真实上游密钥、订阅链接、个人节点名或本机绝对路径；
  示例请使用 `Example Group` / `Example Node` 这类占位名。
- 涉及安全问题的改动或复现请参考 `SECURITY.md`，不要公开披露敏感细节。

## 许可证

提交即表示你同意以 [MIT License](LICENSE) 授权你的贡献。
