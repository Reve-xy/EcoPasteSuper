use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::core::{paths, Result};
use crate::db::DatabaseState;
use crate::settings::{Settings, SettingsStore};
use crate::window::WindowStateStore;

const SETTINGS_UPDATED_EVENT: &str = "settings://updated";
const CLIPBOARD_UPDATED_EVENT: &str = "clipboard://updated";
const STORAGE_CONTENT_DIRS: [&str; 4] = ["db", "resources", "config", "state"];
const CUSTOM_STORAGE_CONTAINER_DIR: &str = "EcoPasteData";

/// 偏好页侧栏展示的本地存储占用概览。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageUsage {
    pub total_bytes: u64,
    pub database_bytes: u64,
    pub resources_bytes: u64,
    pub settings_bytes: u64,
}

/// 清理本地资源缓存后的结果，用于前端展示与刷新侧栏存储占用。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanCacheResult {
    pub removed_files: u64,
    pub removed_bytes: u64,
    pub storage_usage: StorageUsage,
}

/// 当前数据目录位置及是否已切到自定义目录。
pub type StorageLocation = crate::core::paths::StorageLocation;

/// 更改或还原数据目录后的刷新结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeStorageLocationResult {
    pub location: StorageLocation,
    pub storage_usage: StorageUsage,
    /// 目标目录已有数据，本次只切换了指向、没有迁移时为 true。
    pub adopted_existing: bool,
}

/// 偏好页允许打开的固定本地目录，避免前端传入任意文件系统路径。
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreferenceDirectoryTarget {
    Data,
    Logs,
}

/// 读取当前真实数据目录位置。
#[tauri::command]
pub async fn get_storage_location(app: AppHandle) -> Result<StorageLocation> {
    crate::core::paths::storage_location(&app)
}

/// 统计当前 `env_dir()` 数据目录的递归总占用，并拆分常见分项供侧栏展示。
#[tauri::command]
pub async fn get_storage_usage(app: AppHandle) -> Result<StorageUsage> {
    let total_bytes = dir_size(&crate::core::paths::app_data_dir(&app)?)?;
    let database_bytes = database_bytes(&app)?;
    let resources_bytes = dir_size(&crate::core::paths::resources_dir(&app)?)?;
    let settings_bytes = settings_bytes(&app)?;

    Ok(StorageUsage {
        total_bytes,
        database_bytes,
        resources_bytes,
        settings_bytes,
    })
}

/// 将数据目录迁移到用户选择的父目录下，并热切换当前运行时状态。
#[tauri::command]
pub async fn change_storage_location(
    app: AppHandle,
    db: tauri::State<'_, DatabaseState>,
    target_parent_dir: String,
) -> Result<ChangeStorageLocationResult> {
    let target = crate::core::paths::custom_data_dir(Path::new(&target_parent_dir));
    switch_storage_location(app, db.inner(), target).await
}

/// 将数据目录迁回默认位置，并热切换当前运行时状态。
#[tauri::command]
pub async fn reset_storage_location(
    app: AppHandle,
    db: tauri::State<'_, DatabaseState>,
) -> Result<ChangeStorageLocationResult> {
    let target = crate::core::paths::default_data_dir(&app)?;
    switch_storage_location(app, db.inner(), target).await
}

/// 删除资源目录中不再被历史记录或资源索引引用的文件。
#[tauri::command]
pub async fn clean_resource_cache(
    app: AppHandle,
    db: tauri::State<'_, DatabaseState>,
) -> Result<CleanCacheResult> {
    let pool = db.pool().await;
    let resources_dir = crate::core::paths::resources_dir(&app)?;
    let image_files = referenced_image_files(&pool).await?;
    let app_icon_files = referenced_app_icon_files(&pool).await?;
    let file_icon_files = referenced_file_icon_files(&pool).await?;

    let mut removed = CleanCacheStats::default();
    clean_sharded_files(
        &resources_dir.join("clipboard-images").join("origin"),
        &image_files,
        &mut removed,
    )?;
    clean_sharded_files(
        &resources_dir.join("clipboard-images").join("thumbnails"),
        &image_files,
        &mut removed,
    )?;
    clean_flat_files(
        &resources_dir.join("app-icons"),
        &app_icon_files,
        &mut removed,
    )?;
    clean_flat_files(
        &resources_dir.join("file-icons"),
        &file_icon_files,
        &mut removed,
    )?;

    Ok(CleanCacheResult {
        removed_files: removed.files,
        removed_bytes: removed.bytes,
        storage_usage: get_storage_usage(app).await?,
    })
}

