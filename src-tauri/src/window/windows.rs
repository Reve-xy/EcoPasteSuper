//! Windows 窗口管理：剪贴板窗口默认不可聚焦，输入控件编辑期间临时恢复可聚焦。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use tauri::{AppHandle, Manager, WebviewWindow};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SendMessageTimeoutW, SetForegroundWindow,
    SMTO_ABORTIFHUNG, WM_NULL,
};

use super::{get_window, windows_input_focus, CLIPBOARD_WINDOW_LABEL};
use crate::core::Result;
use crate::menu::context_window::{CONTEXT_MENU_WINDOW_LABEL, CONTEXT_SUBMENU_WINDOW_LABEL};
use crate::{keyboard, mouse};

static PRE_EDIT_TARGET: Mutex<Option<PreEditTarget>> = Mutex::new(None);
static PANEL_TARGET: Mutex<Option<HistoryPasteTarget>> = Mutex::new(None);
static EDIT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const HISTORY_PASTE_FOCUS_TIMEOUT_MS: u32 = 150;

struct PreEditTarget {
    id: u64,
    window: HistoryPasteTarget,
    has_element: bool,
}

impl Drop for PreEditTarget {
    fn drop(&mut self) {
        windows_input_focus::forget(self.id);
    }
}

/// 用窗口和进程共同识别普通历史回贴的目标，防止句柄被其它进程复用。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoryPasteTarget {
    hwnd: isize,
    pid: u32,
}

impl HistoryPasteTarget {
    /// 优先使用当前外部前台。面板或其菜单临时接管前台时，沿用本次唤出的目标。
    pub(crate) fn capture(app: &AppHandle) -> Option<Self> {
        let foreground = Self::foreground()?;
        if foreground.pid != std::process::id() {
            return Some(foreground);
        }

        if !foreground.is_clipboard_panel(app) {
            return None;
        }

        remembered_external_window()
    }

    /// 交还焦点并在派发前收起未固定的面板，每次交接后都重新确认前台。
    pub(crate) async fn paste(self, app: &AppHandle) -> Result<()> {
        if let Some(front) = Self::foreground().filter(|front| front.is_clipboard_panel(app)) {
            let clipboard = get_window(app, CLIPBOARD_WINDOW_LABEL)?;
            if let Ok(hwnd) = clipboard.hwnd() {
                if front.hwnd == hwnd.0 as isize && pre_edit_foreground_hwnd() == self.hwnd {
                    end_clipboard_window_editing(
                        app,
                        &clipboard,
                        HWND(front.hwnd as _),
                        Some(self),
                    )?;
                }
            }
            restore_external_foreground(self);
            self.wait_for_foreground()?;
        }

        if !self.is_foreground()
            || !crate::keystroke::wait_for_paste_modifiers(self.hwnd as usize).await
            || !self.is_foreground()
        {
            return Err(anyhow::anyhow!("history paste focus or modifier wait failed").into());
        }

        if !super::is_clipboard_window_pinned() {
            if let Some(panel) = app.get_webview_window(CLIPBOARD_WINDOW_LABEL) {
                if panel.is_visible().map_err(|err| anyhow::anyhow!(err))? {
                    super::hide_window(app, CLIPBOARD_WINDOW_LABEL)?;
                    // The visibility query runs after the queued native hide on the UI thread.
                    if panel.is_visible().map_err(|err| anyhow::anyhow!(err))? {
                        return Err(
                            anyhow::anyhow!("clipboard panel did not hide before paste").into()
                        );
                    }
                }
            }
        }

        self.wait_for_foreground()?;
        crate::keystroke::simulate_paste()?;
        log::debug!("history paste keyboard events submitted to Windows");
        Ok(())
    }

