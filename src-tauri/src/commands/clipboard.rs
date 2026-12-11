//! 剪贴板相关命令：手动重新读取、解析图片路径。供前端按需触发。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::clipboard::{
    add_app_from_path, build_item_with_settings, delete_unreferenced_apps, detect_frontmost,
    materialize_source, persist_and_notify, refresh_running_apps, sanitize_css_color, AppIconStore,
    AppsRegistry, ClipboardReader, FileIconStore, ImageStore, WritebackGuard,
};
use crate::core::{AppError, Result};
use crate::db::items::{
    clear_items, find_item_by_id, find_item_for_list_by_id, increment_item_use_count,
};
use crate::db::models::{
    ClipboardAction, ClipboardApp, ClipboardGroup, ClipboardItem, ClipboardItemPage,
    ClipboardItemQuery, ClipboardKind, ClipboardListEntry, ClipboardSubKind, FileEntry, Platform,
};
use crate::db::DatabaseState;
use crate::settings::SettingsStore;
use crate::window::{self, CLIPBOARD_WINDOW_LABEL};

/// 与前端 `src/constants/events.ts` 的 `TAURI_EVENT.CLIPBOARD_UPDATED` 一一对应。
use crate::clipboard::CLIPBOARD_UPDATED_EVENT;

/// 与前端 `src/constants/events.ts` 的 `TAURI_EVENT.CLIPBOARD_GROUPS_UPDATED` 一一对应。
const CLIPBOARD_GROUPS_UPDATED_EVENT: &str = "clipboard-groups://updated";

const DEFAULT_CLIPBOARD_GROUP_ICON: &str = "i-lets-icons:folder";
const MAX_GROUP_NAME_CHARS: usize = 32;
const MAX_GROUP_ICON_BYTES: usize = 256 * 1024;

/// `read_clipboard` 的返回：入库后的记录 + 是否命中去重（前端据此决定提示/滚动行为）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadClipboardResult {
    pub item: ClipboardItem,
    pub deduplicated: bool,
    /// 剪贴板为空 / 无可识别内容时为 `false`，此时 `item` 为 `None`。
    pub captured: bool,
}

/// 新建或更新自定义剪贴板分组的输入。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardGroupInput {
    pub name: String,
    pub icon: String,
    #[serde(default)]
    pub is_hidden: bool,
    pub retention_days: Option<u32>,
}

/// 批量保存自定义分组排序和主界面显隐状态的输入。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardGroupLayoutInput {
    pub order: Vec<String>,
    pub visible_ids: Vec<String>,
}

/// 手动读取当前剪贴板并入库（「重新读取」按钮）。
///
/// 复用监听管线：read_all → build_item（含图片落盘）→ persist_and_notify（去重入库 + emit）。
/// 与 OS 监听走同一条入库路径，语义一致；emit 同样触发前端列表刷新。
///
/// `ClipboardReader` 持有的 `ClipboardContext` 是 `!Send`，故读取与转换全部在
/// await 之前的同步块内完成并 drop，之后才进入异步入库——保证命令 future 满足 `Send`。
#[tauri::command]
pub async fn read_clipboard(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    app_icon_store: State<'_, AppIconStore>,
    registry: State<'_, AppsRegistry>,
) -> Result<Option<ReadClipboardResult>> {
    // 先在同步段抓前台应用 + 读取剪贴板。
    // 注意：手动「重新读取」时前台应用就是 EcoPaste 自己，不像 OS 监听场景能拿到原应用——
    // 这里仍保留探测：若用户在外部应用复制后立刻命令式触发，多少能捕获到正确来源；
    // 命中我们自己也无害（apps 表只是多记一条「EcoPaste」）。
    let (item_opt, source) = {
        let source = detect_frontmost();
        let reader = ClipboardReader::new()?;
        let settings = app.state::<SettingsStore>().snapshot();
        let payload = reader.read_with_capture(
            &settings.clipboard.capture,
            settings.clipboard.content.copy_plain,
        )?;
        let item = match payload {
            Some(payload) => build_item_with_settings(
                &store,
                &payload,
                &settings.clipboard.capture,
                &settings.clipboard.sensitive,
                settings.clipboard.content.copy_plain,
            )?,
            None => None,
        };
        (item, source)
        // reader 在此 drop，!Send 句柄不跨下方 await。
    };

    let Some(mut item) = item_opt else {
        return Ok(None);
    };

    let source_app = source.map(|src| materialize_source(&app_icon_store, Some(&registry), src));
    if let Some(src) = &source_app {
        item.source_app_id = Some(src.id.clone());
    }

    let pool = db.pool().await;
    let result = persist_and_notify(&app, &pool, &item, source_app.as_ref()).await?;
    Ok(Some(ReadClipboardResult {
        item,
        deduplicated: result.deduplicated,
        captured: true,
    }))
}

/// 把入库的图片文件名解析为磁盘绝对路径，供前端预览取图。
/// `thumbnail = true` 取缩略图，否则取原图。
///
/// 缩略图按需生成：不存在时在 `spawn_blocking` 里从原图解码 + 缩放 + 编码后落盘，再返回路径。
/// 解码/编码是 CPU 阻塞活，放到阻塞线程池避免占用 async worker；且「返回时文件已确保存在」，
/// 前端拿到路径即可安全 `convertFileSrc` 加载，不会撞到半成品文件。
///
/// `file_name` 来自前端（即记录的 `content`），是唯一的外部输入，需防路径穿越：
/// 仅允许「单层、纯 `<hash>.png` 形态」的文件名，含分隔符 / `..` / 子目录一律拒绝。
#[tauri::command]
pub async fn get_clipboard_image_path(
    store: State<'_, ImageStore>,
    file_name: String,
    thumbnail: bool,
) -> Result<String> {
    validate_image_file_name(&file_name)?;

    let path = if thumbnail {
        let store = store.inner().clone();
        tauri::async_runtime::spawn_blocking(move || store.ensure_thumbnail(&file_name))
            .await
            .map_err(|err| AppError::Clipboard(format!("thumbnail task join failed: {err}")))??
    } else {
        store.origin_path(&file_name)
    };

    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::Clipboard("image path is not valid utf-8".to_owned()))
}

/// 把 `clipboard_apps.icon_file`（形如 `<hash>.png`）解析为磁盘绝对路径，
/// 供前端用 `convertFileSrc` 渲染。文件名复用图片同款防穿越校验。
#[tauri::command]
pub async fn get_clipboard_app_icon_path(
    store: State<'_, AppIconStore>,
    file_name: String,
) -> Result<String> {
    validate_image_file_name(&file_name)?;
    store
        .icon_path(&file_name)
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::Clipboard("app icon path is not valid utf-8".to_owned()))
}

/// 将图片历史记录另存为本地 PNG 文件。
///
/// 保存对话框优先打开用户配置的目录，路径不可用时使用系统下载目录。
#[tauri::command]
pub async fn save_clipboard_image_to_file(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    id: String,
) -> Result<Option<String>> {
    static SAVE_DIALOG: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_only_dialog) = SAVE_DIALOG.try_lock() else {
        return Ok(None);
    };

    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    if item.kind != ClipboardKind::Image {
        return Err(AppError::Clipboard(
            "selected item is not an image".to_owned(),
        ));
    }

    validate_image_file_name(&item.content)?;

    let source = store.origin_path(&item.content);
    if !source.is_file() {
        return Err(AppError::Clipboard("image file does not exist".to_owned()));
    }

    let _auto_hide_guard = window::suspend_clipboard_window_auto_hide();
    let mut dialog = app
        .dialog()
        .file()
        .add_filter("PNG", &["png"])
        .set_can_create_directories(true)
        .set_file_name(default_saved_image_file_name(&item))
        .set_title(crate::i18n::clipboard_menu::label(
            crate::i18n::current_language(&app),
            crate::i18n::clipboard_menu::Key::SaveImage,
        ));

    let settings = app.state::<SettingsStore>().snapshot();
    let directory = resolve_image_save_directory(
        &settings.clipboard.content.image_save_directory,
        || match app.path().download_dir() {
            Ok(download_dir) => Some(download_dir),
            Err(err) => {
                log::warn!("resolve download directory for image save failed: {err}");
                None
            }
        },
    );
    if let Some(directory) = directory {
        dialog = dialog.set_directory(directory);
    }

    #[cfg(target_os = "windows")]
    let dialog = {
        let owner = window::get_window(&app, CLIPBOARD_WINDOW_LABEL)?;
        // The history panel normally leaves the foreground with the external program.
        // Give the modal an active owner and let its native controls receive Enter and Esc.
        if let Err(err) = window::set_clipboard_window_editing(&app, true) {
            if let Err(reset) = window::set_clipboard_window_editing(&app, false) {
                log::warn!("reset clipboard window after failed save dialog preparation: {reset}");
            }
            return Err(err);
        }
        dialog.set_parent(&owner)
    };

    let (choose, selection) = tokio::sync::oneshot::channel();
    dialog.save_file(move |path| {
        let _ = choose.send(path);
    });
    let selected = selection.await;
    #[cfg(target_os = "windows")]
    if let Err(err) = window::set_clipboard_window_editing(&app, false) {
        log::warn!("restore clipboard window after image save dialog failed: {err}");
    }
    let Some(target_path) =
        selected.map_err(|err| AppError::Clipboard(format!("save image dialog failed: {err}")))?
    else {
        return Ok(None);
    };

    let target = target_path
        .into_path()
        .map_err(|err| AppError::Clipboard(format!("save path is invalid: {err}")))?;
    let source_for_copy = source.clone();
    let target_for_copy = target.clone();

    tauri::async_runtime::spawn_blocking(move || std::fs::copy(source_for_copy, target_for_copy))
        .await
        .map_err(|err| AppError::Clipboard(format!("save image task join failed: {err}")))?
        .map_err(|err| AppError::Clipboard(format!("save image failed: {err}")))?;

    target
        .to_str()
        .map(str::to_owned)
        .map(Some)
        .ok_or_else(|| AppError::Clipboard("save path is not valid utf-8".to_owned()))
}

/// `get_file_icon_path` 的返回：icon 绝对路径 + 文件当前是否存在于磁盘。
/// 前端据 `exists = false` 给已删除的文件显示弱化样式 / 提示。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileIconResult {
    /// icon 文件磁盘绝对路径；抽取失败 / 路径已删除且未缓存时为 `None`。
    pub icon_path: Option<String>,
    /// 当前路径是否仍存在于磁盘。
    pub exists: bool,
}

/// 偏好页来源应用列表项：在 DB 模型基础上补齐前端可直接渲染的 icon 绝对路径。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardAppView {
    pub filter_id: Option<String>,
    pub id: String,
    pub name: String,
    pub icon_file: Option<String>,
    pub icon_path: Option<String>,
    pub platform: Platform,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const PREVIEW_FILE_ENTRY_LIMIT: usize = 64;

/// 预览窗口专用 payload：只暴露 Content Viewer 渲染所需的归一化字段。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPreviewPayload {
    pub id: String,
    pub kind: ClipboardKind,
    pub sub_kind: Option<ClipboardSubKind>,
    pub updated_at: DateTime<Utc>,
    /// 预览窗口展示用纯文本。HTML / RTF 条目返回 `search_text`，不返回富文本源。
    pub text: Option<String>,
    pub image_path: Option<String>,
    pub image_width: Option<i64>,
    pub image_height: Option<i64>,
    pub size: Option<i64>,
    pub is_sensitive: bool,
    pub image_exists: bool,
    pub files: Vec<ClipboardPreviewFileEntry>,
    pub total_files: usize,
}