/// 在系统文件管理器中打开偏好页本地数据相关目录。
#[tauri::command]
pub async fn open_preference_directory(
    app: AppHandle,
    target: PreferenceDirectoryTarget,
) -> Result<()> {
    let path = match target {
        PreferenceDirectoryTarget::Data => crate::core::paths::app_data_dir(&app)?,
        PreferenceDirectoryTarget::Logs => app
            .path()
            .app_log_dir()
            .context("failed to resolve app log dir")?,
    };

    fs::create_dir_all(&path).with_context(|| format!("failed to create directory {path:?}"))?;
    let path_str = path
        .to_str()
        .ok_or_else(|| anyhow::Error::msg("directory path is not valid utf-8"))?;

    app.opener()
        .open_path(path_str, None::<&str>)
        .map_err(|err| anyhow::Error::msg(err.to_string()))?;

    Ok(())
}

async fn switch_storage_location(
    app: AppHandle,
    db: &DatabaseState,
    target: PathBuf,
) -> Result<ChangeStorageLocationResult> {
    let storage_paths = app.state::<paths::StoragePaths>();
    let _switch = storage_paths.switch_lock.lock().await;
    let current = paths::app_data_dir(&app)?;
    let default = paths::default_data_dir(&app)?;

    // 回落状态下运行时已经在默认目录，只差提交指向：不关库、不动数据。
    if paths::is_storage_fallback_active(&app) && target == default {
        storage_paths.commit(target)?;

        return current_storage_result(&app, false).await;
    }

    if current == target {
        return current_storage_result(&app, false).await;
    }

    reject_nested_storage_move(&current, &target)?;
    if target != default {
        crate::core::paths::validate_storage_target(&target)?;
    }

    let _pause_guard = pause_watcher(&app);
    // 目标目录已有数据时只切换指向：既不覆盖目标，也不删除当前目录的数据。
    let adopted_existing = target != default && storage_has_data(&target);
    let mut switch_result = Ok(());
    db.close_and_replace(|| async {
        let next = async {
            if !adopted_existing {
                copy_storage_data(&current, &target)?;
            }

            open_and_bind_storage(&app, &storage_paths, &target).await
        }
        .await;
        match next {
            Ok(pool) => Ok(pool),
            Err(err) => {
                switch_result = Err(err);
                crate::db::init(&app).await
            }
        }
    })
    .await?;
    switch_result?;

    if !adopted_existing {
        remove_old_storage_data(&app, &current)?;
    }
    let settings = app.state::<SettingsStore>().snapshot();
    emit_settings_updated(&app, &settings);
    emit_clipboard_imported(&app);

    current_storage_result(&app, adopted_existing).await
}

async fn current_storage_result(
    app: &AppHandle,
    adopted_existing: bool,
) -> Result<ChangeStorageLocationResult> {
    Ok(ChangeStorageLocationResult {
        location: paths::storage_location(app)?,
        storage_usage: get_storage_usage(app.clone()).await?,
        adopted_existing,
    })
}

fn reject_nested_storage_move(current: &Path, target: &Path) -> Result<()> {
    if target.starts_with(current) || current.starts_with(target) {
        return Err(anyhow::anyhow!("新旧数据目录不能互相包含").into());
    }

    Ok(())
}

