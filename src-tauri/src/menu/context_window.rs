//! Windows 自定义右键菜单窗（webview）。
//!
//! 用 `focusable: false` 的 webview 窗替代 muda：muda 的 `TrackPopupMenu` 必须把
//! 菜单 owner 拉到前台，会把用户原本聚焦的目标 App（资源管理器重命名编辑框、
//! 浏览器地址栏 IME 等）挤掉焦点。本窗口不抢焦，跟剪贴板窗口一样隐形挂在桌面上。
//!
//! - 启动时预热并保留一级菜单。二级菜单按需创建，轻量模式可回收。前端渲染当前请求后才显示菜单窗。
//! - 外部点击关闭：复用 [`crate::mouse`] 的全局鼠标钩子，菜单可见且光标在矩形外
//!   即 hide（不用轮询）。
//! - 菜单项点击：前端直接 emit `clipboard://menu-action` 给剪贴板窗口，业务派发与
//!   macOS 路径走同一套。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, PhysicalSize,
    WebviewUrl, WebviewWindowBuilder,
};

use crate::commands::{
    ContextMenuItemPayload, ContextMenuShowPayload, ContextSubmenuGroupInput,
    ShowContextSubmenuInput,
};
use crate::core::{AppError, Result};
use crate::settings::Language;
use crate::window::lifecycle;

use super::clipboard_item::{
    ClipboardItemMenuRequest, ClipboardMenuAction, ClipboardMenuGroup, ACTION_GROUPS,
};

pub const CONTEXT_MENU_WINDOW_LABEL: &str = "context-menu";
pub const CONTEXT_SUBMENU_WINDOW_LABEL: &str = "context-submenu";

/// 菜单窗订阅载荷，渲染完成后确认当前请求。
const CONTEXT_MENU_SHOW_EVENT: &str = "context-menu://show";
const CONTEXT_SUBMENU_SHOW_EVENT: &str = "context-submenu://show";

// 几何常量（logical px）：跟前端 `ContextMenu` 的 CSS 必须一致，否则 hit-test
// 与裁切会错位。前端那侧用同名 token 写在 `ContextMenu/index.tsx` 头部。
const MENU_WIDTH: u32 = 220;
const SUBMENU_WIDTH: u32 = 220;
const ITEM_HEIGHT: u32 = 32;
const SEPARATOR_HEIGHT: u32 = 9;
const MENU_PADDING_Y: u32 = 8; // 上下各 4
const SURFACE_BORDER: u32 = 2;
const SUBMENU_GAP: u32 = 4;

static CONTEXT_BUILD_LOCK: Mutex<()> = Mutex::new(());
static MENU_REQUEST_ID: AtomicU64 = AtomicU64::new(0);
static SUBMENU_REQUEST_ID: AtomicU64 = AtomicU64::new(0);
static CONTEXT_MENU_PAYLOAD: LazyLock<Mutex<Option<ContextMenuShowPayload>>> =
    LazyLock::new(|| Mutex::new(None));
static CONTEXT_SUBMENU_PAYLOAD: LazyLock<Mutex<Option<ShowContextSubmenuInput>>> =
    LazyLock::new(|| Mutex::new(None));

/// 在后台预建一级菜单并保留，使首次右击与之后的右击复用同一 WebView。
pub fn warm_root(app: &AppHandle) {
    static WARMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if app.get_webview_window(CONTEXT_MENU_WINDOW_LABEL).is_some()
        || WARMING.swap(true, Ordering::AcqRel)
    {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(err) = build_context_menu_window(&app) {
            log::warn!("warm context menu failed: {err}");
        } else if !is_visible(&app) {
            lifecycle::on_hidden(&app, CONTEXT_MENU_WINDOW_LABEL, "menu-preload");
        }
        WARMING.store(false, Ordering::Release);
    });
}

