//! 系统级剪贴板预览窗口骨架。
//!
//! Rust 提供显示器坐标中的卡片和连线布局。Windows 的透明窗口只覆盖两者的绘制区域。
//! 窗口接入生命周期管理（`DestroyWhenIdle`）：隐藏空闲后销毁 WebView 释放内存，
//! 仅在预览请求到达时按需建窗，不随剪贴板窗口显示预热。

#![allow(clippy::unused_unit)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalRect, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::core::Result;
#[cfg(any(not(target_os = "windows"), test))]
use tauri::{PhysicalPosition, PhysicalSize};

use super::{get_window, lifecycle, CLIPBOARD_PREVIEW_WINDOW_LABEL, CLIPBOARD_WINDOW_LABEL};

#[cfg(target_os = "macos")]
use tauri_nspanel::{tauri_panel, ManagerExt, PanelLevel, WebviewWindowExt};

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    SetWindowPos, HWND_TOPMOST, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW,
};

const PREVIEW_UPDATED_EVENT: &str = "preview://updated";
const PREVIEW_PANEL_WIDTH: f64 = 480.0;
const PREVIEW_PANEL_HEIGHT: f64 = 480.0;
const PREVIEW_PANEL_GAP: f64 = 40.0;
const PREVIEW_PANEL_MARGIN: f64 = 32.0;
const PREVIEW_POINTER_ANCHOR_SIZE: f64 = 1.0;
const PREVIEW_HIDE_DELAY_MS: u64 = 180;

static PREVIEW_REQUEST_ID: AtomicU64 = AtomicU64::new(0);
static PREVIEW_SESSION_ID: AtomicU64 = AtomicU64::new(0);
static PREVIEW_SUPPRESSED: AtomicBool = AtomicBool::new(false);
static PREVIEW_STATE: LazyLock<Mutex<Option<ClipboardPreviewState>>> =
    LazyLock::new(|| Mutex::new(None));
/// 串行化建窗：多个预览请求（如连续 hover）可能并发走到「检查不存在 → 建窗」，
/// 都过了存在性检查会触发重复 label 建窗报错。建窗都来自命令/后台线程、主线程从不持锁，
/// 不会与 builder 内部的主线程派发互锁。
static PREVIEW_BUILD_LOCK: Mutex<()> = Mutex::new(());