/// 预览窗口里的单个文件条目，比列表卡片保留更多文件并带上 size。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardPreviewFileEntry {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub is_image: bool,
    pub exists: bool,
    pub size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
}

/// 获取文件类型 icon 的磁盘绝对路径，供前端 FilesCard 渲染。
///
/// 懒加载：缓存 miss 时，若路径存在则抽取 icon 并缓存；路径已删除则 `iconPath = None`（前端显示弱化态）。
/// `file_types` 来自 `clipboard_items.file_types`（如 "d,f,f"），`index` 为路径在列表中的索引（0-based）。
#[tauri::command]
pub async fn get_file_icon_path(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    file_icon_store: State<'_, FileIconStore>,
    path: String,
    file_types: Option<String>,
    index: usize,
) -> Result<FileIconResult> {
    let pool = db.pool().await;
    let (icon_path, exists) = resolve_file_icon_path(
        &app,
        &pool,
        &file_icon_store,
        &path,
        file_types.as_deref(),
        index,
    )
    .await?;

    Ok(FileIconResult { icon_path, exists })
}

/// 读取单条剪贴板记录的完整预览 payload。
///
/// 列表查询会裁剪 text content；预览必须走完整记录，再按 Content Viewer 的三类视图归一化。
#[tauri::command]
pub async fn get_clipboard_preview_payload(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    image_store: State<'_, ImageStore>,
    file_icon_store: State<'_, FileIconStore>,
    item_id: String,
) -> Result<Option<ClipboardPreviewPayload>> {
    let pool = db.pool().await;
    let Some(item) = find_item_by_id(&pool, &item_id).await? else {
        return Ok(None);
    };

    let redact_sensitive = app
        .state::<SettingsStore>()
        .snapshot()
        .clipboard
        .sensitive
        .redact_secrets;
    let payload = build_clipboard_preview_payload(
        &app,
        &pool,
        &image_store,
        &file_icon_store,
        item,
        redact_sensitive,
    )
    .await?;
    Ok(Some(payload))
}

/// 播放一次复制成功提示音，用于偏好设置页试听。
#[tauri::command]
pub async fn play_copy_sound() {
    crate::clipboard::play_copy_sound();
}

/// 把指定历史记录写回系统剪贴板（不触发模拟粘贴）。
/// `plain = true` 强制纯文本，剥离 HTML/RTF。
///
/// `ClipboardContext` 是 `!Send`，写回逻辑在 `clipboard::write_to_clipboard` 内同步完成，
/// 之后无 await，命令 future 仍满足 `Send`。
#[tauri::command]
pub async fn write_to_clipboard(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    guard: State<'_, Arc<WritebackGuard>>,
    id: String,
    plain: bool,
) -> Result<()> {
    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let settings = app.state::<SettingsStore>().snapshot();
    let write_plain =
        should_write_plain_for_copy(plain, item.kind, settings.clipboard.content.copy_plain);
    let hide_after_copy = settings.clipboard.content.copy_then_hide_window;

    let formats = crate::db::formats::find_item_formats_for(&pool, &item).await?;
    crate::clipboard::write_item_to_clipboard(
        &store,
        guard.inner().as_ref(),
        &item,
        write_plain,
        &formats,
        crate::i18n::current_language(&app),
    )?;
    mark_item_reused_if_enabled(&app, &pool, &id, item.kind).await?;

    // 应用内复制成功（S01）：系统剪贴板写入成功即计数。
    if settings.clipboard.stats.enabled {
        crate::db::metrics::record_metric_best_effort(
            &pool,
            crate::db::metrics::METRIC_IN_APP_COPY,
            item.source_app_id.as_deref(),
            1,
            0,
        )
        .await;
    }

    if should_hide_after_copy(hide_after_copy, window::is_clipboard_window_pinned()) {
        if let Err(err) = window::hide_window(&app, CLIPBOARD_WINDOW_LABEL) {
            log::warn!("hide clipboard window after copy failed: {err:?}");
        }
    }

    Ok(())
}

/// 写回历史记录，核对动作发起时的前台目标，再派发系统粘贴。
#[tauri::command]
pub async fn paste_clipboard_item(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    guard: State<'_, Arc<WritebackGuard>>,
    id: String,
    plain: bool,
) -> Result<()> {
    // 同一次按键可能被前端多处触发；没有互斥时每次调用都会注入一次 Ctrl+V，内容被粘贴多份。
    let Ok(_in_flight) = crate::keystroke::PASTE_IN_FLIGHT.try_lock() else {
        log::warn!("paste clipboard item ignored: another paste is in flight");

        return Ok(());
    };

    let target = window::HistoryPasteTarget::capture(&app);
    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let settings = app.state::<SettingsStore>().snapshot();
    let write_plain = should_write_plain_for_paste(
        plain,
        item.kind,
        settings.clipboard.content.paste_plain,
        settings.clipboard.content.paste_files_as_path,
    );

    let formats = crate::db::formats::find_item_formats_for(&pool, &item).await?;
    crate::clipboard::write_item_to_clipboard(
        &store,
        guard.inner().as_ref(),
        &item,
        write_plain,
        &formats,
        crate::i18n::current_language(&app),
    )?;
    paste_to_history_target(
        &app,
        target,
        #[cfg(target_os = "linux")]
        crate::gnome_wayland::last_write_generation(),
    )
    .await?;

    if let Err(err) = mark_item_reused_if_enabled(&app, &pool, &id, item.kind).await {
        log::warn!("update usage after history paste failed: {err}");
    }

    // 粘贴触发成功（S01）：按键注入调用成功即计数，不宣称目标应用已接收。
    if settings.clipboard.stats.enabled {
        crate::db::metrics::record_metric_best_effort(
            &pool,
            crate::db::metrics::METRIC_PASTE,
            item.source_app_id.as_deref(),
            1,
            0,
        )
        .await;
    }

    Ok(())
}

/// 将已写回的内容发给动作开始时记录的应用，按平台处理面板交接。
pub(super) async fn paste_to_history_target(
    app: &AppHandle,
    target: Option<window::HistoryPasteTarget>,
    #[cfg(target_os = "linux")] write_generation: Option<u32>,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    if !crate::keystroke::history_paste_permitted() {
        return Err(history_paste_error(
            app,
            crate::i18n::keys::CommandKey::PastePermissionMissing,
        ));
    }

    let failure = crate::i18n::keys::CommandKey::PasteTargetUnavailable;
    #[cfg(target_os = "linux")]
    let failure = if crate::gnome_wayland::is_wayland() {
        crate::i18n::keys::CommandKey::GnomeWaylandManualPasteRequired
    } else {
        failure
    };
    let target = target.ok_or_else(|| history_paste_error(app, failure))?;
    let auto_hide_guard = window::suspend_clipboard_window_auto_hide();
    let outcome = target
        .paste(
            app,
            #[cfg(target_os = "linux")]
            write_generation,
        )
        .await;
    if let Err(err) = outcome {
        log::warn!("history paste dispatch failed: {err}");
        return Err(history_paste_error(app, failure));
    }

    #[cfg(target_os = "macos")]
    if window::is_clipboard_window_pinned() {
        // 将焦点留给目标窗口一拍，再让固定面板恢复键盘操作。
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        if let Err(err) = window::macos::make_clipboard_panel_key(app) {
            log::warn!("restore clipboard panel key after paste failed: {err}");
        }
    } else if let Err(err) = window::hide_window(app, CLIPBOARD_WINDOW_LABEL) {
        log::warn!("hide clipboard window after paste failed: {err}");
    }
    drop(auto_hide_guard);

    Ok(())
}

fn history_paste_error(app: &AppHandle, key: crate::i18n::keys::CommandKey) -> AppError {
    AppError::Clipboard(
        crate::i18n::commands::label(crate::i18n::current_language(app), key).to_owned(),
    )
}

/// 「按格式粘贴颜色」：把颜色条目解析为 RGB 后按 HEX / RGB / CMYK 格式写回剪贴板。
#[tauri::command]
pub async fn write_color_to_clipboard(
    db: State<'_, DatabaseState>,
    guard: State<'_, Arc<WritebackGuard>>,
    id: String,
    format: String,
) -> Result<()> {
    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let source = item.summary.as_deref().unwrap_or(&item.content);
    let color = crate::clipboard::parse_color(source)
        .map_err(|err| AppError::Clipboard(format!("无法解析颜色值：{err}")))?;
    let text = color.format(crate::clipboard::ColorFormat::parse(&format)?);

    crate::clipboard::write_raw_text(guard.inner().as_ref(), &text)
}

/// 「运行指令」：执行 Windows 系统指令条目（白名单二次校验，隐藏控制台窗口）。
#[cfg(target_os = "windows")]
#[tauri::command]
pub async fn run_clipboard_command(db: State<'_, DatabaseState>, id: String) -> Result<()> {
    use std::os::windows::process::CommandExt;

    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let command = item.content.trim();
    if item.sub_kind != Some(ClipboardSubKind::Command)
        || !crate::clipboard::is_whitelisted_command(command)
    {
        return Err(AppError::Clipboard("指令不在可运行白名单内".to_owned()));
    }

    std::process::Command::new("cmd")
        .args(["/C", command])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    Ok(())
}

/// 计算复制写回是否强制走纯文本；默认复制纯文本只作用于文本记录。
fn should_write_plain_for_copy(force_plain: bool, kind: ClipboardKind, copy_plain: bool) -> bool {
    force_plain || kind == ClipboardKind::Text && copy_plain
}

/// 「选中文本 → 复制」：把卡片内选中的一段纯文本写回系统剪贴板。
/// 不入库、不计复用；登记回环抑制避免监听把选中文本再次捕获。
#[tauri::command]
pub async fn write_text_to_clipboard(
    guard: State<'_, Arc<WritebackGuard>>,
    text: String,
) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }

    crate::clipboard::write_raw_text(guard.inner().as_ref(), &text)
}

/// 百度 OCR 配置状态：凭据是否已配置（keyring 内敏感值不外露）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduOcrConfigView {
    pub configured: bool,
}

/// 智谱 OCR 配置状态：API Key 是否已配置（keyring 内敏感值不外露）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZhipuOcrConfigView {
    pub configured: bool,
}

/// 读取百度 OCR 配置状态。
#[tauri::command]
pub async fn get_baidu_ocr_config() -> Result<BaiduOcrConfigView> {
    Ok(BaiduOcrConfigView {
        configured: crate::clipboard::ocr::is_configured(),
    })
}

/// 保存百度 OCR 凭据；空串字段保留旧值（与 S3 配置的合并语义一致）。
#[tauri::command]
pub async fn set_baidu_ocr_config(api_key: String, secret_key: String) -> Result<()> {
    crate::clipboard::ocr::save_credentials(&api_key, &secret_key)
}

