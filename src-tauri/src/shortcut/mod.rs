//! 全局快捷键：注册由 Rust 主导，前端在偏好设置里改完通过 `update_settings` 触发重注册。
//!
//! 配置来自 `settings::Shortcuts`，动作包括打开窗口及粘贴系统剪贴板的纯文本。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
#[cfg(target_os = "linux")]
use tauri_plugin_global_shortcut::{Code, Modifiers};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

use crate::clipboard::{write_raw_text, ClipboardReader, WritebackGuard};
use crate::core::{AppError, Result};
use crate::keystroke;
use crate::settings::{SettingsStore, Shortcuts};
use crate::window::{self, CLIPBOARD_WINDOW_LABEL, PREFERENCE_WINDOW_LABEL};

#[cfg(target_os = "windows")]
mod win_v;

pub const CONFLICT_EVENT: &str = "shortcut://conflict";
pub(crate) const NATIVE_PASTE_BINDING: &str = "CmdOrCtrl+V";
const PASTE_PLAIN_ACTION: &str = "paste_plain";
const STATUS_EVENT: &str = "shortcut://status";
const RESUME_DEBOUNCE: Duration = Duration::from_millis(160);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ShortcutConflict {
    pub action: &'static str,
    pub binding: String,
    pub reason: String,
}

#[derive(Default)]
pub struct ShortcutManager {
    active: Mutex<Vec<(&'static str, Shortcut)>>,
    conflicts: Mutex<Vec<ShortcutConflict>>,
    pause: Mutex<ShortcutPause>,
    #[cfg(target_os = "linux")]
    wayland_update: Mutex<()>,
}

#[derive(Default)]
struct ShortcutPause {
    resume_epoch: u64,
    suspend_count: usize,
}

impl ShortcutPause {
    /// 记录一次暂停请求，并返回是否需要实际注销已注册快捷键。
    fn suspend(&mut self) -> bool {
        self.resume_epoch += 1;
        self.suspend_count += 1;

        self.suspend_count == 1
    }

    /// 释放一次暂停请求；返回 `None` 表示没有对应的暂停可释放。
    fn resume(&mut self) -> Option<bool> {
        if self.suspend_count == 0 {
            return None;
        }

        self.suspend_count -= 1;

        Some(self.suspend_count == 0)
    }

    /// 开启新的恢复世代，用于让更早的延迟恢复任务失效。
    fn next_resume_epoch(&mut self) -> u64 {
        self.resume_epoch += 1;
        self.resume_epoch
    }

    /// 判断延迟恢复任务是否仍对当前暂停状态有效。
    fn allows_resume(&self, epoch: u64) -> bool {
        self.resume_epoch == epoch && self.suspend_count == 0
    }

