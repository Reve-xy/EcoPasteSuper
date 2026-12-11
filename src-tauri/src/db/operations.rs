//! 操作会话：清理预览与「全选筛选结果」共用的有限期集合快照（方案 §11.4）。
//!
//! 会话在创建时把候选记录的身份与指纹冻结进 `operation_sessions` /
//! `operation_targets`；确认执行只依据会话内容，预览之后新增、导入或回填的
//! 记录不会进入已确认的删除集合。保护条件在最终 DELETE 语句内校验（N03），
//! 批次逐个提交并维护累计结果，中途失败返回部分成功与剩余集合（N05）。

use anyhow::Context;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{Arguments, QueryBuilder, Sqlite, SqlitePool};
use uuid::Uuid;

use super::items::{self, BatchDeleteGuard, StatsTimeRange};
use super::{recycle, sync};
use crate::core::{AppError, Result};

/// 会话有效期（分钟）：预览 / 选择创建后 5 分钟内未执行即过期。
const SESSION_TTL_MINUTES: i64 = 5;
/// 同时保留的 prepared 会话上限：超过时淘汰最旧的。
const MAX_PREPARED_SESSIONS: usize = 3;
/// 单会话目标上限：超过时提示缩小范围，不静默截断。
const MAX_SESSION_TARGETS: usize = 100_000;
/// 批量处理每批条数（与前端旧分批粒度一致，防 SQL 绑定超限）。
pub const OPERATION_BATCH_SIZE: usize = 500;

/// 按类型清理的完整条件：类型 + 时间范围 + 收藏范围 + 保护策略。
/// `favorites_only` 对应统计大盘的「仅收藏」视图——候选集合限定为收藏，
/// 配合保护策略，收藏视图不会清理普通记录（N02）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeCleanupFilter {
    pub types: Vec<String>,
    pub range: StatsTimeRange,
    pub favorites_only: bool,
    pub delete_favorites: bool,
    pub delete_pinned: bool,
}

/// 清理预览结果：集合已冻结进会话，`session_id` 是确认执行的唯一凭据。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPreview {
    pub session_id: String,
    pub removable_count: i64,
    pub removable_size: i64,
    pub protected_count: i64,
    pub expires_at: DateTime<Utc>,
}

/// 「全选筛选结果」的会话快照：前端只持有标识与计数，不取回 ID 全集（N07）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionSnapshot {
    pub session_id: String,
    pub count: i64,
    pub expires_at: DateTime<Utc>,
    /// 回显创建请求携带的查询版本，前端据此丢弃过期响应（N06）。
    pub query_version: String,
}

/// 批量操作结果（方案 §11.4 契约）：失败与剩余互斥，分项之和等于请求数。
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchOperationResult {
    pub requested_count: u64,
    pub succeeded_count: u64,
    pub skipped_protected_count: u64,
    pub missing_count: u64,
    pub failed_count: u64,
    pub remaining_count: u64,
    /// completed / partial / failed
    pub status: String,
    /// 未执行（失败 + 剩余）的目标 id，供前端以剩余集合重试，不重复执行已成功批次。
    pub remaining_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_id: Option<String>,
}

/// 批量命令的目标来源：显式 ID 集合，或选择会话 + 少量排除（N07）。
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BatchOperationInput {
    pub ids: Option<Vec<String>>,
    pub selection_session_id: Option<String>,
    pub excluded_ids: Option<Vec<String>>,
}