/// 测试百度 OCR 凭据（换取 access_token 即视为成功）。
/// 传入非空 Key 时验证传入值（保存前测试），否则验证已存凭据。
#[tauri::command]
pub async fn test_baidu_ocr_connection(
    api_key: Option<String>,
    secret_key: Option<String>,
) -> Result<()> {
    let (api_key, secret_key) = match (api_key, secret_key) {
        (Some(api_key), Some(secret_key))
            if !api_key.trim().is_empty() && !secret_key.trim().is_empty() =>
        {
            (api_key, secret_key)
        }
        _ => {
            let stored = crate::clipboard::ocr::load_credentials();
            (stored.api_key, stored.secret_key)
        }
    };

    if api_key.trim().is_empty() || secret_key.trim().is_empty() {
        return Err(AppError::Clipboard(
            "请先填写 API Key 与 Secret Key".to_owned(),
        ));
    }

    crate::clipboard::ocr::fetch_token(&api_key, &secret_key).await?;
    Ok(())
}

/// 清空百度 OCR 凭据（断开云端识别）。
#[tauri::command]
pub async fn clear_baidu_ocr_config() -> Result<()> {
    crate::clipboard::ocr::clear_credentials()
}

/// 读取智谱 OCR 配置状态（敏感值不回显）。
#[tauri::command]
pub async fn get_zhipu_ocr_config() -> Result<ZhipuOcrConfigView> {
    Ok(ZhipuOcrConfigView {
        configured: crate::clipboard::ocr::zhipu::is_configured(),
    })
}

/// 保存智谱 OCR API Key；空串视为清空。
#[tauri::command]
pub async fn set_zhipu_ocr_config(api_key: String) -> Result<()> {
    crate::clipboard::ocr::zhipu::save_credentials(&api_key)
}

/// 测试智谱 API Key：传入非空时验证传入值（保存前测试），否则验证已存凭据。
#[tauri::command]
pub async fn test_zhipu_ocr_connection(api_key: Option<String>) -> Result<()> {
    let key = match api_key {
        Some(key) if !key.trim().is_empty() => key,
        _ => crate::clipboard::ocr::zhipu::load_credentials().api_key,
    };

    crate::clipboard::ocr::zhipu::test_connection(&key).await
}

/// 清空智谱 OCR 凭据（断开云端识别）。
#[tauri::command]
pub async fn clear_zhipu_ocr_config() -> Result<()> {
    crate::clipboard::ocr::zhipu::clear_credentials()
}

/// 「选中文本 → 粘贴」：写回选中的一段纯文本并触发系统级粘贴。
/// 窗口隐藏与粘贴时序复用 [`paste_clipboard_item`] 的结论，见其注释。
#[tauri::command]
pub async fn paste_text(
    app: AppHandle,
    guard: State<'_, Arc<WritebackGuard>>,
    text: String,
) -> Result<()> {
    let trimmed = text.trim().to_owned();
    if trimmed.is_empty() {
        return Ok(());
    }

    let Ok(_in_flight) = crate::keystroke::PASTE_IN_FLIGHT.try_lock() else {
        log::debug!("selected text paste ignored: another paste is in flight");
        return Ok(());
    };

    let target = window::HistoryPasteTarget::capture(&app);
    crate::clipboard::write_raw_text(guard.inner().as_ref(), &trimmed)?;

    paste_to_history_target(
        &app,
        target,
        #[cfg(target_os = "linux")]
        crate::gnome_wayland::last_write_generation(),
    )
    .await
}

/// 计算粘贴写回是否强制走纯文本；文本去格式与文件路径粘贴分别由各自设置控制。
fn should_write_plain_for_paste(
    force_plain: bool,
    kind: ClipboardKind,
    paste_plain: bool,
    paste_files_as_path: bool,
) -> bool {
    force_plain
        || kind == ClipboardKind::Text && paste_plain
        || kind == ClipboardKind::Files && paste_files_as_path
}

/// 按设置决定是否把复制 / 粘贴历史记录计为一次复用。
async fn mark_item_reused_if_enabled(
    app: &AppHandle,
    pool: &SqlitePool,
    id: &str,
    kind: ClipboardKind,
) -> Result<()> {
    let settings = app.state::<SettingsStore>().snapshot();
    if !settings.clipboard.content.update_on_reuse {
        return Ok(());
    }

    increment_item_use_count(pool, id).await?;
    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        serde_json::json!({
            "id": id,
            "kind": kind,
            "deduplicated": true,
        }),
    ) {
        log::warn!("emit {CLIPBOARD_UPDATED_EVENT} after item reuse failed: {err}");
    }

    Ok(())
}

/// Pinning keeps the history window available for repeated copies.
fn should_hide_after_copy(hide_after_copy: bool, pinned: bool) -> bool {
    hide_after_copy && !pinned
}

/// 列表查询命令（薄封装）：参数缺省时走 Rust 端默认（limit=20, offset=0, updatedAtDesc）；
/// `keyword` 非空时由 `query_items` 内部自动委派 FTS5。
/// 返回 [`ClipboardItemPage`]：顶页项 + 同过滤下的总数 + `hasMore`，
/// 供前端一次 IPC 同时拿到「列表 / Footer 总数 / 是否还有下一页」。
/// 顺带把 `source_app_icon_file` 解析为绝对路径写到 `source_app_icon_path`，
/// 前端无需再拉 `get_clipboard_app_icon_path`。
#[tauri::command]
pub async fn list_clipboard_items(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    image_store: State<'_, ImageStore>,
    app_icon_store: State<'_, AppIconStore>,
    file_icon_store: State<'_, FileIconStore>,
    query: Option<ClipboardItemQuery>,
    anchor_id: Option<String>,
) -> Result<ClipboardItemPage> {
    let pool = db.pool().await;
    let q = query.unwrap_or_default();
    let anchored_page = match anchor_id {
        Some(id) => crate::db::items::query_items_around_anchor(&pool, &q, &id).await?,
        None => None,
    };
    let (mut items, total, anchor) = match anchored_page {
        Some((items, total, anchor)) => (items, total, Some(anchor)),
        None => {
            let (items, total) = crate::db::items::query_items_page(&pool, &q).await?;
            (items, total, None)
        }
    };
    let now = Local::now();
    let settings = app.state::<SettingsStore>().snapshot();
    let file_entry_limit = settings.clipboard.display.file_entry_limit();
    let redact_sensitive = settings.clipboard.sensitive.redact_secrets;
    for item in &mut items {
        attach_image_thumbnail_path(&image_store, item).await?;
        attach_source_app_icon_path(&app_icon_store, item);
        attach_file_entries(&app, &pool, &file_icon_store, item, file_entry_limit).await?;
        attach_color_preview(item);
        attach_display_created_at(item, &now);
        redact_sensitive_list_item(item, redact_sensitive);
        item.available_actions = compute_available_actions(item);
    }

    let mut entries: Vec<ClipboardListEntry> = items
        .into_iter()
        .map(|item| ClipboardListEntry {
            item,
            match_snippet: None,
        })
        .collect();
    attach_match_snippets(&pool, &mut entries, q.keyword.as_deref(), redact_sensitive).await?;

    let offset = anchor.as_ref().map_or(q.offset, |anchor| anchor.offset);
    let has_more = offset + (entries.len() as i64) < total;
    Ok(ClipboardItemPage {
        list: entries,
        total,
        has_more,
        anchor,
    })
}

/// 命中片段半径（字符）：首个命中位置前后各取这么多字符的上下文窗口。
const SNIPPET_RADIUS_CHARS: usize = 40;

/// 为关键词命中的文本条目生成有限命中片段（P04）：列表载荷刻意裁掉正文，
/// 这里只为当前页（≤ 分页大小）文本条目按 id 补取全文，取首个命中位置
/// 前后的窗口返回。拼音 / 备注命中（正文无字面命中）与敏感条目不生成。
async fn attach_match_snippets(
    pool: &sqlx::SqlitePool,
    entries: &mut [ClipboardListEntry],
    keyword: Option<&str>,
    redact_sensitive: bool,
) -> Result<()> {
    let Some(keyword) = keyword.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };

    let ids: Vec<String> = entries
        .iter()
        .filter(|entry| {
            entry.item.kind == ClipboardKind::Text && !(entry.item.is_sensitive && redact_sensitive)
        })
        .map(|entry| entry.item.id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }

    let mut select = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT id, content FROM clipboard_items WHERE id IN (",
    );
    let mut separated = select.separated(", ");
    for id in &ids {
        separated.push_bind(id);
    }
    select.push(")");
    let rows: Vec<(String, String)> = select
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    let contents: std::collections::HashMap<String, &str> = rows
        .iter()
        .map(|(id, content)| (id.clone(), content.as_str()))
        .collect();

    for entry in entries.iter_mut() {
        if entry.item.kind != ClipboardKind::Text {
            continue;
        }
        let Some(content) = contents.get(entry.item.id.as_str()) else {
            continue;
        };
        entry.match_snippet = build_match_snippet(content, keyword);
    }

    Ok(())
}

/// 取首个命中（大小写不敏感）前后各 [`SNIPPET_RADIUS_CHARS`] 字符的窗口；
/// 首尾截断处加省略号。正文无字面命中返回 `None`。
fn build_match_snippet(content: &str, keyword: &str) -> Option<String> {
    let haystack = content.to_lowercase();
    let needle = keyword.to_lowercase();
    let hit = haystack.find(&needle)?;
    let hit_end = hit + needle.len();

    let chars: Vec<(usize, char)> = content.char_indices().collect();
    let total = chars.len();
    let hit_char_start = chars.iter().position(|(byte, _)| *byte >= hit)?;
    let hit_char_end = chars
        .iter()
        .position(|(byte, _)| *byte >= hit_end)
        .unwrap_or(total);

    let start = hit_char_start.saturating_sub(SNIPPET_RADIUS_CHARS);
    let end = (hit_char_end + SNIPPET_RADIUS_CHARS).min(total);

    let mut snippet: String = chars[start..end].iter().map(|(_, ch)| *ch).collect();
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < total {
        snippet.push('…');
    }

    Some(snippet)
}

/// 单条查询命令：监听到 `clipboard://updated` 后前端按 id 拉单条，
/// 避免事件驱动刷新时整页 refetch。不存在返回 `None`，前端按需降级。
///
/// 这里故意走列表视图（text 类型 content 置空）保持与列表查询同款裁剪；
/// 需要完整 content 的写回/预览走各自专用命令。
#[tauri::command]
pub async fn get_clipboard_item(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    image_store: State<'_, ImageStore>,
    app_icon_store: State<'_, AppIconStore>,
    file_icon_store: State<'_, FileIconStore>,
    id: String,
) -> Result<Option<ClipboardItem>> {
    let pool = db.pool().await;
    let mut item = find_item_for_list_by_id(&pool, &id).await?;
    if let Some(item) = item.as_mut() {
        let settings = app.state::<SettingsStore>().snapshot();
        let file_entry_limit = settings.clipboard.display.file_entry_limit();
        let redact_sensitive = settings.clipboard.sensitive.redact_secrets;
        attach_image_thumbnail_path(&image_store, item).await?;
        attach_source_app_icon_path(&app_icon_store, item);
        attach_file_entries(&app, &pool, &file_icon_store, item, file_entry_limit).await?;
        attach_color_preview(item);
        attach_display_created_at(item, &Local::now());
        redact_sensitive_list_item(item, redact_sensitive);
        item.available_actions = compute_available_actions(item);
    }
    Ok(item)
}

