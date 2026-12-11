//! OS 级剪贴板监听：把 [`clipboard_rs`] 的 watcher 接到「读取 → 去重入库 → emit」闭环。
//!
//! [`clipboard_rs`] 内部已实现 macOS（`NSPasteboard.changeCount` 轮询）/ Windows
//! （`AddClipboardFormatListener` → `WM_CLIPBOARDUPDATE`）的平台监听，这里不重复造。
//!
//! 线程模型：`ClipboardWatcherContext::start_watch()` 是阻塞调用，故整个监听跑在独立
//! `std::thread` 上。`ClipboardContext` 等平台句柄**在该线程内构造**，不跨线程移动，
//! 从而绕开其 `Send` 约束；只有 `Send` 的数据（`AppHandle`、`item`）会被
//! 投递进 Tauri 异步运行时做 sqlx 入库与事件 emit。

#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use clipboard_rs::{ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext};
use serde_json::json;
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};

use super::app_store::AppIconStore;
use super::apps_registry::AppsRegistry;
use super::guard::WritebackGuard;
use super::ingest::{
    apply_companion_secret_policy, build_item_with_settings, collect_rich_formats,
};
use super::payload::ClipboardPayload;
use super::read::ClipboardReader;
#[cfg(target_os = "windows")]
use super::selection_restore::{self, CaptureDecision, SelectionRestore};
use super::sound;
use super::source::{self, FrontmostApp};
use super::storage::ImageStore;
use crate::db::apps::upsert_app;
use crate::db::formats::ItemFormat;
#[cfg(test)]
use crate::db::items::upsert_item;
use crate::db::items::{upsert_item_with_formats, UpsertResult};
use crate::db::models::{ClipboardApp, ClipboardItem, ClipboardKind, ClipboardSubKind};
use crate::settings::SettingsStore;

/// 剪贴板更新事件名。前端监听此事件后增量刷新 / 重新拉取列表。
pub const CLIPBOARD_UPDATED_EVENT: &str = "clipboard://updated";

/// macOS 轮询 `changeCount` 的间隔。上游 clipboard-rs 默认 500ms，对复制响应（尤其图片）
/// 偏慢；我们 fork 出 `new_with_interval` 后调到 120ms，跟手且 CPU 开销可忽略。
/// Windows 走事件驱动（`WM_CLIPBOARDUPDATE`），此值被忽略。
const CLIPBOARD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

/// Windows 上别的剪贴板监听者可能短暂占着剪贴板，源程序也可能延迟渲染；在有限窗口内重试。
/// 总时长约 1.2 秒：源程序繁忙时（例如 Visual Studio 刚复制完）125 毫秒远远不够，内容会被直接丢掉。
const CLIPBOARD_READ_RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(15),
    Duration::from_millis(35),
    Duration::from_millis(75),
    Duration::from_millis(150),
    Duration::from_millis(300),
    Duration::from_millis(600),
];

/// Windows 通知可能早于格式发布。空剪贴板只使用前四次退避（共 275 毫秒）。
const CLIPBOARD_EMPTY_READ_RETRY_LIMIT: usize = 4;

/// 监听初始化失败或监听线程异常退出后的重启间隔，逐级退避。
/// 没有重启的话，一次异常之后就再也不采集，用户只会看到「复制的东西没进历史」。
const WATCHER_RESTART_DELAYS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
];

/// 一轮监听持续超过这个时长视为稳定运行，之后的重启从最短间隔重新开始。
const WATCHER_STABLE_AFTER: Duration = Duration::from_secs(60);

/// 读取失败时退避，格式暂未发布时只做短重试。每次等待后先检查写入序列，避免把新内容归给旧事件。
fn read_with_retry<T, E>(
    retry_delays: &[Duration],
    mut read: impl FnMut() -> Result<Option<T>, E>,
    mut retry_empty: impl FnMut() -> bool,
    mut superseded: impl FnMut() -> bool,
) -> Result<Option<T>, E> {
    let mut result = read();
    for (attempt, delay) in retry_delays.iter().enumerate() {
        match &result {
            Ok(Some(_)) => return result,
            Ok(None) if attempt >= CLIPBOARD_EMPTY_READ_RETRY_LIMIT || !retry_empty() => {
                return result;
            }
            _ => {}
        }
        std::thread::sleep(*delay);
        if superseded() {
            return result;
        }
        result = read();
    }

    result
}

#[cfg(target_os = "windows")]
fn clipboard_sequence_number() -> Option<u32> {
    use windows::Win32::System::DataExchange::GetClipboardSequenceNumber;

    let current = unsafe { GetClipboardSequenceNumber() };
    (current != 0).then_some(current)
}

