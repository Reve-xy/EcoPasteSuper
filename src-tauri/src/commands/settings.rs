use tauri::{AppHandle, Emitter, Manager};

use crate::clipboard::cleanup::{self, HistoryCleanupPreview, HistoryLimitChange};
use crate::core::paths::StoragePaths;
use crate::core::Result;
use crate::settings::{Settings, SettingsStore};
use crate::{admin, autostart, shortcut, tray, window};

/// 与前端 `src/constants/events.ts` 的 `TAURI_EVENT.SETTINGS_UPDATED` 一一对应。
const SETTINGS_UPDATED_EVENT: &str = "settings://updated";

#[tauri::command]
pub async fn get_settings(app: AppHandle) -> Result<Settings> {
    Ok(app.state::<SettingsStore>().snapshot())
}

/// 返回当前未成功注册的全局快捷键。
#[tauri::command]
pub async fn get_global_shortcut_conflicts(
    app: AppHandle,
) -> Result<Vec<shortcut::ShortcutConflict>> {
    Ok(shortcut::conflicts(&app))
}

/// 暂停当前全局快捷键注册；用于前端录入快捷键期间避免旧绑定被触发。
#[tauri::command]
pub async fn suspend_global_shortcuts(app: AppHandle) -> Result<()> {
    shortcut::suspend(&app)
}

/// 按当前设置快照恢复全局快捷键注册；录入结束、取消或失焦时调用。
#[tauri::command]
pub async fn resume_global_shortcuts(app: AppHandle) -> Result<()> {
    shortcut::resume(&app)
}

/// 用 JSON patch 深度合并到现设置。返回合并后的完整快照。
/// 若 `shortcuts` 段被改动，会顺带重注册全局快捷键；
/// 若 `general.trayIcon` 或 `appearance.language` 被改动，重建托盘菜单/显隐。
#[tauri::command]
pub async fn update_settings(app: AppHandle, patch: serde_json::Value) -> Result<Settings> {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let patch_obj = patch.as_object();
    let touches_shortcuts = patch_obj
        .map(|m| m.contains_key("shortcuts"))
        .unwrap_or(false);
    let touches_tray = patch_obj
        .map(|m| {
            m.get("general")
                .and_then(|v| v.as_object())
                .is_some_and(|g| g.contains_key("trayIcon"))
                || m.get("appearance")
                    .and_then(|v| v.as_object())
                    .is_some_and(|a| a.contains_key("language"))
        })
        .unwrap_or(false);
    let touches_run_as_admin = patch_obj
        .map(|m| {
            m.get("general")
                .and_then(|v| v.as_object())
                .is_some_and(|g| g.contains_key("runAsAdmin"))
        })
        .unwrap_or(false);
    let next = app.state::<SettingsStore>().update(patch)?;
    apply_preference_side_effects(&app, &next, touches_shortcuts, touches_tray);

    if touches_run_as_admin {
        admin::sync_scheduled_task(next.general.run_as_admin);
    }

    emit_settings_updated(&app, &next);

    Ok(next)
}

/// 同步普通偏好修改涉及的系统状态。云端偏好只更新实际变动的快捷键或托盘语言。
pub(crate) fn apply_preference_side_effects(
    app: &AppHandle,
    settings: &Settings,
    update_shortcuts: bool,
    update_tray: bool,
) {
    // 固定态下剪贴板面板仍然可见，键盘钩子读的是设置镜像。
    refresh_keyboard_settings(app);

    if update_shortcuts {
        if let Err(err) = shortcut::apply(app, &settings.shortcuts) {
            log::warn!("re-apply shortcuts after settings update failed: {err}");
        }
    }

    if update_tray {
        if let Err(err) = tray::apply(app, settings) {
            log::warn!("re-apply tray after settings update failed: {err}");
        }
    }
}

/// 预览修改一项历史保留限制会触发的清理。
#[tauri::command]
pub(crate) async fn preview_history_cleanup(
    app: AppHandle,
    change: HistoryLimitChange,
) -> Result<HistoryCleanupPreview> {
    cleanup::preview_limit(&app, change).await
}

/// 保存历史保留设置，并仅清理确认过的记录。
#[tauri::command]
pub(crate) async fn apply_history_limit(
    app: AppHandle,
    preview: HistoryCleanupPreview,
) -> Result<Settings> {
    cleanup::apply_limit(&app, preview).await
}

/// 恢复所有设置默认值，保留历史记录与资源文件。
#[tauri::command]
pub async fn reset_settings(app: AppHandle) -> Result<Settings> {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let next = app.state::<SettingsStore>().reset()?;

    apply_settings_side_effects(&app, &next);
    emit_settings_updated(&app, &next);

    Ok(next)
}

/// 重置或恢复完整设置后同步系统级副作用，失败只记日志。
pub(crate) fn apply_settings_side_effects(app: &AppHandle, settings: &Settings) {
    if let Err(err) = autostart::set_enabled(app, settings.general.auto_start) {
        log::warn!("apply autostart settings failed: {err}");
    }

    if let Err(err) = shortcut::apply(app, &settings.shortcuts) {
        log::warn!("apply shortcuts settings failed: {err}");
    }

    if let Err(err) = tray::apply(app, settings) {
        log::warn!("apply tray settings failed: {err}");
    }

    if let Err(err) = window::show_taskbar_icon(app, settings.general.dock_icon) {
        log::warn!("apply taskbar icon setting failed: {err}");
    }

    admin::sync_scheduled_task(settings.general.run_as_admin);
    refresh_keyboard_settings(app);
}

/// 把设置镜像同步给键盘钩子（目前只有空格预览开关）。非 Windows 平台没有键盘钩子。
fn refresh_keyboard_settings(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    crate::keyboard::refresh_settings(app);

    #[cfg(not(target_os = "windows"))]
    let _ = app;
}

/// 广播最新设置快照给所有前端窗口。
pub(crate) fn emit_settings_updated(app: &AppHandle, settings: &Settings) {
    if let Err(err) = app.emit(SETTINGS_UPDATED_EVENT, settings) {
        log::warn!("emit settings updated event failed: {err}");
    }
}
