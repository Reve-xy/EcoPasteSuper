//! 云端增量同步：按 `(sync_rev, id)` 游标推送本机变更，拉取并合并其它设备的变更。
//!
//! 复用云端备份的连接配置与加密体系——同步对象
//! 在云端只存密文（`seal_bytes`）。云端布局（挂在备份 `prefix` 下）：
//!
//! ```text
//! <prefix>/sync/delta/<device_id>/<seq>.bin   各设备独立递增的密封增量包（条目 + 墓碑）
//! <prefix>/sync/images/<content_hash>.enc     密封图片字节，按内容哈希命名，天然幂等
//! <prefix>/sync/files/<record_revision>.enc 密封文件包，按条目内容指纹和版本寻址
//! ```
//!
//! 本地游标按远端目标分文件存于 state/sync 目录。
//! 冲突策略为弱合并：`sync_rev` 新者胜；同内容（content_hash）合并为一行，use_count
//! 取最大；删除墓碑仅当本地行 `updated_at` 早于删除时间才生效。合并与删除回推通过
//! 「sync_rev 用远端值 + 应用墓碑走 hard delete」抑制回环，一次无害回推后自然收敛。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use chrono::{DateTime, Utc};
use object_store::path::Path as StorePath;
use object_store::{ObjectMeta, ObjectStore, ObjectStoreExt, PutMode, PutPayload};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use super::s3::{self, S3BackupConfig};
use super::{app_error_detail_value, app_error_value, seal_bytes, unseal_bytes};
use crate::clipboard::{ImageStore, CLIPBOARD_UPDATED_EVENT};
use crate::core::{AppError, Result};
use crate::db::formats::ItemFormat;
use crate::db::models::{ClipboardItem, ClipboardKind};
use crate::db::sync as db_sync;
use crate::db::sync_scope::{lane, PullProgress, SyncScope, ALL_LANES, RICH_TEXT_LANES};
use crate::i18n::commands::{localize, Key};

#[path = "sync_files.rs"]
mod files;

/// 一次同步的结果统计，命令层透传给前端 toast。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncSummary {
    pub pushed_items: u64,
    pub pushed_tombstones: u64,
    pub pulled_items: u64,
    pub applied_tombstones: u64,
    pub pulled_images: u64,
    pub pushed_file_archives: u64,
    pub pulled_file_archives: u64,
    pub files_unavailable: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct SyncReport {
    pub last_success: Option<String>,
    pub attempt: Option<String>,
    pub error: Option<String>,
    pub summary: Option<SyncSummary>,
}

/// `sync_now` 的对外结果：`busy = true` 表示已有一轮同步在途，本次没有执行任何动作，
/// 手动与定时触发共用该互斥状态，界面据此展示同一个「进行中」事实。
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncNowResult {
    pub busy: bool,
    pub summary: SyncSummary,
}

/// 当前远端目标的本地同步状态。
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncState {
    pub device_id: Option<String>,
    pub next_push_seq: u64,
    pub push_item_cursor: Option<(DateTime<Utc>, String)>,
    pub push_tombstone_cursor: Option<(DateTime<Utc>, String)>,
    pub push_purge_cursor: Option<(DateTime<Utc>, i64)>,
    /// 各设备已拉取到的最大 seq。
    pub pulled: HashMap<String, u64>,
    pull_progress: HashMap<String, PullProgress>,
    push_scope: SyncScope,
    skipped_purges: HashMap<i64, DateTime<Utc>>,
    rich_formats_enabled: bool,
    format_backfill_cursor: Option<(DateTime<Utc>, String)>,
    format_progress: HashMap<String, PullProgress>,
}

impl SyncState {
    fn progress(&self, device: &str) -> PullProgress {
        self.pull_progress
            .get(device)
            .cloned()
            .unwrap_or_else(|| PullProgress::from_legacy(self.pulled.get(device).copied()))
    }

    /// Track format-only replay independently so migration never reapplies old deletions.
    fn pending_formats(&self, device: &str, scope: &SyncScope, seq: u64) -> u32 {
        let lanes = scope.lanes() & RICH_TEXT_LANES;
        self.format_progress
            .get(device)
            .map_or(lanes, |progress| progress.pending_rows(lanes, seq))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncIdentity {
    device_id: String,
}

struct SyncRun<'a> {
    pool: &'a sqlx::SqlitePool,
    client: &'a Arc<dyn ObjectStore>,
    config: &'a S3BackupConfig,
    state_path: &'a Path,
    device_id: &'a str,
    images: Option<&'a ImageStore>,
    downloads: Option<&'a Path>,
}

/// 单个增量包载荷。
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeltaPayload {
    #[serde(with = "portable_items")]
    items: Vec<ClipboardItem>,
    tombstones: Vec<db_sync::SyncTombstone>,
    #[serde(default)]
    purges: Vec<db_sync::SyncPurgeEvent>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    item_formats: HashMap<String, Vec<ItemFormat>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    format_backfill: Vec<ClipboardItem>,
}

/// Retain Linux origins while letting older cloud clients read the POSIX path representation.
mod portable_items {
    use std::borrow::Cow;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::db::models::{ClipboardItem, Platform};

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PortableItem<T> {
        #[serde(flatten)]
        item: T,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_platform: Option<Platform>,
    }

    pub(super) fn serialize<S>(items: &[ClipboardItem], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(items.iter().map(|item| {
            if item.platform == Platform::Linux {
                let mut portable = item.clone();
                portable.platform = Platform::Macos;
                return PortableItem {
                    item: Cow::Owned(portable),
                    source_platform: Some(Platform::Linux),
                };
            }

            PortableItem {
                item: Cow::Borrowed(item),
                source_platform: None,
            }
        }))
    }

    pub(super) fn deserialize<'de, D>(deserializer: D) -> Result<Vec<ClipboardItem>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let items = Vec::<PortableItem<ClipboardItem>>::deserialize(deserializer)?;
        Ok(items
            .into_iter()
            .map(|mut portable| {
                if let Some(origin) = portable.source_platform {
                    portable.item.platform = origin;
                }
                portable.item
            })
            .collect())
    }
}

/// 每页推送的条目 / 墓碑上限；首轮基线推送按页分多次对象完成。
const PUSH_PAGE_LIMIT: i64 = 500;
/// 单次 sync_now 内最多推送的页数，防止巨型库把一次手动同步卡死。
const PUSH_MAX_PAGES: usize = 40;
/// 自有 delta 对象数达到该阈值后触发压缩：以当前全量状态重写基线并删除旧对象，
/// 云端对象数从此有界。
const COMPACT_THRESHOLD: usize = 100;
/// 墓碑 / 清除事件的本地保留天数；超过视为放弃让长期离线设备获知这些删除。
const DELETE_RETENTION_DAYS: i64 = 90;

/// 全局同步互斥：手动与定时调度并发触发时，后到者直接返回「进行中」。
pub(super) static SYNC_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub const CLOUD_SYNC_UPDATED_EVENT: &str = "cloud-sync://updated";

pub(crate) fn notify(app: &AppHandle) {
    if let Err(error) = app.emit(CLOUD_SYNC_UPDATED_EVENT, ()) {
        log::debug!("cloud sync status emit failed: {error}");
    }
}

pub(crate) fn is_running() -> bool {
    SYNC_GATE.try_lock().is_err()
}

pub(crate) fn config_guard(app: &AppHandle) -> Result<tokio::sync::MutexGuard<'static, ()>> {
    SYNC_GATE.try_lock().map_err(|_| {
        localize(
            app_error_value(Key::CloudSyncBusy),
            crate::i18n::current_language(app),
        )
    })
}

fn state_path(state_dir: &Path, config: &S3BackupConfig) -> PathBuf {
    state_dir
        .join("sync")
        .join(format!("{}.json", s3::sync_destination(config)))
}