#[cfg(target_os = "macos")]
tauri_panel! {
    panel!(PreviewPanel {
        config: {
            is_floating_panel: true,
            can_become_key_window: false,
            can_become_main_window: false
        }
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAnchorRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub pointer_y: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewWorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewClipboardWindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRect {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewPlacement {
    Right,
    Left,
    Bottom,
    Top,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewLayout {
    pub overlay_rect: PreviewRect,
    pub viewport_rect: PreviewRect,
    pub source_rect: PreviewRect,
    pub panel_rect: PreviewRect,
    pub placement: PreviewPlacement,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPreviewState {
    pub request_id: u64,
    pub session_id: u64,
    pub item_id: String,
    pub anchor: PreviewAnchorRect,
    pub scale_factor: f64,
    pub work_area: PreviewWorkArea,
    pub clipboard_window: Option<PreviewClipboardWindowRect>,
    pub layout: PreviewLayout,
}

/// 打开或重定向预览窗口，并把最新预览状态广播到预览 webview。
pub async fn show_clipboard_preview(
    app: &AppHandle,
    item_id: String,
    anchor: PreviewAnchorRect,
) -> Result<Option<ClipboardPreviewState>> {
    validate_anchor(&anchor)?;

    if PREVIEW_SUPPRESSED.load(Ordering::SeqCst) || !is_clipboard_window_visible(app) {
        close_clipboard_preview_now(app)?;
        return Ok(None);
    }

    let request_id = PREVIEW_REQUEST_ID.fetch_add(1, Ordering::SeqCst) + 1;
    let session_id = preview_session_id_for_show();
    let window = ensure_preview_window(app)?;
    super::wait_for_webview_usable(&window).await?;
    if PREVIEW_REQUEST_ID.load(Ordering::SeqCst) != request_id
        || PREVIEW_SUPPRESSED.load(Ordering::SeqCst)
        || !is_clipboard_window_visible(app)
    {
        return Ok(None);
    }
    let monitor = resolve_preview_monitor(app)?;
    let work_area = preview_overlay_bounds(&monitor);
    let scale_factor = monitor.scale_factor();
    let clipboard_window = clipboard_window_rect(app);
    let layout = build_preview_layout(&anchor, scale_factor, &work_area, clipboard_window.as_ref());

    let state = ClipboardPreviewState {
        request_id,
        session_id,
        item_id,
        anchor,
        scale_factor,
        work_area: PreviewWorkArea {
            x: work_area.position.x,
            y: work_area.position.y,
            width: work_area.size.width,
            height: work_area.size.height,
        },
        layout,
        clipboard_window,
    };

    if PREVIEW_REQUEST_ID.load(Ordering::SeqCst) != request_id {
        return Ok(None);
    }
    set_preview_state(Some(state.clone()));
    window
        .emit(PREVIEW_UPDATED_EVENT, &state)
        .map_err(|e| anyhow::anyhow!(e))?;

    Ok(Some(state))
}

/// 隐藏预览窗口并清空当前预览状态。
pub fn close_clipboard_preview(app: &AppHandle) -> Result<()> {
    let request_id = PREVIEW_REQUEST_ID.fetch_add(1, Ordering::SeqCst) + 1;
    set_preview_state(None);

    if let Some(window) = app.get_webview_window(CLIPBOARD_PREVIEW_WINDOW_LABEL) {
        window
            .emit(PREVIEW_UPDATED_EVENT, Option::<ClipboardPreviewState>::None)
            .map_err(|e| anyhow::anyhow!(e))?;
        schedule_preview_window_hide(app.clone(), window, request_id);
    }

    Ok(())
}

/// 立即隐藏预览窗口并清空状态；用于剪贴板窗口隐藏等不需要退出动画的路径。
pub fn close_clipboard_preview_now(app: &AppHandle) -> Result<()> {
    let request_id = PREVIEW_REQUEST_ID.fetch_add(1, Ordering::SeqCst) + 1;
    set_preview_state(None);

    if let Some(window) = app.get_webview_window(CLIPBOARD_PREVIEW_WINDOW_LABEL) {
        window
            .emit(PREVIEW_UPDATED_EVENT, Option::<ClipboardPreviewState>::None)
            .map_err(|e| anyhow::anyhow!(e))?;
        hide_preview_window(app, &window, request_id)?;
    }

    Ok(())
}

/// 剪贴板窗口开始隐藏时压制后续过期 show 请求，并立即收起预览窗口。
pub fn suppress_for_clipboard_hide(app: &AppHandle) {
    PREVIEW_SUPPRESSED.store(true, Ordering::SeqCst);
    if let Err(error) = close_clipboard_preview_now(app) {
        log::error!("suppress preview on clipboard hide failed: {error}");
    }
}

/// 剪贴板窗口重新显示后允许新的预览请求进入。预览窗口不随剪贴板窗口预创建，
/// 由首次 [`show_clipboard_preview`] 经 `ensure_preview_window` 按需建窗。
pub fn resume_after_clipboard_show() {
    PREVIEW_SUPPRESSED.store(false, Ordering::SeqCst);
}

/// 返回预览窗口最近一次收到的状态，供预览页首屏补拉。
pub fn get_clipboard_preview_state() -> Result<Option<ClipboardPreviewState>> {
    let guard = PREVIEW_STATE.lock().unwrap_or_else(|poisoned| {
        log::error!("preview state mutex poisoned on get, recovering");
        poisoned.into_inner()
    });

    Ok(guard.clone())
}

/// 按需重建预览窗口。预览窗口不再由 Tauri 配置预创建（改为空闲销毁 + 按需重建），
/// 所有选项必须在此用 builder 完整复刻原 `tauri.conf.json` 声明，否则重建后行为漂移。
///
/// 建窗后保持 `visible: false`：定位与显示由预览 show 流程统一处理；
/// macOS 的 NSPanel 转换由 [`ensure_preview_window`] 在每次取窗时兜底执行。
pub fn build_clipboard_preview_window(app: &AppHandle) -> Result<()> {
    let _guard = PREVIEW_BUILD_LOCK.lock().unwrap_or_else(|poisoned| {
        log::error!("preview build mutex poisoned, recovering");
        poisoned.into_inner()
    });

    if app
        .get_webview_window(CLIPBOARD_PREVIEW_WINDOW_LABEL)
        .is_some()
    {
        return Ok(());
    }

    let builder = WebviewWindowBuilder::new(
        app,
        CLIPBOARD_PREVIEW_WINDOW_LABEL,
        WebviewUrl::App("index.html/#/preview".into()),
    )
    .title("EcoPaste Preview")
    .inner_size(1.0, 1.0)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .always_on_top(true)
    .decorations(false)
    .shadow(false)
    .transparent(true)
    .skip_taskbar(true)
    .focused(false)
    .focusable(false)
    .disable_drag_drop_handler()
    .visible(false);

    #[cfg(target_os = "windows")]
    let builder = builder
        .background_color(tauri::webview::Color(0, 0, 0, 0))
        .additional_browser_args(crate::core::windows_args::ADDITIONAL_BROWSER_ARGS);

    let window = builder
        .build()
        .map_err(|err| anyhow::anyhow!("build clipboard preview window: {err}"))?;
    if !cfg!(target_os = "linux") {
        window
            .set_ignore_cursor_events(true)
            .map_err(anyhow::Error::from)?;
    }

    Ok(())
}

fn set_preview_state(state: Option<ClipboardPreviewState>) {
    let mut guard = PREVIEW_STATE.lock().unwrap_or_else(|poisoned| {
        log::error!("preview state mutex poisoned on set, recovering");
        poisoned.into_inner()
    });
    *guard = state;
}

/// 判断剪贴板窗口是否仍处于可见状态，防止过期 hover 请求在剪贴板窗口隐藏后唤起预览。
fn is_clipboard_window_visible(app: &AppHandle) -> bool {
    app.get_webview_window(CLIPBOARD_WINDOW_LABEL)
        .and_then(|window| window.is_visible().ok())
        .unwrap_or(false)
}

/// 延迟隐藏真实窗口，为前端退出动画留出一小段可见时间。
fn schedule_preview_window_hide(app: AppHandle, window: WebviewWindow, request_id: u64) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(PREVIEW_HIDE_DELAY_MS));

        if PREVIEW_REQUEST_ID.load(Ordering::SeqCst) != request_id {
            return;
        }
        if get_clipboard_preview_state().ok().flatten().is_some() {
            return;
        }

        if let Err(error) = hide_preview_window(&app, &window, request_id) {
            log::error!("hide preview window after exit animation failed: {error}");
        }
    });
}

/// 返回本次 show 所属的可见会话 id；隐藏后再次 show 会开启新会话。
fn preview_session_id_for_show() -> u64 {
    let guard = PREVIEW_STATE.lock().unwrap_or_else(|poisoned| {
        log::error!("preview state mutex poisoned on session, recovering");
        poisoned.into_inner()
    });

    if guard.is_some() {
        return PREVIEW_SESSION_ID.load(Ordering::SeqCst);
    }

    PREVIEW_SESSION_ID.fetch_add(1, Ordering::SeqCst) + 1
}

fn validate_anchor(anchor: &PreviewAnchorRect) -> Result<()> {
    let values = [anchor.left, anchor.top, anchor.width, anchor.height];
    if !values.iter().all(|value| value.is_finite()) || anchor.width <= 0.0 || anchor.height <= 0.0
    {
        return Err(anyhow::anyhow!("preview anchor is invalid").into());
    }
    if let Some(pointer_y) = anchor.pointer_y {
        if !pointer_y.is_finite() {
            return Err(anyhow::anyhow!("preview pointer is invalid").into());
        }
    }

    Ok(())
}

/// 取预览窗口；已被空闲销毁（或尚未创建）时按需重建。
/// macOS 下每次都兜底确保 NSPanel 转换完成，覆盖重建后的全新窗口。
///
/// Windows 下销毁竞态可能留下「注册表还在、原生窗口已死」的僵尸包装：后续
/// `hwnd()`/`SetWindowPos` 会以 "the underlying handle is not available" 失败并
/// toast 到用户。此处用一次 `hwnd()` 探测活性，失效即销毁重建，把竞态收敛为自愈。
fn ensure_preview_window(app: &AppHandle) -> Result<WebviewWindow> {
    #[cfg(target_os = "windows")]
    for _ in 0..3 {
        if app
            .get_webview_window(CLIPBOARD_PREVIEW_WINDOW_LABEL)
            .is_none()
        {
            build_clipboard_preview_window(app)?;
        }

        let window = get_window(app, CLIPBOARD_PREVIEW_WINDOW_LABEL)?;

        if window.hwnd().is_ok() {
            return Ok(window);
        }

        log::warn!("preview window handle unavailable; destroying and rebuilding");
        let _ = window.destroy();
    }

    #[cfg(not(target_os = "windows"))]
    {
        if app
            .get_webview_window(CLIPBOARD_PREVIEW_WINDOW_LABEL)
            .is_none()
        {
            build_clipboard_preview_window(app)?;
        }
    }

    let window = get_window(app, CLIPBOARD_PREVIEW_WINDOW_LABEL)?;

    #[cfg(target_os = "macos")]
    ensure_macos_preview_panel(app, &window)?;

    Ok(window)
}

/// 只显示已完成 React 提交、且仍与当前悬停或空格操作对应的预览。
pub fn show_rendered_preview(window: &WebviewWindow, request_id: u64) -> Result<()> {
    if window.label() != CLIPBOARD_PREVIEW_WINDOW_LABEL {
        return Ok(());
    }

    let window = window.clone();
    let app = window.app_handle().clone();
    app.run_on_main_thread(move || {
        let app = window.app_handle();
        if request_id != PREVIEW_REQUEST_ID.load(Ordering::SeqCst)
            || PREVIEW_SUPPRESSED.load(Ordering::SeqCst)
            || !is_clipboard_window_visible(app)
        {
            return;
        }

        let Ok(Some(state)) = get_clipboard_preview_state() else {
            return;
        };
        if state.request_id != request_id {
            return;
        }
        if let Err(err) = present_preview(&window, &state) {
            log::warn!("show rendered preview: {err}");
            return;
        }
        lifecycle::on_shown(app, CLIPBOARD_PREVIEW_WINDOW_LABEL);
    })
    .map_err(anyhow::Error::from)?;
    Ok(())
}

/// 在 UI 线程按提交的布局一次定位并显示窗口，避免透明 WebView 先以旧尺寸出现在桌面上。
fn present_preview(window: &WebviewWindow, state: &ClipboardPreviewState) -> anyhow::Result<()> {
    let viewport = state.layout.viewport_rect;
    let scale = state.scale_factor;
    let left = (viewport.left * scale).round() as i32;
    let top = (viewport.top * scale).round() as i32;
    let x = state.work_area.x + left;
    let y = state.work_area.y + top;
    let width = ((viewport.right() * scale).round() as i32 - left).max(1);
    let height = ((viewport.bottom() * scale).round() as i32 - top).max(1);

    #[cfg(target_os = "windows")]
    {
        let hwnd = HWND(window.hwnd()?.0);
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
        }
    }

    #[cfg(target_os = "macos")]
    {
        window.set_position(PhysicalPosition::new(x, y))?;
        window.set_size(PhysicalSize::new(width as u32, height as u32))?;
        let panel = window
            .app_handle()
            .get_webview_panel(CLIPBOARD_PREVIEW_WINDOW_LABEL)
            .map_err(|err| anyhow::anyhow!("preview panel not found: {err:?}"))?;
        panel.set_ignores_mouse_events(true);
        panel.set_level(PanelLevel::Status.value());
        panel.show();
    }
    #[cfg(target_os = "linux")]
    {
        window.set_position(PhysicalPosition::new(x, y))?;
        window.set_size(PhysicalSize::new(width as u32, height as u32))?;
        // GTK has no native GDK window to shape before the preview is first shown.
        window.show()?;
        window.set_ignore_cursor_events(true)?;
    }
    Ok(())
}

/// 在实际修改 HWND 或 NSPanel 前重新检查请求，避免上一次退出动画隐藏下一次预览。
fn hide_preview_window(app: &AppHandle, window: &WebviewWindow, request_id: u64) -> Result<()> {
    let window = window.clone();
    app.run_on_main_thread(move || {
        if PREVIEW_REQUEST_ID.load(Ordering::SeqCst) != request_id {
            return;
        }

        if let Err(error) = conceal_preview(&window) {
            log::warn!("hide rendered preview: {error}");
            return;
        }
        lifecycle::on_hidden(
            window.app_handle(),
            CLIPBOARD_PREVIEW_WINDOW_LABEL,
            "preview-hide",
        );
    })
    .map_err(anyhow::Error::from)?;

    Ok(())
}

fn conceal_preview(window: &WebviewWindow) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    unsafe {
        let hwnd = HWND(window.hwnd()?.0);
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        )?;
    }
    #[cfg(target_os = "macos")]
    if let Ok(panel) = window
        .app_handle()
        .get_webview_panel(CLIPBOARD_PREVIEW_WINDOW_LABEL)
    {
        panel.hide();
    }
    #[cfg(target_os = "linux")]
    window.hide()?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_macos_preview_panel(app: &AppHandle, window: &WebviewWindow) -> Result<()> {
    let handle = app.clone();
    let preview_window = window.clone();
    let (tx, rx) = std::sync::mpsc::channel();

    app.run_on_main_thread(move || {
        let result = setup_macos_preview_panel(&handle, &preview_window);
        let _ = tx.send(result);
    })
    .map_err(|e| anyhow::anyhow!(e))?;

    rx.recv()
        .map_err(|e| anyhow::anyhow!("preview panel setup channel closed: {e}"))?
}

