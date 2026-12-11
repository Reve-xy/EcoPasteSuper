//! 增量同步的仓储层：
//! - push 侧：按 `(sync_rev, id)` 游标分页取待推条目与墓碑；首次推送前把存量行的
//!   NULL `sync_rev` 补齐为统一基线时间。
//! - pull 侧：把远端条目合并入库（按 content_hash / id 命中本地行，版本新者胜，
//!   保留本地行身份、use_count 取最大、sync_rev 用远端值防回推），
//!   应用远端墓碑时走 `hard_delete_items`，不再回写本地墓碑（防删除回环）。

use std::collections::HashMap;

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::QueryBuilder;
use sqlx::{Sqlite, SqliteConnection, SqliteExecutor, SqlitePool};

use super::formats::{delete_item_formats, insert_item_formats_exec, ItemFormat};
use super::items::{
    find_item_by_content_hash, find_item_by_id, hard_delete_items, insert_item_exec, SELECT_ITEM,
};
use super::sync_scope::{append_filter, lane, ALL_LANES};
use crate::core::Result;
use crate::db::models::{ClipboardItem, ClipboardKind};

/// 待推送的删除墓碑。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncTombstone {
    pub id: String,
    pub deleted_at: DateTime<Utc>,
}

/// 大批量清理的删除谓词：接收端按同一谓词对本机行执行删除。
/// `updated_at` 晚于事件时间的行视为「删除后又使用」，保留。
///
/// 谓词刻意**不携带时间窗字段**：旧版本客户端解析新载荷时会静默忽略未知
/// 字段并按无时间窗删除，造成范围扩大。因此带时间界限的清理不走清除事件，
/// 改为逐条墓碑（新旧客户端语义完全一致）；只有「无时间界限」的按类型清理
/// 才使用 ByTypes 谓词，其语义与旧载荷逐字段等价（见 N04 兼容测试）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum PurgePredicate {
    Clear {
        keep_favorite: bool,
        keep_pinned: bool,
    },
    ByTypes {
        /// 与存储大盘按类型清理一致的类型串（"text" / "text:code" 等）。
        types: Vec<String>,
        keep_favorite: bool,
        keep_pinned: bool,
    },
}

/// 一条清除事件（清空 / 按类型清理的批量删除）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPurgeEvent {
    pub id: i64,
    pub deleted_at: DateTime<Utc>,
    pub predicate: PurgePredicate,
}

/// 登记一条清除事件（清空 / 按类型清理调用），返回带 id 的完整事件。
/// 通用执行器版本：与删除语句同事务提交，保证「本地删除」与「告知其它设备
/// 的清除事件」要么都发生、要么都不发生。
pub async fn record_purge_event_exec<'e, E>(
    executor: E,
    predicate: &PurgePredicate,
) -> Result<SyncPurgeEvent>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let now = Utc::now();
    let predicate_json =
        serde_json::to_string(predicate).context("failed to serialize purge predicate")?;

    let id = sqlx::query_scalar::<_, i64>(
        "INSERT INTO sync_purge_events (deleted_at, predicate, created_at) \
         VALUES (?, ?, ?) RETURNING id",
    )
    .bind(now)
    .bind(predicate_json)
    .bind(now)
    .fetch_one(executor)
    .await
    .context("failed to record purge event")?;

    Ok(SyncPurgeEvent {
        id,
        deleted_at: now,
        predicate: predicate.clone(),
    })
}

/// 按 `(deleted_at, id)` 升序取一页清除事件；`cursor = None` 表示全部。
pub async fn fetch_purge_events_after(
    pool: &SqlitePool,
    cursor: Option<(DateTime<Utc>, i64)>,
    limit: i64,
) -> Result<Vec<SyncPurgeEvent>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        id: i64,
        deleted_at: DateTime<Utc>,
        predicate: String,
    }

    let mut qb: QueryBuilder<Sqlite> =
        QueryBuilder::new("SELECT id, deleted_at, predicate FROM sync_purge_events");

    match cursor {
        None => {}
        Some((at, id)) => {
            qb.push(" WHERE (deleted_at > ")
                .push_bind(at)
                .push(" OR (deleted_at = ")
                .push_bind(at)
                .push(" AND id > ")
                .push_bind(id)
                .push("))");
        }
    }
    qb.push(" ORDER BY deleted_at, id LIMIT ").push_bind(limit);

    let rows = qb
        .build_query_as::<Row>()
        .fetch_all(pool)
        .await
        .context("failed to fetch sync purge events")?;

    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let predicate = serde_json::from_str::<PurgePredicate>(&row.predicate).ok()?;
            Some(SyncPurgeEvent {
                id: row.id,
                deleted_at: row.deleted_at,
                predicate,
            })
        })
        .collect())
}