/// 非 Windows 平台拿不到剪贴板序列号，重试期间一律视为未被覆盖。
#[cfg(not(target_os = "windows"))]
fn clipboard_sequence_number() -> Option<u32> {
    None
}

/// 只在可确认两个不同的系统序列号时丢弃旧通知。
fn superseded_sequence(initial: Option<u32>, current: Option<u32>) -> bool {
    initial.zip(current).is_some_and(|(old, new)| old != new)
}

/// 一轮监听的结束方式。正常情况下监听会一直阻塞到进程退出，任何结束都意味着它已不在工作；
/// 线程 panic 由 `catch_unwind` 捕获，不走这里。
enum WatchFailure {
    /// 读取器或监听上下文初始化失败。
    Init(String),
    /// 监听循环意外返回。
    Exited,
}

/// 按连续失败次数取下一次重启间隔；上一轮稳定运行过则从头开始。
fn next_restart_delay(consecutive_failures: usize, ran_for: Duration) -> Duration {
    let last = WATCHER_RESTART_DELAYS.len() - 1;
    if ran_for >= WATCHER_STABLE_AFTER {
        return WATCHER_RESTART_DELAYS[0];
    }

    WATCHER_RESTART_DELAYS[consecutive_failures.min(last)]
}

/// 监听暂停开关。托盘菜单「停止监听」翻转，handler 早返回跳过整条入库链路。
/// 用 `Arc<AtomicBool>` 跨线程共享；不停 watcher 线程本身，避免反复重建平台句柄。
#[derive(Debug, Default, Clone)]
pub struct WatcherPause(Arc<AtomicBool>);

/// 定时暂停的到期时刻； = 无定时暂停（手动暂停不设期限）。
static PAUSE_DEADLINE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// 暂停监听指定分钟并启动到点自动恢复的后台任务（F06）。
/// 再次调用会覆盖旧期限；手动「开启监听」清除期限。
pub fn pause_watcher_for(app: &AppHandle, minutes: u64) {
    let Some(pause) = app.try_state::<WatcherPause>() else {
        return;
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(minutes * 60);
    if let Ok(mut slot) = PAUSE_DEADLINE.lock() {
        *slot = Some(deadline);
    }
    pause.set_paused(true);
    log::info!("clipboard watcher paused for {minutes} minutes");

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
        // 到点恢复：take 清掉期限；若已被新的暂停覆盖（值不同）则本任务放弃。
        let still_ours = PAUSE_DEADLINE
            .lock()
            .map(|slot| {
                slot.filter(|current| *current <= deadline + std::time::Duration::from_secs(1))
                    .is_some()
            })
            .unwrap_or(false);
        if still_ours {
            if let Ok(mut slot) = PAUSE_DEADLINE.lock() {
                *slot = None;
            }
        }
        if let Some(pause) = app.try_state::<WatcherPause>() {
            pause.set_paused(false);
            log::info!("clipboard watcher timed pause expired, resumed");
        }
        if let Err(err) = crate::tray::rebuild_menu(&app) {
            log::warn!("rebuild tray after timed resume failed: {err}");
        }
    });
}

/// 手动恢复/切换监听时清除定时期限。
pub fn clear_timed_pause() {
    if let Ok(mut slot) = PAUSE_DEADLINE.lock() {
        *slot = None;
    }
}

impl WatcherPause {
    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.0.store(paused, Ordering::Relaxed);
    }
}

/// 把同步抓到的 [`FrontmostApp`] 落 icon 字节 + 拼成可入库的 [`ClipboardApp`]。
/// icon 落盘失败不阻断（仍保留应用名），仅 warn。
///
/// `registry` 命中缓存时优先复用，省掉一次 PNG 字节 sha256/IO；
/// 缓存未命中再走 FrontmostApp.icon_png 路径，
/// 并把结果回写缓存，让首次见到的应用后续直接命中。
pub fn materialize_source(
    store: &AppIconStore,
    registry: Option<&AppsRegistry>,
    src: FrontmostApp,
) -> ClipboardApp {
    if let Some(reg) = registry {
        if let Some(cached) = reg.get(&src.id) {
            return cached;
        }
    }

    let icon_file = src
        .icon_png
        .as_deref()
        .and_then(|bytes| match store.store(bytes) {
            Ok(name) => Some(name),
            Err(err) => {
                log::warn!("app icon store failed for {}: {err}", src.id);
                None
            }
        });
    let now = Utc::now();
    let app = ClipboardApp {
        id: src.id,
        name: src.name,
        icon_file,
        platform: src.platform,
        created_at: now,
        updated_at: now,
    };
    if let Some(reg) = registry {
        reg.insert_into_cache(app.clone());
    }
    app
}