#[cfg(target_os = "macos")]
fn setup_macos_preview_panel(app: &AppHandle, window: &WebviewWindow) -> Result<()> {
    let panel = match app.get_webview_panel(CLIPBOARD_PREVIEW_WINDOW_LABEL) {
        Ok(panel) => panel,
        Err(_) => window
            .to_panel::<PreviewPanel>()
            .map_err(|e| anyhow::anyhow!("to_panel failed: {e:?}"))?,
    };

    panel.set_level(PanelLevel::Status.value());
    panel.set_ignores_mouse_events(true);

    Ok(())
}

fn resolve_preview_monitor(app: &AppHandle) -> Result<tauri::Monitor> {
    let clipboard_window = get_window(app, CLIPBOARD_WINDOW_LABEL)?;
    if let Some(monitor) = clipboard_window
        .current_monitor()
        .map_err(|e| anyhow::anyhow!(e))?
    {
        return Ok(monitor);
    }

    clipboard_window
        .primary_monitor()
        .map_err(|e| anyhow::anyhow!(e))?
        .ok_or_else(|| anyhow::anyhow!("primary monitor not found").into())
}

/// 用完整显示器区域作为预览 overlay 边界，避免 macOS Dock 压缩 `work_area` 后截断连线。
fn preview_overlay_bounds(monitor: &tauri::Monitor) -> PhysicalRect<i32, u32> {
    PhysicalRect {
        position: *monitor.position(),
        size: *monitor.size(),
    }
}

