//! 误删撤销与有限回收（F04）+ 单条到期调度（F07）。
//!
//! 普通删除（单条 / 批量）把整行挪入 `recycle_bin` 并返回撤销句柄；
//! 删除提示可按操作凭据恢复整批记录，回收站也可按条目恢复。
//! 敏感清除 / 彻底清空 / 会话清理**不进回收**（与方案一致）。
//! 到期条目由启动任务与定时任务按 UTC 补处理。

use anyhow::Context;
use chrono::Utc;
use serde::Serialize;
use sqlx::{QueryBuilder, Sqlite, SqlitePool, Transaction};
use tokio::sync::Mutex;

use super::models::{ClipboardKind, ClipboardSubKind};
use crate::core::{AppError, Result};

/// 回收保留天数（有界回收首版常量；方案上限 7 天）。
pub const RECYCLE_RETENTION_DAYS: i64 = 7;
/// 回收容量上限（字节，按 size 列累计）。
pub const RECYCLE_MAX_BYTES: i64 = 200 * 1024 * 1024;

/// 串行处理回收图片的副本与原图，防止恢复与删图交错。
pub(super) static RECYCLE_RESOURCES: Mutex<()> = Mutex::const_new(());

pub(super) struct RecoveryOperation<'a> {
    pub id: String,
    store: &'a crate::clipboard::ImageStore,
}

#[derive(Default)]
pub(super) struct StagedImages {
    pub saved: u64,
    created: Vec<String>,
    replaced: Vec<String>,
}

impl<'a> RecoveryOperation<'a> {
    pub fn new(store: &'a crate::clipboard::ImageStore) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            store,
        }
    }

    /// 在删除事务中保存快照，敏感和受保护记录不创建回收行。
    pub async fn stash(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        ids: &[String],
        guard: &super::items::BatchDeleteGuard,
        staged: &mut StagedImages,
    ) -> Result<()> {
        let mut previous = QueryBuilder::<Sqlite>::new(
            "SELECT recycle_bin.id, recovery_id FROM recycle_bin \
             JOIN clipboard_items ON clipboard_items.id = recycle_bin.id \
             WHERE recycle_bin.kind = 'image' AND ",
        );
        push_recovery_filter(&mut previous, ids, guard);
        let replaced: Vec<(String, Option<String>)> = previous
            .build_query_as()
            .fetch_all(&mut **tx)
            .await
            .context("failed to read previous recovery images")?;
        staged.replaced.extend(
            replaced
                .into_iter()
                .map(|(id, recovery_id)| image_key(&id, recovery_id.as_deref())),
        );

        let mut stash = QueryBuilder::<Sqlite>::new(
            "INSERT OR REPLACE INTO recycle_bin (id, kind, sub_kind, code_language, group_id, source_app_id, content, content_hash, \
             search_text, summary, file_types, size, width, height, use_count, favorite_order, is_favorite, is_pinned, is_sensitive, \
             platform, note, created_at, updated_at, sync_rev, pinyin, deleted_at, recovery_id, expires_at) \
             SELECT id, kind, sub_kind, code_language, group_id, source_app_id, content, content_hash, search_text, summary, \
             file_types, size, width, height, use_count, favorite_order, is_favorite, is_pinned, is_sensitive, platform, note, \
             created_at, updated_at, sync_rev, COALESCE(pinyin, ''), ",
        );
        stash
            .push_bind(Utc::now())
            .push(", ")
            .push_bind(&self.id)
            .push(", expires_at FROM clipboard_items WHERE ");
        push_recovery_filter(&mut stash, ids, guard);
        stash.push(" RETURNING id, CASE WHEN kind = 'image' THEN content END");
        let rows: Vec<(String, Option<String>)> = stash
            .build_query_as()
            .fetch_all(&mut **tx)
            .await
            .context("failed to preserve deleted items")?;
        staged.saved = rows.len() as u64;

        for (id, content) in rows {
            if let Some(file_name) = content {
                let key = image_key(&id, Some(&self.id));
                staged.created.push(key.clone());
                self.store.stash_recycled_image(&key, &file_name)?;
            }
        }
        Ok(())
    }

    /// 提交后移除被取代的旧副本；失败时只清理本事务创建的副本。
    pub fn finish_images(&self, staged: StagedImages, committed: bool) {
        let unused = if committed {
            staged.replaced
        } else {
            staged.created
        };
        for key in unused {
            if let Err(err) = self.store.remove_recycled_image(&key) {
                log::warn!("remove unused recycle image failed: {err}");
            }
        }
    }

    /// Remove live copies only after the corresponding database chunk commits.
    pub fn remove_deleted_images(&self, image_files: &[String]) {
        for file_name in image_files {
            if let Err(err) = self.store.remove(file_name) {
                log::warn!("remove deleted image {file_name} failed: {err}");
            }
        }
    }
}