/// 读取当前目标进度。不把无远端归属的旧游标用于新状态。
pub(crate) fn load_state(app: &AppHandle, config: &S3BackupConfig) -> Result<SyncState> {
    let path = state_path(&crate::core::paths::state_dir(app)?, config);
    Ok(read_state(&path)?.unwrap_or_default())
}

fn report_path(app: &AppHandle, config: &S3BackupConfig) -> Result<PathBuf> {
    let dir = crate::core::paths::state_dir(app)?;
    Ok(state_path(&dir, config).with_extension("result.json"))
}

pub(super) fn load_report(app: &AppHandle, config: &S3BackupConfig) -> Result<Option<SyncReport>> {
    read_state(&report_path(app, config)?)
}

pub(crate) fn last_summary(
    app: &AppHandle,
    config: &S3BackupConfig,
) -> Result<Option<SyncSummary>> {
    Ok(load_report(app, config)?.and_then(|report| report.summary))
}

pub(super) fn preserve_legacy_report(app: &AppHandle, config: &S3BackupConfig) -> Result<()> {
    if (config.last_sync_at.is_some()
        || config.last_sync_attempt_at.is_some()
        || config.last_sync_failed)
        && load_report(app, config)?.is_none()
    {
        save_state(
            &report_path(app, config)?,
            &SyncReport {
                last_success: config.last_sync_at.clone(),
                attempt: config.last_sync_attempt_at.clone(),
                error: config
                    .last_sync_error
                    .clone()
                    .or_else(|| config.last_sync_failed.then(String::new)),
                summary: None,
            },
        )?;
    }
    Ok(())
}

/// 无法解析的游标可从空游标重放。I/O 错误保留给调用方，避免覆盖暂不可读的文件。
fn read_state<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let content = match std::fs::read(path) {
        Ok(content) => content,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(anyhow::Error::new(err)
                .context("failed to read sync state")
                .into())
        }
    };

    match serde_json::from_slice(&content) {
        Ok(state) => Ok(Some(state)),
        Err(err) => {
            log::warn!("invalid sync state at {path:?}: {err}");
            Ok(None)
        }
    }
}

/// 先持久化临时文件再原子替换，保留中断前最后一份完整状态。
fn save_state(path: &Path, state: &impl Serialize) -> Result<()> {
    let parent = path.parent().context("missing sync state directory")?;
    std::fs::create_dir_all(parent).context("failed to create sync state directory")?;
    let mut temp =
        tempfile::NamedTempFile::new_in(parent).context("failed to create sync state")?;
    serde_json::to_writer(&mut temp, state).context("failed to serialize sync state")?;
    temp.as_file()
        .sync_all()
        .context("failed to flush sync state")?;
    temp.persist(path).context("failed to replace sync state")?;

    Ok(())
}

/// 沿用旧文件中的设备身份，避免把本机的旧日志当成远端变更；旧游标没有目标信息。
fn device_identity(state_dir: &Path) -> Result<String> {
    static DEVICE_ID_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = DEVICE_ID_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let path = state_dir.join("sync.json");
    if let Some(identity) = read_state::<SyncIdentity>(&path)? {
        if Uuid::parse_str(&identity.device_id).is_ok() {
            return Ok(identity.device_id);
        }
    }

    let device_id = Uuid::new_v4().to_string();
    save_state(
        &path,
        &SyncIdentity {
            device_id: device_id.clone(),
        },
    )?;
    Ok(device_id)
}

pub(crate) async fn remember_file_capture(
    app: &AppHandle,
    pool: &sqlx::SqlitePool,
    id: &str,
    item: &ClipboardItem,
) -> Result<()> {
    let device = device_identity(&crate::core::paths::state_dir(app)?)?;
    crate::db::sync_files::remember_source(pool, id, &device, item, None).await
}

pub(super) fn sync_prefix(config: &s3::S3BackupConfig) -> String {
    let trimmed = config.prefix.trim().trim_matches('/');
    if trimmed.is_empty() {
        return "sync".to_owned();
    }

    format!("{trimmed}/sync")
}

fn delta_key(config: &s3::S3BackupConfig, device_id: &str, seq: u64) -> String {
    format!("{}/delta/{}/{}.bin", sync_prefix(config), device_id, seq)
}

fn image_key(config: &s3::S3BackupConfig, content_hash: &str) -> String {
    format!("{}/images/{}.enc", sync_prefix(config), content_hash)
}

/// 立即同步：push 本机变更 → pull 其它设备增量 → 更新状态与 last_sync_at →
/// 有拉取时广播 `clipboard://updated`（前端整表补刷）。
/// 手动与定时调度共用 SYNC_GATE 互斥；在途时返回 `busy = true` 而不是报错，
/// 不把「正在进行中」误标为失败。失败只置警示标记，不覆盖最近成功时间。
pub async fn sync_now(app: &AppHandle) -> Result<SyncNowResult> {
    sync_once(app, false).await
}

pub(super) async fn sync_scheduled(app: &AppHandle) -> Result<()> {
    sync_once(app, true).await.map(|_| ())
}

async fn sync_once(app: &AppHandle, when_due: bool) -> Result<SyncNowResult> {
    let Ok(_gate) = SYNC_GATE.try_lock() else {
        return Ok(SyncNowResult {
            busy: true,
            summary: SyncSummary::default(),
        });
    };

    let lang = crate::i18n::current_language(app);
    let config = s3::load_config(app);
    if when_due && !s3::sync_due(&config, Utc::now()) {
        return Ok(SyncNowResult {
            busy: false,
            summary: SyncSummary::default(),
        });
    }
    s3::validate_config(&config).map_err(|err| AppError::Clipboard(err.message(lang)))?;
    let storage = app.state::<crate::core::paths::StoragePaths>();
    let _storage = storage
        .switch_lock
        .try_lock()
        .map_err(|_| localize(app_error_value(Key::CloudSyncBusy), lang))?;
    let attempt = Utc::now().to_rfc3339();
    if let Err(err) = s3::update_status(app, &config, |current| {
        current.last_sync_attempt_at = Some(attempt.clone());
    }) {
        log::warn!("persist sync attempt time failed: {err}");
    }
    notify(app);

    let mut summary = SyncSummary::default();
    let result = async {
        let client = s3::build_client(&config)?;
        let pool = app.state::<crate::db::DatabaseState>().pool().await;
        let state_dir = crate::core::paths::state_dir(app)?;
        let images = app.try_state::<ImageStore>();
        let downloads = app
            .path()
            .download_dir()
            .ok()
            .map(|path| path.join("EcoPasteSuper").join("Cloud Sync"));
        run_sync(
            &pool,
            &client,
            &config,
            &state_dir,
            images.as_deref(),
            downloads.as_deref(),
            &mut summary,
        )
        .await
    }
    .await;
    if summary.pulled_items > 0
        || summary.applied_tombstones > 0
        || summary.pulled_images > 0
        || summary.pulled_file_archives > 0
    {
        if let Err(err) = app.emit(CLIPBOARD_UPDATED_EVENT, json!({ "imported": true })) {
            log::warn!("emit clipboard updated after sync failed: {err}");
        }
    }
    let outcome = match result {
        Ok(()) => {
            record_sync_result(app, &config, attempt, &summary, None);
            Ok(SyncNowResult {
                busy: false,
                summary,
            })
        }
        Err(err) => {
            // 落盘的失败原因会显示在托盘提示和设置弹窗里，和返回给命令的错误用同一份当前语言文案
            let err = localize(err, lang);
            record_sync_result(app, &config, attempt, &summary, Some(&err.to_string()));
            Err(err)
        }
    };
    drop(_gate);
    notify(app);
    outcome
}

/// 失败原因落盘时的最大长度，超长截断（保持 tooltip 可读）。
const SYNC_ERROR_MAX_CHARS: usize = 200;

