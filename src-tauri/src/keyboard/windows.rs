use std::collections::HashSet;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use winapi::shared::minwindef::{LPARAM, LRESULT, UINT, WPARAM};
use winapi::shared::windef::{HWND, POINT, RECT};
use winapi::um::processthreadsapi::GetCurrentThreadId;
use winapi::um::winuser::{
    CallNextHookEx, GetAsyncKeyState, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowRect, GetWindowThreadProcessId, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, VK_BACK, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_ESCAPE, VK_LCONTROL, VK_LEFT, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_SHIFT,
    VK_SPACE, VK_TAB, VK_UP, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use super::NAV_EVENT;

static NAV_ENABLED: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD_ID: Mutex<Option<u32>> = Mutex::new(None);
static APP_HANDLE: OnceLock<AppHandle> = OnceLock::new();

/// 剪贴板窗口句柄。固定态下钩子直接用 Win32 查它的窗口矩形，不在钩子里走主线程取窗口属性。
static CLIPBOARD_HWND: AtomicIsize = AtomicIsize::new(0);
/// 呼出剪贴板面板时的前台程序；前台换成别的程序后按键不再交给面板。0 表示不限制。
static OWNER_PID: AtomicU32 = AtomicU32::new(0);
/// 设置镜像：空格预览是否开启。
static SPACE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(true);
/// 设置镜像：面板是否处于多选模式，决定是否把 Ctrl+A 交给面板。
static BATCH_MODE: AtomicBool = AtomicBool::new(false);
/// 是否选中了卡片里的文字。普通 Ctrl+V 仅在有选区时交给面板。
static TEXT_SELECTION_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 主键盘数字 0-9 的键名，下标是虚拟键码减 `0x30`。
const DIGIT_KEYS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

fn consumed_keys() -> &'static Mutex<HashSet<u32>> {
    static SET: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// 仅放行当前前端会处理的 Ctrl 快捷键，返回（键名，是否带 Shift）。
/// 白名单外的组合不吞，留给前台程序：
/// - Ctrl+V 在有卡片文字选区时粘贴选区；Ctrl+Shift+V 始终操作粘贴队列；
/// - Ctrl+A 是前台程序的全选，只有面板处于多选模式时才交给面板。
fn ctrl_shortcut_key(
    vk: u32,
    shift_down: bool,
    has_text_selection: bool,
) -> Option<(&'static str, bool)> {
    match vk as i32 {
        0x43 => Some(("c", shift_down)),
        0x44 => Some(("d", false)),
        0x46 => Some(("f", false)),
        0x4B => Some(("k", false)),
        0x4C if !shift_down => Some(("l", false)),
        0x55 if !shift_down => Some(("u", false)),
        0x4D => Some(("m", false)),
        0x4E => Some(("n", false)),
        0x4F => Some(("o", false)),
        // Ctrl+P 固定 / 取消固定面板：处理器在 Header 的 `handlePinShortcut`，不在 List 里。
        0x50 => Some(("p", false)),
        0x51 => Some(("q", false)),
        0x54 => Some(("t", false)),
        0x56 if shift_down || has_text_selection => Some(("v", shift_down)),
        0x41 if BATCH_MODE.load(Ordering::Relaxed) => Some(("a", false)),
        0xBC => Some((",", false)),
        0x30..=0x39 => Some((DIGIT_KEYS[(vk - 0x30) as usize], false)),
        VK_RETURN => Some(("Enter", false)),
        VK_BACK => Some(("Backspace", false)),
        VK_DELETE => Some(("Delete", false)),
        _ => None,
    }
}

fn nav_key(vk: u32) -> Option<&'static str> {
    match vk as i32 {
        VK_LEFT => Some("ArrowLeft"),
        VK_RIGHT => Some("ArrowRight"),
        VK_UP => Some("ArrowUp"),
        VK_DOWN => Some("ArrowDown"),
        VK_RETURN => Some("Enter"),
        VK_ESCAPE => Some("Escape"),
        VK_TAB => Some("Tab"),
        _ => None,
    }
}

/// 预览按键需要 keydown / keyup 配对发送，供前端按住显示、松开关闭。
fn preview_key(vk: u32) -> Option<&'static str> {
    match vk as i32 {
        VK_SPACE => Some(" "),
        _ => None,
    }
}

pub fn enable_navigation_keys(app: &AppHandle) {
    let _ = APP_HANDLE.set(app.clone());
    NAV_ENABLED.store(true, Ordering::Relaxed);

    refresh_settings(app);
    remember_clipboard_window(app);
    remember_owner_process();

    // 已有钩子线程时不再起新线程；NAV_ENABLED 的恢复就够了。
    if HOOK_THREAD_ID
        .lock()
        .expect("hook thread id poisoned")
        .is_some()
    {
        return;
    }

    std::thread::spawn(|| unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), null_mut(), 0);
        if hook.is_null() {
            log::error!("SetWindowsHookExW failed");
            return;
        }

        *HOOK_THREAD_ID.lock().expect("hook thread id poisoned") = Some(GetCurrentThreadId());

        let mut msg: MSG = std::mem::zeroed();
        // GetMessageW 收到 WM_QUIT 返回 0 → 消息泵自然退出。
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}

        UnhookWindowsHookEx(hook);
        *HOOK_THREAD_ID.lock().expect("hook thread id poisoned") = None;
        consumed_keys()
            .lock()
            .expect("consumed keys poisoned")
            .clear();
    });
}