/// 为 image 条目补齐缩略图绝对路径，前端可直接渲染。
/// 历史脏数据（非 `<hash>.png`）或缩略图生成失败时降级为 `None`，不影响列表返回。
async fn attach_image_thumbnail_path(store: &ImageStore, item: &mut ClipboardItem) -> Result<()> {
    if item.kind != ClipboardKind::Image {
        return Ok(());
    }

    if validate_image_file_name(&item.content).is_err() {
        item.image_thumbnail_path = None;
        return Ok(());
    }

    let file_name = item.content.clone();
    let thumb_path = store.thumbnail_path(&file_name);
    let thumb_exists = thumb_path.exists();

    let immediate_path = if thumb_exists {
        thumb_path
    } else {
        store.origin_path(&file_name)
    };

    item.image_thumbnail_path = immediate_path.to_str().map(str::to_owned);

    // 缩略图不存在时后台异步预热，避免把大图缩放阻塞在列表/单条查询的返回路径上。
    if !thumb_exists {
        let store = store.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(err) = store.ensure_thumbnail(&file_name) {
                log::warn!("ensure image thumbnail failed for {:?}: {err}", file_name);
            }
        });
    }

    Ok(())
}

/// 把 `clipboard_apps.icon_file` 解析为磁盘绝对路径写回 [`ClipboardItem::source_app_icon_path`]，
/// utf-8 转换失败时直接置 `None`（前端可降级到首字母占位）。
fn attach_source_app_icon_path(store: &AppIconStore, item: &mut ClipboardItem) {
    item.source_app_icon_path = item
        .source_app_icon_file
        .as_deref()
        .and_then(|name| store.icon_path(name).to_str().map(str::to_owned));
}

/// 把来源应用 DB 模型转换为偏好页列表可直接渲染的视图模型。
fn build_clipboard_app_view(store: &AppIconStore, app: ClipboardApp) -> ClipboardAppView {
    let icon_path = app
        .icon_file
        .as_deref()
        .and_then(|name| store.icon_path(name).to_str().map(str::to_owned));

    ClipboardAppView {
        filter_id: crate::db::apps::packaged_filter_id(&app.id),
        id: app.id,
        name: app.name,
        icon_file: app.icon_file,
        icon_path,
        platform: app.platform,
        created_at: app.created_at,
        updated_at: app.updated_at,
    }
}

/// 仅当 `sub_kind = Color` 时，把 `summary`（或 `content` 兜底）规范化为可信 CSS 颜色串
/// 写入 `color_preview`，前端无需再自行校验即可塞 `style.background`。
fn attach_color_preview(item: &mut ClipboardItem) {
    if item.sub_kind != Some(ClipboardSubKind::Color) {
        return;
    }

    let source = item.summary.as_deref().unwrap_or(&item.content);
    item.color_preview = sanitize_css_color(source).or_else(|| {
        crate::clipboard::parse_color(source)
            .ok()
            .map(|rgb| rgb.to_rgb_string())
    });
}

/// 按当前设置对敏感文本列表项返回脱敏摘要，避免前端列表暴露完整凭据。
fn redact_sensitive_list_item(item: &mut ClipboardItem, redact_sensitive: bool) {
    if !redact_sensitive || !item.is_sensitive {
        return;
    }

    match item.kind {
        // 文本类：遮罩摘要（列表正文本就以 summary 渲染）。
        ClipboardKind::Text => {
            if let Some(summary) = item.summary.as_mut() {
                *summary = mask_sensitive_text(summary);
            }
            item.color_preview = None;
        }
        // 图片类：遮罩 OCR 摘要（searchText 直接渲染在卡片上）。
        ClipboardKind::Image => {
            if let Some(search_text) = item.search_text.as_mut() {
                *search_text = mask_sensitive_text(search_text);
            }
        }
        // 文件类列表不展示敏感正文，无需处理。
        ClipboardKind::Files => {}
    }
}

/// 生成敏感文本遮罩：每行保留头尾少量字符，中间以星号替换。
pub(crate) fn mask_sensitive_text(text: &str) -> String {
    text.split('\n')
        .map(mask_sensitive_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// 遮罩单行敏感文本；短文本全量替换，长文本保留前后 4 个字符。
fn mask_sensitive_line(line: &str) -> String {
    const VISIBLE_EDGE_CHARS: usize = 4;
    const MAX_MASK_CHARS: usize = 8;

    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    if len == 0 {
        return String::new();
    }
    if len <= VISIBLE_EDGE_CHARS * 2 {
        return "*".repeat(len);
    }

    let head = chars[..VISIBLE_EDGE_CHARS].iter().collect::<String>();
    let tail = chars[len - VISIBLE_EDGE_CHARS..].iter().collect::<String>();
    let mask_len = (len - VISIBLE_EDGE_CHARS * 2).min(MAX_MASK_CHARS);

    [head, "*".repeat(mask_len), tail].concat()
}

/// 返回预览 payload 的文本子类型；脱敏展示时敏感内容强制按纯文本展示。
fn preview_sub_kind(item: &ClipboardItem, redact_sensitive: bool) -> Option<ClipboardSubKind> {
    if redact_sensitive && item.is_sensitive && item.kind == ClipboardKind::Text {
        return None;
    }

    item.sub_kind
}

/// 返回预览窗口展示用文本；HTML / RTF 使用 OS 提供的纯文本表示，避免前端渲染富文本源。
fn preview_text(item: &ClipboardItem, redact_sensitive: bool) -> String {
    let source = match item.sub_kind {
        Some(ClipboardSubKind::Html | ClipboardSubKind::Rtf) => {
            item.search_text.as_deref().unwrap_or(&item.content)
        }
        _ => &item.content,
    };

    if redact_sensitive && item.is_sensitive {
        return mask_sensitive_text(source);
    }

    source.to_owned()
}

/// 把 `created_at`（UTC）按本地时区做三档展示格式化：
/// 今天 → `HH:mm:ss`，今年内 → `MM-DD HH:mm`，跨年 → `YYYY-MM-DD HH:mm`。
/// `now` 由调用方在批处理外取一次，避免列表内逐条 syscall。
fn attach_display_created_at(item: &mut ClipboardItem, now: &chrono::DateTime<Local>) {
    let local = item.created_at.with_timezone(&Local);
    let today = now.date_naive() == local.date_naive();
    let same_year = now.year() == local.year();

    item.display_created_at = if today {
        local.format("%H:%M").to_string()
    } else if same_year {
        local.format("%m-%d %H:%M").to_string()
    } else {
        local.format("%Y-%m-%d %H:%M").to_string()
    };
}

/// 按 `kind` / `sub_kind` 计算右键菜单可用动作，按建议展示顺序返回。
/// 前端只负责把每个动作映射成 `MenuItemOptions`（文案 + 快捷键），
/// 不再自行判定「能否打开链接 / 是否文件可揭示」等业务规则。
fn compute_available_actions(item: &ClipboardItem) -> Vec<ClipboardAction> {
    let mut actions = Vec::with_capacity(10);

    actions.push(ClipboardAction::Paste);

    match item.kind {
        ClipboardKind::Text => actions.push(ClipboardAction::PasteAsPlainText),
        ClipboardKind::Files => actions.push(ClipboardAction::PasteAsPath),
        ClipboardKind::Image => {}
    }

    actions.push(ClipboardAction::Copy);
    if item.kind == ClipboardKind::Image {
        actions.push(ClipboardAction::SaveImage);
    }

    match item.sub_kind {
        Some(ClipboardSubKind::Url) => {
            actions.push(ClipboardAction::OpenLink);
            actions.push(ClipboardAction::CleanLink);
        }
        Some(ClipboardSubKind::Email) => actions.push(ClipboardAction::SendEmail),
        Some(ClipboardSubKind::Color) => {
            actions.push(ClipboardAction::PasteColorHex);
            actions.push(ClipboardAction::PasteColorRgb);
            actions.push(ClipboardAction::PasteColorCmyk);
        }
        #[cfg(target_os = "windows")]
        Some(ClipboardSubKind::Command) => actions.push(ClipboardAction::RunCommand),
        _ => {}
    }

    let can_reveal =
        item.kind == ClipboardKind::Files || item.sub_kind == Some(ClipboardSubKind::Path);
    if can_reveal {
        #[cfg(target_os = "macos")]
        actions.push(ClipboardAction::RevealInFinder);
        #[cfg(target_os = "windows")]
        actions.push(ClipboardAction::RevealInExplorer);
    }

    if item.kind == ClipboardKind::Text {
        actions.push(ClipboardAction::EditContent);
    }
    actions.push(ClipboardAction::ToggleFavorite);
    actions.push(ClipboardAction::TogglePinned);
    actions.push(ClipboardAction::EditNote);
    actions.push(ClipboardAction::EditExpiry);
    actions.push(ClipboardAction::Delete);

    actions
}

/// 生成图片另存为对话框默认文件名。
fn default_saved_image_file_name(item: &ClipboardItem) -> String {
    let local = item.created_at.with_timezone(&Local);

    format!("EcoPasteSuper-image-{}.png", local.format("%Y%m%d-%H%M%S"))
}

/// 配置可随备份迁移，使用时验证目录，失效后让用户继续选择保存位置。
fn resolve_image_save_directory(
    configured: &str,
    download_dir: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    let directory = Path::new(configured);
    if directory.is_absolute() && directory.is_dir() {
        return Some(directory.to_path_buf());
    }

    download_dir()
}

/// 为 files 条目按设置组装前若干项 [`FileEntry`]：
/// 路径 / 文件名 / 目录标记 / 图片标记 / icon 绝对路径，前端直接渲染。
/// 非 files 条目或无路径时保持 `file_entries = None`。
async fn attach_file_entries(
    app: &AppHandle,
    pool: &SqlitePool,
    store: &FileIconStore,
    item: &mut ClipboardItem,
    limit: usize,
) -> Result<()> {
    if item.kind != ClipboardKind::Files {
        return Ok(());
    }

    let paths: Vec<&str> = item
        .content
        .split('\n')
        .filter(|p| !p.is_empty())
        .take(limit)
        .collect();
    if paths.is_empty() {
        return Ok(());
    }

    let types: Vec<&str> = item
        .file_types
        .as_deref()
        .unwrap_or("")
        .split(',')
        .collect();

    let mut entries = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let (icon_path, exists) =
            resolve_file_icon_path(app, pool, store, path, item.file_types.as_deref(), index)
                .await?;
        let is_dir = types.get(index).copied() == Some("d");
        let name = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| (*path).to_owned());
        let is_image = !is_dir && is_image_path(path);

        entries.push(FileEntry {
            path: (*path).to_owned(),
            name,
            is_dir,
            is_image,
            exists,
            icon_path,
        });
    }

    item.file_entries = Some(entries);
    item.files_preview_kind = Some(match item.file_entries.as_deref() {
        Some([only]) if only.is_image && only.exists => {
            crate::db::models::FilesPreviewKind::ImagePreview
        }
        _ => crate::db::models::FilesPreviewKind::List,
    });
    Ok(())
}