/// 去重入库 + emit「剪贴板更新」事件。监听回调与 `read_clipboard` 命令共用，
/// 保证两条路径的入库语义与事件契约一致。失败仅记日志（监听场景无人接收 Result）。
///
/// `source_app` 为 `Some` 时先 upsert apps 表再写 item，满足 FK 约束。
/// 应用 upsert 失败不阻断条目入库——清掉 source_app_id 后继续，避免单次系统调用抽风丢内容。
pub async fn persist_and_notify(
    app: &AppHandle,
    pool: &SqlitePool,
    item: &ClipboardItem,
    source_app: Option<&ClipboardApp>,
) -> crate::core::Result<UpsertResult> {
    persist_with_formats_and_notify(app, pool, item, source_app, &[]).await
}

/// 同 [`persist_and_notify`]，并为新入库的条目保存 `formats`（主内容之外的富文本表示）。
/// 新条目和附加格式一起入库，去重命中已有条目时保留其格式。
pub async fn persist_with_formats_and_notify(
    app: &AppHandle,
    pool: &SqlitePool,
    item: &ClipboardItem,
    source_app: Option<&ClipboardApp>,
    formats: &[ItemFormat],
) -> crate::core::Result<UpsertResult> {
    let ocr_provider =
        (item.kind == ClipboardKind::Image).then(|| super::ocr::current_provider(app));
    let mut item_to_write = item.clone();
    if let Some(src) = source_app {
        match upsert_app(pool, src).await {
            Ok(()) => {}
            Err(err) => {
                log::warn!("clipboard source app upsert failed ({}): {err}", src.id);
                item_to_write.source_app_id = None;
            }
        }
    }
    let result = upsert_item_with_formats(pool, &item_to_write, formats).await?;
    if item.kind == ClipboardKind::Files {
        if let Err(error) =
            crate::backup::sync::remember_file_capture(app, pool, &result.id, item).await
        {
            log::warn!("record local file capture for cloud sync failed: {error}");
        }
    }
    // 使用统计（S01）：采集事件必计；新增 / 重复按去重结果分流。
    // 总量与分类日桶在同一事务写入；设置关闭时跳过；
    // 记录失败不阻断采集主流程（当天记入统计缺口）。
    let stats_enabled = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|store| store.snapshot().clipboard.stats.enabled)
        .unwrap_or(false);
    if stats_enabled {
        let bytes = item_to_write.size.unwrap_or(0);
        let category =
            crate::db::metrics::capture_category(item_to_write.kind, item_to_write.sub_kind);
        let gaps = app.try_state::<crate::db::metrics::CategoryGapRegistry>();
        crate::db::metrics::record_capture_event_best_effort(
            pool,
            item_to_write.source_app_id.as_deref(),
            bytes,
            result.deduplicated,
            category,
            gaps.as_deref(),
        )
        .await;
    }

    sound::maybe_play_copy(app);
    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        json!({
            "id": result.id,
            "kind": item_to_write.kind,
            "deduplicated": result.deduplicated,
        }),
    ) {
        log::warn!("emit {CLIPBOARD_UPDATED_EVENT} failed: {err}");
    }

    // 新入库的图片在后台 OCR 补检索文本（设置开启且引擎可用时才实际执行）；
    // 识别在独立线程进行，失败只记日志，不影响本函数返回。
    if let Some(provider) = ocr_provider.filter(|_| !result.deduplicated) {
        super::ocr::maybe_spawn_ocr(
            app,
            provider,
            pool.clone(),
            result.id.clone(),
            item_to_write.content.clone(),
        );
    }

    Ok(result)
}

/// 启动监听：注册 [`WritebackGuard`] / [`ImageStore`] / [`AppIconStore`] 到 Tauri `State`
/// （供写回时打标记 / 取图 / 取来源应用图标），并在独立线程上跑 OS 级监听。
/// 应在 `setup` 中、连接池就绪后调用一次。store 创建失败属致命配置错误，直接返回错误。
pub fn init(app: &AppHandle) -> crate::core::Result<()> {
    let guard = Arc::new(WritebackGuard::new());
    app.manage(guard.clone());

    let store = ImageStore::new(app)?;
    app.manage(store.clone());

    let app_icon_store = AppIconStore::new(app)?;
    app.manage(app_icon_store.clone());

    let file_icon_store = super::FileIconStore::new(app)?;
    app.manage(file_icon_store);

    let registry = AppsRegistry::new(app.clone(), app_icon_store.clone());
    app.manage(registry.clone());

    let pause = WatcherPause::default();
    app.manage(pause.clone());

    // 启动期只把已落库的应用读进缓存；运行中应用由偏好页打开/刷新时补齐。
    {
        let registry = registry.clone();
        let excluded_app_ids = app
            .try_state::<SettingsStore>()
            .map(|store| store.snapshot().clipboard.filters.excluded_app_ids)
            .unwrap_or_default();
        tauri::async_runtime::spawn(async move {
            if let Err(err) = registry.load_from_db().await {
                log::warn!("apps registry: initial DB load failed: {err}");
            }
            if let Err(err) =
                super::apps_registry::add_apps_from_ids(registry.clone(), excluded_app_ids).await
            {
                log::warn!("apps registry: initial excluded app materialization failed: {err}");
            }
        });
    }

    super::cleanup::spawn(app.clone());

    #[cfg(target_os = "linux")]
    if crate::gnome_wayland::is_wayland() {
        return spawn_wayland_watch_thread(ClipboardChangeHandler {
            app: app.clone(),
            guard,
            store,
            app_icon_store,
            registry,
            pause,
            last_sequence: None,
        });
    }

    spawn_watch_thread(app.clone(), guard, store, app_icon_store, registry, pause);
    Ok(())
}

