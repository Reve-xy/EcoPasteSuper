mod app_store;
mod apps_registry;
pub(crate) mod cleanup;
mod color;
mod detect;
pub(crate) mod file_archive;
mod file_icon_store;
mod guard;
mod icon;
mod ingest;
pub mod ocr;
mod payload;
mod read;
mod secrets;
#[cfg(target_os = "windows")]
mod selection_restore;
mod sound;
mod source;
mod storage;
mod watcher;
mod write;

pub use app_store::AppIconStore;
pub use apps_registry::{
    add_app_from_path, delete_unreferenced_apps, refresh_running_apps, AppsRegistry,
};
pub use color::{parse_color, ColorFormat};
#[cfg(target_os = "windows")]
pub use detect::is_whitelisted_command;
pub use detect::sanitize_css_color;
pub use file_icon_store::FileIconStore;
pub use guard::WritebackGuard;
pub use icon::{get_icon_cache_key, icon_png, DIR_CACHE_KEY};
#[cfg(test)]
pub use ingest::build_item;
pub use ingest::build_item_with_settings;
pub(crate) use ingest::{apply_companion_secret_policy, collect_rich_formats};
pub use payload::{ClipboardPayload, ImagePayload, TextPayload};
pub(crate) use read::file_exclusion_suffixes;
pub use read::ClipboardReader;
pub use sound::play_copy_sound;
pub use source::detect_frontmost;
pub use storage::ImageStore;
pub use watcher::{
    clear_timed_pause, init, materialize_source, pause_watcher_for, persist_and_notify,
    persist_with_formats_and_notify, WatcherPause, CLIPBOARD_UPDATED_EVENT,
};
#[cfg(target_os = "linux")]
pub(crate) use watcher::{gnome_bridge_changed, gnome_selection_changed};
pub use write::{write_item_to_clipboard, write_raw_text};

/// 剪贴板上 PNG 格式的名字。读的时候按它直取原始字节，写的时候按它原样写回，两处必须是同一个名字。
#[cfg(target_os = "macos")]
pub(super) const PNG_FORMAT: &str = "public.png";
#[cfg(target_os = "windows")]
pub(super) const PNG_FORMAT: &str = "PNG";
#[cfg(target_os = "linux")]
pub(super) const PNG_FORMAT: &str = "image/png";

#[cfg(test)]
pub(crate) mod test_lock {
    use std::sync::{Mutex, MutexGuard};

    /// 系统剪贴板是单一全局资源，触碰它的测试不能并行（否则相互覆盖内容而 flaky）。
    /// 这些测试统一持有此锁串行执行，即使用默认多线程 runner 也稳定。
    static LOCK: Mutex<()> = Mutex::new(());

    /// 获取串行锁。即便上一个持锁测试 panic 导致锁中毒，也恢复使用——
    /// 锁仅用于串行化，内部 `()` 无状态可破坏。
    pub fn serial() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