/// 把影响按键处理的设置读进原子量。钩子线程只读原子量、不碰设置锁，保证钩子尽快返回。
/// 固定态下面板改设置时仍然可见，所以设置更新后要重新调用。
pub fn refresh_settings(app: &AppHandle) {
    let space_enabled = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|store| store.snapshot().clipboard.preview.space_enabled)
        .unwrap_or(true);

    SPACE_PREVIEW_ENABLED.store(space_enabled, Ordering::Relaxed);
}

/// 前端进入或退出多选模式时同步，决定是否把 Ctrl+A 交给面板。
pub fn set_batch_mode(active: bool) {
    BATCH_MODE.store(active, Ordering::Relaxed);
}

/// 同步可见面板的文字选区，隐藏或编辑时不会重新开启按键接管。
pub fn set_text_selection(active: bool) {
    TEXT_SELECTION_ACTIVE.store(
        active && NAV_ENABLED.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
}

fn remember_clipboard_window(app: &AppHandle) {
    let hwnd = app
        .get_webview_window(crate::window::CLIPBOARD_WINDOW_LABEL)
        .and_then(|window| window.hwnd().ok())
        .map(|hwnd| hwnd.0 as isize)
        .unwrap_or(0);

    CLIPBOARD_HWND.store(hwnd, Ordering::Relaxed);
}

/// 记下前台程序。面板仍占着前台时，使用唤出或进入编辑前记下的外部进程。
fn remember_owner_process() {
    let clipboard_hwnd = CLIPBOARD_HWND.load(Ordering::Relaxed);
    let owner = unsafe { GetForegroundWindow() };

    let mut pid = 0u32;
    if owner as isize == clipboard_hwnd {
        pid = crate::window::windows::clipboard_navigation_owner();
    } else if !owner.is_null() {
        unsafe {
            GetWindowThreadProcessId(owner, &mut pid);
        }
    }
    if pid == 0 || pid == std::process::id() {
        pid = 0;
    }

    OWNER_PID.store(pid, Ordering::Relaxed);
}

/// 当前按键是否该交给剪贴板面板。
///
/// - 固定态：面板常驻时用户多半在别的程序里干活，只有鼠标停在面板上才算在操作面板。
/// - 非固定态：只在「呼出面板时的前台程序」仍是前台程序时接管，Alt+Tab 切走后按键还给那个程序。
///   否则在别的程序里空格、回车、方向键都会被吞，回车还会把选中项粘出去。
unsafe fn should_capture_keys() -> bool {
    if crate::window::is_clipboard_window_pinned() {
        return cursor_in_clipboard_window();
    }

    foreground_belongs_to_owner()
}

unsafe fn cursor_in_clipboard_window() -> bool {
    let hwnd = CLIPBOARD_HWND.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return false;
    }

    let mut rect: RECT = std::mem::zeroed();
    let mut cursor: POINT = std::mem::zeroed();
    if GetWindowRect(hwnd, &mut rect) == 0 || GetCursorPos(&mut cursor) == 0 {
        return false;
    }

    cursor.x >= rect.left && cursor.x < rect.right && cursor.y >= rect.top && cursor.y < rect.bottom
}

unsafe fn foreground_belongs_to_owner() -> bool {
    let owner_pid = OWNER_PID.load(Ordering::Relaxed);
    if owner_pid == 0 {
        return true;
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);

    pid == owner_pid
}

pub fn disable_navigation_keys() {
    NAV_ENABLED.store(false, Ordering::Relaxed);
    OWNER_PID.store(0, Ordering::Relaxed);
    set_text_selection(false);

    // 隐藏窗口时主动通知前端 Ctrl 已松开：隐藏后钩子线程随即退出，
    // 此后真实的 Ctrl keyup 不会再被捕获，否则前端会残留"Ctrl 按下"状态。
    if let Some(app) = APP_HANDLE.get() {
        if let Err(err) = app.emit(
            NAV_EVENT,
            json!({ "type": "keyup", "key": "Control", "ctrlKey": false }),
        ) {
            log::warn!("emit nav event failed: {err:?}");
        }
    }

    let tid = HOOK_THREAD_ID
        .lock()
        .expect("hook thread id poisoned")
        .take();
    if let Some(tid) = tid {
        unsafe {
            PostThreadMessageW(tid, WM_QUIT, 0, 0);
        }
    }
}