/// 将完整 `ClipboardItem` 转为预览窗口的轻量数据模型。
async fn build_clipboard_preview_payload(
    app: &AppHandle,
    pool: &SqlitePool,
    image_store: &ImageStore,
    file_icon_store: &FileIconStore,
    item: ClipboardItem,
    redact_sensitive: bool,
) -> Result<ClipboardPreviewPayload> {
    let mut text = None;
    let mut image_path = None;
    let mut image_exists = false;
    let mut files = Vec::new();
    let mut total_files = 0;

    match item.kind {
        ClipboardKind::Text => {
            text = Some(preview_text(&item, redact_sensitive));
        }
        ClipboardKind::Image => {
            validate_image_file_name(&item.content)?;
            let path = image_store.origin_path(&item.content);
            image_exists = path.exists();
            image_path = Some(path_to_string(&path, "image path")?);
        }
        ClipboardKind::Files => {
            total_files = count_file_paths(&item.content);
            files = build_preview_file_entries(app, pool, file_icon_store, &item).await?;
        }
    }
    let preview_sub_kind = preview_sub_kind(&item, redact_sensitive);

    Ok(ClipboardPreviewPayload {
        id: item.id,
        kind: item.kind,
        sub_kind: preview_sub_kind,
        updated_at: item.updated_at,
        text,
        image_path,
        image_width: item.width,
        image_height: item.height,
        size: item.size,
        is_sensitive: item.is_sensitive,
        image_exists,
        files,
        total_files,
    })
}

/// 解析 files 类型记录中的路径列表，最多返回前 64 项以控制 IPC 与 icon 抽取成本。
async fn build_preview_file_entries(
    app: &AppHandle,
    pool: &SqlitePool,
    store: &FileIconStore,
    item: &ClipboardItem,
) -> Result<Vec<ClipboardPreviewFileEntry>> {
    let paths: Vec<&str> = item
        .content
        .split('\n')
        .filter(|path| !path.is_empty())
        .take(PREVIEW_FILE_ENTRY_LIMIT)
        .collect();

    let mut entries = Vec::with_capacity(paths.len());
    for (index, path) in paths.iter().enumerate() {
        let (icon_path, exists) =
            resolve_file_icon_path(app, pool, store, path, item.file_types.as_deref(), index)
                .await?;
        let path_obj = Path::new(path);
        let is_dir = resolve_preview_file_is_dir(path_obj, item.file_types.as_deref(), index);
        let is_image = !is_dir && is_image_path(path);
        let size = resolve_preview_file_size(path_obj, is_dir);
        let name = path_obj
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| (*path).to_owned());

        entries.push(ClipboardPreviewFileEntry {
            path: (*path).to_owned(),
            name,
            is_dir,
            is_image,
            exists,
            size,
            icon_path,
        });
    }

    Ok(entries)
}

/// 统计 files payload 中的有效路径数量。
fn count_file_paths(content: &str) -> usize {
    content.split('\n').filter(|path| !path.is_empty()).count()
}

/// 解析文件是否为目录：存在时信任实时 metadata，缺失时回退到入库时保存的 file_types。
fn resolve_preview_file_is_dir(path: &Path, file_types: Option<&str>, index: usize) -> bool {
    if let Ok(metadata) = path.metadata() {
        return metadata.is_dir();
    }

    file_types
        .and_then(|types| types.split(',').nth(index))
        .map(|file_type| file_type == "d")
        .unwrap_or(false)
}

/// 解析普通文件大小；目录或缺失路径不显示 size。
fn resolve_preview_file_size(path: &Path, is_dir: bool) -> Option<i64> {
    if is_dir {
        return None;
    }

    path.metadata().ok().map(|metadata| metadata.len() as i64)
}

/// 将本地路径转为 UTF-8 字符串，失败时返回面向用户的 clipboard 错误。
fn path_to_string(path: &Path, label: &str) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::Clipboard(format!("{label} is not valid utf-8")))
}

/// 与前端 `utils/is.ts` 的 `isImage` 同义：按扩展名（大小写不敏感）判断常见图片格式。
fn is_image_path(path: &str) -> bool {
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };

    matches!(
        ext.to_ascii_lowercase().as_str(),
        "jpg"
            | "jpeg"
            | "png"
            | "webp"
            | "avif"
            | "gif"
            | "svg"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "heic"
            | "apng"
    )
}

/// 解析文件 icon 路径：优先命中缓存，未命中时在路径存在的前提下抽取并落盘缓存。
/// 返回 `(icon_path, exists)`，其中 `icon_path` 可能为 `None`（抽取失败或已删除且无缓存）。
async fn resolve_file_icon_path(
    _app: &AppHandle,
    pool: &SqlitePool,
    file_icon_store: &FileIconStore,
    path: &str,
    file_types: Option<&str>,
    index: usize,
) -> Result<(Option<String>, bool)> {
    let path_obj = Path::new(path);
    let exists = path_obj.exists();
    let platform = Platform::current();

    let is_directory = file_types
        .and_then(|types| types.split(',').nth(index))
        .map(|t| t == "d");

    let cache_key = if is_directory == Some(true) {
        crate::clipboard::DIR_CACHE_KEY.to_string()
    } else {
        // 路径存在时实时判断（覆盖入库后类型变化的情况）；已删除时按扩展名推断。
        crate::clipboard::get_icon_cache_key(path_obj)
    };

    // DB 命中后还要确认 icon 文件仍在磁盘上：用户清缓存 / 手动删 file-icons 目录后，
    // 表里的 <hash>.png 映射就成了死引用，落到前端 convertFileSrc 会 404。缺了就当 miss 重抽。
    if let Some(icon_file) = crate::db::file_icons::get_icon(pool, &cache_key, platform).await? {
        let icon_path = file_icon_store.icon_path(&icon_file);
        if icon_path.exists() {
            return Ok((icon_path.to_str().map(str::to_owned), exists));
        }
    }

    if !exists {
        return Ok((None, false));
    }

    let path_for_extract = path_obj.to_path_buf();
    // Linux resolves the GTK icon theme on the UI thread.
    #[cfg(target_os = "linux")]
    let png_bytes = {
        let (send, receive) = tokio::sync::oneshot::channel();
        _app.run_on_main_thread(move || {
            let _ = send.send(crate::clipboard::icon_png(&path_for_extract, None));
        })
        .map_err(anyhow::Error::from)?;
        receive.await.map_err(anyhow::Error::from)?
    };
    #[cfg(not(target_os = "linux"))]
    let png_bytes = tauri::async_runtime::spawn_blocking(move || {
        crate::clipboard::icon_png(&path_for_extract, None)
    })
    .await
    .map_err(|err| AppError::Clipboard(format!("icon extract task join failed: {err}")))?;

    let Some(png) = png_bytes else {
        return Ok((None, exists));
    };

    let icon_file = file_icon_store.store(&png)?;
    crate::db::file_icons::upsert_icon(pool, &cache_key, platform, &icon_file).await?;

    let icon_path = file_icon_store.icon_path(&icon_file);
    Ok((icon_path.to_str().map(str::to_owned), exists))
}

/// 按 id 列表批量取来源应用——前端渲染卡片时一次性补齐图标/名称。
#[tauri::command]
pub async fn list_clipboard_apps(
    db: State<'_, DatabaseState>,
    ids: Vec<String>,
) -> Result<Vec<crate::db::models::ClipboardApp>> {
    let pool = db.pool().await;
    crate::db::apps::list_apps_by_ids(&pool, &ids).await
}

/// 列出可过滤应用：DB 已知应用加上本次运行中枚举到的临时应用。
#[tauri::command]
pub async fn list_all_apps(
    app_icon_store: State<'_, AppIconStore>,
    db: State<'_, DatabaseState>,
    registry: State<'_, AppsRegistry>,
    group_package_versions: Option<bool>,
) -> Result<Vec<ClipboardAppView>> {
    let pool = db.pool().await;
    let running_apps = refresh_running_apps(registry.inner().clone()).await?;
    let known_apps = crate::db::apps::list_all_apps(&pool).await?;
    let mut apps = merge_clipboard_apps(known_apps, running_apps);
    if group_package_versions == Some(true) {
        apps = group_apps_for_history_filter(apps);
    }

    sort_clipboard_apps(&mut apps);
    Ok(apps
        .into_iter()
        .map(|app| build_clipboard_app_view(&app_icon_store, app))
        .collect())
}

/// 从用户手动选择的应用路径写入来源应用注册表。
#[tauri::command]
pub async fn add_clipboard_app_from_path(
    app_icon_store: State<'_, AppIconStore>,
    registry: State<'_, AppsRegistry>,
    path: String,
) -> Result<ClipboardAppView> {
    let app = add_app_from_path(registry.inner().clone(), path).await?;

    Ok(build_clipboard_app_view(&app_icon_store, app))
}

/// 删除未被历史记录引用的来源应用，通常用于从忽略列表移除手动/默认物化应用。
#[tauri::command]
pub async fn delete_unreferenced_clipboard_apps(
    registry: State<'_, AppsRegistry>,
    ids: Vec<String>,
) -> Result<Vec<String>> {
    delete_unreferenced_apps(registry.inner().clone(), ids).await
}

/// 合并 DB 已知应用与运行中临时应用，同 id 时保留 DB 行。
fn merge_clipboard_apps(
    known_apps: Vec<ClipboardApp>,
    running_apps: Vec<ClipboardApp>,
) -> Vec<ClipboardApp> {
    let mut merged = HashMap::with_capacity(known_apps.len() + running_apps.len());

    for app in running_apps {
        merged.insert(app.id.clone(), app);
    }
    for mut app in known_apps {
        if app.icon_file.is_none() {
            app.icon_file = merged
                .get(&app.id)
                .and_then(|running| running.icon_file.clone());
        }
        merged.insert(app.id.clone(), app);
    }

    merged.into_values().collect()
}

/// 历史筛选按包系列和包内程序归并。优先使用最近记录的名称，缺图标时沿用旧版图标。
fn group_apps_for_history_filter(mut apps: Vec<ClipboardApp>) -> Vec<ClipboardApp> {
    apps.sort_unstable_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    let mut grouped = HashMap::<String, ClipboardApp>::with_capacity(apps.len());
    for mut app in apps {
        if app.platform == Platform::Windows {
            if let Some(filter_id) = crate::db::apps::packaged_filter_id(&app.id) {
                app.id = filter_id;
            }
        }
        match grouped.entry(app.id.clone()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(app);
            }
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if entry.get().icon_file.is_none() {
                    entry.get_mut().icon_file = app.icon_file;
                }
            }
        }
    }
    grouped.into_values().collect()
}

/// 按名称和 id 稳定排序来源应用列表。
fn sort_clipboard_apps(apps: &mut [ClipboardApp]) {
    apps.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
}

/// 归一化分组名称，保证持久化前去除首尾空白并限制长度。
fn normalize_group_name(name: &str) -> Result<String> {
    let normalized = name.trim();
    if normalized.is_empty() {
        return Err(AppError::Clipboard("分组名称不能为空".to_owned()));
    }

    if normalized.chars().count() > MAX_GROUP_NAME_CHARS {
        return Err(AppError::Clipboard("分组名称不能超过 32 个字符".to_owned()));
    }

    Ok(normalized.to_owned())
}