fn build_preview_layout(
    anchor: &PreviewAnchorRect,
    scale_factor: f64,
    work_area: &PhysicalRect<i32, u32>,
    clipboard_window: Option<&PreviewClipboardWindowRect>,
) -> PreviewLayout {
    let overlay_rect = PreviewRect {
        left: 0.0,
        top: 0.0,
        width: work_area.size.width as f64 / scale_factor,
        height: work_area.size.height as f64 / scale_factor,
    };
    let source_rect = resolve_source_rect(
        anchor,
        scale_factor,
        work_area,
        clipboard_window,
        overlay_rect,
    );
    let (panel_rect, placement) = resolve_panel_rect(source_rect, overlay_rect);
    let viewport_rect = if cfg!(target_os = "windows") {
        preview_viewport(source_rect, panel_rect, overlay_rect, scale_factor)
    } else {
        overlay_rect
    };

    PreviewLayout {
        overlay_rect,
        viewport_rect,
        source_rect,
        panel_rect,
        placement,
    }
}

/// 保留卡片、最大预览和阴影所需的区域。像素向外取整，避免混合 DPI 下出现一像素裁切。
fn preview_viewport(
    source: PreviewRect,
    panel: PreviewRect,
    screen: PreviewRect,
    scale: f64,
) -> PreviewRect {
    let lo = |edge: f64| ((edge - PREVIEW_PANEL_MARGIN).max(0.0) * scale).floor() / scale;
    let hi =
        |edge: f64, limit: f64| ((edge + PREVIEW_PANEL_MARGIN).min(limit) * scale).ceil() / scale;
    let left = lo(source.left.min(panel.left));
    let top = lo(source.top.min(panel.top));
    PreviewRect {
        left,
        top,
        width: hi(source.right().max(panel.right()), screen.width) - left,
        height: hi(source.bottom().max(panel.bottom()), screen.height) - top,
    }
}

