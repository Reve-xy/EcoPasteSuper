//! `#[tauri::command]` 入口层（薄封装）：参数校验 + 调用 `clipboard` / `db` 下层，不写业务逻辑。

mod admin;
mod autostart;
mod backup;
mod clipboard;
mod context_menu;
mod device_transfer;
mod drag;
mod extras;
mod link;
mod merge;
mod onboarding;
mod paste_queue;
mod recycle;
mod settings;
pub mod stats;
mod storage;
mod sync_config;
mod sync_status;
pub mod update;
mod window;

// glob 再导出：`#[tauri::command]` 会在函数旁生成隐藏辅助项（`__cmd__*`），
// `generate_handler!` 依赖它们，故用 `*` 一并带出，而非逐个具名 re-export。
pub use admin::*;
pub use autostart::*;
pub use backup::*;
pub use clipboard::*;
pub use context_menu::*;
pub use device_transfer::*;
pub use drag::*;
pub use extras::*;
pub use link::*;
pub use merge::*;
pub use onboarding::*;
pub use paste_queue::*;
pub use recycle::*;
pub use settings::*;
pub use stats::*;
pub use storage::*;
pub use sync_config::*;
pub use sync_status::*;
pub use update::*;
pub use window::*;