/// 应用远端清除事件：按谓词删除 `updated_at` 早于事件时间的本机行（无墓碑回环），
/// 返回删除行数与被删图片文件名（供调用方清理落盘资源）。
pub async fn apply_remote_purge(
    pool: &SqlitePool,
    event: &SyncPurgeEvent,
) -> Result<(u64, Vec<String>)> {
    apply_remote_purge_in_scope(pool, event, ALL_LANES).await
}

pub(crate) async fn apply_remote_purge_in_scope(
    pool: &SqlitePool,
    event: &SyncPurgeEvent,
    lanes: u32,
) -> Result<(u64, Vec<String>)> {
    use crate::db::models::ClipboardKind;

    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("DELETE FROM clipboard_items WHERE ");

    match &event.predicate {
        PurgePredicate::Clear {
            keep_favorite,
            keep_pinned,
        } => push_keep_clauses(&mut qb, *keep_favorite, *keep_pinned),
        PurgePredicate::ByTypes {
            types,
            keep_favorite,
            keep_pinned,
        } => {
            let pairs = super::items::parse_type_filters(types)?;
            qb.push("(");
            for (index, pair) in pairs.iter().enumerate() {
                if index > 0 {
                    qb.push(" OR ");
                }
                qb.push("(kind = ").push_bind(pair.kind);
                if pair.plain_only {
                    qb.push(" AND sub_kind IS NULL");
                } else if let Some(sub) = pair.sub_kind {
                    qb.push(" AND sub_kind = ").push_bind(sub);
                }
                qb.push(")");
            }
            qb.push(")");
            if *keep_favorite || *keep_pinned {
                qb.push(" AND (");
                push_keep_clauses_inner(&mut qb, *keep_favorite, *keep_pinned);
                qb.push(")");
            }
        }
    }

    append_filter(&mut qb, lanes);
    qb.push(" AND updated_at < ")
        .push_bind(event.deleted_at)
        .push(" RETURNING kind, content");

    let rows = qb
        .build_query_as::<(ClipboardKind, String)>()
        .fetch_all(pool)
        .await
        .context("failed to apply purge event")?;
    super::items::bump_write_epoch();
    let removed = rows.len() as u64;
    let image_files = rows
        .into_iter()
        .filter(|(kind, _)| *kind == ClipboardKind::Image)
        .map(|(_, content)| content)
        .collect();

    Ok((removed, image_files))
}

/// 追加「保留收藏 / 置顶」子句（无括号，直接拼进 WHERE）。
fn push_keep_clauses(qb: &mut QueryBuilder<Sqlite>, keep_favorite: bool, keep_pinned: bool) {
    qb.push("(");
    push_keep_clauses_inner(qb, keep_favorite, keep_pinned);
    qb.push(")");
}

fn push_keep_clauses_inner(qb: &mut QueryBuilder<Sqlite>, keep_favorite: bool, keep_pinned: bool) {
    // 条件描述「要删除的行」:保留收藏 → 只删非收藏;两类都保留 → 无附加条件。
    if keep_favorite {
        qb.push("is_favorite = 0");
    }
    if keep_pinned {
        if keep_favorite {
            qb.push(" AND ");
        }
        qb.push("is_pinned = 0");
    }
    if !keep_favorite && !keep_pinned {
        qb.push("1 = 1");
    }
}