/// 归一化分组图标；空值回退到默认预设图标，自定义 SVG 做基础校验。
fn normalize_group_icon(icon: &str) -> Result<String> {
    let normalized = icon.trim();
    if normalized.is_empty() {
        return Ok(DEFAULT_CLIPBOARD_GROUP_ICON.to_owned());
    }

    if normalized.len() > MAX_GROUP_ICON_BYTES {
        return Err(AppError::Clipboard("SVG 图标不能超过 256 KB".to_owned()));
    }

    if normalized.starts_with("<svg") {
        normalize_group_svg(normalized)?;
    }

    Ok(normalized.to_owned())
}

/// 校验自定义 SVG 图标的基础形态。
fn normalize_group_svg(icon: &str) -> Result<()> {
    let normalized = icon.trim_start();
    if !normalized.starts_with("<svg") {
        return Err(AppError::Clipboard("请选择有效的 SVG 图标".to_owned()));
    }

    let lower = normalized.to_ascii_lowercase();
    if lower.contains("<script") || lower.contains("<foreignobject") {
        return Err(AppError::Clipboard(
            "SVG 图标不能包含脚本或 foreignObject".to_owned(),
        ));
    }

    Ok(())
}

/// 广播自定义分组变更，打开的前端窗口据此刷新分组列表。
fn emit_clipboard_groups_updated(app: &AppHandle) {
    if let Err(err) = app.emit(CLIPBOARD_GROUPS_UPDATED_EVENT, ()) {
        log::warn!("emit clipboard groups updated failed: {err}");
    }
}

/// 列出全部分组（薄封装），供前端构建分组 tab 栏。
/// 按 `sort_order` 升序，同序按 `created_at` 兜底。
#[tauri::command]
pub async fn list_clipboard_groups(db: State<'_, DatabaseState>) -> Result<Vec<ClipboardGroup>> {
    let pool = db.pool().await;
    crate::db::groups::list_groups(&pool).await
}

/// 新建自定义剪贴板分组。
#[tauri::command]
pub async fn create_clipboard_group(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: ClipboardGroupInput,
) -> Result<ClipboardGroup> {
    let pool = db.pool().await;
    let name = normalize_group_name(&input.name)?;
    let icon = normalize_group_icon(&input.icon)?;
    let now = Utc::now();
    let group = ClipboardGroup {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        icon,
        is_hidden: input.is_hidden,
        retention_days: input.retention_days,
        sort_order: crate::db::groups::next_group_sort_order(&pool).await?,
        created_at: now,
        updated_at: now,
    };

    crate::db::groups::insert_group(&pool, &group).await?;
    emit_clipboard_groups_updated(&app);

    Ok(group)
}

/// 更新自定义剪贴板分组名称、图标和显示状态。
#[tauri::command]
pub async fn update_clipboard_group(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
    input: ClipboardGroupInput,
) -> Result<()> {
    let pool = db.pool().await;
    let name = normalize_group_name(&input.name)?;
    let icon = normalize_group_icon(&input.icon)?;

    crate::db::groups::update_group(
        &pool,
        &id,
        &name,
        &icon,
        input.is_hidden,
        input.retention_days,
    )
    .await?;
    emit_clipboard_groups_updated(&app);

    Ok(())
}

/// 批量更新自定义剪贴板分组排序和显示状态。
#[tauri::command]
pub async fn update_clipboard_groups_layout(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: ClipboardGroupLayoutInput,
) -> Result<()> {
    let pool = db.pool().await;

    crate::db::groups::update_group_layout(&pool, &input.order, &input.visible_ids).await?;
    emit_clipboard_groups_updated(&app);

    Ok(())
}

/// 删除自定义剪贴板分组。
#[tauri::command]
pub async fn delete_clipboard_group(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<()> {
    let pool = db.pool().await;

    crate::db::groups::delete_group(&pool, &id).await?;
    emit_clipboard_groups_updated(&app);

    Ok(())
}

/// 读取用户通过 Tauri dialog 选择的 SVG 文件内容，供前端作为自定义分组图标保存。
#[tauri::command]
pub async fn import_clipboard_group_svg(path: String) -> Result<String> {
    let path = Path::new(&path);
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension != "svg" {
        return Err(AppError::Clipboard("请选择 SVG 文件".to_owned()));
    }

    let bytes = std::fs::read(path)
        .map_err(|err| AppError::Clipboard(format!("无法读取 SVG 文件：{err}")))?;
    if bytes.len() > MAX_GROUP_ICON_BYTES {
        return Err(AppError::Clipboard("SVG 文件不能超过 256 KB".to_owned()));
    }

    let icon = String::from_utf8(bytes)
        .map_err(|_| AppError::Clipboard("SVG 文件必须是 UTF-8 文本".to_owned()))?;
    normalize_group_svg(&icon)?;

    Ok(icon)
}

/// 翻转收藏状态（薄封装）。前端在调用前/后做乐观更新；这里不返回新状态，
/// 失败时前端按需回滚 / 重拉单条。
#[tauri::command]
pub async fn toggle_clipboard_item_favorite(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<bool> {
    let pool = db.pool().await;
    let favorite = crate::db::items::toggle_item_favorite(&pool, &id).await?;
    if favorite {
        crate::device_transfer::queue(&app, crate::device_transfer::Trigger::Favorite, [id]);
    }
    Ok(favorite)
}

/// 翻转置顶状态（薄封装）。不更新 `updated_at`，避免污染最近使用排序。
#[tauri::command]
pub async fn toggle_clipboard_item_pinned(
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<bool> {
    let pool = db.pool().await;
    crate::db::items::toggle_item_pinned(&pool, &id).await
}

/// 删除单条记录（薄封装）。若删的是图片记录，连带删除其落盘文件（原图 + 缩略图）。
/// 行已删成功，删文件失败仅记日志、不回滚——残留文件最坏占用磁盘，不影响功能。
#[tauri::command]
pub async fn delete_clipboard_item(
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    id: String,
) -> Result<Option<String>> {
    let pool = db.pool().await;

    crate::db::recycle::delete_with_undo(&pool, &store, &id).await
}

/// 批量删除记录（多选）。目标来源：显式 ID 集合，或「全选筛选结果」的选择会话
/// （可带少量排除）。保护条件写进最终 DELETE（后端按设置二次校验），逐批事务
/// 提交；中途失败返回部分成功与剩余集合，前端以剩余 ID 重试且不重复已成功批次。
/// 图片记录连带删除落盘文件，删文件失败仅记日志。不广播事件，前端按结果刷新。
#[tauri::command]
pub async fn delete_clipboard_items(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    input: crate::db::operations::BatchOperationInput,
) -> Result<crate::db::operations::BatchOperationResult> {
    let settings = app
        .state::<crate::settings::SettingsStore>()
        .snapshot()
        .clipboard
        .content;
    let guard = crate::db::items::BatchDeleteGuard {
        allow_delete_favorites: settings.delete_favorite_items,
        allow_delete_pinned: settings.delete_pinned_items,
    };

    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    let ids = crate::db::operations::resolve_operation_ids(&pool, &data_root, &input).await?;
    // 显式 ID 与选择会话删除都登记逐条墓碑（选择集合是冻结快照，不适合谓词重放）。
    let session_id = input.selection_session_id.as_deref();
    crate::db::operations::delete_recoverably(&pool, &store, &ids, &guard, session_id).await
}

/// 创建「全选筛选结果」的选择会话：完整集合冻结在后端（有界），前端只取
/// 会话标识与计数（N07）；`query_version` 由前端生成并回显，用于丢弃过期响应（N06）。
#[tauri::command]
pub async fn prepare_clipboard_selection(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    query: ClipboardItemQuery,
    query_version: String,
) -> Result<crate::db::operations::SelectionSnapshot> {
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    crate::db::operations::create_selection_session(&pool, &data_root, &query, &query_version).await
}

/// 批量设置收藏 / 取消收藏（多选）。目标来源与删除一致（显式 ID 或选择会话），
/// 后端内部分批执行。元数据变更不刷新 `updated_at`，返回受影响行数。
#[tauri::command]
pub async fn set_clipboard_items_favorite(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: crate::db::operations::BatchOperationInput,
    favorite: bool,
) -> Result<u64> {
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    let ids = crate::db::operations::resolve_operation_ids(&pool, &data_root, &input).await?;

    let mut affected = 0;
    for chunk in ids.chunks(crate::db::operations::OPERATION_BATCH_SIZE) {
        let changed = crate::db::items::set_items_favorite(&pool, chunk, favorite).await?;
        affected += changed.len() as u64;
        if favorite {
            crate::device_transfer::queue(&app, crate::device_transfer::Trigger::Favorite, changed);
        }
    }
    Ok(affected)
}

/// 批量移动分组（多选）；`group_id = None` 表示移出分组。目标来源与删除一致
/// （显式 ID 或选择会话），后端内部分批执行。返回受影响行数。
#[tauri::command]
pub async fn set_clipboard_items_group(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: crate::db::operations::BatchOperationInput,
    group_id: Option<String>,
) -> Result<u64> {
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    if let Some(group_id) = group_id.as_deref() {
        let exists = crate::db::groups::list_groups(&pool)
            .await?
            .iter()
            .any(|group| group.id == group_id);
        if !exists {
            return Err(AppError::Clipboard("分组不存在".to_owned()));
        }
    }

    let ids = crate::db::operations::resolve_operation_ids(&pool, &data_root, &input).await?;

    let mut affected = 0;
    for chunk in ids.chunks(crate::db::operations::OPERATION_BATCH_SIZE) {
        affected += crate::db::items::set_items_group(&pool, chunk, group_id.as_deref()).await?;
    }
    Ok(affected)
}

/// 清空全部历史记录，并删除对应图片资源。完成后广播列表刷新事件。
#[tauri::command]
pub async fn clear_clipboard_items(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    delete_favorites: bool,
    delete_pinned: bool,
) -> Result<u64> {
    let pool = db.pool().await;
    let outcome = clear_items(&pool, delete_favorites, delete_pinned).await?;

    // 彻底清空连回收站一并清空（敏感清除绕过恢复,F04）。
    if let Err(err) = crate::db::recycle::purge_recycle(&pool, &store).await {
        log::warn!("purge recycle bin after clear failed: {err}");
    }

    for file_name in &outcome.image_files {
        if let Err(err) = store.remove(file_name) {
            log::warn!("remove cleared image {file_name} failed: {err}");
        }
    }

    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        serde_json::json!({
            "cleanup": outcome.removed,
        }),
    ) {
        log::warn!("emit {CLIPBOARD_UPDATED_EVENT} after clear failed: {err}");
    }

    Ok(outcome.removed)
}

/// 更新备注（薄封装）。`note = None` 或空串清空备注；空串归一化为 None，
/// 保证「无备注」在库里只有一种表示（NULL），避免后续筛选/展示判别两套逻辑。
///
/// 备注更新结果：归一化后的备注串（去前后空白；纯空白返回 `None`）+ 是否触发 auto-favorite。
/// 前端用 `note` 直接回填本地镜像，避免「输入 `   ` 时前端镜像非空但 DB 为 NULL」的漂移。
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateNoteResult {
    pub note: Option<String>,
    pub auto_favorited: bool,
}

/// 写入备注；`note` 由 Rust 统一 trim + 空串归一化为 NULL。
/// auto-favorite：写入非空备注时，若 `settings.clipboard.content.autoFavorite` 开启，
/// 顺带把 `is_favorite` 置为 true（已收藏的无变化；清空备注不触发）。
#[tauri::command]
pub async fn update_clipboard_item_note(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
    note: Option<String>,
) -> Result<UpdateNoteResult> {
    let pool = db.pool().await;
    let normalized = note.as_deref().and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });
    crate::db::items::update_item_note(&pool, &id, normalized).await?;

    let mut auto_favorited = false;
    if normalized.is_some() {
        let auto_favorite = app
            .try_state::<crate::settings::SettingsStore>()
            .map(|s| s.snapshot().clipboard.content.auto_favorite)
            .unwrap_or(false);
        if auto_favorite {
            if crate::db::items::mark_item_favorite(&pool, &id).await? {
                crate::device_transfer::queue(
                    &app,
                    crate::device_transfer::Trigger::Favorite,
                    [id.clone()],
                );
            }
            auto_favorited = true;
        }
    }
    Ok(UpdateNoteResult {
        note: normalized.map(str::to_owned),
        auto_favorited,
    })
}

