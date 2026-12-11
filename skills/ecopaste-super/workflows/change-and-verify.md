# 变更与验证

1. 从[人工规范](../../../AGENTS.md)确认改动范围、平台支持和已有约束。先看当前工作区和相关改动，定位最接近的实现与测试。
2. 按任务追踪入口。
   - **剪贴板、原生行为或数据**：从 Rust [注册入口](../../../src-tauri/src/lib.rs)追到实际的剪贴板、窗口、快捷键或仓储模块。设置变更核对 [SettingsStore](../../../src-tauri/src/settings/mod.rs) 的默认值、旧数据读取和更新路径。Schema 变更同时核对 [migrations](../../../src-tauri/migrations) 和仓储 SQL。
   - **界面**：从页面、组件或 hooks 追到前端调用点，复用既有组件、主题和国际化入口。IPC 变更对照[命令常量](../../../src/constants/commands.ts)、[事件常量](../../../src/constants/events.ts)和 Rust 注册位置，检查所有调用方。
   - **中文发布日志**：有对应工具入口时，沿用现有中文日志 Skill 的翻译与检查流程。
3. 在根目录用 `pnpm lint` 和 `pnpm tsc` 验证前端，需要打包时用 `pnpm tauri build`。Rust 在 src-tauri 下用 `cargo fmt --check`、`cargo clippy -- -D warnings` 和 `cargo test`。选择能覆盖改动的检查并记录实际结果。
4. 前端功能改动有运行条件时优先使用 Playwright，核对主路径、边界、控制台和失败请求，截图放项目 playwright 目录。如本机保留了 UI 回归脚本，可在本地 `playwright/` 目录安装 Playwright，再运行 `node --test scripts/ui-regression.mjs` 验证浏览器与模拟 IPC。系统剪贴板、焦点、多屏定位、按键回环及原生权限，按涉及的平台选择实机验证场景。
5. 交付时说明影响范围、执行过的验证，以及仍缺少的实机或平台证据。发布和提交沿用现行人工规范及本轮授权。