/// 把同步成败写入 S3 配置（托盘与设置弹窗展示用）。
/// 成功**总是**刷新 `last_sync_at`（连续成功也不例外——「没有新变化」也是一次
/// 成功同步），调度到期从完成时间重新起算，避免到期后每个 tick 重复执行；
/// 失败只置位标记并保留可读原因，不覆盖最近成功时间。
fn record_sync_result(
    app: &AppHandle,
    config: &S3BackupConfig,
    attempt: String,
    summary: &SyncSummary,
    error: Option<&str>,
) {
    let report = SyncReport {
        last_success: if error.is_none() {
            Some(Utc::now().to_rfc3339())
        } else {
            config.last_sync_at.clone()
        },
        attempt: Some(attempt),
        error: error.map(|message| message.chars().take(SYNC_ERROR_MAX_CHARS).collect()),
        summary: Some(summary.clone()),
    };
    if let Err(err) = report_path(app, config).and_then(|path| save_state(&path, &report)) {
        log::warn!("persist cloud sync report failed: {err}");
    }
    if let Err(err) = s3::update_status(app, config, |current| {
        current.last_sync_at = report.last_success;
        current.last_sync_attempt_at = report.attempt;
        current.last_sync_failed = report.error.is_some();
        current.last_sync_error = report.error;
    }) {
        log::warn!("persist sync status failed: {err}");
    }
    if let Err(err) = crate::tray::rebuild_menu(app) {
        log::warn!("rebuild tray after sync failed: {err}");
    }
}

/// 同步协议与 Tauri 窗口解耦，供两端独立的数据库与对象存储测试复用。
async fn run_sync(
    pool: &sqlx::SqlitePool,
    client: &Arc<dyn ObjectStore>,
    config: &S3BackupConfig,
    state_dir: &Path,
    images: Option<&ImageStore>,
    downloads: Option<&Path>,
    summary: &mut SyncSummary,
) -> Result<()> {
    let state_path = state_path(state_dir, config);
    let device_id = device_identity(state_dir)?;
    let mut state: SyncState = read_state(&state_path)?.unwrap_or_default();
    if state.device_id.as_deref() != Some(&device_id) {
        state = SyncState {
            device_id: Some(device_id.clone()),
            rich_formats_enabled: true,
            ..SyncState::default()
        };
        save_state(&state_path, &state)?;
    }
    if state.push_scope.lanes() != config.sync_scope.lanes()
        || state.push_scope.file_lanes() != config.sync_scope.file_lanes()
    {
        state.push_item_cursor = None;
        state.format_backfill_cursor = None;
        state.push_scope = config.sync_scope.clone();
        save_state(&state_path, &state)?;
    }
    let run = SyncRun {
        pool,
        client,
        config,
        state_path: &state_path,
        device_id: &device_id,
        images,
        downloads,
    };

    // 压缩可能已删除某个旧序号。恢复游标时始终在当前远端序号之后追加。
    let old_objects = own_deltas(&run).await?;
    let local_seq = state.next_push_seq;
    advance_past_remote(&mut state, &old_objects)?;
    if state.next_push_seq != local_seq {
        save_state(run.state_path, &state)?;
    }
    push_deltas(&run, &mut state, summary).await?;
    push_existing_formats(&run, &mut state).await?;
    pull_deltas(&run, &mut state, summary).await?;

    // 自有 delta 对象数超阈值时压缩为全量基线；失败只记日志，下次同步再试。
    if config.sync_scope.lanes() == ALL_LANES {
        if let Err(err) = compact_deltas(&run, &mut state, &old_objects).await {
            log::warn!("sync compaction failed (deferred to next sync): {err}");
        }
    }

    Ok(())
}

/// 推送本机变更：循环按页打包增量对象，直到取空或达到单次页数上限。
/// 图片行先把字节密封上传（按内容哈希命名，天然幂等），再进增量包。
async fn push_deltas(
    run: &SyncRun<'_>,
    state: &mut SyncState,
    summary: &mut SyncSummary,
) -> Result<()> {
    let pool = run.pool;
    if state.push_item_cursor.is_none() {
        db_sync::bootstrap_sync_revs(pool).await?;
    }

    // 推送前修剪过期删除记录，墓碑/清除事件不会无限累积。
    match db_sync::prune_expired_deletes(pool, DELETE_RETENTION_DAYS).await {
        Ok(_) => {
            let oldest = Utc::now() - chrono::Duration::days(DELETE_RETENTION_DAYS);
            state
                .skipped_purges
                .retain(|_, deleted_at| *deleted_at >= oldest);
        }
        Err(err) => log::warn!("prune expired deletes failed: {err}"),
    }

    for _ in 0..PUSH_MAX_PAGES {
        let scope = &run.config.sync_scope;
        let db_sync::SyncItemPage { items, formats } = db_sync::fetch_item_page(
            pool,
            state.push_item_cursor.clone(),
            PUSH_PAGE_LIMIT,
            scope.lanes(),
        )
        .await?;
        let tombstones = db_sync::fetch_tombstones_after(
            pool,
            state.push_tombstone_cursor.clone(),
            PUSH_PAGE_LIMIT,
        )
        .await?;
        let purges =
            db_sync::fetch_purge_events_after(pool, state.push_purge_cursor, PUSH_PAGE_LIMIT)
                .await?;

        if items.is_empty() && tombstones.is_empty() && purges.is_empty() {
            return Ok(());
        }

        let item_cursor = items
            .last()
            .and_then(|item| item.sync_rev.map(|rev| (rev, item.id.clone())));
        let purge_cursor = purges.last().map(|event| (event.deleted_at, event.id));
        let page_drained = items.len() < PUSH_PAGE_LIMIT as usize
            && tombstones.len() < PUSH_PAGE_LIMIT as usize
            && purges.len() < PUSH_PAGE_LIMIT as usize;
        // 旧客户端会把清空事件应用于整个库。受限范围跳过这类事件，压缩时也不补发。
        let purges = if scope.lanes() == ALL_LANES {
            purges
                .into_iter()
                .filter(|event| state.skipped_purges.get(&event.id) != Some(&event.deleted_at))
                .collect()
        } else {
            state
                .skipped_purges
                .extend(purges.into_iter().map(|event| (event.id, event.deleted_at)));
            Vec::new()
        };
        let payload = DeltaPayload {
            items,
            tombstones,
            purges,
            item_formats: formats,
            format_backfill: Vec::new(),
        };
        if !payload.items.is_empty() || !payload.tombstones.is_empty() || !payload.purges.is_empty()
        {
            write_payload_page(run, state, &payload, summary).await?;
        }

        if let Some(cursor) = item_cursor {
            state.push_item_cursor = Some(cursor);
        }
        if let Some(last) = payload.tombstones.last() {
            state.push_tombstone_cursor = Some((last.deleted_at, last.id.clone()));
        }

        summary.pushed_items += payload.items.len() as u64;
        summary.pushed_tombstones += payload.tombstones.len() as u64;

        if let Some(cursor) = purge_cursor {
            state.push_purge_cursor = Some(cursor);
        }
        save_state(run.state_path, state)?;

        if page_drained {
            return Ok(());
        }
    }

    // 达到页数上限：剩余变更留到下一次同步继续推送。
    log::info!("sync push reached page cap, remaining changes deferred");
    Ok(())
}

/// Upgrade existing senders by publishing format-only entries without replaying their history.
async fn push_existing_formats(run: &SyncRun<'_>, state: &mut SyncState) -> Result<()> {
    if state.rich_formats_enabled {
        return Ok(());
    }
    let lanes = run.config.sync_scope.lanes() & RICH_TEXT_LANES;
    let mut maintenance = SyncSummary::default();
    for _ in 0..PUSH_MAX_PAGES {
        let db_sync::SyncItemPage { mut items, formats } = db_sync::fetch_item_page(
            run.pool,
            state.format_backfill_cursor.clone(),
            PUSH_PAGE_LIMIT,
            lanes,
        )
        .await?;
        let drained = items.len() < PUSH_PAGE_LIMIT as usize;
        let cursor = items
            .last()
            .and_then(|item| item.sync_rev.map(|rev| (rev, item.id.clone())));
        if !formats.is_empty() {
            items.retain(|item| formats.contains_key(&item.id));
            write_payload_page(
                run,
                state,
                &DeltaPayload {
                    items: Vec::new(),
                    tombstones: Vec::new(),
                    purges: Vec::new(),
                    item_formats: formats,
                    format_backfill: items,
                },
                &mut maintenance,
            )
            .await?;
        }
        state.rich_formats_enabled = drained;
        state.format_backfill_cursor = if drained { None } else { cursor };
        save_state(run.state_path, state)?;
        if drained {
            break;
        }
    }
    Ok(())
}