/// 更新条目所属分组；分组 id 来自右键菜单的实时分组列表。
#[tauri::command]
pub async fn update_clipboard_item_group(
    db: State<'_, DatabaseState>,
    id: String,
    group_id: String,
) -> Result<()> {
    let pool = db.pool().await;
    let exists = crate::db::groups::list_groups(&pool)
        .await?
        .iter()
        .any(|group| group.id == group_id);
    if !exists {
        return Err(AppError::Clipboard("分组不存在".to_owned()));
    }

    crate::db::items::update_item_group(&pool, &id, Some(&group_id)).await
}

/// 打开条目 URL：按 `id` 取完整 `content`，trim 后用系统默认浏览器/邮件 client 打开。
/// `mailto = true` 时自动补 `mailto:` 前缀，供右键菜单「发送邮件」复用。
/// 仅适用于 text 类条目；files 类调用方应改用 `reveal_clipboard_item`。
#[tauri::command]
pub async fn open_clipboard_item_link(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
    mailto: bool,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;

    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let value = item.content.trim();
    if value.is_empty() {
        return Ok(());
    }

    let url = if mailto {
        format!("mailto:{value}")
    } else if value.starts_with("www.") {
        format!("https://{value}")
    } else {
        value.to_owned()
    };

    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|err| AppError::Clipboard(err.to_string()))
}

/// E06 链接清理视图：原文 + 清理结果（前端预览弹窗直接渲染）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanLinkItemView {
    pub original_url: String,
    pub cleaned_url: String,
    pub removed_params: Vec<String>,
    pub skipped_by_signature: bool,
}

/// 按条目 id 清理链接跟踪参数（E06 菜单入口）：服务端取完整 URL
/// （列表视图的 text 条目 `content` 为空，不能由前端传入），纯字符串处理。
#[tauri::command]
pub async fn clean_clipboard_item_link(
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<CleanLinkItemView> {
    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;
    if item.sub_kind != Some(ClipboardSubKind::Url) {
        return Err(AppError::Clipboard(
            "仅链接类型的记录支持清理跟踪参数".to_owned(),
        ));
    }

    let original_url = item.content.trim().to_owned();
    let result = crate::commands::clean_link_params(crate::commands::CleanLinkInput {
        url: original_url.clone(),
        domain_exceptions: Vec::new(),
        force: false,
    })?;

    Ok(CleanLinkItemView {
        original_url,
        cleaned_url: result.cleaned_url,
        removed_params: result.removed_params,
        skipped_by_signature: result.skipped_by_signature,
    })
}

/// 在系统文件管理器中显示条目对应文件：files 类取第一条路径，text 类（subKind=path）按 trim 后的字面量。
#[tauri::command]
pub async fn reveal_clipboard_item(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;

    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("clipboard item not found: {id}")))?;

    let target = if item.kind == ClipboardKind::Files {
        item.content
            .split('\n')
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_owned()
    } else {
        item.content.trim().to_owned()
    };

    if target.is_empty() {
        return Ok(());
    }

    app.opener()
        .reveal_item_in_dir(&target)
        .map_err(|err| AppError::Clipboard(err.to_string()))
}

/// 校验图片文件名：必须是单层 `<name>.png`，不含路径分隔符 / 父目录引用。
fn validate_image_file_name(file_name: &str) -> Result<()> {
    let invalid = file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || !file_name.ends_with(".png");

    if invalid {
        return Err(AppError::Clipboard(format!(
            "invalid image file name: {file_name:?}"
        )));
    }
    Ok(())
}

/// 收藏手动排序：按前端给出的完整顺序重排 favorite_order（1024 步长，越前越大）。
/// 只更新确实收藏的条目；单事务批量提交，失败整体回滚。
#[tauri::command]
pub async fn update_clipboard_favorite_order(
    db: State<'_, DatabaseState>,
    ordered_ids: Vec<String>,
) -> Result<()> {
    let pool = db.pool().await;
    let mut tx = pool
        .begin()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let total = ordered_ids.len() as i64;
    for (index, id) in ordered_ids.iter().enumerate() {
        let order = (total - index as i64) * 1024;

        sqlx::query(
            "UPDATE clipboard_items SET favorite_order = ? WHERE id = ? AND is_favorite = 1",
        )
        .bind(order)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    }

    tx.commit()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    Ok(())
}

/// 读取编辑需要的完整纯文本。保留换行和空白，且避免把脱敏内容当作原文编辑。
#[tauri::command]
pub async fn get_clipboard_editable_text(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
) -> Result<Option<String>> {
    let pool = db.pool().await;
    let item = find_item_by_id(&pool, &id).await?;
    let Some(item) = item.filter(|item| item.kind == ClipboardKind::Text) else {
        return Ok(None);
    };

    if item.is_sensitive
        && app
            .state::<SettingsStore>()
            .snapshot()
            .clipboard
            .sensitive
            .redact_secrets
    {
        let language = crate::i18n::current_language(&app);
        let key = crate::i18n::keys::CommandKey::EditSensitiveTextHidden;
        return Err(AppError::Clipboard(
            crate::i18n::commands::label(language, key).to_owned(),
        ));
    }

    Ok(Some(preview_text(&item, false)))
}

/// 「编辑内容」：更新条目文本与可选的子类型 / 代码语言，返回更新后的完整条目。
/// `sub_kind` / `code_language` 传 None 表示保持原值；空串归一化为 NULL。
#[tauri::command]
pub async fn update_clipboard_item_content(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    id: String,
    content: String,
    sub_kind: Option<String>,
    code_language: Option<String>,
) -> Result<ClipboardItem> {
    let pool = db.pool().await;

    let next_sub_kind = match sub_kind.as_deref() {
        None => None,
        Some("") => None,
        Some(raw) => Some(
            serde_json::from_value::<ClipboardSubKind>(serde_json::Value::String(raw.to_owned()))
                .map_err(|_| AppError::Clipboard(format!("unknown sub kind: {raw}")))?,
        ),
    };

    let next_language = code_language
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());

    // 子类型切到非 code 时清掉语言标识，避免残留脏数据。
    let next_language = if next_sub_kind != Some(ClipboardSubKind::Code) {
        None
    } else {
        next_language
    };

    let updated = crate::db::items::update_item_content(
        &pool,
        &id,
        &content,
        next_sub_kind,
        next_language.as_deref(),
    )
    .await?;

    if updated {
        if let Some(mut item) = find_item_by_id(&pool, &id).await? {
            // 前端整条替换本地镜像，补齐侧栏和右键菜单动作。
            item.available_actions = compute_available_actions(&item);
            return Ok(item);
        }
    }

    let language = crate::i18n::current_language(&app);
    let key = crate::i18n::keys::CommandKey::EditTextUnavailable;
    Err(AppError::Clipboard(
        crate::i18n::commands::label(language, key).to_owned(),
    ))
}

/// 存储统计大盘：按类型聚合条数与体积。`favorites_only` 限定收藏范围；
/// `range` 由 Rust 解析为本地日历边界（今天/本周/本月）或滚动窗口（最近 N 天）的
/// UTC 左闭右开区间，展示口径与清理口径共用同一解析。
#[tauri::command]
pub async fn get_storage_type_stats(
    db: State<'_, DatabaseState>,
    favorites_only: bool,
    range: crate::db::items::StatsTimeRange,
) -> Result<Vec<crate::db::items::TypeStatRow>> {
    let pool = db.pool().await;
    let window = crate::db::items::resolve_stats_window(&range, chrono::Local::now())?;
    crate::db::items::stats_by_type(&pool, favorites_only, window).await
}

/// 清理预览：按「类型 + 时间范围 + 收藏范围 + 保护策略」创建有限期的预览会话，
/// 候选集合连同指纹冻结在后端；返回会话标识、条数、体积、被保护数与过期时间。
/// 确认执行只凭会话标识，预览之后新增 / 导入的记录不会进入删除集合（N01/N02）。
#[tauri::command]
pub async fn preview_clipboard_cleanup_by_types(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    filter: crate::db::operations::TypeCleanupFilter,
) -> Result<crate::db::operations::CleanupPreview> {
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    crate::db::operations::create_cleanup_session(&pool, &data_root, &filter).await
}