/// 把 `src` 的数据内容复制到 `dst`，并在 `dst` 写入 identity。
///
/// 目标里已有的同名条目先改名暂存，全部拷贝成功后再删除；中途失败则把目标恢复原样，
/// 迁移失败或拷贝到一半都不会丢目标数据。
fn copy_storage_data(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("failed to create storage dir {dst:?}"))?;

    let mut stash = MigrationStash::default();
    if let Err(err) = copy_storage_contents(src, dst, &mut stash, replace_path) {
        stash.rollback();

        return Err(err);
    }
    stash.commit()?;

    crate::core::paths::write_storage_identity(dst)
}

/// 逐个复制数据内容目录；`copy` 注入单个条目的复制方式，便于单测模拟中途失败。
fn copy_storage_contents(
    src: &Path,
    dst: &Path,
    stash: &mut MigrationStash,
    mut copy: impl FnMut(&Path, &Path, &mut MigrationStash) -> Result<()>,
) -> Result<()> {
    for name in STORAGE_CONTENT_DIRS {
        copy(&src.join(name), &dst.join(name), stash)?;
    }

    Ok(())
}

/// 目标目录是否已有 EcoPaste 数据：有 identity 文件，且任一内容目录非空。
fn storage_has_data(dir: &Path) -> bool {
    if !crate::core::paths::has_storage_identity(dir) {
        return false;
    }

    STORAGE_CONTENT_DIRS
        .iter()
        .any(|name| dir_has_entries(&dir.join(name)))
}

fn dir_has_entries(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

fn remove_old_storage_data(app: &AppHandle, old: &Path) -> Result<()> {
    let default = crate::core::paths::default_data_dir(app)?;
    if old == default {
        remove_bootstrap_storage_payload(old)?;
        return Ok(());
    }

    remove_custom_storage_root(old)?;

    Ok(())
}

fn remove_custom_storage_root(old: &Path) -> Result<()> {
    if old.exists() {
        fs::remove_dir_all(old)
            .with_context(|| format!("failed to remove old data dir {old:?}"))?;
    }

    let Some(container) = old.parent() else {
        return Ok(());
    };
    if container.file_name().and_then(|name| name.to_str()) != Some(CUSTOM_STORAGE_CONTAINER_DIR) {
        return Ok(());
    }

    match fs::remove_dir(container) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(err) => {
            Err(anyhow::anyhow!("failed to remove old data container {container:?}: {err}").into())
        }
    }
}

fn remove_bootstrap_storage_payload(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }

    for entry in
        fs::read_dir(dir).with_context(|| format!("failed to read old data dir {dir:?}"))?
    {
        let entry = entry.with_context(|| format!("failed to read entry under {dir:?}"))?;
        if entry.file_name() == "storage.json" {
            continue;
        }

        remove_path(&entry.path())?;
    }

    Ok(())
}

/// 迁移暂存条目的文件名后缀：目标原有的 `db` 先改名为 `db.ecopaste-migrating`。
const MIGRATING_SUFFIX: &str = "ecopaste-migrating";

/// 被改名挪开的目标条目；目标原本不存在时 `temp` 为 `None`。
struct StashedPath {
    original: PathBuf,
    temp: Option<PathBuf>,
}

/// 目标目录的暂存账本：记录本次迁移动过的每个目标条目，供成功后清理、失败后回滚。
#[derive(Default)]
struct MigrationStash {
    entries: Vec<StashedPath>,
}

impl MigrationStash {
    /// 把 `original` 挪开（存在时），之后调用方只管往 `original` 写新内容。
    fn stash(&mut self, original: &Path) -> Result<()> {
        let temp = migrating_path(original);

        // 上次迁移被中断留下的暂存：里面才是目标原有数据，先放回原位。
        if temp.exists() {
            restore_stashed(&temp, original)?;
        }

        if !original.exists() {
            self.entries.push(StashedPath {
                original: original.to_path_buf(),
                temp: None,
            });

            return Ok(());
        }

        fs::rename(original, &temp)
            .with_context(|| format!("failed to stash {original:?} before replacing"))?;
        self.entries.push(StashedPath {
            original: original.to_path_buf(),
            temp: Some(temp),
        });

        Ok(())
    }

    /// 迁移成功：删除全部暂存。
    fn commit(self) -> Result<()> {
        for temp in self
            .entries
            .iter()
            .filter_map(|entry| entry.temp.as_deref())
        {
            remove_path(temp)?;
        }

        Ok(())
    }