/// 先上传原图，再发布引用它的增量包。已有的哈希对象保持原样。
async fn upload_delta_images(
    store: &crate::clipboard::ImageStore,
    client: &Arc<dyn ObjectStore>,
    config: &s3::S3BackupConfig,
    items: &[ClipboardItem],
) -> Result<()> {
    for item in items
        .iter()
        .filter(|item| item.kind == ClipboardKind::Image)
    {
        let origin = store.origin_path(&item.content);
        let bytes = std::fs::read(&origin).context("failed to read sync image")?;
        let sealed = seal_bytes(&bytes, &config.backup_password)?;
        let path = StorePath::from(image_key(config, &item.content_hash));
        match client
            .put_opts(&path, sealed.into(), PutMode::Create.into())
            .await
        {
            Ok(_) | Err(object_store::Error::AlreadyExists { .. }) => {}
            Err(err) => {
                return Err(anyhow::Error::new(err)
                    .context("failed to upload sync image")
                    .into())
            }
        }
    }

    Ok(())
}

async fn load_remote_delta(
    client: &Arc<dyn ObjectStore>,
    location: &StorePath,
    password: &str,
) -> Result<DeltaPayload> {
    let object = client
        .get(location)
        .await
        .context("failed to get sync delta")?;
    let sealed = object.bytes().await.context("failed to read sync delta")?;
    let bytes = unseal_bytes(&sealed, password)?;
    serde_json::from_slice(&bytes)
        .context("failed to parse sync delta")
        .map_err(AppError::from)
}

async fn apply_then_advance(
    state: &mut SyncState,
    device: &str,
    seq: u64,
    apply: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    apply.await?;
    let cursor = state.pulled.entry(device.to_owned()).or_default();
    *cursor = (*cursor).max(seq);
    Ok(())
}

/// 列出未拉取的远端对象，按设备和数值序号排序。
async fn pending_deltas(
    client: &Arc<dyn ObjectStore>,
    config: &s3::S3BackupConfig,
    state: &SyncState,
    device_id: &str,
) -> Result<Vec<(String, u64, StorePath)>> {
    use futures::TryStreamExt;

    let list_prefix = format!("{}/delta/", sync_prefix(config));
    let list_path = StorePath::from(list_prefix.as_str());
    let objects = client
        .list(Some(&list_path))
        .try_collect::<Vec<_>>()
        .await
        .map_err(|err| app_error_detail_value(Key::SyncListFailed, err))?;

    let mut entries: Vec<(String, u64, StorePath)> = Vec::new();
    for meta in objects {
        let Some(mut parts) = meta.location.prefix_match(&list_path) else {
            continue;
        };
        let (Some(device), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Some(seq) = parse_seq(file.as_ref()) else {
            continue;
        };
        let remote_device = device.as_ref();
        if remote_device == device_id
            || (state
                .progress(remote_device)
                .pending(&config.sync_scope, seq)
                == (0, 0)
                && state.pending_formats(remote_device, &config.sync_scope, seq) == 0)
        {
            continue;
        }

        entries.push((remote_device.to_owned(), seq, meta.location.clone()));
    }
    entries.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    Ok(entries)
}

/// 逐包解密合并，图片行在本机缺文件时下载还原。
async fn pull_deltas(
    run: &SyncRun<'_>,
    state: &mut SyncState,
    summary: &mut SyncSummary,
) -> Result<()> {
    let SyncRun {
        client,
        config,
        pool,
        images,
        ..
    } = run;
    let entries = pending_deltas(client, config, state, run.device_id).await?;

    for (remote_device, seq, location) in entries {
        let mut progress = state.progress(&remote_device);
        let (rows, file_lanes) = progress.pending(&config.sync_scope, seq);
        let format_lanes = state.pending_formats(&remote_device, &config.sync_scope, seq);
        let apply = async {
            let payload = load_remote_delta(client, &location, &config.backup_password).await?;

            for item in &payload.items {
                let lane = 1 << lane(item);
                let row_pending = rows & lane != 0;
                let formats = payload
                    .item_formats
                    .get(&item.id)
                    .map_or(&[][..], Vec::as_slice);
                let format_pending = format_lanes & lane != 0 && !formats.is_empty();
                let file_pending = item.kind == ClipboardKind::Files
                    && file_lanes & (1 << usize::from(item.is_favorite)) != 0;
                if (!row_pending && !file_pending && !format_pending)
                    || db_sync::has_newer_local_delete(pool, item).await?
                {
                    continue;
                }
                if item.kind == ClipboardKind::Files {
                    files::pull(run, item, row_pending, file_pending, summary).await?;
                    continue;
                }
                if item.kind == ClipboardKind::Image {
                    let store =
                        images.ok_or_else(|| app_error_value(Key::SyncImageStoreUnavailable))?;
                    if restore_sync_image(store, client, config, item).await? {
                        summary.pulled_images += 1;
                    }
                }

                if db_sync::merge_remote_item(pool, item, formats, row_pending).await? {
                    summary.pulled_items += 1;
                }
            }

            for item in &payload.format_backfill {
                if format_lanes & (1 << lane(item)) == 0
                    || db_sync::has_newer_local_delete(pool, item).await?
                {
                    continue;
                }
                if let Some(formats) = payload.item_formats.get(&item.id) {
                    if db_sync::merge_remote_item(pool, item, formats, false).await? {
                        summary.pulled_items += 1;
                    }
                }
            }

            for tombstone in &payload.tombstones {
                let removed = if rows == ALL_LANES {
                    db_sync::apply_remote_tombstone(pool, &tombstone.id, tombstone.deleted_at)
                        .await?
                } else if rows != 0 {
                    db_sync::apply_remote_tombstone_in_scope(
                        pool,
                        &tombstone.id,
                        tombstone.deleted_at,
                        rows,
                    )
                    .await?
                } else {
                    false
                };
                if removed {
                    summary.applied_tombstones += 1;
                }
            }

            for purge in &payload.purges {
                if rows == 0 {
                    break;
                }
                let (removed, image_files) = if rows == ALL_LANES {
                    db_sync::apply_remote_purge(pool, purge).await?
                } else {
                    db_sync::apply_remote_purge_in_scope(pool, purge, rows).await?
                };
                summary.applied_tombstones += removed;
                cleanup_purge_images(*images, &image_files);
            }

            Ok(())
        };
        apply_then_advance(state, &remote_device, seq, apply).await?;
        progress.advance(rows, file_lanes, seq);
        state
            .format_progress
            .entry(remote_device.clone())
            .or_default()
            .advance(format_lanes, 0, seq);
        state.pull_progress.insert(remote_device, progress);
        // 逐包落盘：中断后已处理的 seq 不重复拉取。
        save_state(run.state_path, state)?;
    }

    Ok(())
}

/// 还原本机缺失的同步图片：下载密封字节 → 解密 → 写入原图路径 → 确保缩略图。
/// 本机已有同哈希文件时跳过（返回 false）。
async fn restore_sync_image(
    store: &crate::clipboard::ImageStore,
    client: &Arc<dyn ObjectStore>,
    config: &s3::S3BackupConfig,
    item: &ClipboardItem,
) -> Result<bool> {
    let origin = store.origin_path(&item.content);
    if origin.exists() {
        return Ok(false);
    }

    let key = image_key(config, &item.content_hash);
    let sealed = client
        .get(&StorePath::from(key.as_str()))
        .await
        .map_err(|err| app_error_detail_value(Key::SyncImageDownloadFailed, err))?
        .bytes()
        .await
        .map_err(|err| app_error_detail_value(Key::SyncImageReadFailed, err))?;

    let bytes = unseal_bytes(&sealed, &config.backup_password)?;

    if let Some(parent) = origin.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create image dir {parent:?}"))?;
    }
    std::fs::write(&origin, &bytes)
        .with_context(|| format!("failed to write sync image {origin:?}"))?;
    store.ensure_thumbnail(&item.content)?;

    Ok(true)
}