#[cfg(target_os = "linux")]
struct WaylandWake {
    sender: mpsc::SyncSender<()>,
    bridge_epoch: Arc<AtomicU64>,
}

/// A change supersedes older unread selections. Keep at most one pending wakeup.
#[cfg(target_os = "linux")]
pub(crate) fn gnome_selection_changed(app: &AppHandle) {
    if let Some(wake) = app.try_state::<WaylandWake>() {
        let _ = wake.sender.try_send(());
    }
}

/// Extension reloads start a new selection serial domain.
#[cfg(target_os = "linux")]
pub(crate) fn gnome_bridge_changed(app: &AppHandle) {
    if let Some(wake) = app.try_state::<WaylandWake>() {
        wake.bridge_epoch.fetch_add(1, Ordering::AcqRel);
    }
}

#[cfg(target_os = "linux")]
fn spawn_wayland_watch_thread(mut handler: ClipboardChangeHandler) -> crate::core::Result<()> {
    let (wake, changes) = mpsc::sync_channel(1);
    let app = handler.app.clone();
    let bridge_epoch = Arc::new(AtomicU64::new(0));
    let observed_epoch = bridge_epoch.clone();
    std::thread::Builder::new()
        .name("gnome-clipboard-watcher".to_owned())
        .spawn(move || {
            let mut last_epoch = 0;
            for () in changes {
                let epoch = observed_epoch.load(Ordering::Acquire);
                if epoch != last_epoch {
                    handler.last_sequence = None;
                    last_epoch = epoch;
                }
                if handler.pause.is_paused() || handler.guard.should_skip_current_sequence() {
                    continue;
                }
                match ClipboardReader::new() {
                    Ok(reader) => handler.process_change(&reader),
                    Err(err) => log::debug!("Wayland clipboard selection unavailable: {err}"),
                }
            }
        })
        .map_err(anyhow::Error::from)?;
    app.manage(WaylandWake {
        sender: wake,
        bridge_epoch,
    });
    Ok(())
}

fn spawn_watch_thread(
    app: AppHandle,
    guard: Arc<WritebackGuard>,
    store: ImageStore,
    app_icon_store: AppIconStore,
    registry: AppsRegistry,
    pause: WatcherPause,
) {
    std::thread::Builder::new()
        .name("clipboard-watcher".to_owned())
        .spawn(move || {
            let mut consecutive_failures = 0usize;

            loop {
                let started = std::time::Instant::now();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_watch_once(&app, &guard, &store, &app_icon_store, &registry, &pause)
                }));
                let ran_for = started.elapsed();
                let delay = next_restart_delay(consecutive_failures, ran_for);
                consecutive_failures += 1;

                let reason = match outcome {
                    Ok(WatchFailure::Init(err)) => format!("init failed: {err}"),
                    Ok(WatchFailure::Exited) => "watch loop exited unexpectedly".to_owned(),
                    Err(_) => "watch thread panicked".to_owned(),
                };
                log::error!("clipboard watcher: {reason}; restarting in {delay:?}");

                std::thread::sleep(delay);
            }
        })
        .expect("failed to spawn clipboard watcher thread");
}