fn emit_nav(payload: serde_json::Value) {
    let Some(app) = APP_HANDLE.get() else {
        return;
    };
    if let Err(err) = app.emit(NAV_EVENT, payload) {
        log::warn!("emit nav event failed: {err:?}");
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 || !NAV_ENABLED.load(Ordering::Relaxed) {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    let kbd = &*(lparam as *const KBDLLHOOKSTRUCT);
    // Pinned panels keep this hook active during the Ctrl+V sent to the external app.
    if kbd.flags & LLKHF_INJECTED != 0 && kbd.dwExtraInfo == crate::keystroke::PASTE_INPUT_MARKER {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }
    let vk = kbd.vkCode;
    let msg = wparam as UINT;
    let key_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
    let key_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
    let ctrl_down = (GetAsyncKeyState(VK_CONTROL) as u16) & 0x8000 != 0;

    let is_ctrl = matches!(vk as i32, VK_CONTROL | VK_LCONTROL | VK_RCONTROL);

    if is_ctrl {
        // 按下只在按键该交给面板时通报，抬起总是通报，否则前端会残留「Ctrl 按住」的状态。
        if key_up || should_capture_keys() {
            let event_type = if key_up { "keyup" } else { "keydown" };
            emit_nav(json!({
                "type": event_type,
                "key": "Control",
                "ctrlKey": !key_up,
            }));
        }

        // Ctrl 状态只用于前端展示与组合键识别，不在此处吞键，避免影响系统行为。
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    // 按下时被吞掉的键，抬起也要配对吞掉并通报——即使此刻按键已不该交给面板（鼠标移出了固定态的
    // 面板、前台换成了别的程序）。否则前端的「按住预览」收不起来，残留的登记还会吞掉下一次按键。
    if key_up {
        let consumed = consumed_keys()
            .lock()
            .expect("consumed keys poisoned")
            .remove(&vk);
        if consumed {
            if let Some(preview_key) = preview_key(vk) {
                emit_nav(json!({ "type": "keyup", "key": preview_key, "code": "Space" }));
            }

            return 1;
        }

        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    if !key_down || !should_capture_keys() {
        return CallNextHookEx(null_mut(), code, wparam, lparam);
    }

    let shift_down = (GetAsyncKeyState(VK_SHIFT) as u16) & 0x8000 != 0;
    let alt_down = (GetAsyncKeyState(VK_MENU) as u16) & 0x8000 != 0;

    let nav_key = nav_key(vk);
    // 带修饰键的空格留给前台程序和输入法（Ctrl+Space 切换中英文）；关闭空格预览时同样不吞。
    let space_preview_key = preview_key(vk).filter(|_| {
        !ctrl_down && !shift_down && !alt_down && SPACE_PREVIEW_ENABLED.load(Ordering::Relaxed)
    });
    // 带 Alt 的组合不算快捷键：部分键盘布局的 AltGr 会同时上报 Ctrl 和 Alt，否则打字会误触快捷键。
    let shortcut_key = if ctrl_down && !alt_down {
        ctrl_shortcut_key(
            vk,
            shift_down,
            TEXT_SELECTION_ACTIVE.load(Ordering::Relaxed),
        )
    } else {
        None
    };

    if let Some((shortcut_key, shift)) = shortcut_key {
        // 自动重复只吞不转发：按住 Ctrl+数字不能连发粘贴。首次按下已把 vk 记入 consumed_keys。
        let mut consumed = consumed_keys().lock().expect("consumed keys poisoned");
        if !consumed.contains(&vk) {
            consumed.insert(vk);
            drop(consumed);

            emit_nav(json!({
                "type": "keydown",
                "key": shortcut_key,
                "ctrlKey": true,
                "shiftKey": shift,
            }));
        }

        return 1;
    }

    if let Some(space_preview_key) = space_preview_key {
        let mut consumed = consumed_keys().lock().expect("consumed keys poisoned");
        if consumed.contains(&vk) {
            return 1;
        }

        consumed.insert(vk);
        drop(consumed);

        emit_nav(json!({
            "type": "keydown",
            "key": space_preview_key,
            "code": "Space",
        }));

        return 1;
    }

    if let Some(nav_key) = nav_key {
        // shift 只对 Tab 有意义（反向切换分组），其它导航键不带。
        let shift_down = if nav_key == "Tab" { shift_down } else { false };

        emit_nav(json!({ "type": "keydown", "key": nav_key, "shiftKey": shift_down }));

        // 记下 KEYDOWN 的 VK，配对的 KEYUP 也要吞——
        // 否则背后被聚焦的应用会收到孤立 KEYUP，造成奇怪行为。
        consumed_keys()
            .lock()
            .expect("consumed keys poisoned")
            .insert(vk);
        return 1;
    }

    CallNextHookEx(null_mut(), code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::ctrl_shortcut_key;

    #[test]
    fn paste_shortcut_only_captures_plain_ctrl_v_for_text_selection() {
        assert_eq!(ctrl_shortcut_key(0x56, false, false), None);
        assert_eq!(ctrl_shortcut_key(0x56, false, true), Some(("v", false)));
        assert_eq!(ctrl_shortcut_key(0x56, true, false), Some(("v", true)));
        assert_eq!(ctrl_shortcut_key(0x56, true, true), Some(("v", true)));
        assert_eq!(ctrl_shortcut_key(0x43, false, true), Some(("c", false)));
        assert_eq!(ctrl_shortcut_key(0x43, true, true), Some(("c", true)));
    }
}