/// 清理清除事件连带删除的本地图片文件；删失败仅记日志。
fn cleanup_purge_images(images: Option<&ImageStore>, image_files: &[String]) {
    let Some(store) = images else {
        return;
    };

    for file_name in image_files {
        if let Err(err) = store.remove(file_name) {
            log::warn!("sync pull: remove purged image {file_name} failed: {err}");
        }
    }
}

/// 压缩自有 delta 日志：对象数达到阈值后，以当前全量状态（条目 + 墓碑 + 清除事件）
/// 重写为一组新基线对象，再删除全部旧对象。其它设备已拉取的部分被基线幂等覆盖，
/// 新设备只需从基线起拉——云端对象数从此有界。压缩期间的本地新变更不受影响
/// （推送游标未动，下次推送照常以增量发出）。
async fn compact_deltas(
    run: &SyncRun<'_>,
    state: &mut SyncState,
    old_objects: &[ObjectMeta],
) -> Result<()> {
    if old_objects.len() < COMPACT_THRESHOLD {
        return Ok(());
    }
    let pool = run.pool;
    let mut maintenance = SyncSummary::default();

    // 基线第一页的 seq:旧对象全部小于它,压缩完成后统一删除。
    let first_baseline_seq = state.next_push_seq;

    // 全量条目分页。
    let mut item_cursor: Option<(DateTime<Utc>, String)> = None;
    loop {
        let db_sync::SyncItemPage { items, formats } =
            db_sync::fetch_item_page(pool, item_cursor.clone(), PUSH_PAGE_LIMIT, ALL_LANES).await?;
        let drained = items.len() < PUSH_PAGE_LIMIT as usize;
        if let Some(last) = items.last() {
            if let Some(rev) = last.sync_rev {
                item_cursor = Some((rev, last.id.clone()));
            }
        }
        write_payload_page(
            run,
            state,
            &DeltaPayload {
                items,
                tombstones: Vec::new(),
                purges: Vec::new(),
                item_formats: formats,
                format_backfill: Vec::new(),
            },
            &mut maintenance,
        )
        .await?;
        if drained {
            break;
        }
    }

    // 全量墓碑分页。
    let mut tombstone_cursor: Option<(DateTime<Utc>, String)> = None;
    loop {
        let tombstones =
            db_sync::fetch_tombstones_after(pool, tombstone_cursor.clone(), PUSH_PAGE_LIMIT)
                .await?;
        let drained = tombstones.len() < PUSH_PAGE_LIMIT as usize;
        if let Some(last) = tombstones.last() {
            tombstone_cursor = Some((last.deleted_at, last.id.clone()));
        }
        write_payload_page(
            run,
            state,
            &DeltaPayload {
                items: Vec::new(),
                tombstones,
                purges: Vec::new(),
                item_formats: HashMap::new(),
                format_backfill: Vec::new(),
            },
            &mut maintenance,
        )
        .await?;
        if drained {
            break;
        }
    }

    // 全量清除事件分页。
    let mut purge_cursor: Option<(DateTime<Utc>, i64)> = None;
    loop {
        let mut purges =
            db_sync::fetch_purge_events_after(pool, purge_cursor, PUSH_PAGE_LIMIT).await?;
        let drained = purges.len() < PUSH_PAGE_LIMIT as usize;
        if let Some(last) = purges.last() {
            purge_cursor = Some((last.deleted_at, last.id));
        }
        purges.retain(|event| state.skipped_purges.get(&event.id) != Some(&event.deleted_at));
        write_payload_page(
            run,
            state,
            &DeltaPayload {
                items: Vec::new(),
                tombstones: Vec::new(),
                purges,
                item_formats: HashMap::new(),
                format_backfill: Vec::new(),
            },
            &mut maintenance,
        )
        .await?;
        if drained {
            break;
        }
    }

    // 基线全部上传且序号已落盘后，才删除同步开始时观察到的旧对象。
    save_state(run.state_path, state)?;
    for meta in old_objects {
        if let Err(err) = run.client.delete(&meta.location).await {
            log::warn!("sync compaction: delete old delta failed: {err}");
        }
    }

    log::info!(
        "sync compaction: rewrote {} deltas into baseline from seq {first_baseline_seq}",
        old_objects.len()
    );
    Ok(())
}

/// 识别现有协议的数值序号。对象名的扩展名也是协议的一部分。
fn parse_seq(file_name: &str) -> Option<u64> {
    file_name.strip_suffix(".bin")?.parse().ok()
}

/// 只列出本设备直接拥有的增量对象，供序号恢复和压缩共用。
async fn own_deltas(run: &SyncRun<'_>) -> Result<Vec<ObjectMeta>> {
    use futures::TryStreamExt;

    let prefix = StorePath::from(format!(
        "{}/delta/{}",
        sync_prefix(run.config),
        run.device_id
    ));
    let objects = run
        .client
        .list(Some(&prefix))
        .try_collect::<Vec<_>>()
        .await
        .context("failed to list this device's sync deltas")?;
    Ok(objects
        .into_iter()
        .filter(|meta| {
            meta.location
                .prefix_match(&prefix)
                .is_some_and(|mut parts| {
                    parts
                        .next()
                        .is_some_and(|part| parse_seq(part.as_ref()).is_some())
                        && parts.next().is_none()
                })
        })
        .collect())
}

/// 远端可能已收到写入，而本机还未保存游标。保留远端字节并从更高序号重放。
fn advance_past_remote(state: &mut SyncState, objects: &[ObjectMeta]) -> Result<()> {
    if let Some(seq) = objects
        .iter()
        .filter_map(|meta| parse_seq(meta.location.filename()?))
        .max()
    {
        state.next_push_seq = state.next_push_seq.max(next_seq(seq)?);
    }
    Ok(())
}

fn next_seq(seq: u64) -> Result<u64> {
    seq.checked_add(1)
        .context("sync sequence exhausted")
        .map_err(AppError::from)
}