/// 跑一轮监听：建读取器与监听上下文，阻塞到监听退出。
/// 平台剪贴板句柄在本线程内构造，不跨线程移动；每轮都用全新的上下文，上一轮残留的状态不会被带上。
fn run_watch_once(
    app: &AppHandle,
    guard: &Arc<WritebackGuard>,
    store: &ImageStore,
    app_icon_store: &AppIconStore,
    registry: &AppsRegistry,
    pause: &WatcherPause,
) -> WatchFailure {
    let reader = match ClipboardReader::new() {
        Ok(reader) => reader,
        Err(err) => return WatchFailure::Init(format!("failed to create reader: {err}")),
    };

    let mut watcher = match ClipboardWatcherContext::new_with_interval(CLIPBOARD_POLL_INTERVAL) {
        Ok(watcher) => watcher,
        Err(err) => return WatchFailure::Init(format!("failed to create watcher: {err}")),
    };

    #[cfg(target_os = "windows")]
    let selection = if pause.is_paused() {
        SelectionRestore::default()
    } else {
        initial_selection(&reader, app).unwrap_or_default()
    };

    watcher.add_handler(NativeClipboardWatcher {
        reader,
        handler: ClipboardChangeHandler {
            app: app.clone(),
            guard: guard.clone(),
            store: store.clone(),
            app_icon_store: app_icon_store.clone(),
            registry: registry.clone(),
            pause: pause.clone(),
            last_sequence: None,
            #[cfg(target_os = "windows")]
            selection,
        },
    });

    log::info!("clipboard watcher started");
    watcher.start_watch();

    WatchFailure::Exited
}

/// 仅为还原识别记住启动前的文本指纹，且遵守应用过滤和采集限制。
#[cfg(target_os = "windows")]
fn initial_selection(reader: &ClipboardReader, app: &AppHandle) -> Option<SelectionRestore> {
    let settings = app.try_state::<SettingsStore>()?.snapshot();
    let clipboard = &settings.clipboard;
    let capture = &clipboard.capture;
    if !(capture.text || (!clipboard.content.copy_plain && (capture.html || capture.rtf))) {
        return None;
    }
    if !clipboard.filters.excluded_app_ids.is_empty()
        && source::clipboard_owner_path().is_none_or(|id| clipboard.filters.excludes(&id))
    {
        return None;
    }

    let sequence = clipboard_sequence_number()?;
    let text = reader.read_plain_text().ok()??;
    if text.is_empty()
        || capture
            .max_text_bytes()
            .is_some_and(|limit| text.len() as u64 > limit)
        || clipboard_sequence_number() != Some(sequence)
    {
        return None;
    }
    Some(SelectionRestore::with_current_text(&text))
}

struct NativeClipboardWatcher {
    reader: ClipboardReader,
    handler: ClipboardChangeHandler,
}

impl ClipboardHandler for NativeClipboardWatcher {
    fn on_clipboard_change(&mut self) {
        self.handler.process_change(&self.reader);
    }
}

struct ClipboardChangeHandler {
    app: AppHandle,
    guard: Arc<WritebackGuard>,
    store: ImageStore,
    app_icon_store: AppIconStore,
    registry: AppsRegistry,
    pause: WatcherPause,
    last_sequence: Option<u32>,
    #[cfg(target_os = "windows")]
    selection: SelectionRestore,
}

