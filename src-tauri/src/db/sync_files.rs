use anyhow::Context;
use chrono::Utc;
use sqlx::SqlitePool;

use crate::core::Result;
use crate::db::models::{ClipboardItem, ClipboardKind};

#[derive(sqlx::FromRow)]
pub(crate) struct FileSource {
    pub paths: String,
    pub archive_key: Option<String>,
}

/// 仅本机确认过的路径允许读取。设备标识也隔离从其它电脑恢复的数据库。
pub(crate) async fn find_source(
    pool: &SqlitePool,
    item: &ClipboardItem,
    device_id: &str,
) -> Result<Option<FileSource>> {
    let source = sqlx::query_as::<_, FileSource>(
        "SELECT paths, archive_key FROM clipboard_sync_files
         WHERE item_id = ? AND device_id = ? AND content_hash = ?",
    )
    .bind(&item.id)
    .bind(device_id)
    .bind(&item.content_hash)
    .fetch_optional(pool)
    .await
    .context("failed to query local sync file source")?;
    Ok(source)
}

/// 记录系统采集到的路径，或本机刚刚解包的已验证文件。
pub(crate) async fn remember_source(
    pool: &SqlitePool,
    id: &str,
    device_id: &str,
    item: &ClipboardItem,
    archive_key: Option<&str>,
) -> Result<()> {
    let now = Utc::now();
    let revision = if archive_key.is_none() {
        Some(super::sync::next_sync_rev(pool).await?)
    } else {
        None
    };
    let mut transaction = pool
        .begin()
        .await
        .context("failed to begin sync file source update")?;
    let changed = sqlx::query(
        "INSERT INTO clipboard_sync_files
            (item_id, device_id, content_hash, paths, archive_key, created_at, updated_at)
         SELECT id, ?, content_hash, ?, ?, ?, ? FROM clipboard_items
         WHERE id = ? AND kind = 'files' AND content_hash = ?
         ON CONFLICT(item_id) DO UPDATE SET device_id = excluded.device_id,
             content_hash = excluded.content_hash, paths = excluded.paths,
             archive_key = excluded.archive_key, updated_at = excluded.updated_at",
    )
    .bind(device_id)
    .bind(&item.content)
    .bind(archive_key)
    .bind(now)
    .bind(now)
    .bind(id)
    .bind(&item.content_hash)
    .execute(&mut *transaction)
    .await
    .context("failed to save local sync file source")?
    .rows_affected();
    if let Some(revision) = revision.filter(|_| changed > 0) {
        // If a sync scanned the row before its local origin was recorded, publish it again.
        sqlx::query(
            "UPDATE clipboard_items SET sync_rev = MAX(COALESCE(sync_rev, ?), ?) WHERE id = ?",
        )
        .bind(revision)
        .bind(revision)
        .bind(id)
        .execute(&mut *transaction)
        .await
        .context("failed to schedule captured file for sync")?;
    }
    transaction
        .commit()
        .await
        .context("failed to commit sync file source update")?;
    Ok(())
}

/// 已同步过的路径记录补齐原件时，只更新本机路径，保留源记录的修订和指纹。
pub(crate) async fn attach_paths(
    pool: &SqlitePool,
    file: &ClipboardItem,
    paths: &str,
    types: &str,
) -> Result<bool> {
    let changed = sqlx::query(
        "UPDATE clipboard_items SET content = ?, file_types = ?
         WHERE id = ? AND kind = ? AND content_hash = ? AND content = ?",
    )
    .bind(paths)
    .bind(types)
    .bind(&file.id)
    .bind(ClipboardKind::Files)
    .bind(&file.content_hash)
    .bind(&file.content)
    .execute(pool)
    .await
    .context("failed to attach restored cloud files")?
    .rows_affected()
        > 0;
    if changed {
        super::items::bump_write_epoch();
    }
    Ok(changed)
}
