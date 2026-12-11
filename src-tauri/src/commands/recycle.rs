//! 回收站管理命令（F04 可视化）：分页列表 / 恢复 / 彻底删除。

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::clipboard::{ImageStore, CLIPBOARD_UPDATED_EVENT};
use crate::core::{AppError, Result};
use crate::db::recycle::{self, RecycleItemRow};
use crate::db::DatabaseState;

/// 单页最大行数，防止一次拉全表。
const MAX_PAGE_SIZE: u64 = 100;

/// 撤销本次普通删除，刷新已恢复的记录，失败记录保留在回收站。
#[tauri::command]
pub async fn undo_clipboard_delete(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    recovery_id: String,
) -> Result<recycle::UndoOutcome> {
    let pool = db.pool().await;
    let result = recycle::undo_recovery_operation(&pool, &store, &recovery_id).await?;
    if result.restored_count > 0 {
        if let Err(err) = app.emit(
            CLIPBOARD_UPDATED_EVENT,
            serde_json::json!({ "imported": true }),
        ) {
            log::warn!("emit clipboard updated after undo failed: {err}");
        }
    }
    Ok(result)
}

/// 回收站分页结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecycleListResult {
    pub rows: Vec<RecycleItemRow>,
    pub total: i64,
}

/// 分页列出回收站条目（新 → 旧）。
#[tauri::command]
pub async fn list_recycle_items(
    db: State<'_, DatabaseState>,
    page: u64,
    page_size: u64,
) -> Result<RecycleListResult> {
    if page_size == 0 || page_size > MAX_PAGE_SIZE {
        return Err(AppError::Clipboard(format!(
            "每页数量需在 1-{MAX_PAGE_SIZE} 之间"
        )));
    }
    let pool = db.pool().await;
    let (rows, total) = recycle::list_recycle(
        &pool,
        page_size as i64,
        page.saturating_mul(page_size) as i64,
    )
    .await?;
    Ok(RecycleListResult { rows, total })
}

/// 从回收站恢复一条记录；成功后通知列表刷新。
/// 条目不存在（已被清理）时返回 false 而不是报错，管理界面按“已失效”处理。
#[tauri::command]
pub async fn restore_recycle_item(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    id: String,
) -> Result<bool> {
    let pool = db.pool().await;
    let restored = recycle::restore_recycle_by_id(&pool, &store, &id).await?;
    if let Some(id) = restored {
        // 与 undo 路径同一事件语义：imported 使前端无条件回到顶部刷新。
        if let Err(err) = app.emit(
            CLIPBOARD_UPDATED_EVENT,
            serde_json::json!({ "id": id, "imported": true }),
        ) {
            log::warn!("emit clipboard updated after restore failed: {err}");
        }
        return Ok(true);
    }
    Ok(false)
}

/// 彻底删除回收条目：`clear = true` 清空全部，否则删除指定 id 集合。
#[tauri::command]
pub async fn purge_recycle_items(
    db: State<'_, DatabaseState>,
    store: State<'_, ImageStore>,
    ids: Vec<String>,
    clear: bool,
) -> Result<u64> {
    let pool = db.pool().await;
    if clear {
        return recycle::purge_recycle(&pool, &store).await;
    }
    if ids.is_empty() {
        return Ok(0);
    }
    recycle::purge_recycle_by_ids(&pool, &store, &ids).await
}