/// 按需重建一级右键菜单窗口。
pub fn build_context_menu_window(app: &AppHandle) -> Result<()> {
    build_menu_window(
        app,
        CONTEXT_MENU_WINDOW_LABEL,
        "index.html/#/context-menu",
        MENU_WIDTH,
        240,
    )?;

    Ok(())
}

/// 按需重建二级右键菜单窗口。
pub fn build_context_submenu_window(app: &AppHandle) -> Result<()> {
    build_menu_window(
        app,
        CONTEXT_SUBMENU_WINDOW_LABEL,
        "index.html/#/context-submenu",
        SUBMENU_WIDTH,
        120,
    )
}

fn build_menu_window(
    app: &AppHandle,
    label: &str,
    url: &str,
    width: u32,
    height: u32,
) -> Result<()> {
    let _guard = CONTEXT_BUILD_LOCK.lock().unwrap_or_else(|poisoned| {
        log::error!("context menu build mutex poisoned, recovering");
        poisoned.into_inner()
    });

    if app.get_webview_window(label).is_some() {
        return Ok(());
    }

    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(url.into()))
        .inner_size(width as f64, height as f64)
        .decorations(false)
        .transparent(true)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .focusable(false)
        .visible(false)
        .skip_taskbar(true)
        .drag_and_drop(false);

    #[cfg(target_os = "windows")]
    let builder =
        builder.additional_browser_args(crate::core::windows_args::ADDITIONAL_BROWSER_ARGS);

    builder
        .build()
        .map_err(|err| AppError::Other(anyhow::anyhow!("build {label} window: {err}")))?;

    Ok(())
}

/// 在光标处定位菜单窗并发送载荷。窗口在前端确认本次请求已渲染后显示。
pub(super) async fn show_for_clipboard_item(
    app: &AppHandle,
    request: &ClipboardItemMenuRequest,
) -> Result<()> {
    let lang = crate::i18n::current_language(app);
    let groups = build_groups(
        &request.available_actions,
        &request.groups,
        request.current_group_id.as_deref(),
        lang,
        request.is_favorite,
        request.is_pinned,
        request.has_note,
    );
    if groups.is_empty() {
        return Ok(());
    }

    let request_id = MENU_REQUEST_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let (width, height) = compute_size(&groups);
    let payload = ContextMenuShowPayload {
        request_id,
        item_id: request.item_id.clone(),
        is_favorite: request.is_favorite,
        is_pinned: request.is_pinned,
        groups,
    };

    hide_submenu(app);
    build_context_menu_window(app)?;

    let window = app
        .get_webview_window(CONTEXT_MENU_WINDOW_LABEL)
        .ok_or_else(|| AppError::Other(anyhow::anyhow!("context-menu window missing")))?;
    crate::window::wait_for_webview_usable(&window).await?;
    if MENU_REQUEST_ID.load(Ordering::SeqCst) != request_id {
        return Ok(());
    }

    let (position, size) = root_menu_bounds(&window, request.position, width, height)?;
    window
        .set_position(position)
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-menu set_position: {err}")))?;
    window
        .set_size(size)
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-menu set_size: {err}")))?;

    set_context_menu_payload(Some(payload.clone()));
    window
        .emit(CONTEXT_MENU_SHOW_EVENT, payload)
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-menu emit show: {err}")))?;
    Ok(())
}