/// 执行确认清理：只处理预览会话冻结的目标；正文 / 分组变化要求重新预览，
/// 不存在与刚受保护的记录跳过。图片资源由后端清理；完成后广播列表刷新。
#[tauri::command]
pub async fn delete_clipboard_items_by_types(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    session_id: String,
) -> Result<crate::db::operations::BatchOperationResult> {
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let pool = db.pool().await;
    let (result, image_files) =
        crate::db::operations::execute_cleanup_session(&pool, &data_root, &session_id).await?;

    for file_name in &image_files {
        if let Err(err) = store.remove(file_name) {
            log::warn!("remove cleared image {file_name} failed: {err}");
        }
    }

    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        serde_json::json!({
            "cleanup": result.succeeded_count,
        }),
    ) {
        log::warn!("emit {CLIPBOARD_UPDATED_EVENT} after type cleanup failed: {err}");
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::items::content_hash;
    use crate::db::models::Platform;
    use chrono::Utc;

    /// URL 条目额外提供「清理链接跟踪参数」（E06），且紧跟「打开链接」之后。
    #[test]
    fn url_items_expose_clean_link_after_open_link() {
        let item = text_item(Some(ClipboardSubKind::Url), false);
        let actions = compute_available_actions(&item);

        let open = actions
            .iter()
            .position(|a| *a == ClipboardAction::OpenLink)
            .expect("open link action");
        let clean = actions
            .iter()
            .position(|a| *a == ClipboardAction::CleanLink)
            .expect("clean link action");
        assert_eq!(clean, open + 1);

        // 非 URL 文本条目不提供清理入口。
        let plain = text_item(None, false);
        assert!(!compute_available_actions(&plain).contains(&ClipboardAction::CleanLink));
    }

    /// P04：命中片段取首个命中前后窗口，截断处带省略号；无字面命中返回 None。
    #[test]
    fn match_snippet_windows_around_first_hit() {
        let content = format!(
            "{}目标关键词在中部{}",
            "前部填充".repeat(30),
            "后部填充".repeat(30)
        );
        let snippet = build_match_snippet(&content, "关键词").unwrap();
        assert!(
            snippet.starts_with('…') && snippet.ends_with('…'),
            "{snippet}"
        );
        assert!(snippet.contains("关键词"));

        // 命中在开头时不加前侧省略号；短文本整体在窗口内也不加尾省略号。
        let head = build_match_snippet("命中开头的内容", "命中").unwrap();
        assert!(!head.starts_with('…') && !head.ends_with('…'));

        // 大小写不敏感。
        assert!(build_match_snippet("Hello WORLD", "world").is_some());
        // 无字面命中（如拼音命中）返回 None。
        assert_eq!(build_match_snippet("南京长江", "nanjing"), None);
        // 多字节字符不切断。
        let cjk = build_match_snippet("中文字符串的中部命中测试", "中部命中").unwrap();
        assert!(cjk.contains("中部命中"));
    }

    #[test]
    fn history_filter_groups_versions_without_merging_a_same_named_portable_app() {
        let old_time = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let new_time = DateTime::from_timestamp(1_700_000_100, 0).unwrap();
        let old = ClipboardApp {
            id: r"C:\WindowsApps\Example.Chat_1.0.0.0_x64__123456789abcd\Chat.exe".to_owned(),
            name: "Chat".to_owned(),
            icon_file: Some("old.png".to_owned()),
            platform: Platform::Windows,
            created_at: old_time,
            updated_at: old_time,
        };
        let current = ClipboardApp {
            id: r"C:\WindowsApps\Example.Chat_2.0.0.0_x64__123456789abcd\Chat.exe".to_owned(),
            icon_file: None,
            updated_at: new_time,
            ..old.clone()
        };
        let portable = ClipboardApp {
            id: r"C:\Tools\Chat.exe".to_owned(),
            ..old.clone()
        };
        let grouped = group_apps_for_history_filter(vec![old, current, portable.clone()]);

        assert_eq!(grouped.len(), 2);
        assert!(grouped.iter().any(|app| app.id == portable.id));
        let packaged = grouped
            .iter()
            .find(|app| app.id == "windows-package:example.chat_123456789abcd/chat.exe")
            .unwrap();
        assert_eq!(packaged.updated_at, new_time);
        assert_eq!(packaged.icon_file.as_deref(), Some("old.png"));
    }

    fn text_item(sub_kind: Option<ClipboardSubKind>, is_sensitive: bool) -> ClipboardItem {
        let content = "<b>secret</b>".to_owned();

        ClipboardItem {
            id: "item".to_owned(),
            kind: ClipboardKind::Text,
            sub_kind,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, &content),
            content,
            search_text: None,
            summary: None,
            file_types: None,
            size: None,
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive,
            platform: Platform::Macos,
            note: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            sync_rev: None,
            expires_at: None,
            source_app_name: None,
            source_app_icon_file: None,
            source_app_icon_path: None,
            image_thumbnail_path: None,
            file_entries: None,
            files_preview_kind: None,
            available_actions: Vec::new(),
            color_preview: None,
            display_created_at: String::new(),
        }
    }

    fn image_item() -> ClipboardItem {
        let content = "abcdef0123.png".to_owned();
        let mut item = text_item(None, false);

        item.kind = ClipboardKind::Image;
        item.content_hash = content_hash(ClipboardKind::Image, &content);
        item.content = content;
        item
    }

    #[test]
    fn copy_only_hides_when_enabled_and_window_is_unpinned() {
        for (setting, pinned, hidden) in [
            (true, true, false),
            (true, false, true),
            (false, true, false),
            (false, false, false),
        ] {
            assert_eq!(should_hide_after_copy(setting, pinned), hidden);
        }
    }

    #[test]
    fn copy_plain_default_only_affects_text_items() {
        assert!(should_write_plain_for_copy(
            false,
            ClipboardKind::Text,
            true
        ));
        assert!(!should_write_plain_for_copy(
            false,
            ClipboardKind::Files,
            true
        ));
        assert!(!should_write_plain_for_copy(
            false,
            ClipboardKind::Image,
            true
        ));
        assert!(!should_write_plain_for_copy(
            false,
            ClipboardKind::Text,
            false
        ));
    }

    #[test]
    fn force_plain_copy_overrides_item_kind() {
        assert!(should_write_plain_for_copy(
            true,
            ClipboardKind::Files,
            false
        ));
        assert!(should_write_plain_for_copy(
            true,
            ClipboardKind::Image,
            false
        ));
    }

    #[test]
    fn paste_plain_defaults_follow_item_kind() {
        assert!(should_write_plain_for_paste(
            false,
            ClipboardKind::Text,
            true,
            false,
        ));
        assert!(should_write_plain_for_paste(
            false,
            ClipboardKind::Files,
            false,
            true,
        ));
        assert!(!should_write_plain_for_paste(
            false,
            ClipboardKind::Files,
            true,
            false,
        ));
        assert!(!should_write_plain_for_paste(
            false,
            ClipboardKind::Image,
            true,
            true,
        ));
    }

    #[test]
    fn force_plain_paste_overrides_item_kind() {
        assert!(should_write_plain_for_paste(
            true,
            ClipboardKind::Image,
            false,
            false,
        ));
    }

    #[test]
    fn mask_sensitive_text_replaces_middle_with_stars() {
        assert_eq!(
            mask_sensitive_text("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890"),
            "sk-a********7890"
        );
    }

    #[test]
    fn mask_sensitive_text_replaces_short_lines_fully() {
        assert_eq!(mask_sensitive_text("secret"), "******");
    }

    #[test]
    fn mask_sensitive_text_masks_each_line() {
        assert_eq!(
            mask_sensitive_text("abcd1234xyz\nshort"),
            "abcd***4xyz\n*****"
        );
    }

    #[test]
    fn redact_sensitive_list_item_masks_summary_when_enabled() {
        let mut item = text_item(None, true);
        item.summary = Some("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890".to_owned());

        redact_sensitive_list_item(&mut item, true);

        assert_eq!(item.summary.as_deref(), Some("sk-a********7890"));
    }

    #[test]
    fn redact_sensitive_list_item_keeps_summary_when_disabled() {
        let mut item = text_item(None, true);
        item.summary = Some("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890".to_owned());

        redact_sensitive_list_item(&mut item, false);

        assert_eq!(
            item.summary.as_deref(),
            Some("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890")
        );
    }

    #[test]
    fn preview_sub_kind_drops_sensitive_text_subtype_when_redacted() {
        let item = text_item(Some(ClipboardSubKind::Html), true);

        assert_eq!(preview_sub_kind(&item, true), None);
    }

    #[test]
    fn preview_sub_kind_keeps_sensitive_text_subtype_when_not_redacted() {
        let item = text_item(Some(ClipboardSubKind::Html), true);

        assert_eq!(preview_sub_kind(&item, false), Some(ClipboardSubKind::Html));
    }

    #[test]
    fn preview_sub_kind_keeps_regular_text_subtype() {
        let item = text_item(Some(ClipboardSubKind::Html), false);

        assert_eq!(preview_sub_kind(&item, true), Some(ClipboardSubKind::Html));
    }

    #[test]
    fn preview_text_keeps_plain_text_content() {
        let mut item = text_item(None, false);
        item.content = "plain text".to_owned();

        assert_eq!(preview_text(&item, false), "plain text");
    }

    #[test]
    fn preview_text_uses_search_text_for_html() {
        let mut item = text_item(Some(ClipboardSubKind::Html), false);
        item.content = "<b>Hello</b> World".to_owned();
        item.search_text = Some("Hello World".to_owned());

        assert_eq!(preview_text(&item, false), "Hello World");
    }

    #[test]
    fn preview_text_uses_search_text_for_rtf() {
        let mut item = text_item(Some(ClipboardSubKind::Rtf), false);
        item.content = r"{\rtf1 Hello World}".to_owned();
        item.search_text = Some("Hello World".to_owned());

        assert_eq!(preview_text(&item, false), "Hello World");
    }

    #[test]
    fn preview_text_masks_sensitive_plain_source() {
        let mut item = text_item(Some(ClipboardSubKind::Html), true);
        item.content = "<b>sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890</b>".to_owned();
        item.search_text = Some("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890".to_owned());

        assert_eq!(preview_text(&item, true), "sk-a********7890");
    }

    #[test]
    fn image_actions_include_save_image() {
        let actions = compute_available_actions(&image_item());

        assert!(actions.contains(&ClipboardAction::SaveImage));
    }

    #[test]
    fn image_save_directory_accepts_existing_absolute_directories_and_falls_back() {
        let root = crate::db::test_support::TempDbDir::new("image-save");
        let directory = root.path().to_str().unwrap();
        let fallback = root.path().join("Downloads");
        let file = root.path().join("picture.png");
        std::fs::write(&file, b"fixture").unwrap();

        assert_eq!(
            resolve_image_save_directory(directory, || panic!("unexpected fallback")),
            Some(root.path().to_path_buf())
        );
        for invalid in [
            "",
            "assets",
            file.to_str().unwrap(),
            fallback.to_str().unwrap(),
        ] {
            assert_eq!(
                resolve_image_save_directory(invalid, || Some(fallback.clone())),
                Some(fallback.clone())
            );
        }
    }

    #[test]
    fn text_actions_do_not_include_save_image() {
        let actions = compute_available_actions(&text_item(None, false));

        assert!(!actions.contains(&ClipboardAction::SaveImage));
    }

    #[test]
    fn accepts_plain_png_file_name() {
        assert!(validate_image_file_name("abcdef0123.png").is_ok());
    }

    #[test]
    fn rejects_traversal_and_subpaths() {
        for bad in [
            "",
            "evil.txt",
            "../secret.png",
            "..\\secret.png",
            "sub/dir.png",
            "a/b.png",
            "/abs.png",
            "name..png", // 含 ".." 序列，保守拒绝
        ] {
            assert!(
                validate_image_file_name(bad).is_err(),
                "should reject: {bad:?}"
            );
        }
    }
}

/// 为单条记录设置 / 取消到期（F07）；到期由 Rust 调度删除。
#[tauri::command]
pub async fn set_clipboard_item_expiry(
    db: State<'_, DatabaseState>,
    id: String,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<()> {
    let pool = db.pool().await;
    if expires_at.is_some_and(|deadline| deadline <= Utc::now()) {
        return Err(AppError::Clipboard("到期时间必须晚于当前时间".to_owned()));
    }
    crate::db::recycle::set_item_expiry(&pool, &id, expires_at).await
}

/// 处理全部已到期条目（启动 / 调度调用；命令暴露给前端手动触发检查）。
#[tauri::command]
pub async fn process_expired_clipboard_items(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
) -> Result<crate::db::recycle::ExpiryOutcome> {
    let pool = db.pool().await;
    let outcome = crate::db::recycle::process_expired(&pool).await?;

    for file_name in &outcome.image_files {
        if let Err(err) = store.remove(file_name) {
            log::warn!("remove expired image {file_name} failed: {err}");
        }
    }

    if outcome.removed > 0 {
        if let Err(err) = app.emit(
            CLIPBOARD_UPDATED_EVENT,
            serde_json::json!({ "cleanup": outcome.removed }),
        ) {
            log::warn!("emit after expiry failed: {err}");
        }
    }

    Ok(outcome)
}
