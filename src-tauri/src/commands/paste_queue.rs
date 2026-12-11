//! 顺序粘贴队列（F02）：Rust 管理的有界粘贴队列。
//!
//! 每次用户快捷键只处理队首一项（写回 + 模拟粘贴），注入失败不前进；
//! 队列仅本机会话有效（不落盘），退出即清空。所有写回走现有回环抑制。

use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use tauri::{AppHandle, State};

use crate::clipboard::WritebackGuard;
use crate::core::{AppError, Result};
use crate::db::models::ClipboardKind;
use crate::db::DatabaseState;

/// 队列容量上限（方案 §11.8：100 项）。
const QUEUE_CAPACITY: usize = 100;

/// 队列内容变更事件（前端 `constants/events.ts` 同步维护同名常量）。
pub const PASTE_QUEUE_UPDATED_EVENT: &str = "paste-queue://updated";

/// 队列项：记录 id + 明确粘贴模式（默认 / 纯文本）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEntry {
    pub id: String,
    pub kind: ClipboardKind,
    pub summary: Option<String>,
    pub plain: bool,
}

static QUEUE: Mutex<VecDeque<QueueEntry>> = Mutex::new(VecDeque::new());
static QUEUE_OPERATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn try_queue_operation(gate: &tokio::sync::Mutex<()>) -> Result<tokio::sync::MutexGuard<'_, ()>> {
    gate.try_lock()
        .map_err(|_| AppError::Clipboard("粘贴队列操作正在进行，请稍候".to_owned()))
}

/// 队列快照（前端展示当前项与剩余数）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueSnapshot {
    pub entries: Vec<QueueEntry>,
    pub current: Option<QueueEntry>,
}

fn snapshot_locked() -> QueueSnapshot {
    let queue = QUEUE.lock().expect("paste queue poisoned");
    snapshot(&queue)
}

fn snapshot(queue: &VecDeque<QueueEntry>) -> QueueSnapshot {
    QueueSnapshot {
        entries: queue.iter().cloned().collect(),
        current: queue.front().cloned(),
    }
}

/// 读取队列（F02 界面展示）。
#[tauri::command]
pub fn get_paste_queue() -> Result<QueueSnapshot> {
    Ok(snapshot_locked())
}

/// 批量加入队列尾部（多选 → 队列）；超容量直接拒绝并说明。
#[tauri::command]
pub async fn extend_paste_queue(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: crate::db::operations::BatchOperationInput,
    plain: bool,
) -> Result<QueueSnapshot> {
    let _operation = try_queue_operation(&QUEUE_OPERATION)?;
    let pool = db.pool().await;
    let data_root = crate::core::paths::app_data_dir(&app)?
        .to_string_lossy()
        .into_owned();
    let ids = crate::db::operations::resolve_operation_ids(&pool, &data_root, &input).await?;
    if ids.is_empty() {
        return Ok(snapshot_locked());
    }
    if ids.len() > QUEUE_CAPACITY {
        return Err(AppError::Clipboard(format!(
            "粘贴队列最多 {QUEUE_CAPACITY} 项"
        )));
    }

    let entries = resolve_queue_entries(&pool, &ids, plain).await?;
    let snapshot = {
        let mut queue = QUEUE.lock().expect("paste queue poisoned");
        if queue.len() + entries.len() > QUEUE_CAPACITY {
            return Err(AppError::Clipboard(format!(
                "粘贴队列最多 {QUEUE_CAPACITY} 项，当前已有 {} 项",
                queue.len()
            )));
        }
        queue.extend(entries);
        snapshot(&queue)
    };
    emit_updated(&app, &snapshot);

    Ok(snapshot)
}

/// 广播队列快照；失败只记日志（订阅方丢了刷新可以重新拉取）。
fn emit_updated(app: &AppHandle, snapshot: &QueueSnapshot) {
    use tauri::Emitter;

    if let Err(err) = app.emit(PASTE_QUEUE_UPDATED_EVENT, snapshot) {
        log::warn!("emit paste queue updated failed: {err}");
    }
}

async fn resolve_queue_entries(
    pool: &sqlx::SqlitePool,
    ids: &[String],
    plain: bool,
) -> Result<Vec<QueueEntry>> {
    let mut entries = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(500) {
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, kind, summary FROM clipboard_items WHERE id IN (",
        );
        let mut separated = qb.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        qb.push(")");

        let rows: Vec<(String, ClipboardKind, Option<String>)> = qb
            .build_query_as()
            .fetch_all(pool)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
        for (id, kind, summary) in rows {
            entries.insert(
                id.clone(),
                QueueEntry {
                    id,
                    kind,
                    summary,
                    plain,
                },
            );
        }
    }

    ids.iter()
        .map(|id| {
            entries
                .get(id)
                .cloned()
                .ok_or_else(|| AppError::Clipboard("所选记录已不存在，请重新选择".to_owned()))
        })
        .collect()
}

