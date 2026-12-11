use std::path::Path;

use anyhow::Context;
use futures::TryStreamExt;
use object_store::path::Path as StorePath;
use object_store::{ObjectStoreExt, PutMode};

use crate::clipboard::file_archive::{pack_files, unpack_files, FILE_ARCHIVE_LIMIT};
use crate::core::{AppError, Result};
use crate::db::models::ClipboardItem;
use crate::db::sync_files as db_files;
use crate::i18n::commands::Key;

use super::{
    app_error_detail_value, app_error_value, db_sync, seal_bytes, sync_prefix, unseal_bytes,
    SyncRun, SyncSummary,
};

/// 原件对象先于对应修订上传，普通增量包仍使用旧版剪贴板记录结构。
fn key(run: &SyncRun<'_>, item: &ClipboardItem) -> StorePath {
    let version = item.updated_at.to_rfc3339();
    let identity = format!("{}:{}:{version}", item.id, item.content_hash);
    let hash = blake3::hash(identity.as_bytes());
    StorePath::from(format!("{}/files/{hash}.enc", sync_prefix(run.config)))
}

pub(super) async fn upload(
    run: &SyncRun<'_>,
    item: &ClipboardItem,
    summary: &mut SyncSummary,
) -> Result<()> {
    let path = key(run, item);
    match run.client.head(&path).await {
        Ok(_) => return Ok(()),
        Err(object_store::Error::NotFound { .. }) => {}
        Err(error) => return Err(app_error_detail_value(Key::CloudSyncFileUpload, error)),
    }
    // 云端历史只有路径字符串，不能将它当成本机授权读取的文件。
    let Some(source) = db_files::find_source(run.pool, item, run.device_id).await? else {
        summary.files_unavailable += 1;
        return Ok(());
    };
    let password = run.config.backup_password.clone();
    let sealed = tauri::async_runtime::spawn_blocking(move || {
        let paths = source
            .paths
            .lines()
            .filter(|path| !path.is_empty())
            .map(Path::new);
        let data = match pack_files(paths) {
            Ok(data) => data,
            Err(error) => {
                log::debug!("cloud sync skipped unavailable file archive: {error}");
                return Ok(None);
            }
        };
        seal_bytes(&data, &password).map(Some)
    })
    .await
    .context("cloud file archive task stopped")??;
    let Some(sealed) = sealed else {
        summary.files_unavailable += 1;
        return Ok(());
    };
    match run
        .client
        .put_opts(&path, sealed.into(), PutMode::Create.into())
        .await
    {
        Ok(_) => summary.pushed_file_archives += 1,
        Err(object_store::Error::AlreadyExists { .. }) => {}
        Err(error) => return Err(app_error_detail_value(Key::CloudSyncFileUpload, error)),
    }
    Ok(())
}

async fn download(
    run: &SyncRun<'_>,
    key: &StorePath,
) -> Result<Option<(tempfile::TempDir, Vec<String>)>> {
    // 加密封装只额外占用很小的头部空间。流式限定下载上限，不信任服务的 Content-Length。
    const SEALED_LIMIT: usize = FILE_ARCHIVE_LIMIT + 16 * 1024;
    let object = match run.client.get(key).await {
        Ok(object) => object,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(app_error_detail_value(Key::CloudSyncFileDownload, error)),
    };
    if object.meta.size > SEALED_LIMIT as u64 {
        return Err(app_error_value(Key::CloudSyncFileLimit));
    }
    let mut body = object.into_stream();
    let mut sealed = Vec::new();
    while let Some(chunk) = body
        .try_next()
        .await
        .map_err(|error| app_error_detail_value(Key::CloudSyncFileDownload, error))?
    {
        if sealed.len().saturating_add(chunk.len()) > SEALED_LIMIT {
            return Err(app_error_value(Key::CloudSyncFileLimit));
        }
        sealed.extend_from_slice(&chunk);
    }
    let directory = run
        .downloads
        .ok_or_else(|| app_error_value(Key::CloudSyncFileFolder))?
        .to_path_buf();
    let password = run.config.backup_password.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let bytes = unseal_bytes(&sealed, &password)?;
        unpack_files(bytes, &directory, None, &[])
            .map(Some)
            .map_err(|error| app_error_detail_value(Key::CloudSyncFileDownload, error))
    })
    .await
    .context("cloud file extraction task stopped")
    .map_err(AppError::from)?
}

/// 文件下载可在元数据已经同步过后补齐，同时保留本机确认过的原件和更新的版本。
pub(super) async fn pull(
    run: &SyncRun<'_>,
    remote: &ClipboardItem,
    merge_row: bool,
    receive_archive: bool,
    summary: &mut SyncSummary,
) -> Result<()> {
    let local = crate::db::items::find_item_by_content_hash(run.pool, &remote.content_hash).await?;
    if !merge_row && local.is_none() {
        return Ok(());
    }
    let source = match &local {
        Some(local) => db_files::find_source(run.pool, local, run.device_id).await?,
        None => None,
    };
    let path = key(run, remote);
    let download_needed = receive_archive
        && match (&source, &local) {
            (Some(source), local) => source.archive_key.as_deref().is_some_and(|current| {
                current != path.as_ref()
                    && local
                        .as_ref()
                        .is_none_or(|local| local.sync_rev <= remote.sync_rev)
            }),
            (None, _) => true,
        };
    let restored = if download_needed {
        download(run, &path).await?
    } else {
        None
    };
    if download_needed && restored.is_none() && source.is_none() {
        summary.files_unavailable += 1;
    }

    let mut incoming = remote.clone();
    if let Some((_, paths)) = &restored {
        incoming.content = paths.join("\n");
        incoming.file_types = Some(
            paths
                .iter()
                .map(|path| if Path::new(path).is_dir() { "d" } else { "f" })
                .collect::<Vec<_>>()
                .join(","),
        );
    } else if let (Some(source), Some(local)) = (&source, &local) {
        incoming.content.clone_from(&source.paths);
        incoming.file_types.clone_from(&local.file_types);
    }

    let merged = merge_row && db_sync::merge_remote_item(run.pool, &incoming, &[], true).await?;
    if merged {
        summary.pulled_items += 1;
    }
    if let Some((staging, _)) = restored {
        let current =
            match crate::db::items::find_item_by_content_hash(run.pool, &incoming.content_hash)
                .await?
            {
                Some(current) => current,
                None => return Ok(()),
            };
        let used = current.content == incoming.content
            || db_files::attach_paths(
                run.pool,
                &current,
                &incoming.content,
                incoming.file_types.as_deref().unwrap_or_default(),
            )
            .await?;
        if used {
            let _ = staging.keep();
            db_files::remember_source(
                run.pool,
                &current.id,
                run.device_id,
                &incoming,
                Some(path.as_ref()),
            )
            .await?;
            summary.pulled_file_archives += 1;
        }
    }
    Ok(())
}