/// 根据一级菜单项矩形显示二级菜单窗口。
pub async fn show_submenu(app: &AppHandle, mut input: ShowContextSubmenuInput) -> Result<()> {
    if input.groups.is_empty() {
        hide_submenu(app);

        return Ok(());
    }

    let request_id = SUBMENU_REQUEST_ID.fetch_add(1, Ordering::SeqCst) + 1;
    input.request_id = request_id;
    build_context_submenu_window(app)?;

    let root = app
        .get_webview_window(CONTEXT_MENU_WINDOW_LABEL)
        .ok_or_else(|| AppError::Other(anyhow::anyhow!("context-menu window missing")))?;
    let submenu = app
        .get_webview_window(CONTEXT_SUBMENU_WINDOW_LABEL)
        .ok_or_else(|| AppError::Other(anyhow::anyhow!("context-submenu window missing")))?;
    crate::window::wait_for_webview_usable(&submenu).await?;
    if SUBMENU_REQUEST_ID.load(Ordering::SeqCst) != request_id {
        return Ok(());
    }

    let (width, height) = compute_submenu_size(input.groups.len() as u32);
    let (x, y) = compute_submenu_position(&root, &input.anchor, width, height)?;

    submenu
        .set_size(LogicalSize::new(width as f64, height as f64))
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-submenu set_size: {err}")))?;
    submenu
        .set_position(LogicalPosition::new(x as f64, y as f64))
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-submenu set_position: {err}")))?;

    set_context_submenu_payload(Some(input.clone()));
    submenu
        .emit(CONTEXT_SUBMENU_SHOW_EVENT, input)
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-submenu emit show: {err}")))?;
    Ok(())
}

/// A late acknowledgement from a hidden or superseded menu must never reopen it.
pub fn show_rendered(window: &tauri::WebviewWindow, request_id: u64) -> Result<()> {
    let current = match window.label() {
        CONTEXT_MENU_WINDOW_LABEL => &MENU_REQUEST_ID,
        CONTEXT_SUBMENU_WINDOW_LABEL => &SUBMENU_REQUEST_ID,
        _ => return Ok(()),
    };
    let window = window.clone();
    let app = window.app_handle().clone();
    app.run_on_main_thread(move || {
        if request_id == 0 || current.load(Ordering::SeqCst) != request_id {
            return;
        }
        match window.show() {
            Ok(()) => lifecycle::on_shown(window.app_handle(), window.label()),
            Err(err) => log::warn!("show rendered menu: {err}"),
        }
    })
    .map_err(|err| anyhow::anyhow!(err).into())
}

fn build_groups(
    available: &[ClipboardMenuAction],
    clipboard_groups: &[ClipboardMenuGroup],
    current_group_id: Option<&str>,
    lang: Language,
    is_favorite: bool,
    is_pinned: bool,
    has_note: bool,
) -> Vec<Vec<ContextMenuItemPayload>> {
    let mut active = available.to_vec();
    if !clipboard_groups.is_empty() {
        active.push(ClipboardMenuAction::MoveToGroup);
    }

    ACTION_GROUPS
        .iter()
        .map(|group| {
            group
                .iter()
                .filter(|a| active.contains(a))
                .map(|a| ContextMenuItemPayload {
                    action: *a,
                    label: a.label(lang, is_favorite, is_pinned, has_note).into(),
                    accelerator: a.accelerator().map(String::from),
                    groups: build_group_items(*a, clipboard_groups, current_group_id),
                })
                .collect::<Vec<_>>()
        })
        .filter(|g| !g.is_empty())
        .collect()
}

fn build_group_items(
    action: ClipboardMenuAction,
    clipboard_groups: &[ClipboardMenuGroup],
    current_group_id: Option<&str>,
) -> Vec<ContextSubmenuGroupInput> {
    if action != ClipboardMenuAction::MoveToGroup {
        return Vec::new();
    }

    clipboard_groups
        .iter()
        .map(|group| ContextSubmenuGroupInput {
            checked: current_group_id == Some(group.id.as_str()),
            id: group.id.clone(),
            label: group.name.clone(),
        })
        .collect()
}

fn compute_size(groups: &[Vec<ContextMenuItemPayload>]) -> (u32, u32) {
    let item_count: u32 = groups.iter().map(|g| g.len() as u32).sum();
    let separator_count = groups.len().saturating_sub(1) as u32;
    let root_height = compute_surface_height(item_count, separator_count);

    add_surface_border(MENU_WIDTH, root_height)
}

fn compute_submenu_size(item_count: u32) -> (u32, u32) {
    add_surface_border(SUBMENU_WIDTH, compute_surface_height(item_count, 0))
}