/// 创建清理预览会话：候选集合按「类型 + 时间窗 + 收藏范围 + 保护策略」选定，
/// 受保护项不入目标集合、单独计数；返回会话标识与过期时间。
pub async fn create_cleanup_session(
    pool: &SqlitePool,
    data_root: &str,
    filter: &TypeCleanupFilter,
) -> Result<CleanupPreview> {
    recycle_stale_sessions(pool).await?;
    let expires_at = Utc::now() + chrono::Duration::minutes(SESSION_TTL_MINUTES);

    let pairs = items::parse_type_filters(&filter.types)?;
    let type_conditions = pairs
        .iter()
        .map(|pair| {
            if pair.plain_only {
                "(kind = ? AND sub_kind IS NULL)"
            } else if pair.sub_kind.is_some() {
                "(kind = ? AND sub_kind = ?)"
            } else {
                "(kind = ?)"
            }
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let window = items::resolve_stats_window(&filter.range, Local::now())?;

    // 候选 = 类型 + 时间窗 + 视图范围 + 保护策略（保护项排除在目标之外）。
    // 指纹取 sync_rev + 分组：正文编辑会提升 sync_rev（content_hash 刻意保持
    // 去重身份不变，检测不到编辑）；收藏 / 置顶翻转也会提升 sync_rev，
    // 触发重新预览（比「跳过」更保守，同样不会误删）。
    // 静态 SQL + bind（与 stats_by_type 同款）：sqlx 0.9 的 QueryBuilder 动态拼接
    // 在真库上产生运行时错误；动态部分只有可信常量，值全部走绑定参数。
    let mut sql = String::from(
        "SELECT id, COALESCE(sync_rev, ''), COALESCE(group_id, ''), COALESCE(size, 0) \
         FROM clipboard_items WHERE 1 = 1",
    );
    sql.push_str(" AND (");
    sql.push_str(&type_conditions);
    sql.push(')');
    if !filter.delete_favorites {
        sql.push_str(" AND is_favorite = 0");
    }
    if !filter.delete_pinned {
        sql.push_str(" AND is_pinned = 0");
    }
    let (start, end) = (window.0, window.1);
    if start.is_some() {
        sql.push_str(" AND created_at >= ?");
    }
    if end.is_some() {
        sql.push_str(" AND created_at < ?");
    }
    if filter.favorites_only {
        sql.push_str(" AND is_favorite = 1");
    }

    let mut query = sqlx::query_as::<_, (String, String, String, i64)>(sqlx::AssertSqlSafe(sql));
    for pair in &pairs {
        query = query.bind(pair.kind);
        if let Some(sub) = pair.sub_kind {
            query = query.bind(sub);
        }
    }
    if let Some(start) = start {
        query = query.bind(start);
    }
    if let Some(end) = end {
        query = query.bind(end);
    }
    let candidates: Vec<(String, String, String, i64)> = query
        .fetch_all(pool)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    if candidates.len() > MAX_SESSION_TARGETS {
        return Err(AppError::Clipboard(format!(
            "候选记录超过 {MAX_SESSION_TARGETS} 条，请缩小时间或类型范围后重试"
        )));
    }

    // 受保护条数（同候选条件、仅保护开关取反），静态 SQL 同上。
    let mut sql = String::from("SELECT COUNT(*) FROM clipboard_items WHERE 1 = 1");
    sql.push_str(" AND (");
    sql.push_str(&type_conditions);
    sql.push(')');
    if start.is_some() {
        sql.push_str(" AND created_at >= ?");
    }
    if end.is_some() {
        sql.push_str(" AND created_at < ?");
    }
    if filter.favorites_only {
        sql.push_str(" AND is_favorite = 1");
    }
    sql.push_str(" AND (");
    let mut guarded = false;
    if !filter.delete_favorites {
        sql.push_str("is_favorite = 1");
        guarded = true;
    }
    if !filter.delete_pinned {
        if guarded {
            sql.push_str(" OR ");
        }
        sql.push_str("is_pinned = 1");
    }
    sql.push(')');

    let mut query = sqlx::query_as::<_, (i64,)>(sqlx::AssertSqlSafe(sql));
    for pair in &pairs {
        query = query.bind(pair.kind);
        if let Some(sub) = pair.sub_kind {
            query = query.bind(sub);
        }
    }
    if let Some(start) = start {
        query = query.bind(start);
    }
    if let Some(end) = end {
        query = query.bind(end);
    }
    let (protected_count,): (i64,) = query
        .fetch_one(pool)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let removable_size: i64 = candidates.iter().map(|(_, _, _, size)| size).sum();
    let session_id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let filter_json =
        serde_json::to_string(filter).map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let mut tx = pool
        .begin()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    sqlx::query(
        "INSERT INTO operation_sessions \
         (id, kind, filter_json, data_root, status, requested_count, created_at, updated_at, expires_at) \
         VALUES (?, 'cleanup', ?, ?, 'prepared', ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(&filter_json)
    .bind(data_root)
    .bind(candidates.len() as i64)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *tx)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    for chunk in candidates.chunks(OPERATION_BATCH_SIZE) {
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT INTO operation_targets (session_id, item_id, fingerprint, created_at, updated_at) VALUES ",
        );
        let mut separated = insert.separated(", ");
        for (item_id, sync_rev, group_id, _) in chunk {
            separated.push("(");
            separated.push_bind_unseparated(session_id.clone());
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(item_id.clone());
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(target_fingerprint(sync_rev, group_id));
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(now);
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(now);
            separated.push_unseparated(")");
        }
        insert
            .build()
            .execute(&mut *tx)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    }
    tx.commit()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    Ok(CleanupPreview {
        session_id,
        removable_count: candidates.len() as i64,
        removable_size,
        protected_count,
        expires_at,
    })
}

/// 执行清理会话：只处理会话冻结的目标；正文 / 分组变化要求重新预览，
/// 不存在与刚受保护的记录跳过。返回批量结果与被删图片文件名。
pub async fn execute_cleanup_session(
    pool: &SqlitePool,
    data_root: &str,
    session_id: &str,
) -> Result<(BatchOperationResult, Vec<String>)> {
    let filter = validate_session_for_execute(pool, data_root, session_id, "cleanup").await?;
    let filter: TypeCleanupFilter = serde_json::from_str(&filter)
        .map_err(|err| AppError::Clipboard(format!("预览条件已损坏，请重新预览：{err}")))?;

    let targets = load_pending_targets(pool, session_id).await?;
    let targets = validate_target_fingerprints(pool, session_id, &targets).await?;

    // Older peers only understand whole-kind purges and named subtypes.
    // Send exact IDs for time-limited requests and for plain text that excludes subtypes.
    let needs_tombstones = !matches!(filter.range, StatsTimeRange::All)
        || filter
            .types
            .iter()
            .any(|key| key == items::PLAIN_TEXT_FILTER);

    let guard = BatchDeleteGuard {
        allow_delete_favorites: filter.delete_favorites,
        allow_delete_pinned: filter.delete_pinned,
    };
    mark_session_status(pool, session_id, "running").await?;
    let (result, image_files) =
        run_guarded_delete(pool, &targets, &guard, needs_tombstones, Some(session_id)).await?;

    // 无时间界限的批量删除以清除事件表达，接收端按同谓词对齐删除。
    if !needs_tombstones && result.succeeded_count > 0 {
        let predicate = sync::PurgePredicate::ByTypes {
            types: filter.types.clone(),
            keep_favorite: !filter.delete_favorites,
            keep_pinned: !filter.delete_pinned,
        };
        record_purge_event_best_effort(pool, &predicate).await;
    }

    persist_session_result(pool, session_id, &result).await?;
    Ok((result, image_files))
}

// ---------------------------------------------------------------------------
// 全选筛选结果：创建与解析
// ---------------------------------------------------------------------------

/// 创建选择会话：把冻结查询的完整结果冻结为目标集合。`query_version` 由前端
/// 生成（查询指纹），仅回显用于丢弃过期响应，不参与服务端判断。
pub async fn create_selection_session(
    pool: &SqlitePool,
    data_root: &str,
    query: &crate::db::models::ClipboardItemQuery,
    query_version: &str,
) -> Result<SelectionSnapshot> {
    recycle_stale_sessions(pool).await?;
    let expires_at = Utc::now() + chrono::Duration::minutes(SESSION_TTL_MINUTES);

    let ids = items::list_item_ids(pool, query).await?;
    if ids.len() > MAX_SESSION_TARGETS {
        return Err(AppError::Clipboard(format!(
            "筛选结果超过 {MAX_SESSION_TARGETS} 条，请先缩小范围再全选"
        )));
    }

    let session_id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let filter_json = serde_json::json!({ "queryVersion": query_version }).to_string();

    let mut tx = pool
        .begin()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    sqlx::query(
        "INSERT INTO operation_sessions \
         (id, kind, filter_json, data_root, status, requested_count, created_at, updated_at, expires_at) \
         VALUES (?, 'selection', ?, ?, 'prepared', ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(&filter_json)
    .bind(data_root)
    .bind(ids.len() as i64)
    .bind(now)
    .bind(now)
    .bind(expires_at)
    .execute(&mut *tx)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    // 选择会话不做指纹校验（收藏 / 移组等操作前会即时重新校验），指纹留空。
    for chunk in ids.chunks(OPERATION_BATCH_SIZE) {
        let mut insert = QueryBuilder::<Sqlite>::new(
            "INSERT INTO operation_targets (session_id, item_id, fingerprint, created_at, updated_at) VALUES ",
        );
        let mut separated = insert.separated(", ");
        for item_id in chunk {
            separated.push("(");
            separated.push_bind_unseparated(session_id.clone());
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(item_id.clone());
            separated.push_unseparated(", ");
            separated.push_bind_unseparated("");
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(now);
            separated.push_unseparated(", ");
            separated.push_bind_unseparated(now);
            separated.push_unseparated(")");
        }
        insert
            .build()
            .execute(&mut *tx)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    }
    tx.commit()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    Ok(SelectionSnapshot {
        session_id,
        count: ids.len() as i64,
        expires_at,
        query_version: query_version.to_owned(),
    })
}

/// 解析批量命令的目标集合：显式 ID 优先；会话模式取未处理目标并排除显式勾除项。
pub async fn resolve_operation_ids(
    pool: &SqlitePool,
    data_root: &str,
    input: &BatchOperationInput,
) -> Result<Vec<String>> {
    if let Some(ids) = &input.ids {
        return Ok(ids.clone());
    }

    let Some(session_id) = &input.selection_session_id else {
        return Ok(Vec::new());
    };

    validate_session_for_execute(pool, data_root, session_id, "selection").await?;
    let targets = load_pending_targets(pool, session_id).await?;

    let excluded: std::collections::HashSet<&str> = input
        .excluded_ids
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .collect();

    Ok(targets
        .into_iter()
        .filter(|id| !excluded.contains(id.as_str()))
        .collect())
}

// ---------------------------------------------------------------------------
// 分批守卫删除引擎（清理会话 / 选择会话 / 显式 ID 共用）
// ---------------------------------------------------------------------------

/// 分批执行守卫删除：保护条件写进最终 DELETE 语句（N03），逐批独立事务提交
/// （删除行 + 墓碑 + 会话目标标记同事务）；中途失败停止并返回部分成功与
/// 剩余集合（N05）。`tombstones = false` 时由调用方以清除事件表达删除。
pub async fn run_guarded_delete(
    pool: &SqlitePool,
    ids: &[String],
    guard: &BatchDeleteGuard,
    tombstones: bool,
    session_id: Option<&str>,
) -> Result<(BatchOperationResult, Vec<String>)> {
    run_delete(pool, ids, guard, tombstones, session_id, None).await
}

/// 普通删除为成功提交的非敏感记录生成同一个撤销凭据。
pub async fn delete_recoverably(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    ids: &[String],
    guard: &BatchDeleteGuard,
    session_id: Option<&str>,
) -> Result<BatchOperationResult> {
    let _resources = recycle::RECYCLE_RESOURCES.lock().await;
    let recovery = recycle::RecoveryOperation::new(store);
    let (result, _) = run_delete(pool, ids, guard, true, session_id, Some(&recovery)).await?;

    Ok(result)
}

/// 单条删除沿用相同事务，同时向命令层返回具体失败原因。
pub(super) async fn delete_one_recoverably(
    pool: &SqlitePool,
    store: &crate::clipboard::ImageStore,
    id: &str,
) -> Result<Option<String>> {
    let _resources = recycle::RECYCLE_RESOURCES.lock().await;
    let recovery = recycle::RecoveryOperation::new(store);
    let guard = BatchDeleteGuard {
        allow_delete_favorites: true,
        allow_delete_pinned: true,
    };
    let outcome =
        guarded_delete_chunk(pool, &[id.to_owned()], &guard, true, None, Some(&recovery)).await?;

    recovery.remove_deleted_images(&outcome.image_files);
    Ok(outcome.recovery_id)
}

async fn run_delete(
    pool: &SqlitePool,
    ids: &[String],
    guard: &BatchDeleteGuard,
    tombstones: bool,
    session_id: Option<&str>,
    recovery: Option<&recycle::RecoveryOperation<'_>>,
) -> Result<(BatchOperationResult, Vec<String>)> {
    let mut result = BatchOperationResult {
        requested_count: ids.len() as u64,
        status: "failed".to_owned(),
        ..Default::default()
    };
    let mut image_files = Vec::new();

    for (chunk_index, chunk) in ids.chunks(OPERATION_BATCH_SIZE).enumerate() {
        match guarded_delete_chunk(pool, chunk, guard, tombstones, session_id, recovery).await {
            Ok(chunk_outcome) => {
                result.succeeded_count += chunk_outcome.deleted;
                result.skipped_protected_count += chunk_outcome.skipped_protected;
                result.missing_count += chunk_outcome.missing;
                if chunk_outcome.recovery_id.is_some() {
                    result.recovery_id = chunk_outcome.recovery_id;
                }
                if let Some(recovery) = recovery {
                    recovery.remove_deleted_images(&chunk_outcome.image_files);
                } else {
                    image_files.extend(chunk_outcome.image_files);
                }
            }
            Err(err) => {
                // 本批失败：本批起之后的全部目标视为未执行（失败与剩余互斥计数）。
                log::warn!("guarded delete chunk failed: {err}");
                result.remaining_ids = ids[chunk_index * OPERATION_BATCH_SIZE..].to_vec();
                break;
            }
        }
    }

    if result.remaining_ids.is_empty() {
        result.status = "completed".to_owned();
    } else if result.succeeded_count > 0
        || result.skipped_protected_count > 0
        || result.missing_count > 0
    {
        result.status = "partial".to_owned();
    } else {
        result.status = "failed".to_owned();
    }
    result.remaining_count = result.remaining_ids.len() as u64;

    Ok((result, image_files))
}

/// 单批删除的事务内结果。
struct ChunkOutcome {
    deleted: u64,
    skipped_protected: u64,
    missing: u64,
    image_files: Vec<String>,
    recovery_id: Option<String>,
}

/// 一批删除：存在性检查 → DELETE（保护条件在 SQL 内）→ 墓碑 / 目标标记 → 提交。
async fn guarded_delete_chunk(
    pool: &SqlitePool,
    chunk: &[String],
    guard: &BatchDeleteGuard,
    tombstones: bool,
    session_id: Option<&str>,
    recovery: Option<&recycle::RecoveryOperation<'_>>,
) -> Result<ChunkOutcome> {
    let mut staged = recycle::StagedImages::default();
    let mut outcome = delete_chunk(
        pool,
        chunk,
        guard,
        tombstones,
        session_id,
        recovery,
        &mut staged,
    )
    .await;
    if let Some(recovery) = recovery {
        if let Ok(chunk) = &mut outcome {
            if staged.saved > 0 {
                chunk.recovery_id = Some(recovery.id.clone());
            }
        }
        recovery.finish_images(staged, outcome.is_ok());
    }
    outcome
}

async fn delete_chunk(
    pool: &SqlitePool,
    chunk: &[String],
    guard: &BatchDeleteGuard,
    tombstones: bool,
    session_id: Option<&str>,
    recovery: Option<&recycle::RecoveryOperation<'_>>,
    staged: &mut recycle::StagedImages,
) -> Result<ChunkOutcome> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let mut select = QueryBuilder::<Sqlite>::new("SELECT id FROM clipboard_items WHERE id IN (");
    let mut separated = select.separated(", ");
    for id in chunk {
        separated.push_bind(id);
    }
    select.push(")");
    let existing: Vec<(String,)> = select
        .build_query_as()
        .fetch_all(&mut *tx)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    let missing = (chunk.len() - existing.len()) as u64;

    if !existing.is_empty() {
        if let Some(recovery) = recovery {
            recovery.stash(&mut tx, chunk, guard, staged).await?;
        }
        // N03：保护条件写进最终 DELETE；并发翻转收藏 / 置顶在语句执行时生效。
        let mut delete = QueryBuilder::<Sqlite>::new("DELETE FROM clipboard_items WHERE id IN (");
        let mut separated = delete.separated(", ");
        for (id,) in &existing {
            separated.push_bind(id);
        }
        delete.push(")");
        if !guard.allow_delete_favorites {
            delete.push(" AND is_favorite = 0");
        }
        if !guard.allow_delete_pinned {
            delete.push(" AND is_pinned = 0");
        }
        delete.push(" RETURNING id, kind, content");

        let rows: Vec<(String, crate::db::models::ClipboardKind, String)> = delete
            .build_query_as()
            .fetch_all(&mut *tx)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

        let deleted = rows.len() as u64;
        let skipped_protected = (existing.len() as u64) - deleted;
        let deleted_ids: Vec<String> = rows.iter().map(|(id, _, _)| id.clone()).collect();
        let image_files = rows
            .iter()
            .filter_map(|(_, kind, content)| items::image_file_name(*kind, content.clone()))
            .collect();

        if tombstones {
            items::record_tombstones_exec(&mut *tx, &deleted_ids).await?;
        }

        if let Some(session_id) = session_id {
            // 注：这里不用 QueryBuilder——先 push_bind 再 separated 的组合会产出
            // 缺失分隔符的 IN (???)。AssertSqlSafe 声明已审计：动态部分只有由
            // 条数生成的占位符，id 全部走绑定参数。
            let placeholders = vec!["?"; existing.len()].join(", ");
            let sql = format!(
                "UPDATE operation_targets SET processed = 1, updated_at = ? \
                 WHERE session_id = ? AND item_id IN ({placeholders})"
            );
            let mut arguments = sqlx::sqlite::SqliteArguments::default();
            let _ = arguments.add(Utc::now());
            let _ = arguments.add(session_id.to_owned());
            for (id,) in &existing {
                let _ = arguments.add(id.clone());
            }
            sqlx::query_with(sqlx::AssertSqlSafe(sql), arguments)
                .execute(&mut *tx)
                .await
                .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
        }

        tx.commit().await.context("failed to commit delete chunk")?;
        super::items::bump_write_epoch();

        Ok(ChunkOutcome {
            deleted,
            skipped_protected,
            missing,
            image_files,
            recovery_id: None,
        })
    } else {
        tx.commit()
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
        Ok(ChunkOutcome {
            deleted: 0,
            skipped_protected: 0,
            missing,
            image_files: Vec::new(),
            recovery_id: None,
        })
    }
}

// ---------------------------------------------------------------------------
// 会话工具函数
// ---------------------------------------------------------------------------

/// 目标指纹：sync_rev + 分组。正文 / 分组 / 保护标记变化都会提升 sync_rev，
/// 触发重新预览（比跳过更保守）；静默不变则指纹稳定。
fn target_fingerprint(sync_rev: &str, group_id: &str) -> String {
    format!("{sync_rev}|{group_id}")
}

/// 校验会话可执行：存在、类型匹配、数据根一致、未过期、状态允许；返回过滤条件 JSON。
async fn validate_session_for_execute(
    pool: &SqlitePool,
    data_root: &str,
    session_id: &str,
    kind: &str,
) -> Result<String> {
    let row: Option<(String, String, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT kind, status, data_root, filter_json, expires_at FROM operation_sessions WHERE id = ?",
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let Some((row_kind, status, row_root, filter_json, expires_at)) = row else {
        return Err(AppError::Clipboard(
            "会话不存在，请重新预览或选择".to_owned(),
        ));
    };
    if row_kind != kind {
        return Err(AppError::Clipboard("会话类型不匹配".to_owned()));
    }
    if row_root != data_root {
        return Err(AppError::Clipboard(
            "数据目录已切换，本次预览已失效，请重新操作".to_owned(),
        ));
    }
    if expires_at < Utc::now() {
        mark_session_status(pool, session_id, "expired").await?;
        return Err(AppError::Clipboard(
            "操作已超时（5 分钟），请重新预览或选择".to_owned(),
        ));
    }
    // partial 允许续跑（剩余目标）；prepared 是首次执行；其余状态拒绝。
    if status != "prepared" && status != "partial" {
        return Err(AppError::Clipboard(format!(
            "当前会话状态（{status}）不可执行，请重新预览或选择"
        )));
    }

    Ok(filter_json)
}

/// 读取会话中未处理的目标 id（保持插入顺序）。
async fn load_pending_targets(pool: &SqlitePool, session_id: &str) -> Result<Vec<String>> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT item_id FROM operation_targets WHERE session_id = ? AND processed = 0 \
         ORDER BY rowid",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// 指纹校验：不存在的目标计入跳过（交由删除引擎统计）；正文 / 分组变化的
/// 目标存在则要求整体重新预览，不执行任何删除。
async fn validate_target_fingerprints(
    pool: &SqlitePool,
    session_id: &str,
    targets: &[String],
) -> Result<Vec<String>> {
    let stored: Vec<(String, String)> =
        sqlx::query_as("SELECT item_id, fingerprint FROM operation_targets WHERE session_id = ?")
            .bind(session_id)
            .fetch_all(pool)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    let fingerprints: std::collections::HashMap<String, String> = stored.into_iter().collect();

    for chunk in targets.chunks(OPERATION_BATCH_SIZE) {
        let mut select = QueryBuilder::<Sqlite>::new(
            "SELECT id, COALESCE(sync_rev, ''), COALESCE(group_id, '') FROM clipboard_items WHERE id IN (",
        );
        let mut separated = select.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        select.push(")");
        let rows: Vec<(String, String, String)> = select
            .build_query_as()
            .fetch_all(pool)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

        for (id, sync_rev, group_id) in rows {
            let Some(expected) = fingerprints.get(&id) else {
                continue;
            };
            if *expected != target_fingerprint(&sync_rev, &group_id) {
                return Err(AppError::Clipboard(
                    "预览后记录内容或分组已变化，请重新预览后再清理".to_owned(),
                ));
            }
        }
    }

    Ok(targets.to_vec())
}

/// 更新会话状态。
async fn mark_session_status(pool: &SqlitePool, session_id: &str, status: &str) -> Result<()> {
    sqlx::query("UPDATE operation_sessions SET status = ?, updated_at = ? WHERE id = ?")
        .bind(status)
        .bind(Utc::now())
        .bind(session_id)
        .execute(pool)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    Ok(())
}

/// 把执行结果写回会话（供诊断与续跑判断）。
async fn persist_session_result(
    pool: &SqlitePool,
    session_id: &str,
    result: &BatchOperationResult,
) -> Result<()> {
    sqlx::query(
        "UPDATE operation_sessions SET status = ?, succeeded_count = ?, \
         skipped_protected_count = ?, missing_count = ?, failed_count = ?, updated_at = ? \
         WHERE id = ?",
    )
    .bind(&result.status)
    .bind(result.succeeded_count as i64)
    .bind(result.skipped_protected_count as i64)
    .bind(result.missing_count as i64)
    .bind(result.failed_count as i64)
    .bind(Utc::now())
    .bind(session_id)
    .execute(pool)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
    Ok(())
}

/// 清理过期会话并把 prepared 会话数量压到上限内（淘汰最旧）。
async fn recycle_stale_sessions(pool: &SqlitePool) -> Result<()> {
    sqlx::query("DELETE FROM operation_sessions WHERE expires_at < ?")
        .bind(Utc::now())
        .execute(pool)
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    let stale: Vec<(String,)> = sqlx::query_as(
        "SELECT id FROM operation_sessions WHERE status = 'prepared' ORDER BY created_at DESC LIMIT -1 OFFSET ?",
    )
    .bind(MAX_PREPARED_SESSIONS as i64)
    .fetch_all(pool)
    .await
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    for (session_id,) in stale {
        let _ = mark_session_status(pool, &session_id, "expired").await;
    }
    Ok(())
}

/// 登记清除事件；失败仅记日志（本地删除已生效）。
async fn record_purge_event_best_effort(pool: &SqlitePool, predicate: &sync::PurgePredicate) {
    if let Err(err) = sync::record_purge_event_exec(pool, predicate).await {
        log::warn!("record purge event failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::items::{content_hash, insert_item};
    use crate::db::models::{ClipboardItem, ClipboardItemQuery, ClipboardKind};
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

    fn allow_all() -> BatchDeleteGuard {
        BatchDeleteGuard {
            allow_delete_favorites: true,
            allow_delete_pinned: true,
        }
    }

    fn forbid_all() -> BatchDeleteGuard {
        BatchDeleteGuard {
            allow_delete_favorites: false,
            allow_delete_pinned: false,
        }
    }

    async fn remaining_ids(pool: &SqlitePool) -> Vec<String> {
        let mut ids: Vec<String> = sqlx::query_scalar("SELECT id FROM clipboard_items ORDER BY id")
            .fetch_all(pool)
            .await
            .unwrap();
        ids.sort();
        ids
    }

    /// N03：保护条件写进最终 DELETE；受保护与不存在的目标分别计数，墓碑随批落盘。
    #[tokio::test]
    async fn guarded_delete_counts_protection_and_missing_in_sql() {
        let pool = memory_pool().await;
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        insert_item(&pool, &fav).await.unwrap();
        let mut pin = sample_item("pin");
        pin.is_pinned = true;
        insert_item(&pool, &pin).await.unwrap();
        let mut image = sample_item("img");
        image.kind = ClipboardKind::Image;
        image.content = "abc123.png".to_owned();
        image.content_hash = content_hash(ClipboardKind::Image, &image.content);
        insert_item(&pool, &image).await.unwrap();

        let (result, image_files) = run_guarded_delete(
            &pool,
            &[
                "fav".to_owned(),
                "pin".to_owned(),
                "img".to_owned(),
                "ghost".to_owned(),
            ],
            &forbid_all(),
            true,
            None,
        )
        .await
        .unwrap();

        assert_eq!(result.status, "completed");
        assert_eq!(result.succeeded_count, 1);
        assert_eq!(result.skipped_protected_count, 2);
        assert_eq!(result.missing_count, 1);
        assert_eq!(image_files, ["abc123.png"]);
        assert_eq!(remaining_ids(&pool).await, ["fav", "pin"]);

        // 放开保护后（模拟设置变更），同一集合可删。
        let (result, _) = run_guarded_delete(
            &pool,
            &["fav".to_owned(), "pin".to_owned()],
            &allow_all(),
            true,
            None,
        )
        .await
        .unwrap();
        assert_eq!(result.succeeded_count, 2);
        assert_eq!(result.skipped_protected_count, 0);
        assert!(remaining_ids(&pool).await.is_empty());

        // 墓碑与删除行同批落盘。
        let tombstones: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tombstones")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tombstones, 3);
    }

    #[tokio::test]
    async fn ordinary_batch_delete_recovers_only_its_nonsensitive_rows() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());
        let mut ordinary = sample_item("ordinary");
        ordinary.note = Some("retain this note".to_owned());
        let mut image = sample_item("image");
        image.kind = ClipboardKind::Image;
        image.content = "abcdef0123.png".to_owned();
        image.content_hash = content_hash(image.kind, &image.content);
        let origin = store.origin_path(&image.content);
        std::fs::create_dir_all(origin.parent().unwrap()).unwrap();
        std::fs::write(&origin, b"image bytes").unwrap();
        let mut sensitive = sample_item("secret");
        sensitive.is_sensitive = true;
        let mut pinned = sample_item("pinned");
        pinned.is_pinned = true;
        for item in [ordinary, image, sensitive, pinned, sample_item("separate")] {
            insert_item(&pool, &item).await.unwrap();
        }

        let deadline = Utc::now() + chrono::Duration::hours(1);
        recycle::set_item_expiry(&pool, "ordinary", Some(deadline))
            .await
            .unwrap();
        let ids = ["ordinary", "image", "secret", "pinned"].map(str::to_owned);
        let result = delete_recoverably(&pool, &store, &ids, &forbid_all(), None)
            .await
            .unwrap();

        assert_eq!(result.succeeded_count, 3);
        assert_eq!(result.skipped_protected_count, 1);
        assert!(!origin.exists());
        let recycled: Vec<String> = sqlx::query_scalar("SELECT id FROM recycle_bin ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(recycled, ["image", "ordinary"]);
        let recovery_id = result.recovery_id.unwrap();
        let other = recycle::delete_with_undo(&pool, &store, "separate")
            .await
            .unwrap()
            .unwrap();
        assert_ne!(recovery_id, other);
        let undo = recycle::undo_recovery_operation(&pool, &store, &recovery_id)
            .await
            .unwrap();
        assert_eq!(undo.restored_count, 2);
        assert_eq!(undo.failed_count, 0);
        assert_eq!(remaining_ids(&pool).await, ["image", "ordinary", "pinned"]);
        assert_eq!(std::fs::read(origin).unwrap(), b"image bytes");
        let restored = items::find_item_for_list_by_id(&pool, "ordinary")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.note.as_deref(), Some("retain this note"));
        assert_eq!(restored.expires_at, Some(deadline));

        sqlx::query("UPDATE recycle_bin SET deleted_at = ? WHERE recovery_id = ?")
            .bind(Utc::now() - chrono::Duration::minutes(1))
            .bind(&other)
            .execute(&pool)
            .await
            .unwrap();
        let restored = recycle::undo_recovery_operation(&pool, &store, &other)
            .await
            .unwrap();
        assert_eq!(restored.restored_count, 1);
        assert!(items::find_item_by_id(&pool, "separate")
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn dashboard_cleaning_matches_exact_category_and_protects_marked_items() {
        use crate::db::models::ClipboardSubKind;
        let pool = memory_pool().await;
        for (id, sub_kind, favorite, pinned) in [
            ("plain", None, false, false),
            ("html", Some(ClipboardSubKind::Html), false, false),
            ("pinned", Some(ClipboardSubKind::Html), false, true),
            ("favorite", Some(ClipboardSubKind::Html), true, false),
            ("link", Some(ClipboardSubKind::Url), false, false),
        ] {
            let mut item = sample_item(id);
            item.sub_kind = sub_kind;
            item.is_favorite = favorite;
            item.is_pinned = pinned;
            insert_item(&pool, &item).await.unwrap();
        }
        for (key, id, protected) in [("text:plain", "plain", 0), ("text:html", "html", 2)] {
            let filter = TypeCleanupFilter {
                types: vec![key.to_owned()],
                range: StatsTimeRange::All,
                favorites_only: false,
                delete_favorites: false,
                delete_pinned: false,
            };
            let preview = create_cleanup_session(&pool, "test", &filter)
                .await
                .unwrap();
            assert_eq!(
                (preview.removable_count, preview.protected_count),
                (1, protected)
            );
            execute_cleanup_session(&pool, "test", &preview.session_id)
                .await
                .unwrap();
            assert!(items::find_item_by_id(&pool, id).await.unwrap().is_none());
        }
        let tombstones: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tombstones")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tombstones, 1);
        for id in ["favorite", "pinned", "link"] {
            assert!(items::find_item_by_id(&pool, id).await.unwrap().is_some());
        }
    }

    /// N01：预览集合冻结——预览后新增的同类型记录不进入本次删除；
    /// 带时间界限的清理以逐条墓碑表达（N04），不产生清除事件。
    #[tokio::test]
    async fn cleanup_session_freezes_set_against_new_records() {
        let pool = memory_pool().await;
        let mut early = sample_item("early");
        early.created_at = Utc::now() - chrono::Duration::days(3);
        insert_item(&pool, &early).await.unwrap();
        let mut late = sample_item("late");
        late.created_at = Utc::now() - chrono::Duration::days(10);
        insert_item(&pool, &late).await.unwrap();

        let filter = TypeCleanupFilter {
            types: vec!["text".to_owned()],
            range: StatsTimeRange::LastDays { days: 7 },
            favorites_only: false,
            delete_favorites: false,
            delete_pinned: false,
        };
        let preview = create_cleanup_session(&pool, "root-a", &filter)
            .await
            .unwrap();
        assert_eq!(preview.removable_count, 1);
        assert_eq!(preview.protected_count, 0);

        // 预览之后新增同类型记录（预览窗口内），不得进入已确认的删除集合。
        let mut intruder = sample_item("intruder");
        intruder.created_at = Utc::now();
        insert_item(&pool, &intruder).await.unwrap();

        let (result, _) = execute_cleanup_session(&pool, "root-a", &preview.session_id)
            .await
            .unwrap();
        assert_eq!(result.status, "completed");
        assert_eq!(result.succeeded_count, 1);
        assert_eq!(remaining_ids(&pool).await, ["intruder", "late"]);

        // 有界窗口清理：逐条墓碑，无清除事件。
        let purges: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_purge_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(purges, 0);
        let tombstones: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tombstones")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(tombstones, 1);

        // 数据根不一致（目录切换 / 覆盖恢复后）旧会话拒绝执行。
        let err = execute_cleanup_session(&pool, "root-b", &preview.session_id).await;
        assert!(err.is_err());
    }

    /// N02：收藏视图（favorites_only）+ 默认保护时，不会清理任何普通记录；
    /// 预览只展示保护提示（removable = 0）。
    #[tokio::test]
    async fn cleanup_session_favorite_view_never_deletes_plain_records() {
        let pool = memory_pool().await;
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        insert_item(&pool, &fav).await.unwrap();
        insert_item(&pool, &sample_item("plain")).await.unwrap();

        let filter = TypeCleanupFilter {
            types: vec!["text".to_owned()],
            range: StatsTimeRange::All,
            favorites_only: true,
            delete_favorites: false,
            delete_pinned: false,
        };
        let preview = create_cleanup_session(&pool, "root-a", &filter)
            .await
            .unwrap();
        assert_eq!(preview.removable_count, 0);
        assert_eq!(preview.protected_count, 1);

        let (result, _) = execute_cleanup_session(&pool, "root-a", &preview.session_id)
            .await
            .unwrap();
        assert_eq!(result.succeeded_count, 0);
        assert_eq!(remaining_ids(&pool).await, ["fav", "plain"]);
    }

    /// 正文 / 分组 / 保护标记在预览后变化（sync_rev 提升）→ 指纹失配，
    /// 要求重新预览，不执行任何删除。
    #[tokio::test]
    async fn cleanup_session_requires_repreview_after_change() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        let filter = TypeCleanupFilter {
            types: vec!["text".to_owned()],
            range: StatsTimeRange::All,
            favorites_only: false,
            delete_favorites: false,
            delete_pinned: false,
        };
        let preview = create_cleanup_session(&pool, "root-a", &filter)
            .await
            .unwrap();

        // 预览后编辑内容（sync_rev 提升 → 指纹失配）。
        crate::db::items::update_item_content(&pool, "a", "edited", None, None)
            .await
            .unwrap();

        let err = execute_cleanup_session(&pool, "root-a", &preview.session_id).await;
        assert!(err.is_err());
        assert_eq!(remaining_ids(&pool).await, ["a"]);

        // 预览后把记录标记为收藏（同样提升 sync_rev）也要求重新预览。
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("b")).await.unwrap();
        let preview = create_cleanup_session(&pool, "root-a", &filter)
            .await
            .unwrap();
        crate::db::items::mark_item_favorite(&pool, "b")
            .await
            .unwrap();
        assert!(
            execute_cleanup_session(&pool, "root-a", &preview.session_id)
                .await
                .is_err()
        );
        assert_eq!(remaining_ids(&pool).await, ["b"]);
    }

    /// 会话过期后拒绝执行（标记 expired）。
    #[tokio::test]
    async fn expired_cleanup_session_rejected() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        let filter = TypeCleanupFilter {
            types: vec!["text".to_owned()],
            range: StatsTimeRange::All,
            favorites_only: false,
            delete_favorites: false,
            delete_pinned: false,
        };
        let preview = create_cleanup_session(&pool, "root-a", &filter)
            .await
            .unwrap();

        sqlx::query("UPDATE operation_sessions SET expires_at = ? WHERE id = ?")
            .bind(Utc::now() - chrono::Duration::minutes(1))
            .bind(&preview.session_id)
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            execute_cleanup_session(&pool, "root-a", &preview.session_id)
                .await
                .is_err()
        );
        let status: String =
            sqlx::query_scalar("SELECT status FROM operation_sessions WHERE id = ?")
                .bind(&preview.session_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "expired");
        assert_eq!(remaining_ids(&pool).await, ["a"]);
    }

    /// N07：选择会话由后端持有集合，解析时应用排除；过期后拒绝。
    #[tokio::test]
    async fn selection_session_resolves_with_exclusions() {
        let pool = memory_pool().await;
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        insert_item(&pool, &fav).await.unwrap();
        let mut fav2 = sample_item("fav2");
        fav2.is_favorite = true;
        insert_item(&pool, &fav2).await.unwrap();
        insert_item(&pool, &sample_item("plain")).await.unwrap();

        let query = ClipboardItemQuery {
            favorite: Some(true),
            ..Default::default()
        };
        let snapshot = create_selection_session(&pool, "root-a", &query, "v1")
            .await
            .unwrap();
        assert_eq!(snapshot.count, 2);
        assert_eq!(snapshot.query_version, "v1");

        let input = BatchOperationInput {
            ids: None,
            selection_session_id: Some(snapshot.session_id.clone()),
            excluded_ids: Some(vec!["fav".to_owned()]),
        };
        let ids = resolve_operation_ids(&pool, "root-a", &input)
            .await
            .unwrap();
        assert_eq!(ids, ["fav2"]);

        // 过期后拒绝。
        sqlx::query("UPDATE operation_sessions SET expires_at = ? WHERE id = ?")
            .bind(Utc::now() - chrono::Duration::minutes(1))
            .bind(&snapshot.session_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(resolve_operation_ids(&pool, "root-a", &input)
            .await
            .is_err());
    }

    /// N05：批次中途失败返回部分成功与剩余集合；以剩余集合重试可完成，
    /// 不重复执行已成功批次。
    #[tokio::test]
    async fn chunk_failure_returns_partial_and_retry_completes() {
        let pool = memory_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::clipboard::ImageStore::for_test(dir.path().to_path_buf());

        // 502 条：第一批 500 条成功；第二批含触发 ABORT 的 'boom'。
        for index in 0..500 {
            insert_item(&pool, &sample_item(&format!("item-{index:03}")))
                .await
                .unwrap();
        }
        insert_item(&pool, &sample_item("boom")).await.unwrap();
        insert_item(&pool, &sample_item("tail")).await.unwrap();

        sqlx::query(
            "CREATE TRIGGER fail_on_boom BEFORE DELETE ON clipboard_items \
             WHEN OLD.id = 'boom' BEGIN SELECT RAISE(ABORT, 'boom'); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let all_ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM clipboard_items ORDER BY rowid")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(all_ids.len(), 502);

        let result = delete_recoverably(&pool, &store, &all_ids, &allow_all(), None)
            .await
            .unwrap();

        assert_eq!(result.status, "partial");
        assert_eq!(result.succeeded_count, 500);
        assert_eq!(result.remaining_ids, ["boom".to_owned(), "tail".to_owned()]);
        assert_eq!(result.remaining_count, 2);
        let recycled: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM recycle_bin")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(recycled, 500);
        let recovery_id = result.recovery_id.unwrap();
        // 分项之和等于请求数（失败与剩余互斥）。
        assert_eq!(
            result.succeeded_count
                + result.skipped_protected_count
                + result.missing_count
                + result.failed_count
                + result.remaining_count,
            502
        );

        // 移除故障源后以剩余集合重试 → 完成。
        sqlx::query("DROP TRIGGER fail_on_boom")
            .execute(&pool)
            .await
            .unwrap();
        let result = delete_recoverably(&pool, &store, &result.remaining_ids, &allow_all(), None)
            .await
            .unwrap();
        assert_eq!(result.status, "completed");
        assert_eq!(result.succeeded_count, 2);
        assert_ne!(result.recovery_id.as_deref(), Some(recovery_id.as_str()));
        assert!(remaining_ids(&pool).await.is_empty());
    }
}