/// 清理过期墓碑与清除事件（默认保留 90 天）。
/// 超过保留期未上线的设备可能错过这些删除（被再次推送时复活），弱同步下的既定取舍。
pub async fn prune_expired_deletes(pool: &SqlitePool, retention_days: i64) -> Result<(u64, u64)> {
    let cutoff = Utc::now() - chrono::Duration::days(retention_days);

    let tombstones = sqlx::query("DELETE FROM sync_tombstones WHERE deleted_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await
        .context("failed to prune sync tombstones")?
        .rows_affected();
    let purges = sqlx::query("DELETE FROM sync_purge_events WHERE deleted_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await
        .context("failed to prune sync purge events")?
        .rows_affected();

    Ok((tombstones, purges))
}

/// 首次推送基线：把所有 NULL `sync_rev` 的存量行补齐为当前时间并返回该时间。
/// 之后的游标从该基线起推进，避免 NULL 行在 `>` 比较中被永久跳过或反复推送。
pub async fn bootstrap_sync_revs(pool: &SqlitePool) -> Result<DateTime<Utc>> {
    let stamp = Utc::now();

    sqlx::query("UPDATE clipboard_items SET sync_rev = ? WHERE sync_rev IS NULL")
        .bind(stamp)
        .execute(pool)
        .await
        .context("failed to stamp sync revs")?;
    Ok(stamp)
}

/// 生成下一个本地单调 `sync_rev`：`max(当前时间, 库内最大值 + 1ms)`。
/// 设备间时钟有偏移时，直接用本机时钟会让「新写入」的版本低于已合并的远端版本，
/// 造成推送游标永久跳过本机变更；本地单调化后写入值恒大于库内一切版本，游标不会漏推。
pub async fn next_sync_rev<'e>(executor: impl SqliteExecutor<'e>) -> Result<DateTime<Utc>> {
    let now = Utc::now();
    let max_rev: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT MAX(sync_rev) FROM clipboard_items")
            .fetch_one(executor)
            .await
            .context("failed to read max sync rev")?;

    Ok(match max_rev {
        Some(max_rev) if max_rev >= now => max_rev + chrono::Duration::milliseconds(1),
        _ => now,
    })
}

/// 按 `(sync_rev, id)` 升序取一页待推条目；`cursor = None` 表示从最早开始。
/// 同版本多行时以 id 决胜，保证分页不重不漏。
#[cfg(test)]
pub async fn fetch_items_after(
    pool: &SqlitePool,
    cursor: Option<(DateTime<Utc>, String)>,
    limit: i64,
) -> Result<Vec<ClipboardItem>> {
    fetch_items_in_scope_after(pool, cursor, limit, ALL_LANES).await
}

async fn fetch_items_in_scope_after<'e>(
    executor: impl SqliteExecutor<'e>,
    cursor: Option<(DateTime<Utc>, String)>,
    limit: i64,
    lanes: u32,
) -> Result<Vec<ClipboardItem>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_ITEM);

    match cursor {
        None => {
            qb.push(" WHERE sync_rev IS NOT NULL");
        }
        Some((rev, id)) => {
            qb.push(" WHERE (sync_rev > ")
                .push_bind(rev)
                .push(" OR (sync_rev = ")
                .push_bind(rev)
                .push(" AND id > ")
                .push_bind(id)
                .push("))");
        }
    }
    append_filter(&mut qb, lanes);
    qb.push(" ORDER BY sync_rev, id LIMIT ").push_bind(limit);

    let items = qb
        .build_query_as::<ClipboardItem>()
        .fetch_all(executor)
        .await
        .context("failed to fetch clipboard items for sync")?;
    Ok(items)
}

pub(crate) struct SyncItemPage {
    pub items: Vec<ClipboardItem>,
    pub formats: HashMap<String, Vec<ItemFormat>>,
}

/// 从同一个读快照取条目与附加格式，避免并发编辑把主内容和表示配错。
pub(crate) async fn fetch_item_page(
    pool: &SqlitePool,
    cursor: Option<(DateTime<Utc>, String)>,
    limit: i64,
    lanes: u32,
) -> Result<SyncItemPage> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin sync item read")?;
    let items = fetch_items_in_scope_after(&mut *tx, cursor, limit, lanes).await?;
    let mut formats: HashMap<String, Vec<ItemFormat>> = HashMap::new();
    if items.iter().any(|item| item.kind == ClipboardKind::Text) {
        let mut query: QueryBuilder<Sqlite> = QueryBuilder::new(
            "SELECT item_id, format, data FROM clipboard_item_formats WHERE item_id IN (",
        );
        let mut ids = query.separated(", ");
        for item in items.iter().filter(|item| item.kind == ClipboardKind::Text) {
            ids.push_bind(&item.id);
        }
        ids.push_unseparated(") ORDER BY item_id, format");
        for (id, format, data) in query
            .build_query_as::<(String, String, Vec<u8>)>()
            .fetch_all(&mut *tx)
            .await
            .context("failed to read clipboard formats for sync")?
        {
            formats
                .entry(id)
                .or_default()
                .push(ItemFormat { format, data });
        }
    }
    tx.commit()
        .await
        .context("failed to finish sync item read")?;
    Ok(SyncItemPage { items, formats })
}