fn resolve_source_rect(
    anchor: &PreviewAnchorRect,
    scale_factor: f64,
    work_area: &PhysicalRect<i32, u32>,
    clipboard_window: Option<&PreviewClipboardWindowRect>,
    overlay_rect: PreviewRect,
) -> PreviewRect {
    let source = if let Some(clipboard_window) = clipboard_window {
        let main_rect = PreviewRect {
            left: (clipboard_window.x - work_area.position.x) as f64 / scale_factor,
            top: (clipboard_window.y - work_area.position.y) as f64 / scale_factor,
            width: clipboard_window.width as f64 / scale_factor,
            height: clipboard_window.height as f64 / scale_factor,
        };
        let source = PreviewRect {
            left: main_rect.left + anchor.left,
            top: main_rect.top + anchor.top,
            width: anchor.width,
            height: anchor.height,
        };

        let pointer_y = anchor.pointer_y.map(|y| main_rect.top + y);

        resolve_pointer_anchor_rect(source, pointer_y)
    } else {
        let source = PreviewRect {
            left: anchor.left,
            top: anchor.top,
            width: anchor.width,
            height: anchor.height,
        };

        resolve_pointer_anchor_rect(source, anchor.pointer_y)
    };

    intersect_rect(source, overlay_rect).unwrap_or_else(|| clamp_rect(source, overlay_rect))
}