    /// 判断全局快捷键是否处于暂停态。
    fn suspended(&self) -> bool {
        self.suspend_count > 0
    }
}

pub fn init(app: &AppHandle, shortcuts: &Shortcuts) -> Result<()> {
    app.manage(ShortcutManager::default());
    apply(app, shortcuts)
}

/// 暂停所有已注册的全局快捷键；用于前端录入快捷键期间避免旧绑定被触发。
pub fn suspend(app: &AppHandle) -> Result<()> {
    let manager = app.state::<ShortcutManager>();
    let should_unregister = {
        let mut pause = manager.pause.lock().expect("shortcut state poisoned");
        pause.suspend()
    };

    if should_unregister {
        unregister_active(app)?;
    }

    Ok(())
}

/// 释放一次全局快捷键暂停；只有所有录入器都结束后才按最新设置恢复注册。
pub fn resume(app: &AppHandle) -> Result<()> {
    let manager = app.state::<ShortcutManager>();
    let should_schedule = {
        let mut pause = manager.pause.lock().expect("shortcut state poisoned");

        match pause.resume() {
            Some(should_schedule) => should_schedule,
            None => {
                log::warn!("resume global shortcuts called without active suspend");

                return Ok(());
            }
        }
    };

    if should_schedule {
        schedule_resume(app);
    }

    Ok(())
}

/// 全量替换：先取消上一轮注册，再逐个注册新项。注册失败仅 emit 不中断其它项。
pub fn apply(app: &AppHandle, shortcuts: &Shortcuts) -> Result<()> {
    #[cfg(target_os = "linux")]
    if crate::gnome_wayland::is_wayland() {
        apply_gnome_wayland(app, shortcuts);
        return Ok(());
    }

    unregister_active(app)?;

    if is_suspended(app) {
        return Ok(());
    }

    #[cfg(target_os = "windows")]
    win_v::set_enabled(app, shortcuts.win_v);

    let mut active = Vec::new();
    let mut conflicts = Vec::new();
    for (action, binding) in desired_shortcuts(shortcuts) {
        if binding.trim().is_empty() {
            continue;
        }
        match register_one(app, action, binding) {
            Ok(shortcut) => active.push((action, shortcut)),
            Err(err) => conflicts.push(shortcut_conflict(app, action, binding, &err)),
        }
    }

    publish_registration(app, active, conflicts);
    Ok(())
}

fn desired_shortcuts(shortcuts: &Shortcuts) -> [(&'static str, &str); 3] {
    [
        ("open_clipboard", shortcuts.open_clipboard.as_str()),
        ("open_preference", shortcuts.open_preference.as_str()),
        (PASTE_PLAIN_ACTION, shortcuts.paste_plain.as_str()),
    ]
}

/// Report a conflict while keeping the remaining bindings usable.
fn shortcut_conflict(
    app: &AppHandle,
    action: &'static str,
    binding: &str,
    err: &dyn std::fmt::Display,
) -> ShortcutConflict {
    log::warn!("register shortcut {action}={binding} failed: {err}");
    let conflict = ShortcutConflict {
        action,
        binding: binding.into(),
        reason: err.to_string(),
    };
    if let Err(err) = app.emit(CONFLICT_EVENT, &conflict) {
        log::warn!("emit shortcut conflict failed: {err}");
    }

    conflict
}

/// Publish the current set, clearing resolved errors when a binding starts working.
fn publish_registration(
    app: &AppHandle,
    active: Vec<(&'static str, Shortcut)>,
    conflicts: Vec<ShortcutConflict>,
) {
    let manager = app.state::<ShortcutManager>();
    *manager.active.lock().expect("shortcut state poisoned") = active;

    let changed = {
        let mut previous = manager.conflicts.lock().expect("shortcut state poisoned");
        if *previous == conflicts {
            false
        } else {
            *previous = conflicts.clone();
            true
        }
    };
    if changed {
        if let Err(err) = app.emit(STATUS_EVENT, &conflicts) {
            log::warn!("emit shortcut status failed: {err}");
        }
    }
}

/// 读取最后一轮注册结果，供新建或重建的偏好窗口显示未生效的键位。
pub fn conflicts(app: &AppHandle) -> Vec<ShortcutConflict> {
    app.state::<ShortcutManager>()
        .conflicts
        .lock()
        .expect("shortcut state poisoned")
        .clone()
}

/// 判断是否仍有录入器持有全局快捷键暂停。
fn is_suspended(app: &AppHandle) -> bool {
    app.state::<ShortcutManager>()
        .pause
        .lock()
        .expect("shortcut state poisoned")
        .suspended()
}

/// 延迟恢复全局快捷键；若用户立即切到另一个录入器，新 suspend 会让本次恢复失效。
fn schedule_resume(app: &AppHandle) {
    let app = app.clone();
    let epoch = {
        let manager = app.state::<ShortcutManager>();
        let mut pause = manager.pause.lock().expect("shortcut state poisoned");
        pause.next_resume_epoch()
    };

    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(RESUME_DEBOUNCE).await;

        if !should_run_scheduled_resume(&app, epoch) {
            return;
        }

        let settings = app.state::<SettingsStore>().snapshot();
        if let Err(err) = apply(&app, &settings.shortcuts) {
            log::warn!("resume delayed global shortcuts failed: {err}");
        }
    });
}

/// 只有仍处于同一恢复世代且暂停计数为 0 时，延迟恢复任务才允许执行。
fn should_run_scheduled_resume(app: &AppHandle, epoch: u64) -> bool {
    let manager = app.state::<ShortcutManager>();
    let pause = manager.pause.lock().expect("shortcut state poisoned");

    pause.allows_resume(epoch)
}

/// 取消当前轮所有已注册快捷键，并清空内部 active 状态。
fn unregister_active(app: &AppHandle) -> Result<()> {
    let manager = app.state::<ShortcutManager>();
    #[cfg(target_os = "linux")]
    let _wayland_update = crate::gnome_wayland::is_wayland().then(|| {
        manager
            .wayland_update
            .lock()
            .expect("shortcut state poisoned")
    });

    let previous = {
        let mut guard = manager.active.lock().expect("shortcut state poisoned");
        std::mem::take(&mut *guard)
    };

    #[cfg(target_os = "linux")]
    if crate::gnome_wayland::is_wayland() {
        if !previous.is_empty() {
            if let Err(err) = crate::gnome_wayland::set_shortcuts(&[]) {
                log::debug!("release GNOME shortcuts during pause failed: {err}");
            }
        }
        return Ok(());
    }

    let plugin = app.global_shortcut();
    for (_, shortcut) in &previous {
        if let Err(err) = plugin.unregister(*shortcut) {
            log::warn!("unregister previous shortcut failed: {err:?}");
        }
    }

    Ok(())
}

/// Replace the GNOME grabs without ever consulting Tauri's X11-only plugin.
#[cfg(target_os = "linux")]
fn apply_gnome_wayland(app: &AppHandle, shortcuts: &Shortcuts) {
    let manager = app.state::<ShortcutManager>();
    let _update = manager
        .wayland_update
        .lock()
        .expect("shortcut state poisoned");
    if is_suspended(app) {
        return;
    }

    let settings = app
        .try_state::<SettingsStore>()
        .map(|store| store.snapshot());
    let shortcuts = settings
        .as_ref()
        .map_or(shortcuts, |settings| &settings.shortcuts);
    let native_paste: Shortcut = NATIVE_PASTE_BINDING.parse().expect("native paste shortcut");
    let mut candidates = Vec::new();
    let mut conflicts = Vec::new();
    for (action, binding) in desired_shortcuts(shortcuts) {
        if binding.trim().is_empty() {
            continue;
        }
        let shortcut = match binding.parse::<Shortcut>() {
            Ok(shortcut) => shortcut,
            Err(err) => {
                conflicts.push(shortcut_conflict(app, action, binding, &err));
                continue;
            }
        };
        if action == PASTE_PLAIN_ACTION
            && (shortcut == native_paste
                || candidates
                    .iter()
                    .any(|(_, _, registered)| *registered == native_paste))
        {
            conflicts.push(shortcut_conflict(
                app,
                action,
                binding,
                &"the system paste shortcut is required for plain paste",
            ));
            continue;
        }
        if candidates
            .iter()
            .any(|(_, _, registered)| *registered == shortcut)
        {
            conflicts.push(shortcut_conflict(
                app,
                action,
                binding,
                &"another global shortcut already uses this binding",
            ));
            continue;
        }
        candidates.push((action, binding, shortcut));
    }

    let bindings: Vec<_> = candidates
        .iter()
        .map(|(action, _, shortcut)| (action.to_string(), gnome_accelerator(*shortcut)))
        .collect();
    let result = crate::gnome_wayland::set_shortcuts(&bindings);
    let mut active = Vec::new();
    for (action, binding, shortcut) in candidates {
        match &result {
            Ok(rejected) if !rejected.iter().any(|name| name == action) => {
                active.push((action, shortcut));
            }
            Ok(_) => conflicts.push(shortcut_conflict(
                app,
                action,
                binding,
                &"GNOME rejected the shortcut",
            )),
            Err(err) => conflicts.push(shortcut_conflict(app, action, binding, err)),
        }
    }

    publish_registration(app, active, conflicts);
}

/// Convert Tauri's parsed physical key names to GTK accelerators used by Mutter.
#[cfg(target_os = "linux")]
fn gnome_accelerator(shortcut: Shortcut) -> String {
    let mut accelerator = String::new();
    for (modifier, name) in [
        (Modifiers::CONTROL, "<Control>"),
        (Modifiers::ALT, "<Alt>"),
        (Modifiers::SHIFT, "<Shift>"),
        (Modifiers::SUPER, "<Super>"),
    ] {
        if shortcut.mods.contains(modifier) {
            accelerator.push_str(name);
        }
    }

    let key = match shortcut.key {
        Code::Backquote => "grave",
        Code::Backslash => "backslash",
        Code::BracketLeft => "bracketleft",
        Code::BracketRight => "bracketright",
        Code::Comma => "comma",
        Code::Equal => "equal",
        Code::Minus => "minus",
        Code::Period => "period",
        Code::Quote => "apostrophe",
        Code::Semicolon => "semicolon",
        Code::Slash => "slash",
        Code::Backspace => "BackSpace",
        Code::CapsLock => "Caps_Lock",
        Code::Enter => "Return",
        Code::Space => "space",
        Code::PageDown => "Page_Down",
        Code::PageUp => "Page_Up",
        Code::PrintScreen => "Print",
        Code::ScrollLock => "Scroll_Lock",
        Code::ArrowDown => "Down",
        Code::ArrowLeft => "Left",
        Code::ArrowRight => "Right",
        Code::ArrowUp => "Up",
        Code::NumLock => "Num_Lock",
        Code::AudioVolumeDown => "XF86AudioLowerVolume",
        Code::AudioVolumeUp => "XF86AudioRaiseVolume",
        Code::AudioVolumeMute => "XF86AudioMute",
        Code::MediaPlay | Code::MediaPlayPause => "XF86AudioPlay",
        Code::MediaPause => "XF86AudioPause",
        Code::MediaStop => "XF86AudioStop",
        Code::MediaTrackNext => "XF86AudioNext",
        Code::MediaTrackPrevious => "XF86AudioPrev",
        key => {
            let name = key.to_string();
            if let Some(letter) = name.strip_prefix("Key") {
                accelerator.push_str(&letter.to_ascii_lowercase());
            } else if let Some(digit) = name.strip_prefix("Digit") {
                accelerator.push_str(digit);
            } else if let Some(keypad) = name.strip_prefix("Numpad") {
                accelerator.push_str("KP_");
                accelerator.push_str(keypad);
            } else {
                accelerator.push_str(&name);
            }
            return accelerator;
        }
    };
    accelerator.push_str(key);
    accelerator
}

/// A reloaded extension needs the latest shortcut preferences.
#[cfg(target_os = "linux")]
pub(crate) fn gnome_bridge_changed(app: &AppHandle) {
    let Some(settings) = app.try_state::<SettingsStore>() else {
        return;
    };
    if app.try_state::<ShortcutManager>().is_some() {
        apply_gnome_wayland(app, &settings.snapshot().shortcuts);
    }
}

/// The Shell sends plain-paste's target from the accelerator event itself.
#[cfg(target_os = "linux")]
pub(crate) fn gnome_shortcut_activated(app: &AppHandle, action: &str, target: u32) {
    let Some(manager) = app.try_state::<ShortcutManager>() else {
        return;
    };
    if is_suspended(app)
        || !manager
            .active
            .lock()
            .expect("shortcut state poisoned")
            .iter()
            .any(|(active, _)| *active == action)
    {
        return;
    }

    if action != PASTE_PLAIN_ACTION {
        toggle_window(app, action);
        return;
    }
    if target == 0 {
        return;
    }
    let Ok(_in_flight) = keystroke::PASTE_IN_FLIGHT.try_lock() else {
        return;
    };

    if let Err(err) = write_plain_text(app).and_then(|written| {
        if written {
            let generation = crate::gnome_wayland::last_write_generation()
                .ok_or_else(|| anyhow::anyhow!("missing Wayland clipboard write"))?;
            crate::gnome_wayland::paste_target(target, generation)?;
        }
        Ok(())
    }) {
        log::warn!("global plain paste failed: {err}");
    }
}

fn register_one(app: &AppHandle, action: &'static str, binding: &str) -> Result<Shortcut> {
    let plugin = app.global_shortcut();
    let shortcut: Shortcut = binding
        .parse()
        .map_err(|err| AppError::Other(anyhow::anyhow!("parse shortcut {binding}: {err}")))?;

    if action == PASTE_PLAIN_ACTION {
        let native_paste: Shortcut = NATIVE_PASTE_BINDING.parse().expect("native paste shortcut");
        if shortcut == native_paste || plugin.is_registered(native_paste) {
            return Err(
                anyhow::anyhow!("the system paste shortcut is required for plain paste").into(),
            );
        }
        if plugin.is_registered(shortcut) {
            return Err(anyhow::anyhow!("another global shortcut already uses {binding}").into());
        }
        #[cfg(target_os = "windows")]
        if win_v::reserves_shortcut(shortcut) {
            return Err(anyhow::anyhow!("the Win+V takeover already uses {binding}").into());
        }
    }

    if plugin.is_registered(shortcut) {
        plugin
            .unregister(shortcut)
            .map_err(|err| AppError::Other(anyhow::anyhow!(err)))?;
    }

    plugin
        .on_shortcut(shortcut, move |app, _scut, event| {
            handle_event(app, action, event);
        })
        .map_err(|err| AppError::Other(anyhow::anyhow!(err)))?;
    Ok(shortcut)
}

fn handle_event(app: &AppHandle, action: &'static str, event: ShortcutEvent) {
    if action == PASTE_PLAIN_ACTION {
        // 使用主键释放事件触发一次，避免长按产生重复粘贴。
        if matches!(event.state(), ShortcutState::Released) {
            paste_current_as_plain(app);
        }

        return;
    }

    // Pressed 触发一次即可（Released 是按键松开），避免 toggle 在按下/松开各执行一次回弹。
    if !matches!(event.state(), ShortcutState::Pressed) {
        return;
    }
    toggle_window(app, action);
}

fn toggle_window(app: &AppHandle, action: &str) {
    let label = match action {
        "open_clipboard" => CLIPBOARD_WINDOW_LABEL,
        "open_preference" => PREFERENCE_WINDOW_LABEL,
        _ => return,
    };
    if let Err(err) = window::toggle_window(app, label) {
        log::warn!("toggle window via shortcut {action} failed: {err}");
    }
}

/// 将系统剪贴板的文本或文件路径转成纯文本，向当前前台窗口发出一次粘贴。
fn paste_current_as_plain(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    let target = keystroke::foreground_window();
    let app = app.clone();

    tauri::async_runtime::spawn(async move {
        let Ok(_in_flight) = keystroke::PASTE_IN_FLIGHT.try_lock() else {
            return;
        };

        #[cfg(target_os = "windows")]
        if !keystroke::wait_for_paste_modifiers(target).await {
            return;
        }

        if let Err(err) = write_and_paste_plain_text(&app) {
            log::warn!("global plain paste failed: {err}");
        }
    });
}

/// 纯文本写回沿用监听回环抑制；前台只接收系统粘贴键，不经过历史列表。
fn write_and_paste_plain_text(app: &AppHandle) -> Result<()> {
    if write_plain_text(app)? {
        keystroke::simulate_paste()?;
    }
    Ok(())
}

/// Resolve and write plain text without choosing an injection backend.
fn write_plain_text(app: &AppHandle) -> Result<bool> {
    let Some(text) = ClipboardReader::new()?.read_text_for_plain_paste()? else {
        return Ok(false);
    };

    let guard = app.state::<Arc<WritebackGuard>>();
    write_raw_text(guard.as_ref(), &text)?;
    Ok(true)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn gnome_accelerators_preserve_modifiers_and_use_native_keysym_names() {
        for (binding, expected) in [
            ("CmdOrCtrl+Alt+V", "<Control><Alt>v"),
            ("Command+Shift+Space", "<Shift><Super>space"),
            ("Control+Numpad1", "<Control>KP_1"),
            ("Alt+ArrowDown", "<Alt>Down"),
            ("Control+NumpadSubtract", "<Control>KP_Subtract"),
            ("Control+;", "<Control>semicolon"),
        ] {
            assert_eq!(gnome_accelerator(binding.parse().unwrap()), expected);
        }
    }
}