    /// 迁移失败：删掉写了一半的新内容，把暂存放回原位。
    fn rollback(&self) {
        for entry in self.entries.iter().rev() {
            if entry.original.exists() {
                if let Err(err) = remove_path(&entry.original) {
                    log::error!("remove partially copied {:?} failed: {err}", entry.original);
                }
            }

            let Some(temp) = &entry.temp else {
                continue;
            };
            if let Err(err) = fs::rename(temp, &entry.original) {
                log::error!(
                    "restore stashed {temp:?} to {:?} failed: {err}",
                    entry.original
                );
            }
        }
    }
}

fn migrating_path(original: &Path) -> PathBuf {
    let name = original
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();

    original.with_file_name(format!("{name}.{MIGRATING_SUFFIX}"))
}

fn restore_stashed(temp: &Path, original: &Path) -> Result<()> {
    if original.exists() {
        remove_path(original)?;
    }
    fs::rename(temp, original)
        .with_context(|| format!("failed to restore stashed {temp:?} to {original:?}"))?;

    Ok(())
}

/// 用 `src` 替换 `dst`：`dst` 原有内容先经 `stash` 挪开，`src` 不存在时只清空 `dst`。
fn replace_path(src: &Path, dst: &Path, stash: &mut MigrationStash) -> Result<()> {
    stash.stash(dst)?;

    if !src.exists() {
        return Ok(());
    }

    if src.is_dir() {
        copy_dir_all(src, dst)?;
        return Ok(());
    }

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent dir {parent:?}"))?;
    }
    fs::copy(src, dst).with_context(|| format!("failed to copy {src:?} to {dst:?}"))?;

    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    if path.is_dir() {
        fs::remove_dir_all(path).with_context(|| format!("failed to remove {path:?}"))?;
        return Ok(());
    }

    fs::remove_file(path).with_context(|| format!("failed to remove {path:?}"))?;
    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).with_context(|| format!("failed to create dir {dst:?}"))?;
    for entry in fs::read_dir(src).with_context(|| format!("failed to read dir {src:?}"))? {
        let entry = entry.with_context(|| format!("failed to read entry under {src:?}"))?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let metadata = entry
            .metadata()
            .with_context(|| format!("failed to read metadata at {src_path:?}"))?;

        if metadata.is_dir() {
            copy_dir_all(&src_path, &dst_path)?;
            continue;
        }

        fs::copy(&src_path, &dst_path)
            .with_context(|| format!("failed to copy {src_path:?} to {dst_path:?}"))?;
    }
    Ok(())
}

/// 先准备目标数据库和需要读取的状态，然后提交指向并更新仓库。调用期间数据库切换锁仍持有。
async fn open_and_bind_storage(
    app: &AppHandle,
    storage_paths: &paths::StoragePaths,
    target: &Path,
) -> Result<SqlitePool> {
    crate::backup::recover_pending_overwrite(target)?;
    let settings = SettingsStore::prepare_rebase(paths::config_dir_in(target))?;
    let windows = WindowStateStore::prepare_rebase(paths::state_dir_in(target))?;
    let pool = crate::db::init::init_in(target).await?;
    let apps = crate::db::apps::list_all_apps(&pool).await?;
    let resources = paths::resources_dir_in(target);

    storage_paths.commit(target.to_path_buf())?;
    app.state::<SettingsStore>().apply_rebase(settings);
    app.state::<WindowStateStore>().apply_rebase(windows);
    app.state::<crate::clipboard::ImageStore>()
        .rebase(&resources);
    app.state::<crate::clipboard::AppIconStore>()
        .rebase(&resources);
    app.state::<crate::clipboard::FileIconStore>()
        .rebase(&resources);
    app.state::<crate::clipboard::AppsRegistry>()
        .replace_cache(apps);

    Ok(pool)
}

fn emit_settings_updated(app: &AppHandle, settings: &Settings) {
    if let Err(err) = app.emit(SETTINGS_UPDATED_EVENT, settings) {
        log::warn!("emit settings updated event failed: {err}");
    }
}