fn resolve_pointer_anchor_rect(source: PreviewRect, pointer_y: Option<f64>) -> PreviewRect {
    let Some(pointer_y) = pointer_y else {
        return source;
    };
    let center_y = pointer_y.clamp(source.top, source.bottom());
    let top = center_y - PREVIEW_POINTER_ANCHOR_SIZE / 2.0;

    PreviewRect {
        left: source.left,
        top,
        width: source.width,
        height: PREVIEW_POINTER_ANCHOR_SIZE,
    }
}

fn resolve_panel_rect(
    source_rect: PreviewRect,
    overlay_rect: PreviewRect,
) -> (PreviewRect, PreviewPlacement) {
    let panel_size = (PREVIEW_PANEL_WIDTH, PREVIEW_PANEL_HEIGHT);
    let candidates = [
        (
            PreviewPlacement::Right,
            source_rect.right() + PREVIEW_PANEL_GAP + PREVIEW_PANEL_WIDTH + PREVIEW_PANEL_MARGIN
                <= overlay_rect.right(),
        ),
        (
            PreviewPlacement::Left,
            source_rect.left - PREVIEW_PANEL_GAP - PREVIEW_PANEL_WIDTH - PREVIEW_PANEL_MARGIN
                >= overlay_rect.left,
        ),
        (
            PreviewPlacement::Bottom,
            source_rect.bottom() + PREVIEW_PANEL_GAP + PREVIEW_PANEL_HEIGHT + PREVIEW_PANEL_MARGIN
                <= overlay_rect.bottom(),
        ),
        (
            PreviewPlacement::Top,
            source_rect.top - PREVIEW_PANEL_GAP - PREVIEW_PANEL_HEIGHT - PREVIEW_PANEL_MARGIN
                >= overlay_rect.top,
        ),
    ];

    let placement = candidates
        .iter()
        .find_map(|(placement, fits)| fits.then_some(*placement))
        .unwrap_or(PreviewPlacement::Right);
    let raw = raw_panel_rect(source_rect, placement, panel_size);

    (
        clamp_rect(raw, inset_rect(overlay_rect, PREVIEW_PANEL_MARGIN)),
        placement,
    )
}

