---
name: ecopaste-super
description: >
  EcoPasteSuper 的项目级开发与验证入口，适用于桌面剪贴板、历史搜索、设置、原生窗口及界面修改。
  例如 "修复剪贴板历史"、"调整快捷键或设置"、"验证 EcoPasteSuper 界面"。
---

# EcoPasteSuper 开发

## 必读

从项目 [AGENTS.md](../../AGENTS.md) 确认人工规则。

## 常见任务

- 开发、排查或验证：进入[变更与验证流程](workflows/change-and-verify.md)，按影响选择 Rust、前端或实机验证。只读任务到结论为止。

## 常见坑点

跨端命令、事件和设置契约要核对调用两端。涉及全局快捷键、系统剪贴板或窗口行为时，按流程选择实机证据。