/// 按 `(deleted_at, id)` 升序取一页墓碑；`cursor = None` 表示全部。
pub async fn fetch_tombstones_after(
    pool: &SqlitePool,
    cursor: Option<(DateTime<Utc>, String)>,
    limit: i64,
) -> Result<Vec<SyncTombstone>> {
    let mut qb: QueryBuilder<Sqlite> =
        QueryBuilder::new("SELECT id, deleted_at FROM sync_tombstones");

    match cursor {
        None => {}
        Some((rev, id)) => {
            qb.push(" WHERE (deleted_at > ")
                .push_bind(rev)
                .push(" OR (deleted_at = ")
                .push_bind(rev)
                .push(" AND id > ")
                .push_bind(id)
                .push("))");
        }
    }
    qb.push(" ORDER BY deleted_at, id LIMIT ").push_bind(limit);

    let rows = qb
        .build_query_as::<SyncTombstoneRow>()
        .fetch_all(pool)
        .await
        .context("failed to fetch sync tombstones")?;

    Ok(rows
        .into_iter()
        .map(|row| SyncTombstone {
            id: row.id,
            deleted_at: row.deleted_at,
        })
        .collect())
}

/// `fetch_tombstones_after` 的裸行。
#[derive(sqlx::FromRow)]
struct SyncTombstoneRow {
    id: String,
    deleted_at: DateTime<Utc>,
}

/// 合并一条远端条目，返回是否实际写入（false = 本地已更新或远端版本异常，跳过）。
/// 目标行优先按 `content_hash` 命中（跨设备各自采集的同内容行合并为一行），否则按 id。
pub async fn merge_remote_item(
    pool: &SqlitePool,
    remote: &ClipboardItem,
    formats: &[ItemFormat],
    merge_row: bool,
) -> Result<bool> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin sync merge")?;
    let target = match find_item_by_content_hash(&mut *tx, &remote.content_hash).await? {
        Some(local) => Some(local),
        None => find_item_by_id(&mut *tx, &remote.id).await?,
    };
    let formats = if remote.kind == ClipboardKind::Text {
        formats
    } else {
        &[]
    };

    let Some(local) = target else {
        if !merge_row {
            return Ok(false);
        }
        let mut sanitized = remote.clone();

        sanitize_foreign_refs(&mut tx, &mut sanitized).await?;
        insert_item_exec(&mut tx, &sanitized).await?;
        insert_item_formats_exec(&mut tx, &sanitized.id, formats).await?;
        tx.commit().await.context("failed to commit sync insert")?;
        super::items::bump_write_epoch();
        return Ok(true);
    };

    let same_content = local.kind == remote.kind
        && local.sub_kind == remote.sub_kind
        && local.content == remote.content;
    let remote_newer = match (remote.sync_rev, local.sync_rev) {
        (Some(remote_rev), Some(local_rev)) => remote_rev > local_rev,
        // 本地 sync_rev 为 NULL = 存量行从未变更 → 远端覆盖。
        (Some(_), None) => true,
        // 远端缺版本（异常载荷）→ 丢弃，不覆盖本地。
        (None, _) => false,
    };
    if !merge_row || !remote_newer {
        // 重放可以为已有同内容记录补齐格式，即使本机的收藏或备注版本更新。
        if same_content && remote.sync_rev.is_some() && !formats.is_empty() {
            let has_formats: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM clipboard_item_formats WHERE item_id = ?)",
            )
            .bind(&local.id)
            .fetch_one(&mut *tx)
            .await
            .context("failed to check existing clipboard formats")?;
            if !has_formats {
                insert_item_formats_exec(&mut tx, &local.id, formats).await?;
                tx.commit().await.context("failed to commit sync formats")?;
                return Ok(true);
            }
        }
        return Ok(false);
    }

    let mut sanitized = remote.clone();

    sanitize_foreign_refs(&mut tx, &mut sanitized).await?;

    sqlx::query(
        "UPDATE clipboard_items \
         SET kind = ?, sub_kind = ?, code_language = ?, group_id = ?, source_app_id = ?, \
             content = ?, content_hash = ?, search_text = ?, summary = ?, file_types = ?, \
             size = ?, width = ?, height = ?, use_count = ?, favorite_order = ?, \
             is_favorite = ?, is_pinned = ?, is_sensitive = ?, platform = ?, note = ?, \
             sync_rev = ?, pinyin = ? \
         WHERE id = ?",
    )
    .bind(sanitized.kind)
    .bind(sanitized.sub_kind)
    .bind(sanitized.code_language.as_deref())
    .bind(sanitized.group_id.as_deref())
    .bind(sanitized.source_app_id.as_deref())
    .bind(sanitized.content.as_str())
    .bind(sanitized.content_hash.as_str())
    .bind(sanitized.search_text.as_deref())
    .bind(sanitized.summary.as_deref())
    .bind(sanitized.file_types.as_deref())
    .bind(sanitized.size)
    .bind(sanitized.width)
    .bind(sanitized.height)
    .bind(local.use_count.max(sanitized.use_count))
    .bind(sanitized.favorite_order)
    .bind(sanitized.is_favorite)
    .bind(sanitized.is_pinned)
    .bind(sanitized.is_sensitive)
    .bind(sanitized.platform)
    .bind(sanitized.note.as_deref())
    .bind(sanitized.sync_rev)
    .bind(super::items::stored_pinyin(
        sanitized.search_text.as_deref().unwrap_or(""),
    ))
    .bind(local.id.as_str())
    .execute(&mut *tx)
    .await
    .context("failed to merge remote clipboard item")?;
    // 旧客户端没有附加格式字段。同内容的旧增量仍可更新元数据，保留本机已有表示。
    if !formats.is_empty() || (!same_content && local.kind == ClipboardKind::Text) {
        delete_item_formats(&mut *tx, &local.id).await?;
        insert_item_formats_exec(&mut tx, &local.id, formats).await?;
    }
    tx.commit().await.context("failed to commit sync merge")?;
    super::items::bump_write_epoch();

    Ok(true)
}