fn raw_panel_rect(
    source_rect: PreviewRect,
    placement: PreviewPlacement,
    (width, height): (f64, f64),
) -> PreviewRect {
    let centered_top = source_rect.center_y() - height / 2.0;
    let centered_left = source_rect.center_x() - width / 2.0;

    match placement {
        PreviewPlacement::Right => PreviewRect {
            left: source_rect.right() + PREVIEW_PANEL_GAP,
            top: centered_top,
            width,
            height,
        },
        PreviewPlacement::Left => PreviewRect {
            left: source_rect.left - PREVIEW_PANEL_GAP - width,
            top: centered_top,
            width,
            height,
        },
        PreviewPlacement::Bottom => PreviewRect {
            left: centered_left,
            top: source_rect.bottom() + PREVIEW_PANEL_GAP,
            width,
            height,
        },
        PreviewPlacement::Top => PreviewRect {
            left: centered_left,
            top: source_rect.top - PREVIEW_PANEL_GAP - height,
            width,
            height,
        },
    }
}

fn clamp_rect(rect: PreviewRect, bounds: PreviewRect) -> PreviewRect {
    let max_left = (bounds.right() - rect.width).max(bounds.left);
    let max_top = (bounds.bottom() - rect.height).max(bounds.top);

    PreviewRect {
        left: rect.left.clamp(bounds.left, max_left),
        top: rect.top.clamp(bounds.top, max_top),
        width: rect.width,
        height: rect.height,
    }
}

fn intersect_rect(a: PreviewRect, b: PreviewRect) -> Option<PreviewRect> {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());

    if right <= left || bottom <= top {
        return None;
    }

    Some(PreviewRect {
        left,
        top,
        width: right - left,
        height: bottom - top,
    })
}

fn inset_rect(rect: PreviewRect, amount: f64) -> PreviewRect {
    PreviewRect {
        left: rect.left + amount,
        top: rect.top + amount,
        width: (rect.width - amount * 2.0).max(1.0),
        height: (rect.height - amount * 2.0).max(1.0),
    }
}

/// 返回剪贴板窗口内容区的屏幕几何，用于映射 WebView DOM rect 到预览 overlay 坐标。
fn clipboard_window_rect(app: &AppHandle) -> Option<PreviewClipboardWindowRect> {
    let window = app.get_webview_window(CLIPBOARD_WINDOW_LABEL)?;
    let pos = window.inner_position().ok()?;
    let size = window.inner_size().ok()?;

    Some(PreviewClipboardWindowRect {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
    })
}

impl PreviewRect {
    fn right(self) -> f64 {
        self.left + self.width
    }

    fn bottom(self) -> f64 {
        self.top + self.height
    }

    fn center_x(self) -> f64 {
        self.left + self.width / 2.0
    }