fn emit_clipboard_imported(app: &AppHandle) {
    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        serde_json::json!({ "imported": true }),
    ) {
        log::warn!("emit clipboard imported event failed: {err}");
    }
}

fn pause_watcher(app: &AppHandle) -> WatcherPauseRestore {
    let pause = app.try_state::<crate::clipboard::WatcherPause>();
    let previous = pause.as_ref().is_some_and(|state| state.is_paused());
    if let Some(state) = pause.as_ref() {
        state.set_paused(true);
    }

    WatcherPauseRestore {
        pause: pause.map(|state| state.inner().clone()),
        previous,
    }
}

struct WatcherPauseRestore {
    pause: Option<crate::clipboard::WatcherPause>,
    previous: bool,
}

impl Drop for WatcherPauseRestore {
    fn drop(&mut self) {
        if let Some(pause) = &self.pause {
            pause.set_paused(self.previous);
        }
    }
}

/// 查询仍被 image 历史记录引用的图片文件名。
async fn referenced_image_files(pool: &SqlitePool) -> Result<HashSet<String>> {
    let rows =
        sqlx::query_scalar::<_, String>("SELECT content FROM clipboard_items WHERE kind = 'image'")
            .fetch_all(pool)
            .await
            .context("failed to query referenced image files")?;

    Ok(rows.into_iter().collect())
}

/// 查询仍被来源应用引用的应用图标文件名。
async fn referenced_app_icon_files(pool: &SqlitePool) -> Result<HashSet<String>> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT icon_file FROM clipboard_apps WHERE icon_file IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .context("failed to query referenced app icon files")?;

    Ok(rows.into_iter().collect())
}

/// 查询仍被文件类型图标索引引用的文件名。
async fn referenced_file_icon_files(pool: &SqlitePool) -> Result<HashSet<String>> {
    let rows = sqlx::query_scalar::<_, String>("SELECT DISTINCT icon_file FROM file_type_icons")
        .fetch_all(pool)
        .await
        .context("failed to query referenced file icon files")?;

    Ok(rows.into_iter().collect())
}

/// 统计 SQLite 主文件与 WAL / SHM sidecar，反映真实数据库占用。
fn database_bytes(app: &AppHandle) -> Result<u64> {
    let db_path = crate::db::db_path(app)?;
    let mut total = file_size(&db_path)?;

    for suffix in ["-wal", "-shm"] {
        total += file_size(Path::new(&format!("{}{}", db_path.display(), suffix)))?;
    }

    Ok(total)
}

#[derive(Default)]
struct CleanCacheStats {
    files: u64,
    bytes: u64,
}

/// 清理平铺目录下没有被引用的文件。
fn clean_flat_files(
    root: &Path,
    referenced_files: &HashSet<String>,
    removed: &mut CleanCacheStats,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }

    for entry in
        fs::read_dir(root).with_context(|| format!("failed to read directory at {root:?}"))?
    {
        let entry = entry.with_context(|| format!("failed to read entry under {root:?}"))?;
        let path = entry.path();
        let metadata = entry
            .metadata()
            .with_context(|| format!("failed to read metadata at {path:?}"))?;

        if metadata.is_dir() {
            clean_flat_files(&path, referenced_files, removed)?;
            remove_dir_if_empty(&path);
            continue;
        }

        remove_unreferenced_file(&path, metadata.len(), referenced_files, removed)?;
    }

    remove_dir_if_empty(root);

    Ok(())
}

/// 清理带分片子目录的缓存文件，保留仍被数据库引用的文件名。
fn clean_sharded_files(
    root: &Path,
    referenced_files: &HashSet<String>,
    removed: &mut CleanCacheStats,
) -> Result<()> {
    clean_flat_files(root, referenced_files, removed)
}