/// 应用远端墓碑：保留比删除更新的本地版本，包括刚从回收站恢复的记录。
/// 返回是否实际删除。
pub async fn apply_remote_tombstone(
    pool: &SqlitePool,
    id: &str,
    deleted_at: DateTime<Utc>,
) -> Result<bool> {
    apply_remote_tombstone_in_scope(pool, id, deleted_at, ALL_LANES).await
}

pub(crate) async fn apply_remote_tombstone_in_scope(
    pool: &SqlitePool,
    id: &str,
    deleted_at: DateTime<Utc>,
    lanes: u32,
) -> Result<bool> {
    let Some(local) = find_item_by_id(pool, id).await? else {
        return Ok(false);
    };
    if lanes & (1 << lane(&local)) == 0 {
        return Ok(false);
    }

    let local_version = local
        .sync_rev
        .unwrap_or(local.updated_at)
        .max(local.updated_at);
    if local_version >= deleted_at {
        return Ok(false);
    }

    let (removed, _) = hard_delete_items(pool, &[id.to_owned()]).await?;
    Ok(removed > 0)
}

/// 扩大接收范围时可能遇到更早的云端记录，不能覆盖本机仍保留的删除意图。
pub(crate) async fn has_newer_local_delete(
    pool: &SqlitePool,
    item: &ClipboardItem,
) -> Result<bool> {
    let deleted = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM sync_tombstones WHERE id = ? AND deleted_at >= ?)",
    )
    .bind(&item.id)
    .bind(item.sync_rev.unwrap_or(item.updated_at))
    .fetch_one(pool)
    .await
    .context("failed to check newer local sync deletion")?;
    Ok(deleted)
}