fn compute_surface_height(item_count: u32, separator_count: u32) -> u32 {
    MENU_PADDING_Y + item_count * ITEM_HEIGHT + separator_count * SEPARATOR_HEIGHT
}

fn add_surface_border(width: u32, height: u32) -> (u32, u32) {
    (width, height + SURFACE_BORDER)
}

/// 右击坐标相对历史窗口客户区。用目标显示器的 DPI 计算物理矩形，冷启动时鼠标移动也不影响落点。
fn root_menu_bounds(
    menu: &tauri::WebviewWindow,
    position: Option<LogicalPosition<f64>>,
    width: u32,
    height: u32,
) -> Result<(PhysicalPosition<i32>, PhysicalSize<u32>)> {
    let history = menu
        .app_handle()
        .get_webview_window(crate::window::CLIPBOARD_WINDOW_LABEL);
    let point = match (position, history) {
        (Some(anchor), Some(history)) => {
            let origin = history.inner_position().map_err(anyhow::Error::from)?;
            let scale = history.scale_factor().map_err(anyhow::Error::from)?;
            PhysicalPosition::new(
                f64::from(origin.x) + anchor.x * scale,
                f64::from(origin.y) + anchor.y * scale,
            )
        }
        _ => menu.cursor_position().map_err(anyhow::Error::from)?,
    };
    let monitor = menu
        .monitor_from_point(point.x, point.y)
        .map_err(anyhow::Error::from)?
        .ok_or_else(|| anyhow::anyhow!("no monitor at the clipboard menu position"))?;
    let size = LogicalSize::new(width, height).to_physical::<u32>(monitor.scale_factor());
    let origin = monitor.position();
    let bounds = monitor.size();
    let fit = |pointer: f64, start: i32, available: u32, menu_size: u32| {
        let pointer = pointer.round() as i32;
        let last = start + available.saturating_sub(menu_size) as i32;
        let preferred = if pointer > last {
            pointer - menu_size as i32
        } else {
            pointer
        };
        preferred.clamp(start, last)
    };
    let x = fit(point.x, origin.x, bounds.width, size.width);
    let y = fit(point.y, origin.y, bounds.height, size.height);
    Ok((PhysicalPosition::new(x, y), size))
}

fn compute_submenu_position(
    root: &tauri::WebviewWindow,
    anchor: &crate::commands::ContextSubmenuAnchor,
    width: u32,
    height: u32,
) -> Result<(i32, i32)> {
    let scale = root
        .scale_factor()
        .map_err(|err| AppError::Other(anyhow::anyhow!("scale_factor: {err}")))?;
    let root_position = root
        .outer_position()
        .map_err(|err| AppError::Other(anyhow::anyhow!("context-menu outer_position: {err}")))?;
    let probe_x = root_position.x + ((anchor.left + anchor.width / 2.0) * scale) as i32;
    let probe_y = root_position.y + ((anchor.top + anchor.height / 2.0) * scale) as i32;
    let monitor = root
        .monitor_from_point(probe_x as f64, probe_y as f64)
        .map_err(|err| AppError::Other(anyhow::anyhow!("monitor_from_point: {err}")))?
        .ok_or_else(|| AppError::Other(anyhow::anyhow!("no monitor under context menu")))?;

    let root_rect = LogicalRect {
        x: root_position.x as f64 / scale,
        y: root_position.y as f64 / scale,
        width: 0.0,
        height: 0.0,
    };
    let monitor_rect = LogicalRect {
        x: monitor.position().x as f64 / scale,
        y: monitor.position().y as f64 / scale,
        width: monitor.size().width as f64 / scale,
        height: monitor.size().height as f64 / scale,
    };

    Ok(compute_submenu_position_in_monitor(
        root_rect,
        LogicalRect {
            x: anchor.left,
            y: anchor.top,
            width: anchor.width,
            height: anchor.height,
        },
        monitor_rect,
        width,
        height,
    ))
}