/// 发布不可变增量对象。条件写入同时防止列表滞后时覆盖远端已存在的序号。
async fn write_payload_page(
    run: &SyncRun<'_>,
    state: &mut SyncState,
    payload: &DeltaPayload,
    summary: &mut SyncSummary,
) -> Result<()> {
    if run.config.sync_scope.file_lanes() != 0 {
        for item in payload
            .items
            .iter()
            .filter(|item| item.kind == ClipboardKind::Files)
        {
            files::upload(run, item, summary).await?;
        }
    }
    if payload
        .items
        .iter()
        .any(|item| item.kind == ClipboardKind::Image)
    {
        let images = run
            .images
            .ok_or_else(|| app_error_value(Key::SyncImageStoreUnavailable))?;
        upload_delta_images(images, run.client, run.config, &payload.items).await?;
    }

    let bytes = serde_json::to_vec(payload).context("failed to serialize sync delta")?;
    let sealed = PutPayload::from(seal_bytes(&bytes, &run.config.backup_password)?);
    loop {
        let seq = state.next_push_seq;
        let following_seq = next_seq(seq)?;
        let path = StorePath::from(delta_key(run.config, run.device_id, seq));
        match run
            .client
            .put_opts(&path, sealed.clone(), PutMode::Create.into())
            .await
        {
            Ok(_) => {
                state.next_push_seq = following_seq;
                return Ok(());
            }
            Err(object_store::Error::AlreadyExists { .. }) => {
                state.next_push_seq = following_seq;
                advance_past_remote(state, &own_deltas(run).await?)?;
            }
            Err(err) => {
                return Err(anyhow::Error::new(err)
                    .context("failed to upload sync delta")
                    .into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{build_item, ClipboardPayload, ImagePayload, TextPayload};
    use crate::db::{items, test_support::memory_pool};
    use object_store::memory::InMemory;

    const PASSWORD: &str = "test-password";

    async fn exchange_scopes_and_originals(
        store: Arc<dyn ObjectStore>,
        mut source_config: S3BackupConfig,
    ) {
        use crate::db::sync_scope::{RecordRange, SyncCategory};

        let source = memory_pool().await;
        let target = memory_pool().await;
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let source_images = ImageStore::for_test(source_dir.path().join("images"));
        let target_downloads = target_dir.path().join("downloads");
        let device = device_identity(source_dir.path()).unwrap();
        let send = |config: S3BackupConfig| {
            let (source, store, dir, source_images) =
                (&source, &store, source_dir.path(), &source_images);
            async move {
                let mut summary = SyncSummary::default();
                run_sync(
                    source,
                    store,
                    &config,
                    dir,
                    Some(source_images),
                    None,
                    &mut summary,
                )
                .await
                .unwrap();
                summary
            }
        };
        let receive = |config: S3BackupConfig| {
            let (target, store, dir) = (&target, &store, target_dir.path());
            let downloads = &target_downloads;
            async move {
                let mut summary = SyncSummary::default();
                run_sync(
                    target,
                    store,
                    &config,
                    dir,
                    None,
                    Some(downloads),
                    &mut summary,
                )
                .await
                .unwrap();
                summary
            }
        };
        let folder = source_dir.path().join("example");
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        std::fs::write(
            folder.join("nested/sample.txt"),
            b"cloud sync original file",
        )
        .unwrap();
        let old_path = source_dir.path().join("unconfirmed.txt");
        std::fs::write(&old_path, b"must not be read without local provenance").unwrap();
        let mut trusted_file = build_item(
            &source_images,
            &ClipboardPayload::Files(vec![folder.to_string_lossy().into_owned()].into()),
        )
        .unwrap()
        .unwrap();
        trusted_file.is_favorite = true;
        let old_file = build_item(
            &source_images,
            &ClipboardPayload::Files(vec![old_path.to_string_lossy().into_owned()].into()),
        )
        .unwrap()
        .unwrap();
        items::insert_item(&source, &trusted_file).await.unwrap();
        items::insert_item(&source, &old_file).await.unwrap();
        crate::db::sync_files::remember_source(
            &source,
            &trusted_file.id,
            &device,
            &trusted_file,
            None,
        )
        .await
        .unwrap();
        let mut favorite_text = build_item(
            &source_images,
            &ClipboardPayload::Text(TextPayload {
                text: "favorite text".into(),
                html: None,
                rtf: None,
            }),
        )
        .unwrap()
        .unwrap();
        favorite_text.is_favorite = true;
        items::insert_item(&source, &favorite_text).await.unwrap();
        insert_text(&source, &source_images, "regular text").await;
        insert_text(&source, &source_images, "https://example.test/cloud-sync").await;

        source_config.sync_scope = SyncScope {
            range: RecordRange::Categories,
            categories: vec![SyncCategory::PlainText],
            favorites_only: true,
            ..SyncScope::default()
        };
        let purge = db_sync::record_purge_event_exec(
            &source,
            &db_sync::PurgePredicate::Clear {
                keep_favorite: false,
                keep_pinned: false,
            },
        )
        .await
        .unwrap();
        let mut target_config = source_config.clone();
        assert_eq!(send(source_config.clone()).await.pushed_items, 1);
        let state: SyncState = read_state(&state_path(source_dir.path(), &source_config))
            .unwrap()
            .unwrap();
        assert_eq!(state.skipped_purges.get(&purge.id), Some(&purge.deleted_at));
        assert_eq!(receive(target_config.clone()).await.pulled_items, 1);
        assert!(items::find_item_by_id(&target, &trusted_file.id)
            .await
            .unwrap()
            .is_none());
        assert!(items::find_item_by_id(&target, &favorite_text.id)
            .await
            .unwrap()
            .is_some());

        source_config.sync_scope = SyncScope::default();
        target_config.sync_scope = SyncScope {
            range: RecordRange::Files,
            favorites_only: true,
            ..SyncScope::default()
        };
        assert_eq!(send(source_config.clone()).await.pushed_items, 5);
        assert_eq!(receive(target_config.clone()).await.pulled_items, 1);
        assert_eq!(
            items::find_item_by_id(&target, &trusted_file.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            trusted_file.content
        );
        assert!(items::find_item_by_id(&target, &favorite_text.id)
            .await
            .unwrap()
            .is_some());
        assert!(items::find_item_by_id(&target, &old_file.id)
            .await
            .unwrap()
            .is_none());
        assert!(!target_downloads.exists());

        source_config.sync_scope.file_contents = true;
        target_config.sync_scope.file_contents = true;
        let sent = send(source_config.clone()).await;
        assert_eq!(sent.pushed_file_archives, 1);
        assert_eq!(sent.files_unavailable, 1);
        assert_eq!(receive(target_config.clone()).await.pulled_file_archives, 1);
        let restored = items::find_item_by_id(&target, &trusted_file.id)
            .await
            .unwrap()
            .unwrap();
        assert!(Path::new(&restored.content).starts_with(&target_downloads));
        assert_eq!(
            std::fs::read(Path::new(&restored.content).join("nested/sample.txt")).unwrap(),
            b"cloud sync original file"
        );

        target_config.sync_scope = SyncScope::default();
        assert_eq!(receive(target_config.clone()).await.pulled_items, 3);
        assert_eq!(receive(target_config.clone()).await.pulled_items, 0);
        assert_eq!(
            items::find_item_by_id(&target, &trusted_file.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            restored.content
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&target)
            .await
            .unwrap();
        assert_eq!(count, 5);

        // Recopying a legacy file authorizes its current local path and schedules a new delta.
        crate::db::sync_files::remember_source(&source, &old_file.id, &device, &old_file, None)
            .await
            .unwrap();
        assert_eq!(send(source_config.clone()).await.pushed_file_archives, 1);
        target_config.sync_scope.file_contents = true;
        assert_eq!(receive(target_config).await.pulled_file_archives, 1);
        let local = items::find_item_by_id(&target, &old_file.id)
            .await
            .unwrap()
            .unwrap();
        assert!(Path::new(&local.content).starts_with(&target_downloads));
        assert_eq!(
            std::fs::read(local.content).unwrap(),
            b"must not be read without local provenance"
        );
    }

    #[tokio::test]
    async fn scoped_sync_uploads_and_receives_originals_after_metadata_only() {
        exchange_scopes_and_originals(
            Arc::new(InMemory::new()),
            S3BackupConfig {
                backup_password: PASSWORD.into(),
                ..Default::default()
            },
        )
        .await;
    }

    #[tokio::test]
    async fn scoped_sync_and_originals_over_webdav_http() {
        let server = crate::backup::webdav::test_server::TestServer::start();
        let config = S3BackupConfig {
            provider: "webdav".into(),
            webdav_url: server.endpoint(),
            webdav_username: "test-user".into(),
            webdav_password: "test-app-password".into(),
            backup_password: PASSWORD.into(),
            prefix: "test/scopes".into(),
            ..Default::default()
        };
        exchange_scopes_and_originals(s3::build_client(&config).unwrap(), config).await;
    }

    #[tokio::test]
    #[ignore = "requires independently provisioned local S3 and WebDAV test servers"]
    async fn scoped_sync_and_originals_over_live_s3_and_webdav() {
        let suffix = Uuid::new_v4().simple().to_string();
        let config = S3BackupConfig {
            endpoint: std::env::var("ECO_CLOUD_TEST_S3").unwrap(),
            access_key_id: "ecopaste-qa".into(),
            secret_access_key: "ecopaste-qa-local-only".into(),
            bucket: "ecopaste-qa".into(),
            region: "us-east-1".into(),
            backup_password: PASSWORD.into(),
            prefix: format!("isolated/{suffix}"),
            ..Default::default()
        };
        exchange_scopes_and_originals(s3::build_client(&config).unwrap(), config.clone()).await;
        let config = S3BackupConfig {
            provider: "webdav".into(),
            webdav_url: std::env::var("ECO_CLOUD_TEST_DAV").unwrap(),
            webdav_username: "ecopaste-qa".into(),
            webdav_password: "ecopaste-qa-local-only".into(),
            ..config
        };
        exchange_scopes_and_originals(s3::build_client(&config).unwrap(), config).await;
    }

    async fn insert_text(pool: &sqlx::SqlitePool, images: &ImageStore, text: &str) {
        let item = build_item(
            images,
            &ClipboardPayload::Text(TextPayload {
                text: text.to_owned(),
                html: None,
                rtf: None,
            }),
        )
        .unwrap()
        .unwrap();
        items::insert_item(pool, &item).await.unwrap();
    }

    #[tokio::test]
    async fn sync_backfills_existing_rich_formats_without_replaying_seen_rows() {
        use crate::db::formats::{find_item_formats, FORMAT_HTML, FORMAT_RTF};
        use crate::db::models::ClipboardSubKind;

        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let config = S3BackupConfig {
            backup_password: PASSWORD.into(),
            ..Default::default()
        };
        let source = memory_pool().await;
        let target = memory_pool().await;
        let source_dir = tempfile::tempdir().unwrap();
        let target_dir = tempfile::tempdir().unwrap();
        let images = ImageStore::for_test(source_dir.path().join("images"));
        let sender = device_identity(source_dir.path()).unwrap();
        let receiver = device_identity(target_dir.path()).unwrap();
        let formats = vec![
            ItemFormat {
                format: FORMAT_HTML.into(),
                data: b"<b>alternate representations</b>".to_vec(),
            },
            ItemFormat {
                format: FORMAT_RTF.into(),
                data: b"{\\rtf1 \'e9\x82}".to_vec(),
            },
        ];
        let mut item = build_item(
            &images,
            &ClipboardPayload::Text(TextPayload {
                text: "alternate representations".into(),
                html: None,
                rtf: Some(String::from_utf8_lossy(&formats[1].data).into_owned()),
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Rtf));
        item.sync_rev = Some(Utc::now());
        items::upsert_item_with_formats(&source, &item, &formats)
            .await
            .unwrap();
        let mut receiver_item = item.clone();
        receiver_item.note = Some("newer note".into());
        receiver_item.sync_rev = item.sync_rev.map(|rev| rev + chrono::Duration::seconds(1));
        items::insert_item(&target, &receiver_item).await.unwrap();
        assert!(find_item_formats(&target, &item.id)
            .await
            .unwrap()
            .is_empty());

        let legacy = serde_json::json!({ "items": [&item], "tombstones": [] });
        let old_path = StorePath::from(delta_key(&config, &sender, 0));
        store
            .put(
                &old_path,
                seal_bytes(&serde_json::to_vec(&legacy).unwrap(), PASSWORD)
                    .unwrap()
                    .into(),
            )
            .await
            .unwrap();
        let old_state = SyncState {
            device_id: Some(sender.clone()),
            next_push_seq: 1,
            push_item_cursor: item.sync_rev.map(|rev| (rev, item.id.clone())),
            ..Default::default()
        };
        save_state(&state_path(source_dir.path(), &config), &old_state).unwrap();
        let mut source_summary = SyncSummary::default();
        run_sync(
            &source,
            &store,
            &config,
            source_dir.path(),
            None,
            None,
            &mut source_summary,
        )
        .await
        .unwrap();
        assert_eq!(source_summary.pushed_items, 0);
        let backfill_path = StorePath::from(delta_key(&config, &sender, 1));
        let delta = load_remote_delta(&store, &backfill_path, PASSWORD)
            .await
            .unwrap();
        assert_eq!(delta.item_formats.get(&item.id), Some(&formats));
        assert!(delta.items.is_empty());
        assert_eq!(delta.format_backfill[0].id, item.id);
        let deleted = memory_pool().await;
        assert!(
            !db_sync::merge_remote_item(&deleted, &item, &formats, false)
                .await
                .unwrap()
        );
        assert!(items::find_item_by_id(&deleted, &item.id)
            .await
            .unwrap()
            .is_none());
        assert!(load_remote_delta(&store, &old_path, PASSWORD)
            .await
            .unwrap()
            .item_formats
            .is_empty());

        // An older receiver already consumed both objects, including the new field it ignored.
        let old_state = SyncState {
            device_id: Some(receiver),
            pulled: HashMap::from([(sender, 1)]),
            push_item_cursor: receiver_item.sync_rev.map(|rev| (rev, item.id.clone())),
            ..Default::default()
        };
        save_state(&state_path(target_dir.path(), &config), &old_state).unwrap();
        let mut summary = SyncSummary::default();
        run_sync(
            &target,
            &store,
            &config,
            target_dir.path(),
            None,
            None,
            &mut summary,
        )
        .await
        .unwrap();
        assert_eq!(summary.pulled_items, 1);
        assert_eq!(find_item_formats(&target, &item.id).await.unwrap(), formats);
        let actual = items::find_item_by_id(&target, &item.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual.note, receiver_item.note);
        assert_eq!(actual.sync_rev, receiver_item.sync_rev);
        let mut summary = SyncSummary::default();
        run_sync(
            &target,
            &store,
            &config,
            target_dir.path(),
            None,
            None,
            &mut summary,
        )
        .await
        .unwrap();
        assert_eq!(summary.pulled_items, 0);
    }

    async fn exchange_first_page(store: Arc<dyn ObjectStore>, config: S3BackupConfig) {
        let sender = memory_pool().await;
        let receiver = memory_pool().await;
        let sender_dir = tempfile::tempdir().unwrap();
        let receiver_dir = tempfile::tempdir().unwrap();
        let sender_images = ImageStore::for_test(sender_dir.path().join("images"));
        let receiver_images = ImageStore::for_test(receiver_dir.path().join("images"));
        insert_text(&sender, &sender_images, "first page").await;

        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 3)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let bytes = png.into_inner();
        let image = build_item(
            &sender_images,
            &ClipboardPayload::Image(ImagePayload {
                bytes: bytes.clone(),
                width: 2,
                height: 3,
            }),
        )
        .unwrap()
        .unwrap();
        items::insert_item(&sender, &image).await.unwrap();

        let mut summary = SyncSummary::default();
        run_sync(
            &sender,
            &store,
            &config,
            sender_dir.path(),
            Some(&sender_images),
            None,
            &mut summary,
        )
        .await
        .unwrap();
        assert_eq!(summary.pushed_items, 2);
        let device = device_identity(sender_dir.path()).unwrap();
        let path = StorePath::from(delta_key(&config, &device, 0));
        assert!(store.head(&path).await.is_ok());
        let image_path = StorePath::from(image_key(&config, &image.content_hash));
        let sealed_image = store.get(&image_path).await.unwrap().bytes().await.unwrap();

        let mut summary = SyncSummary::default();
        run_sync(
            &receiver,
            &store,
            &config,
            receiver_dir.path(),
            Some(&receiver_images),
            None,
            &mut summary,
        )
        .await
        .unwrap();
        assert_eq!(summary.pulled_items, 2);
        assert_eq!(summary.pulled_images, 1);
        let origin = receiver_images.origin_path(&image.content);
        assert_eq!(std::fs::read(&origin).unwrap(), bytes);
        assert!(image::open(origin).is_ok());
        let state: SyncState = read_state(&state_path(receiver_dir.path(), &config))
            .unwrap()
            .unwrap();
        assert_eq!(state.pulled.get(&device), Some(&0));

        let mut summary = SyncSummary::default();
        run_sync(
            &receiver,
            &store,
            &config,
            receiver_dir.path(),
            Some(&receiver_images),
            None,
            &mut summary,
        )
        .await
        .unwrap();
        assert_eq!(summary.pulled_items, 0);
        assert_eq!(summary.pulled_images, 0);
        assert_eq!(
            store.get(&image_path).await.unwrap().bytes().await.unwrap(),
            sealed_image
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&receiver)
            .await
            .unwrap();
        assert_eq!(rows, 2);
    }

    #[tokio::test]
    async fn first_page_transfers_text_and_image_between_databases() {
        exchange_first_page(
            Arc::new(InMemory::new()),
            S3BackupConfig {
                backup_password: PASSWORD.into(),
                ..S3BackupConfig::default()
            },
        )
        .await;
    }

    #[tokio::test]
    async fn webdav_only_transfers_first_page_between_databases() {
        let server = crate::backup::webdav::test_server::TestServer::start();
        let config = S3BackupConfig {
            provider: "webdav".into(),
            webdav_url: server.endpoint(),
            webdav_username: "test-user".into(),
            webdav_password: "test-app-password".into(),
            backup_password: PASSWORD.into(),
            prefix: "test/history".into(),
            ..Default::default()
        };
        let store = s3::build_client(&config).unwrap();
        exchange_first_page(store, config).await;
    }

    #[tokio::test]
    async fn switching_destination_replays_history_and_resumes_previous_target() {
        let pool = memory_pool().await;
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let dir = tempfile::tempdir().unwrap();
        let images = ImageStore::for_test(dir.path().join("images"));
        let a = S3BackupConfig {
            prefix: "a".into(),
            backup_password: PASSWORD.into(),
            ..Default::default()
        };
        let b = S3BackupConfig {
            prefix: "b".into(),
            ..a.clone()
        };
        let legacy = SyncState {
            device_id: Some(Uuid::new_v4().to_string()),
            next_push_seq: 51,
            push_item_cursor: Some((Utc::now() + chrono::Duration::days(1), "legacy".into())),
            pulled: HashMap::from([("peer".into(), 17)]),
            ..SyncState::default()
        };
        let legacy_path = dir.path().join("sync.json");
        save_state(&legacy_path, &legacy).unwrap();
        let device = legacy.device_id.as_deref().unwrap();
        insert_text(&pool, &images, "existing history").await;

        for (config, pushed_items) in [(&a, 1), (&b, 1), (&a, 0)] {
            let mut summary = SyncSummary::default();
            run_sync(
                &pool,
                &store,
                config,
                dir.path(),
                Some(&images),
                None,
                &mut summary,
            )
            .await
            .unwrap();
            assert_eq!(summary.pushed_items, pushed_items);
            let scoped: SyncState = read_state(&state_path(dir.path(), config))
                .unwrap()
                .unwrap();
            assert_eq!(scoped.next_push_seq, 1);
            assert!(scoped.pulled.is_empty());
            let page = load_remote_delta(
                &store,
                &StorePath::from(delta_key(config, device, 0)),
                PASSWORD,
            )
            .await
            .unwrap();
            assert_eq!(page.items[0].content, "existing history");
        }
        let preserved_legacy: SyncState = read_state(&legacy_path).unwrap().unwrap();
        assert_eq!(preserved_legacy.next_push_seq, 51);
    }

    #[tokio::test]
    async fn failed_checkpoint_retries_without_replacing_remote_delta() {
        let pool = memory_pool().await;
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let config = S3BackupConfig {
            backup_password: PASSWORD.into(),
            ..Default::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let images = ImageStore::for_test(dir.path().join("images"));
        let device = device_identity(dir.path()).unwrap();
        let path = state_path(dir.path(), &config);
        let run = SyncRun {
            pool: &pool,
            client: &store,
            config: &config,
            state_path: &path,
            device_id: &device,
            images: Some(&images),
            downloads: None,
        };
        let mut state = SyncState {
            device_id: Some(device.clone()),
            ..Default::default()
        };
        save_state(&path, &state).unwrap();
        let previous = path.with_extension("previous");
        std::fs::rename(&path, &previous).unwrap();
        std::fs::create_dir(&path).unwrap();
        insert_text(&pool, &images, "observed before checkpoint failure").await;
        assert!(push_deltas(&run, &mut state, &mut SyncSummary::default())
            .await
            .is_err());
        let first = StorePath::from(delta_key(&config, &device, 0));
        let observed = store.get(&first).await.unwrap().bytes().await.unwrap();

        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&previous, &path).unwrap();
        insert_text(&pool, &images, "added before retry").await;
        run_sync(
            &pool,
            &store,
            &config,
            dir.path(),
            Some(&images),
            None,
            &mut SyncSummary::default(),
        )
        .await
        .unwrap();
        assert_eq!(
            store.get(&first).await.unwrap().bytes().await.unwrap(),
            observed
        );
        let retry = StorePath::from(delta_key(&config, &device, 1));
        assert_eq!(
            load_remote_delta(&store, &retry, PASSWORD)
                .await
                .unwrap()
                .items
                .len(),
            2
        );

        // 模拟旧序号已被压缩且游标损坏，不能在现有远端最大序号之前追加。
        store.delete(&first).await.unwrap();
        std::fs::write(&path, b"{").unwrap();
        run_sync(
            &pool,
            &store,
            &config,
            dir.path(),
            Some(&images),
            None,
            &mut SyncSummary::default(),
        )
        .await
        .unwrap();
        assert!(matches!(
            store.head(&first).await,
            Err(object_store::Error::NotFound { .. })
        ));
        assert!(store
            .head(&StorePath::from(delta_key(&config, &device, 2)))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn first_remote_delta_is_selected_once() {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let config = s3::S3BackupConfig::default();
        let path = StorePath::from(delta_key(&config, "sender", 0));
        store.put(&path, PutPayload::default()).await.unwrap();

        let mut state = SyncState::default();
        assert_eq!(
            pending_deltas(&store, &config, &state, "receiver")
                .await
                .unwrap(),
            vec![("sender".into(), 0, path)]
        );
        state.pulled.insert("sender".into(), 0);
        state
            .format_progress
            .entry("sender".into())
            .or_default()
            .advance(RICH_TEXT_LANES, 0, 0);
        assert!(pending_deltas(&store, &config, &state, "receiver")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn missing_or_corrupt_delta_is_reported_as_failure() {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let path = StorePath::from("device/1.bin");
        assert!(load_remote_delta(&store, &path, "password").await.is_err());
        store
            .put(&path, PutPayload::from_static(b"invalid"))
            .await
            .unwrap();
        assert!(load_remote_delta(&store, &path, "password").await.is_err());
    }

    #[tokio::test]
    async fn failed_delta_does_not_advance_the_device_cursor() {
        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let path = StorePath::from("device/1.bin");
        let mut state = SyncState::default();
        let failed = apply_then_advance(&mut state, "device", 1, async {
            load_remote_delta(&store, &path, "password").await?;
            Ok(())
        })
        .await;
        assert!(failed.is_err());
        assert!(!state.pulled.contains_key("device"));

        let payload = DeltaPayload {
            items: vec![],
            tombstones: vec![],
            purges: vec![],
            item_formats: HashMap::new(),
            format_backfill: Vec::new(),
        };
        let sealed = seal_bytes(&serde_json::to_vec(&payload).unwrap(), "password").unwrap();
        store.put(&path, PutPayload::from(sealed)).await.unwrap();
        apply_then_advance(&mut state, "device", 1, async {
            load_remote_delta(&store, &path, "password").await?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(state.pulled.get("device"), Some(&1));
    }
}