/// 移除指定项 / 清空队列。
#[tauri::command]
pub fn remove_paste_queue_entries(
    app: AppHandle,
    ids: Vec<String>,
    clear: bool,
) -> Result<QueueSnapshot> {
    let snapshot = remove_entries_core(&ids, clear)?;
    emit_updated(&app, &snapshot);

    Ok(snapshot)
}

/// 移除核心路径（命令与测试共用；不广播事件）。
fn remove_entries_core(ids: &[String], clear: bool) -> Result<QueueSnapshot> {
    let _operation = try_queue_operation(&QUEUE_OPERATION)?;
    let mut queue = QUEUE.lock().expect("paste queue poisoned");
    if clear {
        queue.clear();
    } else {
        let remove: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
        queue.retain(|entry| !remove.contains(entry.id.as_str()));
    }

    Ok(snapshot(&queue))
}

/// 重排（前端给出完整顺序）。
#[tauri::command]
pub fn reorder_paste_queue(app: AppHandle, ids: Vec<String>) -> Result<QueueSnapshot> {
    let _operation = try_queue_operation(&QUEUE_OPERATION)?;
    let snapshot = {
        let mut queue = QUEUE.lock().expect("paste queue poisoned");
        let mut next = VecDeque::with_capacity(queue.len());
        for id in &ids {
            if let Some(position) = queue.iter().position(|entry| entry.id == *id) {
                next.push_back(queue.remove(position).expect("checked position"));
            }
        }
        *queue = next;
        snapshot(&queue)
    };
    emit_updated(&app, &snapshot);

    Ok(snapshot)
}

/// 粘贴队首一项（F02 快捷键）：写回 + 模拟系统粘贴；成功后弹出并返回
/// 新的队首。注入失败不前进（错误上抛，队首保持）。
#[tauri::command]
pub async fn paste_next_from_queue(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    store: State<'_, crate::clipboard::ImageStore>,
    guard: State<'_, Arc<WritebackGuard>>,
) -> Result<QueueSnapshot> {
    let _operation = try_queue_operation(&QUEUE_OPERATION)?;
    let front = {
        let queue = QUEUE.lock().expect("paste queue poisoned");
        queue.front().cloned()
    };
    let Some(entry) = front else {
        return Err(AppError::Clipboard("粘贴队列为空".to_owned()));
    };

    let target = crate::window::HistoryPasteTarget::capture(&app);
    let _paste = try_queue_operation(&crate::keystroke::PASTE_IN_FLIGHT)?;
    let pool = db.pool().await;
    let Some(item) = crate::db::items::find_item_by_id(&pool, &entry.id).await? else {
        let snapshot = {
            let mut queue = QUEUE.lock().expect("paste queue poisoned");
            queue.retain(|candidate| candidate.id != entry.id);
            snapshot(&queue)
        };
        emit_updated(&app, &snapshot);
        return Err(AppError::Clipboard(
            crate::i18n::commands::label(
                crate::i18n::current_language(&app),
                crate::i18n::keys::CommandKey::PasteQueueItemMissing,
            )
            .to_owned(),
        ));
    };

    let formats = crate::db::formats::find_item_formats_for(&pool, &item).await?;
    crate::clipboard::write_item_to_clipboard(
        &store,
        guard.inner().as_ref(),
        &item,
        entry.plain,
        &formats,
        crate::i18n::current_language(&app),
    )?;

    super::clipboard::paste_to_history_target(
        &app,
        target,
        #[cfg(target_os = "linux")]
        crate::gnome_wayland::last_write_generation(),
    )
    .await?;

    // 系统按键派发成功后才弹出队首。
    let snapshot = {
        let mut queue = QUEUE.lock().expect("paste queue poisoned");
        queue.pop_front();
        snapshot(&queue)
    };
    emit_updated(&app, &snapshot);

    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn removing_items_returns_without_relocking_the_queue() {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = remove_entries_core(&[], true);
            sender.send(result.is_ok()).unwrap();
        });
        assert_eq!(receiver.recv_timeout(Duration::from_millis(500)), Ok(true));
    }

    #[test]
    fn concurrent_queue_operations_are_rejected() {
        let gate = tokio::sync::Mutex::new(());
        let first = try_queue_operation(&gate).unwrap();
        assert!(try_queue_operation(&gate).is_err());
        drop(first);
        assert!(try_queue_operation(&gate).is_ok());
    }

    #[tokio::test]
    async fn queue_entries_follow_the_requested_order() {
        let pool = crate::db::test_support::memory_pool().await;
        for id in ["a", "b"] {
            sqlx::query("INSERT INTO clipboard_items (id, kind, content, content_hash, platform, created_at, updated_at) VALUES (?, 'text', ?, ?, 'windows', ?, ?)")
                .bind(id).bind(id).bind(id).bind(chrono::Utc::now()).bind(chrono::Utc::now())
                .execute(&pool).await.unwrap();
        }
        let ids = vec!["b".to_owned(), "a".to_owned()];
        let entries = resolve_queue_entries(&pool, &ids, false).await.unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "a"]
        );
    }
}
