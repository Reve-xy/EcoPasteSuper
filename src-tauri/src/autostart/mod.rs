//! 自启动：直接用 `auto-launch` crate 实现，绕过 `tauri-plugin-autostart` 上游 bug
//! （tauri-apps/plugins-workspace#1922：macOS 下 `is_enabled` 误报、`enable` 路径写错）。
//!
//! 启动参数固定追加 `--auto-launch`，用于识别本次启动来源。

use std::env;

use tauri::{AppHandle, Manager};

use crate::core::{AppError, Result};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod desktop;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use desktop::PlatformAutostart;
#[cfg(target_os = "windows")]
use windows::PlatformAutostart;

pub(super) const AUTO_LAUNCH_ARG: &str = "--auto-launch";

pub struct AutostartManager {
    platform: PlatformAutostart,
}

pub fn init(app: &AppHandle) -> Result<()> {
    let exe = env::current_exe().map_err(|err| {
        log::error!("autostart init: current_exe failed: {err}");
        AppError::Other(anyhow::anyhow!("{err}"))
    })?;
    #[cfg(target_os = "linux")]
    let exe = env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or(exe);
    let exe_path = exe.to_string_lossy().to_string();

    let app_name = app.package_info().name.clone();

    let platform = PlatformAutostart::new(&app_name, &exe_path)?;

    app.manage(AutostartManager { platform });
    Ok(())
}

pub fn is_enabled(app: &AppHandle) -> Result<bool> {
    let manager = app.state::<AutostartManager>();
    manager.platform.is_enabled()
}

pub fn set_enabled(app: &AppHandle, enabled: bool) -> Result<()> {
    let manager = app.state::<AutostartManager>();
    manager.platform.set_enabled(enabled)
}

/// Align the OS autostart entry with the persisted setting during startup.
/// 与 [`set_enabled`] 不同，这是后台对齐而不是用户操作，不得覆盖用户在系统里做的禁用。
pub fn sync_enabled(app: &AppHandle, enabled: bool) -> Result<()> {
    let manager = app.state::<AutostartManager>();
    manager.platform.align_enabled(enabled)
}

/// 判断进程参数是否来自 EcoPaste 注册的系统自启动项。
pub fn is_autostart_launch(args: &[String]) -> bool {
    args.iter().any(|arg| arg == AUTO_LAUNCH_ARG)
}

#[cfg(test)]
mod tests {
    use super::is_autostart_launch;

    #[test]
    fn detects_autostart_launch_argument() {
        let args = vec!["EcoPaste.exe".to_owned(), "--auto-launch".to_owned()];

        assert!(is_autostart_launch(&args));
    }

    #[test]
    fn rejects_regular_launch_arguments() {
        let args = vec!["EcoPaste.exe".to_owned()];

        assert!(!is_autostart_launch(&args));
    }
}