#[derive(Debug, Clone, Copy)]
struct LogicalRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

fn compute_submenu_position_in_monitor(
    root: LogicalRect,
    anchor: LogicalRect,
    monitor: LogicalRect,
    width: u32,
    height: u32,
) -> (i32, i32) {
    let width = width as f64;
    let height = height as f64;
    let gap = SUBMENU_GAP as f64;
    let monitor_right = monitor.x + monitor.width;
    let monitor_bottom = monitor.y + monitor.height;
    let max_x = (monitor_right - width).max(monitor.x);
    let max_y = (monitor_bottom - height).max(monitor.y);

    let right_surface_x = root.x + anchor.x + anchor.width + gap;
    let left_surface_x = root.x + anchor.x - gap - SUBMENU_WIDTH as f64;
    let preferred_x = if right_surface_x + width <= monitor_right {
        right_surface_x
    } else {
        left_surface_x
    };
    let y = root.y + anchor.y;

    (
        preferred_x.clamp(monitor.x, max_x) as i32,
        y.clamp(monitor.y, max_y) as i32,
    )
}

/// 返回最近一次一级右键菜单 show 请求的 payload，供重建后的 WebView 首屏补拉。
pub fn context_menu_payload() -> Option<ContextMenuShowPayload> {
    CONTEXT_MENU_PAYLOAD
        .lock()
        .unwrap_or_else(|poisoned| {
            log::error!("context menu payload mutex poisoned, recovering");
            poisoned.into_inner()
        })
        .clone()
}

/// 返回最近一次二级右键菜单 show 请求的 payload，供重建后的 WebView 首屏补拉。
pub fn context_submenu_payload() -> Option<ShowContextSubmenuInput> {
    CONTEXT_SUBMENU_PAYLOAD
        .lock()
        .unwrap_or_else(|poisoned| {
            log::error!("context submenu payload mutex poisoned, recovering");
            poisoned.into_inner()
        })
        .clone()
}

/// 更新一级右键菜单首屏补拉 payload。
fn set_context_menu_payload(payload: Option<ContextMenuShowPayload>) {
    let mut guard = CONTEXT_MENU_PAYLOAD.lock().unwrap_or_else(|poisoned| {
        log::error!("context menu payload mutex poisoned on set, recovering");
        poisoned.into_inner()
    });
    *guard = payload;
}

/// 更新二级右键菜单首屏补拉 payload。
fn set_context_submenu_payload(payload: Option<ShowContextSubmenuInput>) {
    let mut guard = CONTEXT_SUBMENU_PAYLOAD.lock().unwrap_or_else(|poisoned| {
        log::error!("context submenu payload mutex poisoned on set, recovering");
        poisoned.into_inner()
    });
    *guard = payload;
}

/// 隐藏菜单窗。给鼠标钩子 / 剪贴板窗口隐藏等外部触发处用。
pub fn hide(app: &AppHandle) {
    MENU_REQUEST_ID.fetch_add(1, Ordering::SeqCst);
    SUBMENU_REQUEST_ID.fetch_add(1, Ordering::SeqCst);
    set_context_menu_payload(None);
    set_context_submenu_payload(None);

    for label in [CONTEXT_SUBMENU_WINDOW_LABEL, CONTEXT_MENU_WINDOW_LABEL] {
        let Some(window) = app.get_webview_window(label) else {
            continue;
        };
        if let Err(err) = window.hide() {
            log::warn!("hide {label} window failed: {err}");
            continue;
        }
        lifecycle::on_hidden(app, label, "context-menu-hide");
    }
}

/// 隐藏二级菜单窗。
pub fn hide_submenu(app: &AppHandle) {
    SUBMENU_REQUEST_ID.fetch_add(1, Ordering::SeqCst);
    set_context_submenu_payload(None);

    let Some(window) = app.get_webview_window(CONTEXT_SUBMENU_WINDOW_LABEL) else {
        return;
    };
    if let Err(err) = window.hide() {
        log::warn!("hide context-submenu window failed: {err}");
        return;
    }
    lifecycle::on_hidden(app, CONTEXT_SUBMENU_WINDOW_LABEL, "context-submenu-hide");
}