/// Apply the same protection predicates as the subsequent DELETE in this transaction.
fn push_recovery_filter(
    query: &mut QueryBuilder<Sqlite>,
    ids: &[String],
    guard: &super::items::BatchDeleteGuard,
) {
    query.push("clipboard_items.id IN (");
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(id);
    }
    query.push(") AND clipboard_items.is_sensitive = 0");
    if !guard.allow_delete_favorites {
        query.push(" AND clipboard_items.is_favorite = 0");
    }
    if !guard.allow_delete_pinned {
        query.push(" AND clipboard_items.is_pinned = 0");
    }
}

fn image_key(id: &str, recovery_id: Option<&str>) -> String {
    match recovery_id {
        Some(recovery_id) => format!("{recovery_id}:{id}"),
        None => id.to_owned(),
    }
}

/// 删除单条并返回该次删除的撤销凭据。
pub async fn delete_with_undo(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    id: &str,
) -> Result<Option<String>> {
    super::operations::delete_one_recoverably(pool, store, id).await
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoOutcome {
    pub restored_count: u64,
    pub failed_count: u64,
}

/// 只恢复提示对应操作仍在回收站的条目，失败的条目留在回收站供重试。
pub async fn undo_recovery_operation(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    recovery_id: &str,
) -> Result<UndoOutcome> {
    let _resources = RECYCLE_RESOURCES.lock().await;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM recycle_bin WHERE recovery_id = ? ORDER BY deleted_at DESC, id",
    )
    .bind(recovery_id)
    .fetch_all(pool)
    .await
    .context("failed to find rows for undo")?;

    let mut outcome = UndoOutcome::default();
    for id in ids {
        match restore_from_recycle(pool, store, &id).await {
            Ok(Some(_)) => outcome.restored_count += 1,
            Ok(None) => {}
            Err(err) => {
                outcome.failed_count += 1;
                log::warn!("restore clipboard item during undo failed: {err}");
            }
        }
    }
    Ok(outcome)
}

/// 恢复指定回收条目（供回收站管理界面使用）。
pub async fn restore_recycle_by_id(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    id: &str,
) -> Result<Option<String>> {
    let _resources = RECYCLE_RESOURCES.lock().await;
    restore_from_recycle(pool, store, id).await
}

