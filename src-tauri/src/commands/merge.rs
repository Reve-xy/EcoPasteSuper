//! 合并复制与文本快捷处理（F01）。
//!
//! 多选记录按给定顺序合并纯文本（Rust 完成全部处理），支持分隔符与
//! 常见清理选项；首版只合并文本类与图片的 OCR 文本，图片/文件不静默转换。
//! 默认生成临时结果写回系统剪贴板，不覆盖原记录；显式保存走普通编辑路径。

use serde::Deserialize;
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

use crate::core::{AppError, Result};
use crate::db::models::{ClipboardItem, ClipboardKind};
use crate::db::DatabaseState;

/// 合并条数与结果体积上限（方案 §11.8：500 项 / 沿用文本上限）。
const MERGE_MAX_ITEMS: usize = 500;
/// 单条参与合并的正文截断（字符），防止极端长文撑爆剪贴板。
const MERGE_TEXT_MAX_CHARS: usize = 100_000;

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextCleanup {
    /// 去除每条首尾空白。
    pub trim: bool,
    /// 丢弃空白行。
    pub drop_blank_lines: bool,
    /// 合并后整体去重行（保持首次出现顺序）。
    pub dedup_lines: bool,
    /// 英文转小写 / 大写；None = 不变。
    pub case: Option<TextCase>,
    /// 尝试 JSON 格式化（失败时原样返回并在结果中说明）。
    pub format_json: bool,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextCase {
    Lower,
    Upper,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeInput {
    /// 按顺序参与合并的条目（显式 id 或选择会话；会话目标按入库顺序）。
    #[serde(flatten)]
    pub target: crate::db::operations::BatchOperationInput,
    /// 分隔符：newline / space / comma / 自定义串。
    pub separator: Option<String>,
    #[serde(default)]
    pub cleanup: TextCleanup,
}

/// 合并结果：写入系统剪贴板的文本 + 各条参与情况。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeResult {
    pub text: String,
    pub merged_count: usize,
    /// 因类型不支持而跳过的条数（files / 无 OCR 文本的图片）。
    pub skipped_count: usize,
    /// JSON 格式化失败时保留原文并说明。
    pub json_format_failed: bool,
}

/// 合并多选记录的文本并写回系统剪贴板（F01）。顺序 = `ids` 顺序；
/// 每条取「文本类正文」或「图片的 OCR 文本」。
#[tauri::command]
pub async fn merge_clipboard_items_to_text(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    input: MergeInput,
) -> Result<MergeResult> {
    let pool = db.pool().await;
    let app_data_root = crate::core::paths::app_data_dir(&app)?;
    let ids = crate::db::operations::resolve_operation_ids(
        &pool,
        &app_data_root.to_string_lossy(),
        &input.target,
    )
    .await?;

    if ids.is_empty() {
        return Err(AppError::Clipboard("请至少选择一条记录".to_owned()));
    }
    if ids.len() > MERGE_MAX_ITEMS {
        return Err(AppError::Clipboard(format!(
            "合并数量超过上限 {MERGE_MAX_ITEMS} 条，请缩小选择范围"
        )));
    }

    let items = fetch_items_in_order(&pool, &ids).await?;

    let separator = resolve_separator(input.separator.as_deref());
    let mut parts: Vec<String> = Vec::with_capacity(items.len());
    let mut skipped = 0usize;

    for item in &items {
        match extract_merge_text(item) {
            Some(text) => {
                let mut text: String = text.chars().take(MERGE_TEXT_MAX_CHARS).collect();
                if input.cleanup.trim {
                    text = text.trim().to_owned();
                }
                if input.cleanup.drop_blank_lines {
                    text = text
                        .lines()
                        .filter(|line| !line.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                }
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            None => skipped += 1,
        }
    }

    let mut text = parts.join(&separator);
    if input.cleanup.dedup_lines {
        let mut seen = std::collections::HashSet::new();
        text = text
            .lines()
            .filter(|line| seen.insert(line.to_owned()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    match input.cleanup.case {
        Some(TextCase::Lower) => text = text.to_lowercase(),
        Some(TextCase::Upper) => text = text.to_uppercase(),
        None => {}
    }

    let mut json_failed = false;
    if input.cleanup.format_json {
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value) => match serde_json::to_string_pretty(&value) {
                Ok(pretty) => text = pretty,
                Err(_) => json_failed = true,
            },
            Err(_) => json_failed = true,
        }
    }

    if text.is_empty() {
        return Err(AppError::Clipboard(
            "所选记录没有可合并的文本（图片需先完成文字识别）".to_owned(),
        ));
    }

    let guard = app.state::<Arc<crate::clipboard::WritebackGuard>>();
    crate::clipboard::write_raw_text(guard.inner().as_ref(), &text)?;

    Ok(MergeResult {
        merged_count: parts.len(),
        skipped_count: skipped,
        text,
        json_format_failed: json_failed,
    })
}

/// 取条目可合并文本：文本类用 content；图片用 search_text（OCR）。
fn extract_merge_text(item: &ClipboardItem) -> Option<String> {
    match item.kind {
        ClipboardKind::Text => Some(item.content.clone()),
        ClipboardKind::Image => item.search_text.clone(),
        ClipboardKind::Files => None,
    }
}

fn resolve_separator(raw: Option<&str>) -> String {
    match raw {
        None | Some("newline") => "\n".to_owned(),
        Some("space") => " ".to_owned(),
        Some("comma") => ", ".to_owned(),
        Some(custom) => custom.to_owned(),
    }
}

/// 按 ids 顺序取完整条目（分批 IN 查询后按请求顺序重排）。
async fn fetch_items_in_order(
    pool: &sqlx::SqlitePool,
    ids: &[String],
) -> Result<Vec<ClipboardItem>> {
    let mut items = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(500) {
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT id, kind, sub_kind, code_language, group_id, source_app_id, content, \
             content_hash, search_text, summary, file_types, size, width, height, use_count, \
             favorite_order, is_favorite, is_pinned, is_sensitive, platform, note, created_at, \
             updated_at, sync_rev FROM clipboard_items WHERE id IN (",
        );
        let mut separated = qb.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        qb.push(")");

        let rows = qb
            .build_query_as::<ClipboardItem>()
            .fetch_all(pool)
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;
        items.extend(rows);
    }

    let mut ordered = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(position) = items.iter().position(|item| item.id == *id) {
            ordered.push(items.remove(position));
        }
    }

    Ok(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separator_resolution_covers_presets_and_custom() {
        assert_eq!(resolve_separator(None), "\n");
        assert_eq!(resolve_separator(Some("newline")), "\n");
        assert_eq!(resolve_separator(Some("space")), " ");
        assert_eq!(resolve_separator(Some("comma")), ", ");
        assert_eq!(resolve_separator(Some(" - ")), " - ");
    }
}

/// 手动 OCR（F03）：对用户指定的历史图片重新识别。走 P05 的有界队列与
/// 全部安全边界（敏感检测 / 设置确认 / 活动池校验）；引擎不可用直接报错引导。
#[tauri::command]
pub async fn recognize_clipboard_image(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    item_id: String,
) -> Result<()> {
    let provider = crate::clipboard::ocr::current_provider(&app);
    if !crate::clipboard::ocr::provider_ready(provider) {
        return Err(AppError::Clipboard(
            "请先在偏好设置中选择可用的 OCR 引擎".to_owned(),
        ));
    }

    let pool = db.pool().await;
    let item = crate::db::items::find_item_by_id(&pool, &item_id)
        .await?
        .ok_or_else(|| AppError::Clipboard(format!("记录不存在：{item_id}")))?;
    if item.kind != ClipboardKind::Image {
        return Err(AppError::Clipboard("仅图片记录支持文字识别".to_owned()));
    }
    if item.search_text.is_some() {
        return Err(AppError::Clipboard(
            "该图片已有识别文本；编辑内容可覆盖".to_owned(),
        ));
    }

    crate::clipboard::ocr::maybe_spawn_ocr(&app, provider, pool, item_id, item.content);
    Ok(())
}