/// 文件名不在引用集合中时删除该文件，并累计删除数量与字节数。
fn remove_unreferenced_file(
    path: &Path,
    file_bytes: u64,
    referenced_files: &HashSet<String>,
    removed: &mut CleanCacheStats,
) -> Result<()> {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(());
    };
    if referenced_files.contains(file_name) {
        return Ok(());
    }

    fs::remove_file(path).with_context(|| format!("failed to remove cache file {path:?}"))?;
    removed.files += 1;
    removed.bytes += file_bytes;

    Ok(())
}

/// 尽力删除空目录；非空、缺失或无权限时由文件清理主流程处理即可。
fn remove_dir_if_empty(path: &Path) {
    let _ = fs::remove_dir(path);
}

/// 统计设置主文件大小。
fn settings_bytes(app: &AppHandle) -> Result<u64> {
    let settings_path = crate::core::paths::config_dir(app)?.join("settings.json");

    file_size(&settings_path)
}

/// 文件不存在时按 0 处理，避免首次启动时显示错误状态。
fn file_size(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }

    Ok(fs::metadata(path)
        .with_context(|| format!("failed to read metadata at {path:?}"))?
        .len())
}

/// 递归统计目录大小；目录不存在时按 0 处理。
fn dir_size(path: &Path) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }

    let mut total = 0;
    for entry in
        fs::read_dir(path).with_context(|| format!("failed to read directory at {path:?}"))?
    {
        let entry = entry.with_context(|| format!("failed to read entry under {path:?}"))?;
        let entry_path = entry.path();
        let metadata = entry
            .metadata()
            .with_context(|| format!("failed to read metadata at {entry_path:?}"))?;

        if metadata.is_dir() {
            total += dir_size(&entry_path)?;
            continue;
        }

        total += metadata.len();
    }

    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("ecopaste-clean-cache-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();

            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn clean_flat_files_removes_only_unreferenced_files() {
        let temp = TempDir::new();
        let root = temp.path().join("app-icons");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("keep.png"), b"keep").unwrap();
        fs::write(root.join("drop.png"), b"drop-this").unwrap();

        let referenced = HashSet::from(["keep.png".to_string()]);
        let mut removed = CleanCacheStats::default();

        clean_flat_files(&root, &referenced, &mut removed).unwrap();

        assert!(root.join("keep.png").exists());
        assert!(!root.join("drop.png").exists());
        assert_eq!(removed.files, 1);
        assert_eq!(removed.bytes, 9);
    }

    #[test]
    fn clean_sharded_files_removes_empty_shard_directories() {
        let temp = TempDir::new();
        let root = temp.path().join("clipboard-images").join("origin");
        let shard = root.join("ab");
        fs::create_dir_all(&shard).unwrap();
        fs::write(shard.join("abandoned.png"), b"x").unwrap();

        let mut removed = CleanCacheStats::default();

        clean_sharded_files(&root, &HashSet::new(), &mut removed).unwrap();

        assert_eq!(removed.files, 1);
        assert!(!shard.exists());
        assert!(!root.exists());
    }

    #[test]
    fn bootstrap_storage_cleanup_keeps_only_manifest() {
        let temp = TempDir::new();
        fs::write(temp.path().join("storage.json"), "{}").unwrap();
        fs::write(temp.path().join(".ecopaste-storage.json"), "{}").unwrap();
        fs::create_dir_all(temp.path().join("db")).unwrap();
        fs::write(temp.path().join("db").join("clipboard.db"), b"db").unwrap();
        fs::create_dir_all(temp.path().join("resources")).unwrap();
        fs::write(temp.path().join("resources").join("image.png"), b"image").unwrap();

        remove_bootstrap_storage_payload(temp.path()).unwrap();

        assert!(temp.path().join("storage.json").exists());
        assert!(!temp.path().join(".ecopaste-storage.json").exists());
        assert!(!temp.path().join("db").exists());
        assert!(!temp.path().join("resources").exists());
    }

    #[test]
    fn remove_custom_storage_root_deletes_empty_container() {
        let temp = TempDir::new();
        let root = temp.path().join("EcoPasteData").join("dev");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config").join("settings.json"), "{}").unwrap();

        remove_custom_storage_root(&root).unwrap();

        assert!(!root.exists());
        assert!(!temp.path().join("EcoPasteData").exists());
    }

    #[test]
    fn remove_custom_storage_root_keeps_container_with_sibling_environment() {
        let temp = TempDir::new();
        let container = temp.path().join("EcoPasteData");
        let root = container.join("dev");
        fs::create_dir_all(root.join("config")).unwrap();
        fs::write(root.join("config").join("settings.json"), "{}").unwrap();
        fs::create_dir_all(container.join("prod")).unwrap();

        remove_custom_storage_root(&root).unwrap();

        assert!(!root.exists());
        assert!(container.exists());
        assert!(container.join("prod").exists());
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn child_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();

        names
    }

    #[test]
    fn storage_has_data_requires_identity_and_content() {
        let temp = TempDir::new();

        assert!(!storage_has_data(temp.path()));

        write(&temp.path().join("db").join("clipboard.db"), "db");
        assert!(!storage_has_data(temp.path()));

        crate::core::paths::write_storage_identity(temp.path()).unwrap();
        assert!(storage_has_data(temp.path()));

        fs::remove_dir_all(temp.path().join("db")).unwrap();
        assert!(!storage_has_data(temp.path()));
    }

    #[test]
    fn copy_storage_data_replaces_target_and_leaves_no_stash() {
        let temp = TempDir::new();
        let (src, dst) = (temp.path().join("src"), temp.path().join("dst"));
        write(&src.join("db").join("clipboard.db"), "new-db");
        write(&src.join("config").join("settings.json"), "new-settings");
        write(&dst.join("db").join("clipboard.db"), "old-db");
        write(&dst.join("resources").join("image.png"), "old-image");

        copy_storage_data(&src, &dst).unwrap();

        assert_eq!(
            fs::read_to_string(dst.join("db").join("clipboard.db")).unwrap(),
            "new-db"
        );
        assert_eq!(
            fs::read_to_string(dst.join("config").join("settings.json")).unwrap(),
            "new-settings"
        );
        // 源里没有 resources：目标原有内容被清掉，与迁移语义一致。
        assert!(!dst.join("resources").exists());
        assert!(crate::core::paths::has_storage_identity(&dst));
        assert_eq!(
            child_names(&dst),
            vec![
                ".ecopaste-storage.json".to_owned(),
                "config".to_owned(),
                "db".to_owned()
            ]
        );
    }

    #[test]
    fn copy_storage_failure_restores_target() {
        let temp = TempDir::new();
        let (src, dst) = (temp.path().join("src"), temp.path().join("dst"));
        write(&src.join("db").join("clipboard.db"), "new-db");
        write(&src.join("config").join("settings.json"), "new-settings");
        write(&dst.join("db").join("clipboard.db"), "old-db");
        write(&dst.join("resources").join("image.png"), "old-image");

        let mut stash = MigrationStash::default();
        let mut calls = 0;
        let result = copy_storage_contents(&src, &dst, &mut stash, |src, dst, stash| {
            calls += 1;
            if calls == 2 {
                return Err(anyhow::anyhow!("disk full").into());
            }

            replace_path(src, dst, stash)
        });
        assert!(result.is_err());
        stash.rollback();

        assert_eq!(
            fs::read_to_string(dst.join("db").join("clipboard.db")).unwrap(),
            "old-db"
        );
        assert!(dst.join("resources").join("image.png").exists());
        assert!(!dst.join("config").exists());
        assert_eq!(
            child_names(&dst),
            vec!["db".to_owned(), "resources".to_owned()]
        );
    }

    #[test]
    fn interrupted_stash_is_restored_before_next_migration() {
        let temp = TempDir::new();
        let target = temp.path().join("db");
        write(&target.join("clipboard.db"), "partial-copy");
        write(&migrating_path(&target).join("clipboard.db"), "precious");

        let mut stash = MigrationStash::default();
        stash.stash(&target).unwrap();
        stash.rollback();

        assert_eq!(
            fs::read_to_string(target.join("clipboard.db")).unwrap(),
            "precious"
        );
        assert!(!migrating_path(&target).exists());
    }
}