    /// 仅允许剪贴板面板和条目菜单沿用本次唤出的目标。
    fn is_clipboard_panel(self, app: &AppHandle) -> bool {
        self.pid == std::process::id()
            && [
                CLIPBOARD_WINDOW_LABEL,
                CONTEXT_MENU_WINDOW_LABEL,
                CONTEXT_SUBMENU_WINDOW_LABEL,
            ]
            .iter()
            .any(|label| {
                app.get_webview_window(label)
                    .and_then(|window| window.hwnd().ok())
                    .is_some_and(|hwnd| hwnd.0 as isize == self.hwnd)
            })
    }

    pub(super) fn is_foreground(self) -> bool {
        Self::foreground() == Some(self)
    }

    pub(super) fn contains_process(self, pid: i32) -> bool {
        u32::try_from(pid).ok() == Some(self.pid)
    }

    /// 等待跨线程激活通知处理完成，再判断外部窗口是否仍是原目标。
    fn wait_for_foreground(self) -> Result<()> {
        if !self.is_foreground() {
            let processed = unsafe {
                SendMessageTimeoutW(
                    HWND(self.hwnd as _),
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    HISTORY_PASTE_FOCUS_TIMEOUT_MS,
                    None,
                )
            };
            if processed.0 == 0 || !self.is_foreground() {
                return Err(
                    anyhow::anyhow!("history paste target did not regain foreground").into(),
                );
            }
        }

        Ok(())
    }

    fn foreground() -> Option<Self> {
        Self::from_window(unsafe { GetForegroundWindow() })
    }

    fn from_window(hwnd: HWND) -> Option<Self> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (pid != 0).then_some(Self {
            hwnd: hwnd.0 as isize,
            pid,
        })
    }
}

pub fn show_window(app_handle: &AppHandle, label: &str) -> Result<()> {
    let window = get_window(app_handle, label)?;
    if label == CLIPBOARD_WINDOW_LABEL {
        if !window.is_visible().map_err(|e| anyhow::anyhow!(e))? {
            *PANEL_TARGET.lock().expect("panel target poisoned") =
                HistoryPasteTarget::foreground().filter(|target| target.pid != std::process::id());
        }
        window
            .set_focusable(false)
            .map_err(|e| anyhow::anyhow!(e))?;
        clear_pre_edit_foreground();
    }

    window.show().map_err(|e| anyhow::anyhow!(e))?;
    if window.is_minimized().map_err(|e| anyhow::anyhow!(e))? {
        window.unminimize().map_err(|e| anyhow::anyhow!(e))?;
    }

    if label == CLIPBOARD_WINDOW_LABEL {
        keyboard::enable_navigation_keys(app_handle);
        mouse::enable_outside_click_hide(app_handle);
    } else {
        window.set_focus().map_err(|e| anyhow::anyhow!(e))?;
    }

    Ok(())
}

pub fn set_clipboard_window_editing(app_handle: &AppHandle, editing: bool) -> Result<()> {
    let window = get_window(app_handle, CLIPBOARD_WINDOW_LABEL)?;
    let raw_hwnd = window.hwnd().map_err(|e| anyhow::anyhow!(e))?;
    let hwnd = HWND(raw_hwnd.0);

    if editing {
        remember_pre_edit_foreground(hwnd);
        keyboard::disable_navigation_keys();
        window.set_focusable(true).map_err(|e| anyhow::anyhow!(e))?;
        window.set_focus().map_err(|e| anyhow::anyhow!(e))?;

        return Ok(());
    }

    end_clipboard_window_editing(app_handle, &window, hwnd, None)
}

