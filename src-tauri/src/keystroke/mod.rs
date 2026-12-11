//! 模拟系统级粘贴。
//!
//! 写回剪贴板由 `clipboard::write` 负责；本模块只负责「按键模拟」这一步——
//! 配合 watcher 的 `WritebackGuard` 抑制自身写回带来的回环。
//!
//! - macOS：⌘V（CGEvent）
//! - Windows：Ctrl+V（SendInput）。
//! - Linux X11：Ctrl+V（XTEST）。

/// 粘贴动作持有到剪贴板写入和按键注入完成，避免重叠动作互相覆盖。
pub(crate) static PASTE_IN_FLIGHT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::simulate_paste;
#[cfg(target_os = "linux")]
pub(crate) use linux::simulate_paste_with_check;
#[cfg(target_os = "macos")]
pub(crate) use macos::history_paste_permitted;
#[cfg(target_os = "macos")]
pub use macos::simulate_paste;
#[cfg(target_os = "windows")]
pub(crate) use windows::PASTE_INPUT_MARKER;
#[cfg(target_os = "windows")]
pub use windows::{foreground_window, simulate_paste, wait_for_paste_modifiers};