impl ClipboardChangeHandler {
    /// Process a native change or one consistent snapshot from GNOME.
    fn process_change(&mut self, reader: &ClipboardReader) {
        if self.pause.is_paused() || self.guard.should_skip_current_sequence() {
            #[cfg(target_os = "windows")]
            {
                self.selection = Default::default();
            }
            return;
        }

        #[cfg(target_os = "linux")]
        let wayland_generation = reader.wayland_generation();
        #[cfg(not(target_os = "linux"))]
        let wayland_generation: Option<u32> = None;
        let wayland = wayland_generation.is_some();
        let initial_sequence = wayland_generation.or_else(clipboard_sequence_number);
        if initial_sequence.is_some() && initial_sequence == self.last_sequence {
            return;
        }
        // 未收录（过滤、读取失败等）的变更会中断上一轮选区配对。
        #[cfg(target_os = "windows")]
        let mut selection = std::mem::take(&mut self.selection);
        let captured_at = Utc::now();
        #[cfg(target_os = "windows")]
        let observed_at = std::time::Instant::now();
        #[cfg(target_os = "windows")]
        let selection_input = selection.sample_input();
        let source = source::detect_frontmost();

        // 用户在偏好里勾选了「过滤此应用」时，本次复制整条直接丢弃——不读取、不入库、不 emit。
        // 提前到读 payload 前判定，省掉无效的 OS 调用 + 图片解码开销。
        if let Some(src) = &source {
            let excluded = self
                .app
                .try_state::<SettingsStore>()
                .map(|s| s.snapshot().clipboard.filters.excludes(&src.id))
                .unwrap_or(false);
            if excluded {
                return;
            }
        }

        let settings = self
            .app
            .try_state::<SettingsStore>()
            .map(|s| s.snapshot())
            .unwrap_or_default();

        let capture = &settings.clipboard.capture;
        let plain_only = settings.clipboard.content.copy_plain;
        let captures_text = capture.text || (!plain_only && (capture.html || capture.rtf));
        if !captures_text && !capture.image && !capture.files {
            return;
        }

        // The next GNOME event wakes the worker for the new owner, without retrying old data.
        let retry_delays = if wayland {
            &[][..]
        } else {
            &CLIPBOARD_READ_RETRY_DELAYS[..]
        };
        let payload = match read_with_retry(
            retry_delays,
            || reader.read_with_capture(capture, plain_only),
            || cfg!(target_os = "windows") && reader.available_formats().is_empty(),
            || superseded_sequence(initial_sequence, clipboard_sequence_number()),
        ) {
            Ok(Some(payload)) => payload,
            Ok(None) => return,
            Err(err) => {
                // 带上序列号和格式列表：区分「剪贴板被占用」「源程序拒绝读取」和「内容已被覆盖」。
                log::warn!(
                    "clipboard watcher: read failed: {err} (clipboard sequence {initial_sequence:?}, available formats: {:?})",
                    reader.available_formats()
                );
                return;
            }
        };

        // X11 通知到达后剪贴板拥有者可能已更换。丢弃按旧采集设置读取的内容，
        // 下一次通知会使用最新的大小限制和隐私设置。
        #[cfg(target_os = "linux")]
        if self
            .app
            .try_state::<SettingsStore>()
            .is_some_and(|store| !store.capture_policy_matches(&settings.clipboard))
        {
            return;
        }

        if wayland || initial_sequence == clipboard_sequence_number() {
            self.last_sequence = initial_sequence;
        }
        if let ClipboardPayload::Files(files) = &payload {
            if files
                .original_content_hash
                .as_deref()
                .is_some_and(|hash| self.guard.should_skip(hash))
            {
                return;
            }
        }

        let mut item = match build_item_with_settings(
            &self.store,
            &payload,
            &settings.clipboard.capture,
            &settings.clipboard.sensitive,
            settings.clipboard.content.copy_plain,
        ) {
            Ok(Some(item)) => item,
            Ok(None) => return,
            Err(err) => {
                log::warn!("clipboard watcher: build item failed: {err}");
                return;
            }
        };

        item.created_at = captured_at;
        item.updated_at = captured_at;

        // 自身写回触发的变更：跳过入库，避免回环。
        if self.guard.should_skip(&item.content_hash) {
            return;
        }

        // 主内容之外的富文本表示（另一份 HTML / RTF、RTF 原始字节），入库时一并保存。
        let formats = match (&payload, item.sub_kind) {
            (
                ClipboardPayload::Text(text),
                Some(ClipboardSubKind::Html | ClipboardSubKind::Rtf),
            ) => {
                let rtf_raw = reader
                    .read_rtf_raw(settings.clipboard.capture.max_text_bytes())
                    .unwrap_or_else(|err| {
                        log::info!("clipboard watcher: read raw RTF failed: {err}");
                        None
                    });

                collect_rich_formats(
                    text,
                    &settings.clipboard.capture,
                    settings.clipboard.content.copy_plain,
                    rtf_raw,
                )
            }
            _ => Vec::new(),
        };
        if !apply_companion_secret_policy(&mut item, &formats, &settings.clipboard.sensitive) {
            return;
        }

        #[cfg(target_os = "windows")]
        let decision = selection.observe(
            &item,
            &payload,
            selection_input,
            source
                .as_ref()
                .is_some_and(|app| selection_restore::is_wechat(&app.id)),
            observed_at,
        );
        #[cfg(target_os = "windows")]
        {
            self.selection = selection;
            if matches!(decision, CaptureDecision::Skip) {
                return;
            }
        }

        let source_app =
            source.map(|src| materialize_source(&self.app_icon_store, Some(&self.registry), src));
        if let Some(src) = &source_app {
            item.source_app_id = Some(src.id.clone());
        }

        // 入库与 emit 交给异步运行时；只移动 Send 数据，不碰平台句柄。
        let app = self.app.clone();
        #[cfg(target_os = "linux")]
        let pause = self.pause.clone();
        let persist = async move {
            #[cfg(target_os = "windows")]
            if !decision.should_save().await {
                return;
            }
            let pool = app.state::<crate::db::DatabaseState>().pool().await;
            #[cfg(target_os = "linux")]
            if wayland && pause.is_paused() {
                return;
            }
            #[cfg(target_os = "linux")]
            if app
                .try_state::<SettingsStore>()
                .is_some_and(|store| !store.capture_policy_matches(&settings.clipboard))
            {
                return;
            }

            match persist_with_formats_and_notify(&app, &pool, &item, source_app.as_ref(), &formats)
                .await
            {
                Ok(result) => crate::device_transfer::queue(
                    &app,
                    crate::device_transfer::Trigger::Capture,
                    [result.id],
                ),
                Err(err) => log::error!("clipboard watcher: persist failed: {err}"),
            }
        };

        if wayland {
            // Keep at most one in-flight read/persist in addition to the pending wakeup.
            tauri::async_runtime::block_on(persist);
        } else {
            tauri::async_runtime::spawn(persist);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use clipboard_rs::{Clipboard, ClipboardContext};

    use super::*;
    use crate::clipboard::{build_item, ImageStore, WritebackGuard};
    use crate::db::items::find_item_by_id;
    use crate::db::test_support::memory_pool;

    const ZERO_DELAY_RETRIES: [Duration; 3] = [Duration::ZERO; 3];

    #[test]
    fn clipboard_read_retry_returns_immediate_success() {
        let attempts = Cell::new(0);

        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                Ok::<_, &'static str>(Some("captured"))
            },
            || false,
            || false,
        );

        assert_eq!(result, Ok(Some("captured")));
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn clipboard_read_retry_recovers_after_transient_error() {
        let attempts = Cell::new(0);

        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                if attempts.get() == 1 {
                    Err("clipboard busy")
                } else {
                    Ok(Some("captured"))
                }
            },
            || false,
            || false,
        );