/// 在同一事务还原数据库行并清理回收行。图片缺失时回滚，供重试。
async fn restore_from_recycle(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    id: &str,
) -> Result<Option<String>> {
    let revision = super::sync::next_sync_rev(pool).await?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin recycle restore")?;
    let row = sqlx::query_as::<_, (ClipboardKind, String, Option<String>)>(
        "SELECT kind, content, recovery_id FROM recycle_bin WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .context("failed to peek recycle row")?;
    let Some((kind, content, recovery_id)) = row else {
        return Ok(None);
    };
    let previous_delete: Option<chrono::DateTime<Utc>> =
        sqlx::query_scalar("SELECT deleted_at FROM sync_tombstones WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .context("failed to read previous deletion revision")?;
    let revision = match previous_delete {
        Some(deleted_at) if deleted_at >= revision => {
            deleted_at + chrono::Duration::milliseconds(1)
        }
        _ => revision,
    };

    sqlx::query(
        "INSERT INTO clipboard_items
         (id, kind, sub_kind, code_language, group_id, source_app_id, content, content_hash,
          search_text, summary, file_types, size, width, height, use_count, favorite_order,
          is_favorite, is_pinned, is_sensitive, platform, note, created_at, updated_at, sync_rev, pinyin, expires_at)
         SELECT id, kind, sub_kind, code_language,
          (SELECT id FROM clipboard_groups WHERE id = recycle_bin.group_id),
          (SELECT id FROM clipboard_apps WHERE id = recycle_bin.source_app_id),
          content, content_hash, search_text, summary, file_types, size, width, height, use_count, favorite_order,
          is_favorite, is_pinned, is_sensitive, platform, note, created_at, updated_at, ?, pinyin, expires_at
         FROM recycle_bin WHERE id = ?",
    )
    .bind(revision)
    .bind(id)
    .execute(&mut *tx)
    .await
    .context("failed to restore item from recycle bin")?;

    sqlx::query("DELETE FROM recycle_bin WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("failed to remove recycle bin row")?;

    let resource = if kind == ClipboardKind::Image {
        let key = image_key(id, recovery_id.as_deref());
        store.restore_recycled_image(&key, &content)?;
        Some(key)
    } else {
        None
    };

    tx.commit()
        .await
        .context("failed to commit recycle restore")?;
    super::items::bump_write_epoch();
    if let Some(key) = resource {
        if let Err(err) = store.remove_recycled_image(&key) {
            log::warn!("remove restored recycle image failed: {err}");
        }
    }
    Ok(Some(id.to_owned()))
}

/// 回收站列表行（管理界面展示用；正文不回传，只给摘要）。
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct RecycleItemRow {
    pub id: String,
    pub kind: ClipboardKind,
    pub sub_kind: Option<ClipboardSubKind>,
    pub summary: Option<String>,
    pub size: Option<i64>,
    pub deleted_at: chrono::DateTime<Utc>,
}

/// 分页列出回收站条目（新 → 旧）；返回行列表与总数。
pub async fn list_recycle(
    pool: &SqlitePool,
    limit: i64,
    offset: i64,
) -> Result<(Vec<RecycleItemRow>, i64)> {
    let total = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM recycle_bin")
        .fetch_one(pool)
        .await
        .context("failed to count recycle bin")?;
    let rows = sqlx::query_as::<_, RecycleItemRow>(
        "SELECT id, kind, sub_kind, summary, size, deleted_at FROM recycle_bin \
         ORDER BY deleted_at DESC LIMIT ? OFFSET ?",
    )
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .context("failed to list recycle bin")?;
    Ok((rows, total))
}

/// 彻底删除指定回收条目（连带图片副本）；返回删除行数。
pub async fn purge_recycle_by_ids(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    ids: &[String],
) -> Result<u64> {
    let _resources = RECYCLE_RESOURCES.lock().await;
    let mut removed = 0u64;
    for id in ids {
        let row = sqlx::query_as::<_, (ClipboardKind, Option<String>)>(
            "DELETE FROM recycle_bin WHERE id = ? RETURNING kind, recovery_id",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .context("failed to purge recycle row")?;
        if let Some((kind, recovery_id)) = row {
            if kind == ClipboardKind::Image {
                if let Err(err) =
                    store.remove_recycled_image(&image_key(id, recovery_id.as_deref()))
                {
                    log::warn!("remove purged recycle image failed: {err}");
                }
            }
            removed += 1;
        }
    }
    Ok(removed)
}

/// 修剪回收站：删除过期行与超额容量（按 size 累计，优先删最旧）。
pub async fn prune_recycle(pool: &SqlitePool, store: &crate::clipboard::ImageStore) -> Result<u64> {
    let _resources = RECYCLE_RESOURCES.lock().await;
    let cutoff = Utc::now() - chrono::Duration::days(RECYCLE_RETENTION_DAYS);
    let expired = sqlx::query_as::<_, (String, ClipboardKind, Option<String>)>(
        "DELETE FROM recycle_bin WHERE deleted_at < ? RETURNING id, kind, recovery_id",
    )
    .bind(cutoff)
    .fetch_all(pool)
    .await
    .context("failed to prune expired recycle rows")?;
    remove_recycled_images(store, &expired);

    // 容量有界:累计 size 超限后从最旧开始删。
    let total: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size), 0) FROM recycle_bin")
        .fetch_one(pool)
        .await
        .context("failed to sum recycle size")?;
    let mut removed_capacity = 0u64;
    if total > RECYCLE_MAX_BYTES {
        let rows = sqlx::query_as::<_, (String, i64)>(
            "SELECT id, COALESCE(size, 0) FROM recycle_bin ORDER BY deleted_at ASC",
        )
        .fetch_all(pool)
        .await
        .context("failed to list recycle rows for capacity trim")?;
        let mut overflow = total - RECYCLE_MAX_BYTES;
        for (id, size) in rows {
            if overflow <= 0 {
                break;
            }
            let removed = sqlx::query_as::<_, (String, ClipboardKind, Option<String>)>(
                "DELETE FROM recycle_bin WHERE id = ? RETURNING id, kind, recovery_id",
            )
            .bind(&id)
            .fetch_optional(pool)
            .await
            .context("failed to trim recycle row")?;
            if let Some(row) = removed {
                remove_recycled_images(store, &[row]);
            }
            overflow -= size;
            removed_capacity += 1;
        }
    }

    Ok(expired.len() as u64 + removed_capacity)
}

fn remove_recycled_images(
    store: &crate::clipboard::ImageStore,
    rows: &[(String, ClipboardKind, Option<String>)],
) {
    for (id, kind, recovery_id) in rows {
        if *kind == ClipboardKind::Image {
            if let Err(err) = store.remove_recycled_image(&image_key(id, recovery_id.as_deref())) {
                log::warn!("remove expired recycle image failed: {err}");
            }
        }
    }
}

/// 清空回收站（敏感清除 / 彻底清空路径调用：彻底移除，不可恢复）。
pub async fn purge_recycle(pool: &SqlitePool, store: &crate::clipboard::ImageStore) -> Result<u64> {
    let _resources = RECYCLE_RESOURCES.lock().await;
    let rows = sqlx::query_as::<_, (String, ClipboardKind, Option<String>)>(
        "DELETE FROM recycle_bin RETURNING id, kind, recovery_id",
    )
    .fetch_all(pool)
    .await
    .context("failed to purge recycle bin")?;
    remove_recycled_images(store, &rows);
    Ok(rows.len() as u64)
}

// ---------------------------------------------------------------------------
// F07：单条到期
// ---------------------------------------------------------------------------

/// 到期清理结果。
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryOutcome {
    pub removed: u64,
    pub skipped_protected: u64,
    pub image_files: Vec<String>,
}

/// 处理显式到期或到达分组保留期的条目，收藏和置顶状态以执行时为准。
pub async fn process_expired(pool: &SqlitePool) -> Result<ExpiryOutcome> {
    let now = Utc::now();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin expiry transaction")?;
    let skipped_protected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM clipboard_items WHERE expires_at IS NOT NULL AND expires_at <= ? AND (is_favorite = 1 OR is_pinned = 1)",
    )
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .context("failed to count protected expired items")?;
    let rows = sqlx::query_as::<_, (String, ClipboardKind, String)>(
        "DELETE FROM clipboard_items WHERE is_favorite = 0 AND is_pinned = 0 \
         AND (expires_at <= ? OR (expires_at IS NULL AND id IN ( \
             SELECT grouped.id FROM clipboard_groups \
             JOIN clipboard_items AS grouped ON grouped.group_id = clipboard_groups.id \
             WHERE retention_days > 0 AND julianday(grouped.created_at) + retention_days <= julianday(?) \
         ))) \
         RETURNING id, kind, content",
    )
    .bind(now)
    .bind(now)
    .fetch_all(&mut *tx)
    .await
    .context("failed to process expired items")?;

    let removed = rows.len() as u64;
    let ids: Vec<String> = rows.iter().map(|(id, _, _)| id.clone()).collect();
    let image_files = rows
        .iter()
        .filter_map(|(_, kind, content)| (kind == &ClipboardKind::Image).then_some(content.clone()))
        .collect();

    for chunk in ids.chunks(super::operations::OPERATION_BATCH_SIZE) {
        super::items::record_tombstones_exec(&mut *tx, chunk).await?;
    }
    tx.commit()
        .await
        .context("failed to commit expiry transaction")?;
    if !ids.is_empty() {
        super::items::bump_write_epoch();
    }

    Ok(ExpiryOutcome {
        removed,
        skipped_protected: skipped_protected as u64,
        image_files,
    })
}

/// 为单条设置 / 取消到期（F07）。`expires_at = None` 取消到期。
/// 给受保护内容（收藏 / 置顶）设置到期时返回冲突提示，由调用方确认。
pub async fn set_item_expiry(
    pool: &SqlitePool,
    id: &str,
    expires_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<()> {
    let result = sqlx::query(
        "UPDATE clipboard_items SET expires_at = ? WHERE id = ? \
         AND (? OR (is_favorite = 0 AND is_pinned = 0))",
    )
    .bind(expires_at)
    .bind(id)
    .bind(expires_at.is_none())
    .execute(pool)
    .await
    .context("failed to set item expiry")?;
    if result.rows_affected() == 0 {
        let exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM clipboard_items WHERE id = ?)",
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .context("failed to check item protection before expiry")?;
        return Err(AppError::Clipboard(if exists {
            "该记录受收藏 / 置顶保护；请先解除保护再设置到期".to_owned()
        } else {
            format!("记录不存在：{id}")
        }));
    }
    super::items::bump_write_epoch();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::items::{content_hash, insert_item};
    use crate::db::models::{ClipboardItem, Platform};
    use crate::db::test_support::memory_pool;

    fn sample(id: &str) -> ClipboardItem {
        let content = format!("content-{id}");
        ClipboardItem {
            id: id.to_owned(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, &content),
            content,
            search_text: None,
            summary: None,
            file_types: None,
            size: Some(10),
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Windows,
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

    #[tokio::test]
    async fn delete_then_undo_restores_row() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample("victim")).await.unwrap();

        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        let operation = delete_with_undo(&pool, &store, "victim")
            .await
            .unwrap()
            .unwrap();
        let restore = || undo_recovery_operation(&pool, &store, &operation);
        assert_eq!(restore().await.unwrap().restored_count, 1);
        assert!(super::super::items::find_item_by_id(&pool, "victim")
            .await
            .unwrap()
            .is_some());
        // 只能撤销一次。
        assert_eq!(restore().await.unwrap().restored_count, 0);
    }

    #[tokio::test]
    async fn delete_with_undo_rolls_back_when_tombstone_fails() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        insert_item(&pool, &sample("victim")).await.unwrap();
        sqlx::query("CREATE TRIGGER fail_recycle_tombstone BEFORE INSERT ON sync_tombstones BEGIN SELECT RAISE(FAIL, 'test failure'); END")
            .execute(&pool).await.unwrap();

        assert!(delete_with_undo(&pool, &store, "victim").await.is_err());
        assert!(super::super::items::find_item_by_id(&pool, "victim")
            .await
            .unwrap()
            .is_some());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recycle_bin")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn undo_restores_image_resource_and_newer_sync_revision() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        let mut item = sample("image");
        item.kind = ClipboardKind::Image;
        item.content = "abcdef0123.png".to_owned();
        item.content_hash = content_hash(item.kind, &item.content);
        let origin = store.origin_path(&item.content);
        std::fs::create_dir_all(origin.parent().unwrap()).unwrap();
        std::fs::write(&origin, b"image bytes").unwrap();
        insert_item(&pool, &item).await.unwrap();
        let operation = delete_with_undo(&pool, &store, &item.id)
            .await
            .unwrap()
            .unwrap();
        assert!(!origin.exists());
        let (deleted_at,): (chrono::DateTime<Utc>,) =
            sqlx::query_as("SELECT deleted_at FROM sync_tombstones WHERE id = ?")
                .bind(&item.id)
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            undo_recovery_operation(&pool, &store, &operation)
                .await
                .unwrap()
                .restored_count,
            1
        );
        assert_eq!(std::fs::read(origin).unwrap(), b"image bytes");
        let restored = super::super::items::find_item_by_id(&pool, &item.id)
            .await
            .unwrap()
            .unwrap();
        assert!(restored.sync_rev.unwrap() > deleted_at);
    }

    #[tokio::test]
    async fn pruning_expired_recycle_removes_only_its_image_copy() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        let mut item = sample("old-image");
        item.kind = ClipboardKind::Image;
        item.content = "abcdef0123.png".to_owned();
        item.content_hash = content_hash(item.kind, &item.content);
        let origin = store.origin_path(&item.content);
        std::fs::create_dir_all(origin.parent().unwrap()).unwrap();
        std::fs::write(&origin, b"image bytes").unwrap();
        insert_item(&pool, &item).await.unwrap();
        let recovery = delete_with_undo(&pool, &store, &item.id)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE recycle_bin SET deleted_at = ? WHERE id = ?")
            .bind(Utc::now() - chrono::Duration::days(8))
            .bind(&item.id)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(prune_recycle(&pool, &store).await.unwrap(), 1);
        assert!(store
            .restore_recycled_image(&image_key(&item.id, Some(&recovery)), &item.content)
            .is_err());
    }

    #[tokio::test]
    async fn restored_item_outlives_old_tombstone_and_can_be_deleted_again() {
        let source = memory_pool().await;
        let destination = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        let item = sample("synced");
        insert_item(&source, &item).await.unwrap();
        delete_with_undo(&source, &store, &item.id).await.unwrap();
        let old_delete = super::super::sync::fetch_tombstones_after(&source, None, 10)
            .await
            .unwrap()
            .remove(0);

        restore_recycle_by_id(&source, &store, &item.id)
            .await
            .unwrap();
        let restored = super::super::items::find_item_by_id(&source, &item.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.updated_at, item.updated_at);
        insert_item(&destination, &restored).await.unwrap();
        assert!(!super::super::sync::apply_remote_tombstone(
            &destination,
            &item.id,
            old_delete.deleted_at
        )
        .await
        .unwrap());

        delete_with_undo(&source, &store, &item.id).await.unwrap();
        let mut newer = super::super::sync::fetch_tombstones_after(
            &source,
            Some((old_delete.deleted_at, old_delete.id)),
            10,
        )
        .await
        .unwrap();
        assert_eq!(newer.len(), 1);
        assert!(super::super::sync::apply_remote_tombstone(
            &destination,
            &item.id,
            newer.remove(0).deleted_at
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn explicit_expiry_overrides_group_and_global_retention_until_cleared() {
        let pool = memory_pool().await;
        let now = Utc::now();
        for (id, retention_days) in [("short", Some(1)), ("keep", Some(0)), ("inherit", None)] {
            super::super::groups::insert_group(
                &pool,
                &crate::db::models::ClipboardGroup {
                    id: id.to_owned(),
                    name: id.to_owned(),
                    icon: "i-lets-icons:folder".to_owned(),
                    is_hidden: false,
                    retention_days,
                    sort_order: 0,
                    created_at: now,
                    updated_at: now,
                },
            )
            .await
            .unwrap();
        }
        for (id, group) in [
            ("due", "short"),
            ("explicit", "short"),
            ("kept", "keep"),
            ("global", "inherit"),
        ] {
            let mut item = sample(id);
            item.created_at = now - chrono::Duration::days(3);
            item.group_id = Some(group.to_owned());
            insert_item(&pool, &item).await.unwrap();
        }
        set_item_expiry(&pool, "explicit", Some(now + chrono::Duration::days(1)))
            .await
            .unwrap();
        assert_eq!(process_expired(&pool).await.unwrap().removed, 1);
        let cutoff = now - chrono::Duration::days(2);
        assert_eq!(
            super::super::items::cleanup_history(&pool, Some(cutoff), Some(1))
                .await
                .unwrap()
                .removed,
            1
        );
        set_item_expiry(&pool, "explicit", None).await.unwrap();
        assert_eq!(process_expired(&pool).await.unwrap().removed, 1);
        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM clipboard_items")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(ids, ["kept"]);
    }

    #[tokio::test]
    async fn expiry_removes_due_items_and_records_tombstones_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("expiry.db"))
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        insert_item(&pool, &sample("due")).await.unwrap();
        insert_item(&pool, &sample("later")).await.unwrap();
        insert_item(&pool, &sample("never")).await.unwrap();

        set_item_expiry(
            &pool,
            "due",
            Some(Utc::now() - chrono::Duration::minutes(1)),
        )
        .await
        .unwrap();
        set_item_expiry(
            &pool,
            "later",
            Some(Utc::now() + chrono::Duration::hours(1)),
        )
        .await
        .unwrap();
        pool.close().await;

        let pool = SqlitePool::connect_with(options).await.unwrap();
        let outcome = process_expired(&pool).await.unwrap();
        assert_eq!(outcome.removed, 1);

        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT id FROM clipboard_items ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, ["later", "never"]);

        let tombstones: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tombstones")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tombstones, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn expiry_preserves_an_item_favorited_after_scheduling() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample("protected")).await.unwrap();
        set_item_expiry(
            &pool,
            "protected",
            Some(Utc::now() - chrono::Duration::minutes(1)),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE clipboard_items SET is_favorite = 1 WHERE id = 'protected'")
            .execute(&pool)
            .await
            .unwrap();

        let outcome = process_expired(&pool).await.unwrap();
        assert_eq!(outcome.removed, 0);
        assert_eq!(outcome.skipped_protected, 1);
        assert!(super::super::items::find_item_by_id(&pool, "protected")
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn expiry_rejects_protected_items() {
        let pool = memory_pool().await;
        let mut fav = sample("fav");
        fav.is_favorite = true;
        insert_item(&pool, &fav).await.unwrap();

        let err =
            set_item_expiry(&pool, "fav", Some(Utc::now() + chrono::Duration::hours(1))).await;
        assert!(err.is_err());
    }

    #[tokio::test]
    async fn ordinary_items_remain_recoverable_until_recycle_pruning() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());

        for (id, age) in [
            ("recent", chrono::Duration::minutes(5)),
            (
                "expired",
                chrono::Duration::days(RECYCLE_RETENTION_DAYS + 1),
            ),
        ] {
            insert_item(&pool, &sample(id)).await.unwrap();
            delete_with_undo(&pool, &store, id).await.unwrap().unwrap();
            sqlx::query("UPDATE recycle_bin SET deleted_at = ? WHERE id = ?")
                .bind(Utc::now() - age)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }

        assert_eq!(prune_recycle(&pool, &store).await.unwrap(), 1);
        assert_eq!(
            restore_recycle_by_id(&pool, &store, "recent")
                .await
                .unwrap()
                .as_deref(),
            Some("recent")
        );
        assert_eq!(
            restore_recycle_by_id(&pool, &store, "expired")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn recycle_management_list_restore_and_purge() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        for id in ["one", "two"] {
            insert_item(&pool, &sample(id)).await.unwrap();
            delete_with_undo(&pool, &store, id).await.unwrap();
        }

        let (rows, total) = list_recycle(&pool, 10, 0).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.kind == ClipboardKind::Text));

        assert_eq!(
            restore_recycle_by_id(&pool, &store, "one").await.unwrap(),
            Some("one".to_owned())
        );
        assert!(super::super::items::find_item_by_id(&pool, "one")
            .await
            .unwrap()
            .is_some());
        // 已恢复的 id 再恢复返回 None。
        assert_eq!(
            restore_recycle_by_id(&pool, &store, "one").await.unwrap(),
            None
        );

        // 指定彻底删除：连同剩余行一起清空。
        assert_eq!(
            purge_recycle_by_ids(&pool, &store, &["two".to_owned()])
                .await
                .unwrap(),
            1
        );
        let (_, total_after) = list_recycle(&pool, 10, 0).await.unwrap();
        assert_eq!(total_after, 0);
    }
}