fn end_clipboard_window_editing(
    app_handle: &AppHandle,
    window: &WebviewWindow,
    hwnd: HWND,
    paste_target: Option<HistoryPasteTarget>,
) -> Result<()> {
    let should_restore_foreground = unsafe { GetForegroundWindow() == hwnd };
    let target = PRE_EDIT_TARGET
        .lock()
        .expect("pre edit target poisoned")
        .take();
    window
        .set_focusable(false)
        .map_err(|e| anyhow::anyhow!(e))?;

    let result = (|| {
        let Some(previous) = target.filter(|_| should_restore_foreground) else {
            return Ok(());
        };
        restore_external_foreground(previous.window);
        if paste_target == Some(previous.window) {
            previous.window.wait_for_foreground()?;
            if previous.has_element {
                windows_input_focus::restore(previous.id, previous.window)?;
            }
        }
        Ok(())
    })();

    if window.is_visible().unwrap_or(false) {
        keyboard::enable_navigation_keys(app_handle);
        mouse::enable_outside_click_hide(app_handle);
    }

    result
}

pub fn hide_window(app_handle: &AppHandle, label: &str) -> Result<()> {
    let window = get_window(app_handle, label)?;
    window.hide().map_err(|e| anyhow::anyhow!(e))?;
    if label == CLIPBOARD_WINDOW_LABEL {
        if let Err(err) = window.set_focusable(false) {
            log::warn!("reset clipboard window focusable on hide failed: {err:?}");
        }
        clear_pre_edit_foreground();
        PANEL_TARGET.lock().expect("panel target poisoned").take();
        keyboard::disable_navigation_keys();
        mouse::disable_outside_click_hide();
        crate::menu::context_window::hide(app_handle);
    }

    Ok(())
}

fn remember_pre_edit_foreground(clipboard_hwnd: HWND) {
    let Some(target) = HistoryPasteTarget::foreground() else {
        return;
    };
    if target.hwnd == clipboard_hwnd.0 as isize || target.pid == std::process::id() {
        return;
    }

    let id = EDIT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    {
        let mut guard = PRE_EDIT_TARGET.lock().expect("pre edit target poisoned");
        if guard.is_some() {
            return;
        }
        *guard = Some(PreEditTarget {
            id,
            window: target,
            has_element: false,
        });
    }

    let has_element = windows_input_focus::remember(id, target);
    let mut guard = PRE_EDIT_TARGET.lock().expect("pre edit target poisoned");
    if let Some(previous) = guard.as_mut().filter(|previous| previous.id == id) {
        previous.has_element = has_element;
    } else if has_element {
        windows_input_focus::forget(id);
    }
}

fn restore_external_foreground(previous: HistoryPasteTarget) {
    let window = HWND(previous.hwnd as _);
    if HistoryPasteTarget::from_window(window) != Some(previous) || previous.is_foreground() {
        return;
    }
    if HistoryPasteTarget::foreground().is_some_and(|front| front.pid != std::process::id()) {
        return;
    }

    if !unsafe { SetForegroundWindow(window).as_bool() } {
        log::debug!("restore external foreground window was rejected by Windows");
    }
}

fn clear_pre_edit_foreground() {
    PRE_EDIT_TARGET
        .lock()
        .expect("pre edit target poisoned")
        .take();
}

fn pre_edit_foreground_hwnd() -> isize {
    PRE_EDIT_TARGET
        .lock()
        .expect("pre edit target poisoned")
        .as_ref()
        .map_or(0, |target| target.window.hwnd)
}

/// 面板临时接管前台时，用编辑或唤出前的进程约束导航键的捕获范围。
pub(crate) fn clipboard_navigation_owner() -> u32 {
    remembered_external_window().map_or(0, |target| target.pid)
}

fn remembered_external_window() -> Option<HistoryPasteTarget> {
    let pre_edit = PRE_EDIT_TARGET
        .lock()
        .expect("pre edit target poisoned")
        .as_ref()
        .map(|target| target.window);
    pre_edit.or_else(|| *PANEL_TARGET.lock().expect("panel target poisoned"))
}

pub fn show_taskbar_icon(app_handle: &AppHandle, visible: bool) -> Result<()> {
    let window = get_window(app_handle, CLIPBOARD_WINDOW_LABEL)?;
    window
        .set_skip_taskbar(!visible)
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(())
}