    fn center_y(self) -> f64 {
        self.top + self.height / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn overlay() -> PreviewRect {
        PreviewRect {
            left: 0.0,
            top: 0.0,
            width: 1200.0,
            height: 800.0,
        }
    }

    #[test]
    fn places_panel_on_right_when_space_exists() {
        let source = PreviewRect {
            left: 240.0,
            top: 200.0,
            width: 120.0,
            height: 40.0,
        };
        let (panel, placement) = resolve_panel_rect(source, overlay());

        assert!(matches!(placement, PreviewPlacement::Right));
        assert!(panel.left > source.right());
    }

    #[test]
    fn places_panel_on_left_when_right_side_is_tight() {
        let source = PreviewRect {
            left: 980.0,
            top: 200.0,
            width: 120.0,
            height: 40.0,
        };
        let (panel, placement) = resolve_panel_rect(source, overlay());

        assert!(matches!(placement, PreviewPlacement::Left));
        assert!(panel.right() < source.left);
    }

    #[test]
    fn clamps_panel_inside_overlay_margin() {
        let source = PreviewRect {
            left: 580.0,
            top: 740.0,
            width: 80.0,
            height: 40.0,
        };
        let (panel, _) = resolve_panel_rect(source, overlay());

        assert!(panel.left >= PREVIEW_PANEL_MARGIN);
        assert!(panel.top >= PREVIEW_PANEL_MARGIN);
        assert!(panel.right() <= overlay().right() - PREVIEW_PANEL_MARGIN);
        assert!(panel.bottom() <= overlay().bottom() - PREVIEW_PANEL_MARGIN);
    }

    #[test]
    fn windows_viewport_contains_the_panel_and_anchor_on_fractional_dpi() {
        let screen = PreviewRect {
            left: 0.0,
            top: 0.0,
            width: 1536.0,
            height: 864.0,
        };
        for (x, y) in [(0.0, 0.0), (416.5, 360.25), (1190.25, 810.0)] {
            let source = PreviewRect {
                left: x,
                top: y,
                width: 320.0,
                height: 48.0,
            };
            let (panel, _) = resolve_panel_rect(source, screen);
            let viewport = preview_viewport(source, panel, screen, 1.25);
            assert!(viewport.width < screen.width && viewport.height < screen.height);
            assert!(viewport.left >= 0.0 && viewport.top >= 0.0);
            assert!(viewport.right() <= screen.width && viewport.bottom() <= screen.height);
            for rect in [source, panel] {
                assert!(viewport.left <= rect.left && viewport.top <= rect.top);
                assert!(viewport.right() >= rect.right() && viewport.bottom() >= rect.bottom());
            }
            for edge in [
                viewport.left,
                viewport.top,
                viewport.right(),
                viewport.bottom(),
            ] {
                assert!((edge * 1.25 - (edge * 1.25).round()).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn maps_anchor_from_clipboard_window_to_overlay_local_rect() {
        let work_area = PhysicalRect {
            position: PhysicalPosition::new(100, 50),
            size: PhysicalSize::new(2400, 1600),
        };
        let clipboard = PreviewClipboardWindowRect {
            x: 300,
            y: 250,
            width: 800,
            height: 600,
        };
        let anchor = PreviewAnchorRect {
            left: 20.0,
            pointer_y: None,
            top: 30.0,
            width: 100.0,
            height: 40.0,
        };
        let source = resolve_source_rect(
            &anchor,
            2.0,
            &work_area,
            Some(&clipboard),
            PreviewRect {
                left: 0.0,
                top: 0.0,
                width: 1200.0,
                height: 800.0,
            },
        );

        assert_eq!(source.left, 120.0);
        assert_eq!(source.top, 130.0);
        assert_eq!(source.width, 100.0);
        assert_eq!(source.height, 40.0);
    }

    #[test]
    fn keeps_source_rect_on_clipboard_card_when_card_touches_main_edge() {
        let work_area = PhysicalRect {
            position: PhysicalPosition::new(100, 50),
            size: PhysicalSize::new(2400, 1600),
        };
        let clipboard = PreviewClipboardWindowRect {
            x: 300,
            y: 250,
            width: 800,
            height: 600,
        };
        let anchor = PreviewAnchorRect {
            left: -8.0,
            pointer_y: None,
            top: 40.0,
            width: 120.0,
            height: 80.0,
        };
        let source = resolve_source_rect(
            &anchor,
            2.0,
            &work_area,
            Some(&clipboard),
            PreviewRect {
                left: 0.0,
                top: 0.0,
                width: 1200.0,
                height: 800.0,
            },
        );

        assert_eq!(source.left, 92.0);
        assert_eq!(source.width, 120.0);
    }

    #[test]
    fn follows_pointer_y_inside_clipboard_card() {
        let work_area = PhysicalRect {
            position: PhysicalPosition::new(100, 50),
            size: PhysicalSize::new(2400, 1600),
        };
        let clipboard = PreviewClipboardWindowRect {
            x: 300,
            y: 250,
            width: 800,
            height: 600,
        };
        let anchor = PreviewAnchorRect {
            left: 20.0,
            pointer_y: Some(92.0),
            top: 40.0,
            width: 120.0,
            height: 100.0,
        };
        let source = resolve_source_rect(
            &anchor,
            2.0,
            &work_area,
            Some(&clipboard),
            PreviewRect {
                left: 0.0,
                top: 0.0,
                width: 1200.0,
                height: 800.0,
            },
        );

        assert_eq!(source.left, 120.0);
        assert_eq!(source.top, 191.5);
        assert_eq!(source.width, 120.0);
        assert_eq!(source.height, PREVIEW_POINTER_ANCHOR_SIZE);
    }
}