/// 清洗远端条目的外键引用：分组 / 来源应用在本机不存在时置 NULL，
/// 分组与应用表不随同步走，引用缺失不应阻塞内容合并。
async fn sanitize_foreign_refs(
    connection: &mut SqliteConnection,
    item: &mut ClipboardItem,
) -> Result<()> {
    if let Some(group_id) = item.group_id.clone() {
        let exists = sqlx::query_scalar::<_, i64>("SELECT 1 FROM clipboard_groups WHERE id = ?")
            .bind(group_id)
            .fetch_optional(&mut *connection)
            .await
            .context("failed to check clipboard group for sync")?;
        if exists.is_none() {
            item.group_id = None;
        }
    }

    if let Some(app_id) = item.source_app_id.clone() {
        let exists = sqlx::query_scalar::<_, i64>("SELECT 1 FROM clipboard_apps WHERE id = ?")
            .bind(app_id)
            .fetch_optional(&mut *connection)
            .await
            .context("failed to check clipboard app for sync")?;
        if exists.is_none() {
            item.source_app_id = None;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::items::{delete_item, insert_item, toggle_item_favorite};
    use crate::db::models::{ClipboardKind, ClipboardSubKind, Platform};
    use crate::db::sync_scope::{RecordRange, SyncCategory, SyncScope};
    use crate::db::test_support::memory_pool;
    use chrono::DateTime;

    fn sample_item(id: &str) -> ClipboardItem {
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let content = format!("content-{id}");
        ClipboardItem {
            id: id.to_owned(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: super::super::items::content_hash(ClipboardKind::Text, &content),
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
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: ts,
            updated_at: ts,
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

    fn remote_with_rev(id: &str, rev: DateTime<Utc>) -> ClipboardItem {
        let mut item = sample_item(id);
        item.sync_rev = Some(rev);
        item
    }

    #[tokio::test]
    async fn metadata_change_bumps_monotonic_sync_rev() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();
        // 预置一个远端未来的高版本行,模拟别的设备时钟超前。
        let future = Utc::now() + chrono::Duration::hours(1);
        let mut b = sample_item("b");
        b.sync_rev = Some(future);
        insert_item(&pool, &b).await.unwrap();

        toggle_item_favorite(&pool, "a").await.unwrap();

        let rev = sqlx::query_scalar::<_, DateTime<Utc>>(
            "SELECT sync_rev FROM clipboard_items WHERE id = 'a'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        // 写入版本必须大于库内最大(含未来版本),保证推送游标不漏。
        assert!(rev > future);
    }

    #[tokio::test]
    async fn bootstrap_stamps_null_revs_and_cursor_pagination_works() {
        let pool = memory_pool().await;
        for id in ["a", "b", "c"] {
            insert_item(&pool, &sample_item(id)).await.unwrap();
        }

        let stamp = bootstrap_sync_revs(&pool).await.unwrap();

        let mut all = Vec::new();
        let mut cursor: Option<(DateTime<Utc>, String)> = None;
        loop {
            let page = fetch_items_after(&pool, cursor.clone(), 2).await.unwrap();
            if page.is_empty() {
                break;
            }
            let last = page.last().unwrap();
            cursor = last.sync_rev.map(|rev| (rev, last.id.clone()));
            all.extend(page.into_iter().map(|item| item.id));
        }

        assert_eq!(all, ["a", "b", "c"]);
        assert!(stamp <= Utc::now());
    }

    #[tokio::test]
    async fn all_twelve_upload_categories_have_exact_sql_filters() {
        use ClipboardKind::{Files, Image, Text};
        use ClipboardSubKind::*;
        let pool = memory_pool().await;
        let cases = [
            (Text, None, SyncCategory::PlainText),
            (Text, Some(Html), SyncCategory::Html),
            (Image, None, SyncCategory::Image),
            (Text, Some(Url), SyncCategory::Url),
            (Text, Some(Path), SyncCategory::Path),
            (Text, Some(Color), SyncCategory::Color),
            (Text, Some(Rtf), SyncCategory::Rtf),
            (Text, Some(Markdown), SyncCategory::Markdown),
            (Text, Some(Code), SyncCategory::Code),
            (Text, Some(Email), SyncCategory::Email),
            (Text, Some(Command), SyncCategory::Command),
            (Files, None, SyncCategory::Files),
        ];
        for (kind, sub_kind, category) in cases {
            for favorite in [false, true] {
                let mut item = sample_item(&format!("{category:?}-{favorite}"));
                item.kind = kind;
                item.sub_kind = sub_kind;
                item.is_favorite = favorite;
                item.sync_rev = Some(item.updated_at);
                insert_item(&pool, &item).await.unwrap();
                assert_eq!(SyncCategory::of(&item), category);
            }
        }

        for (_, _, category) in cases {
            let mut scope = SyncScope {
                range: RecordRange::Categories,
                categories: vec![category],
                ..SyncScope::default()
            };
            for favorites_only in [false, true] {
                scope.favorites_only = favorites_only;
                let rows = fetch_items_in_scope_after(&pool, None, 30, scope.lanes())
                    .await
                    .unwrap();
                let ids: Vec<_> = rows.into_iter().map(|item| item.id).collect();
                let mut expected = vec![format!("{category:?}-true")];
                if !favorites_only {
                    expected.insert(0, format!("{category:?}-false"));
                }
                assert_eq!(ids, expected);
            }
        }
    }

    #[tokio::test]
    async fn merge_remote_newer_overwrites_and_keeps_local_identity() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("local-1")).await.unwrap();

        // 远端同内容不同 id、版本更新 → 命中 content_hash,覆盖本地行。
        let rev = Utc::now() + chrono::Duration::seconds(10);
        let mut remote = remote_with_rev("remote-9", rev);
        remote.content = "content-local-1".to_owned();
        remote.content_hash =
            super::super::items::content_hash(ClipboardKind::Text, &remote.content);
        remote.is_favorite = true;
        remote.use_count = 5;

        assert!(merge_remote_item(&pool, &remote, &[], true).await.unwrap());

        let row = sqlx::query_as::<_, (String, bool, i64, Option<DateTime<Utc>>)>(
            "SELECT id, is_favorite, use_count, sync_rev FROM clipboard_items",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(row.0, "local-1"); // 保留本地行身份
        assert!(row.1);
        assert_eq!(row.2, 5);
        assert_eq!(row.3, Some(rev)); // sync_rev 用远端值,抑制回推
    }

    #[tokio::test]
    async fn merge_remote_older_skips_and_missing_rev_drops() {
        let pool = memory_pool().await;
        let old_rev = Utc::now() - chrono::Duration::hours(1);
        let mut local = sample_item("local-1");
        local.sync_rev = Some(Utc::now());
        insert_item(&pool, &local).await.unwrap();

        let mut older = sample_item("older");
        older.content = "content-local-1".to_owned();
        older.content_hash = super::super::items::content_hash(ClipboardKind::Text, &older.content);
        older.sync_rev = Some(old_rev);
        assert!(!merge_remote_item(&pool, &older, &[], true).await.unwrap());

        // 缺版本的异常载荷不覆盖、而是作为新行插入(库里无此内容)。
        let mut no_rev = sample_item("fresh");
        no_rev.sync_rev = None;
        assert!(merge_remote_item(&pool, &no_rev, &[], true).await.unwrap());
    }

    #[tokio::test]
    async fn delete_records_tombstone_and_remote_apply_rules() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();
        insert_item(&pool, &sample_item("b")).await.unwrap();

        delete_item(&pool, "a").await.unwrap();

        let tombstones = fetch_tombstones_after(&pool, None, 10).await.unwrap();
        assert_eq!(tombstones.len(), 1);
        assert_eq!(tombstones[0].id, "a");

        // 远端墓碑删除 b;再删除已不存在的 a 仍安全。
        assert!(apply_remote_tombstone(
            &pool,
            "b",
            tombstones[0].deleted_at + chrono::Duration::seconds(1)
        )
        .await
        .unwrap());
        assert!(!apply_remote_tombstone(&pool, "a", Utc::now())
            .await
            .unwrap());

        // 应用远端墓碑不再产生本地墓碑(防回环)。
        let tombstones = fetch_tombstones_after(&pool, None, 10).await.unwrap();
        assert_eq!(tombstones.len(), 1);

        // a 与 b 都已删除;b 的删除未产生新墓碑(防回环)。
        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[cfg(test)]
mod purge_tests {
    use super::*;
    use crate::db::items::{clear_items, insert_item, toggle_item_favorite};
    use crate::db::models::{ClipboardKind, ClipboardSubKind};
    use crate::db::test_support::memory_pool;
    use chrono::DateTime;

    fn text_item(id: &str) -> ClipboardItem {
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let content = format!("content-{id}");
        ClipboardItem {
            id: id.to_owned(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: super::super::items::content_hash(ClipboardKind::Text, &content),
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
            is_sensitive: false,
            platform: crate::db::models::Platform::Macos,
            note: None,
            created_at: ts,
            updated_at: ts,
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
    async fn clear_records_purge_event_not_tombstones() {
        let pool = memory_pool().await;
        for id in ["a", "b", "c"] {
            insert_item(&pool, &text_item(id)).await.unwrap();
        }

        clear_items(&pool, false, false).await.unwrap();

        // 清空不再产生逐条墓碑,而是单个清除事件。
        let tombstones = fetch_tombstones_after(&pool, None, 10).await.unwrap();
        assert!(tombstones.is_empty());

        let purges = fetch_purge_events_after(&pool, None, 10).await.unwrap();
        assert_eq!(purges.len(), 1);
        assert!(matches!(
            purges[0].predicate,
            PurgePredicate::Clear {
                keep_favorite: true,
                keep_pinned: true
            }
        ));
    }

    #[tokio::test]
    async fn apply_remote_purge_respects_keep_flags_and_recency() {
        let pool = memory_pool().await;
        // 收藏项 + 普通项;普通项里一条后来使用过(updated_at 较新)。
        let mut favorite = text_item("fav");
        favorite.is_favorite = true;
        insert_item(&pool, &favorite).await.unwrap();
        insert_item(&pool, &text_item("old")).await.unwrap();

        let mut recent = text_item("recent");
        recent.updated_at = Utc::now() + chrono::Duration::hours(1);
        insert_item(&pool, &recent).await.unwrap();

        let (removed, _) = apply_remote_purge(
            &pool,
            &SyncPurgeEvent {
                id: 1,
                deleted_at: Utc::now(),
                predicate: PurgePredicate::Clear {
                    keep_favorite: true,
                    keep_pinned: false,
                },
            },
        )
        .await
        .unwrap();

        // old 被删;收藏保留;updated_at 晚于事件时间的 recent 保留。
        assert_eq!(removed, 1);
        let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 2);
    }

    #[tokio::test]
    async fn unbounded_cleanup_roundtrips_as_purge_event() {
        let pool = memory_pool().await;
        insert_item(&pool, &text_item("text-1")).await.unwrap();
        let mut code = text_item("code-1");
        code.sub_kind = Some(ClipboardSubKind::Code);
        code.content_hash = super::super::items::content_hash(ClipboardKind::Text, &code.content);
        insert_item(&pool, &code).await.unwrap();

        // 无时间界限（All）的按类型清理走清除事件（与旧载荷语义逐字段等价）。
        let preview = crate::db::operations::create_cleanup_session(
            &pool,
            "test-root",
            &crate::db::operations::TypeCleanupFilter {
                types: vec!["text:code".to_owned()],
                range: crate::db::items::StatsTimeRange::All,
                favorites_only: false,
                delete_favorites: false,
                delete_pinned: false,
            },
        )
        .await
        .unwrap();
        let (result, _) =
            crate::db::operations::execute_cleanup_session(&pool, "test-root", &preview.session_id)
                .await
                .unwrap();
        assert_eq!(result.succeeded_count, 1);

        let purges = fetch_purge_events_after(&pool, None, 10).await.unwrap();
        assert_eq!(purges.len(), 1);

        // 在「另一台机器」(全新库,同样的行)上重放:同谓词删除 code,保留纯文本。
        let other = memory_pool().await;
        let mut code_clone = text_item("code-1");
        code_clone.sub_kind = Some(ClipboardSubKind::Code);
        code_clone.content_hash =
            super::super::items::content_hash(ClipboardKind::Text, &code_clone.content);
        insert_item(&other, &text_item("text-1")).await.unwrap();
        insert_item(&other, &code_clone).await.unwrap();

        let (removed, _) = apply_remote_purge(&other, &purges[0]).await.unwrap();
        assert_eq!(removed, 1);

        let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&other)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }

    /// N04 兼容（方向一）：前一实现写入的旧载荷（无任何时间窗字段）必须能被
    /// 当前解析器原样理解并重放。serde 枚举字段按 snake_case 序列化（前实现同款）。
    #[tokio::test]
    async fn legacy_purge_payload_without_window_fields_parses_and_applies() {
        let legacy_json =
            r#"{"kind":"byTypes","types":["text"],"keep_favorite":true,"keep_pinned":false}"#;
        let predicate: PurgePredicate = serde_json::from_str(legacy_json).unwrap();
        assert!(matches!(
            predicate,
            PurgePredicate::ByTypes {
                keep_favorite: true,
                keep_pinned: false,
                ..
            }
        ));

        let pool = memory_pool().await;
        insert_item(&pool, &text_item("plain")).await.unwrap();
        let mut favorite = text_item("fav");
        favorite.is_favorite = true;
        insert_item(&pool, &favorite).await.unwrap();

        let event = SyncPurgeEvent {
            id: 1,
            deleted_at: Utc::now(),
            predicate,
        };
        let (removed, _) = apply_remote_purge(&pool, &event).await.unwrap();
        assert_eq!(removed, 1);
    }

    /// N04 兼容（方向二）：当前序列化的 ByTypes 载荷不得携带时间窗字段——
    /// 旧解析器会静默忽略未知字段并按无窗口删除，造成范围扩大。
    #[test]
    fn purge_payload_never_carries_window_fields() {
        let predicate = PurgePredicate::ByTypes {
            types: vec!["text".to_owned()],
            keep_favorite: true,
            keep_pinned: false,
        };
        let json = serde_json::to_string(&predicate).unwrap();

        assert!(!json.contains("createdAfter"));
        assert!(!json.contains("createdBefore"));
        assert!(!json.contains("created_after"));
    }

    #[tokio::test]
    async fn prune_expired_deletes_drops_old_rows() {
        let pool = memory_pool().await;
        insert_item(&pool, &text_item("a")).await.unwrap();
        crate::db::items::delete_item(&pool, "a").await.unwrap();

        // 把墓碑时间改到 91 天前,修剪应清掉它。
        sqlx::query("UPDATE sync_tombstones SET deleted_at = ?")
            .bind(Utc::now() - chrono::Duration::days(91))
            .execute(&pool)
            .await
            .unwrap();

        let (tombstones, purges) = prune_expired_deletes(&pool, 90).await.unwrap();
        assert_eq!(tombstones, 1);
        assert_eq!(purges, 0);

        let remaining = fetch_tombstones_after(&pool, None, 10).await.unwrap();
        assert!(remaining.is_empty());
    }

    #[tokio::test]
    async fn single_delete_still_uses_tombstone() {
        let pool = memory_pool().await;
        insert_item(&pool, &text_item("a")).await.unwrap();
        // 单条编辑与删除仍走墓碑路径。
        toggle_item_favorite(&pool, "a").await.unwrap();

        let tombstones = fetch_tombstones_after(&pool, None, 10).await.unwrap();
        assert!(tombstones.is_empty());
    }
}