/// 菜单窗当前是否可见。给鼠标钩子判断「是否需要做外部点击关闭」。
pub fn is_visible(app: &AppHandle) -> bool {
    [CONTEXT_MENU_WINDOW_LABEL, CONTEXT_SUBMENU_WINDOW_LABEL]
        .iter()
        .any(|label| {
            app.get_webview_window(label)
                .and_then(|w| w.is_visible().ok())
                .unwrap_or(false)
        })
}

/// 判断 physical 坐标是否落在任一菜单窗口矩形内。
pub fn contains_physical_point(app: &AppHandle, x: i32, y: i32) -> bool {
    [CONTEXT_MENU_WINDOW_LABEL, CONTEXT_SUBMENU_WINDOW_LABEL]
        .iter()
        .any(|label| {
            let Some(window) = app.get_webview_window(label) else {
                return false;
            };
            if !window.is_visible().unwrap_or(false) {
                return false;
            }
            let Ok(position) = window.outer_position() else {
                return false;
            };
            let Ok(size) = window.outer_size() else {
                return false;
            };

            x >= position.x
                && x < position.x + size.width as i32
                && y >= position.y
                && y < position.y + size.height as i32
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> LogicalRect {
        LogicalRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn compute_size_keeps_root_menu_single_column() {
        let groups = vec![
            vec![ContextMenuItemPayload {
                action: ClipboardMenuAction::Paste,
                label: "Paste".to_owned(),
                accelerator: None,
                groups: Vec::new(),
            }],
            vec![ContextMenuItemPayload {
                action: ClipboardMenuAction::MoveToGroup,
                label: "Move".to_owned(),
                accelerator: None,
                groups: vec![ContextSubmenuGroupInput {
                    checked: false,
                    id: "g1".to_owned(),
                    label: "Group".to_owned(),
                }],
            }],
        ];

        assert_eq!(
            compute_size(&groups),
            (
                MENU_WIDTH,
                MENU_PADDING_Y + ITEM_HEIGHT * 2 + SEPARATOR_HEIGHT + SURFACE_BORDER,
            )
        );
    }

    #[test]
    fn compute_submenu_position_prefers_right_side() {
        let position = compute_submenu_position_in_monitor(
            rect(100.0, 100.0, 0.0, 0.0),
            rect(8.0, 72.0, 220.0, 32.0),
            rect(0.0, 0.0, 800.0, 600.0),
            SUBMENU_WIDTH,
            120,
        );

        assert_eq!(position, (332, 172));
    }

    #[test]
    fn compute_submenu_position_flips_left_when_right_overflows() {
        let position = compute_submenu_position_in_monitor(
            rect(560.0, 100.0, 0.0, 0.0),
            rect(8.0, 72.0, 220.0, 32.0),
            rect(0.0, 0.0, 800.0, 600.0),
            SUBMENU_WIDTH,
            120,
        );

        assert_eq!(position, (344, 172));
    }

    #[test]
    fn compute_submenu_position_clamps_to_monitor_bottom() {
        let position = compute_submenu_position_in_monitor(
            rect(100.0, 520.0, 0.0, 0.0),
            rect(8.0, 72.0, 220.0, 32.0),
            rect(0.0, 0.0, 800.0, 600.0),
            SUBMENU_WIDTH,
            120,
        );

        assert_eq!(position, (332, 480));
    }

    #[test]
    fn compute_submenu_size_returns_visible_surface_window() {
        assert_eq!(
            compute_submenu_size(2),
            (
                SUBMENU_WIDTH,
                MENU_PADDING_Y + ITEM_HEIGHT * 2 + SURFACE_BORDER,
            )
        );
    }
}