        assert_eq!(result, Ok(Some("captured")));
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn clipboard_read_retry_does_not_retry_empty_content() {
        let attempts = Cell::new(0);

        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                Ok::<Option<&'static str>, &'static str>(None)
            },
            || false,
            || false,
        );

        assert_eq!(result, Ok(None));
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn clipboard_read_retry_recovers_when_formats_arrive_after_notification() {
        let attempts = Cell::new(0);
        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                Ok::<_, &'static str>((attempts.get() == 3).then_some("captured"))
            },
            || true,
            || false,
        );

        assert_eq!(result, Ok(Some("captured")));
        assert_eq!(attempts.get(), 3);
    }

    #[test]
    fn clipboard_read_retry_bounds_empty_retries_and_stops_before_new_content() {
        let attempts = Cell::new(0);
        let read_empty = || {
            attempts.set(attempts.get() + 1);
            Ok::<Option<()>, &'static str>(None)
        };
        let delays = [Duration::ZERO; CLIPBOARD_READ_RETRY_DELAYS.len()];

        assert_eq!(
            read_with_retry(&delays, read_empty, || true, || false),
            Ok(None)
        );
        assert_eq!(attempts.get(), CLIPBOARD_EMPTY_READ_RETRY_LIMIT + 1);

        attempts.set(0);
        assert_eq!(
            read_with_retry(&delays, read_empty, || true, || true),
            Ok(None)
        );
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn clipboard_read_retry_returns_final_error_after_exhaustion() {
        let attempts = Cell::new(0);

        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                Err::<Option<&'static str>, _>(attempts.get())
            },
            || false,
            || false,
        );

        assert_eq!(result, Err(4));
        assert_eq!(attempts.get(), 4);
    }

    #[test]
    fn clipboard_read_retry_stops_once_clipboard_is_superseded() {
        let attempts = Cell::new(0);
        let mut checks = 0;

        let result = read_with_retry(
            &ZERO_DELAY_RETRIES,
            || {
                attempts.set(attempts.get() + 1);
                Err::<Option<&'static str>, _>("clipboard busy")
            },
            || false,
            || {
                checks += 1;

                checks > 1
            },
        );

        // 第一次重试前未被覆盖；第二次重试前被覆盖，立即放弃，不再读第三次。
        assert_eq!(result, Err("clipboard busy"));
        assert_eq!(attempts.get(), 2);
    }

    #[test]
    fn superseded_sequence_requires_two_distinct_numbers() {
        assert!(!superseded_sequence(None, Some(7)));
        assert!(!superseded_sequence(Some(7), None));
        assert!(!superseded_sequence(Some(7), Some(7)));
        assert!(superseded_sequence(Some(7), Some(8)));
    }

    #[test]
    fn restart_delay_backs_off_and_resets_after_stable_run() {
        assert_eq!(
            next_restart_delay(0, Duration::ZERO),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_restart_delay(2, Duration::ZERO),
            Duration::from_secs(5)
        );
        assert_eq!(
            next_restart_delay(99, Duration::ZERO),
            Duration::from_secs(30)
        );
        assert_eq!(
            next_restart_delay(99, WATCHER_STABLE_AFTER),
            Duration::from_secs(1)
        );
    }

    fn temp_image_store() -> (TempDir, ImageStore) {
        let dir = TempDir::new();
        let store = ImageStore::for_test(dir.path().join("resources").join("clipboard-images"));
        (dir, store)
    }

    // 复刻 on_clipboard_change 的同步部分（读取 → 转换 → 去重判定）+ async 入库，
    // 但绕开 Tauri AppHandle / emit（无法在单测里构造），验证整条数据链路。
    // 触碰真实系统剪贴板，默认 ignore；本机用 `cargo test -- --ignored` 验证。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    async fn end_to_end_text_ingests_once_then_dedups() {
        let pool = memory_pool().await;
        let guard = WritebackGuard::new();
        let (_dir, store) = temp_image_store();

        // 串行锁只覆盖触碰真实剪贴板的同步段，await DB 前即释放（不跨 await 持锁）。
        let item = {
            let _serial = crate::clipboard::test_lock::serial();
            let ctx = ClipboardContext::new().unwrap();
            ctx.set_text("e2e ecopaste watcher".to_owned()).unwrap();

            let reader = ClipboardReader::new().unwrap();
            let payload = reader
                .read_with_capture(&crate::settings::Capture::default(), false)
                .unwrap()
                .expect("should read text");
            build_item(&store, &payload)
                .unwrap()
                .expect("should map to item")
        };
        assert!(!guard.should_skip(&item.content_hash));

        // 首次入库：新行。
        let first = upsert_item(&pool, &item).await.unwrap();
        assert!(!first.deduplicated);
        assert_eq!(
            find_item_by_id(&pool, &first.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            "e2e ecopaste watcher"
        );

        // 同内容再来一次：命中去重，use_count 累加，不新增行。
        let second = upsert_item(&pool, &item).await.unwrap();
        assert!(second.deduplicated);
        assert_eq!(first.id, second.id);
        assert_eq!(
            find_item_by_id(&pool, &first.id)
                .await
                .unwrap()
                .unwrap()
                .use_count,
            2
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    async fn writeback_guard_suppresses_self_copy() {
        let (_dir, store) = temp_image_store();
        let _serial = crate::clipboard::test_lock::serial();
        let ctx = ClipboardContext::new().unwrap();
        ctx.set_text("self writeback content".to_owned()).unwrap();

        let reader = ClipboardReader::new().unwrap();
        let payload = reader
            .read_with_capture(&crate::settings::Capture::default(), false)
            .unwrap()
            .unwrap();
        let item = build_item(&store, &payload).unwrap().unwrap();

        // 模拟写回前登记 → 监听读到同内容 → 被抑制。
        let guard = WritebackGuard::new();
        guard.suppress(item.content_hash.clone());
        assert!(guard.should_skip(&item.content_hash));
    }

    // 验证真实剪贴板图片链路：set_image（OS 原生 TIFF）→ read_with_capture 解码为 PNG →
    // build_item 落盘原图/缩略图 → upsert 入库。覆盖合成 PNG 测不到的 OS 解码段。
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "touches the real system clipboard; run with --ignored on a desktop session"]
    async fn end_to_end_image_stores_and_ingests() {
        use clipboard_rs::common::RustImage;

        let pool = memory_pool().await;
        let (_dir, store) = temp_image_store();

        let item = {
            let _serial = crate::clipboard::test_lock::serial();
            let png = {
                use std::io::Cursor;
                let buf = image::RgbaImage::from_pixel(40, 24, image::Rgba([7, 8, 9, 255]));
                let mut out = Cursor::new(Vec::new());
                image::DynamicImage::ImageRgba8(buf)
                    .write_to(&mut out, image::ImageFormat::Png)
                    .unwrap();
                out.into_inner()
            };
            let ctx = ClipboardContext::new().unwrap();
            ctx.set_image(clipboard_rs::RustImageData::from_bytes(&png).unwrap())
                .unwrap();

            let reader = ClipboardReader::new().unwrap();
            let payload = reader
                .read_with_capture(&crate::settings::Capture::default(), false)
                .unwrap()
                .expect("should read image");
            build_item(&store, &payload)
                .unwrap()
                .expect("image should map to item")
        };

        assert_eq!(item.kind, crate::db::models::ClipboardKind::Image);
        assert!(item.content.ends_with(".png"));
        assert!(item.width.unwrap() > 0 && item.height.unwrap() > 0);
        // 复制热路径只落原图；缩略图懒生成，此刻尚未存在。
        assert!(store.origin_path(&item.content).exists());
        assert!(!store.thumbnail_path(&item.content).exists());
        // 模拟前端首次取图：按需生成缩略图。
        assert!(store.ensure_thumbnail(&item.content).unwrap().exists());

        let result = upsert_item(&pool, &item).await.unwrap();
        assert!(!result.deduplicated);
        assert_eq!(
            find_item_by_id(&pool, &result.id)
                .await
                .unwrap()
                .unwrap()
                .kind,
            crate::db::models::ClipboardKind::Image
        );
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("ecopaste-watcher-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
}
