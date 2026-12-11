//! 使用统计与存储维护命令（S02 / S03）。

use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::core::Result;
use crate::db::items::{resolve_usage_window, StatsTimeRange, TimeWindow};
use crate::db::metrics::{
    self, CategoryDailyPoint, DailyMetricPoint, SourceDistributionRow, TopUsedRow,
};
use crate::db::DatabaseState;

/// 使用统计汇总（S02）：概览（当前存量）+ 趋势（历史事件）+ 分布 + 常用内容。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardStatistics {
    /// 当前存量概览（与趋势的事件口径不同，前端分别标注）。
    pub total_items: i64,
    pub favorite_items: i64,
    pub image_items: i64,
    /// 统计历史起点（首条日桶日期）；None = 尚未累计。
    pub since_date: Option<String>,
    /// 时间窗内日序列（含补零）；缺口日期 coverage 为不可用。
    pub series: Vec<DailyMetricPoint>,
    /// 来源应用分布（采集事件口径，前 10）。
    pub sources: Vec<SourceDistributionRow>,
    /// 常用内容（当前存量 use_count 前 20，仅摘要级字段）。
    pub top_used: Vec<TopUsedRow>,
    /// 首次成功记录分类的时间；None = 尚无分类数据（不回补历史）。
    pub category_since: Option<String>,
    /// 分类日序列（与 `series` 同一组日期）；counts 为 null 的日期不能画成零。
    pub category_series: Vec<CategoryDailyPoint>,
    /// 窗口内存在已检测到的统计写入缺口（不代表能检测所有历史缺口）。
    pub category_incomplete: bool,
}

/// 使用统计汇总：`range` 按使用统计口径解析（所有范围包含今天、无未来日期，
/// 本地日历边界，左闭右开）。常用内容的敏感条目摘要已脱敏（遮罩），
/// 并只返回摘要不返回正文。
#[tauri::command]
pub async fn get_clipboard_statistics(
    app: AppHandle,
    db: State<'_, DatabaseState>,
    range: StatsTimeRange,
) -> Result<ClipboardStatistics> {
    let pool = db.pool().await;
    let window: TimeWindow = resolve_usage_window(&range, chrono::Local::now())?;
    let pending_gaps = app
        .try_state::<metrics::CategoryGapRegistry>()
        .map(|registry| registry.pending_dates())
        .unwrap_or_default();

    let (total_items, favorite_items, image_items): (i64, i64, i64) = sqlx::query_as(
        "SELECT \
            COUNT(*), \
            COALESCE(SUM(is_favorite = 1), 0), \
            COALESCE(SUM(kind = 'image'), 0) \
         FROM clipboard_items",
    )
    .fetch_one(&pool)
    .await
    .map_err(|err| crate::core::AppError::Other(anyhow::anyhow!("{err}")))?;

    let since_date = metrics::metrics_since_date(&pool).await?;
    let series = metrics::daily_series(&pool, window, &pending_gaps).await?;
    let sources = metrics::source_distribution(&pool, window, 10).await?;
    let category_since = metrics::category_metrics_since(&pool).await?;
    let category = metrics::category_daily_series(&pool, window, &pending_gaps).await?;

    let stats_enabled = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|store| store.snapshot().clipboard.stats.enabled)
        .unwrap_or(false);
    let mut top_used = if stats_enabled {
        metrics::top_used(&pool, 20).await?
    } else {
        Vec::new()
    };

    // 敏感条目摘要脱敏：与列表口径一致（遮罩），敏感条目遮罩后再返回。
    let redact = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|store| store.snapshot().clipboard.sensitive.redact_secrets)
        .unwrap_or(false);
    if redact {
        for row in &mut top_used {
            if row.is_sensitive {
                if let Some(summary) = row.summary.as_mut() {
                    *summary = crate::commands::clipboard::mask_sensitive_text(summary);
                }
            }
        }
    }

    Ok(ClipboardStatistics {
        total_items,
        favorite_items,
        image_items,
        since_date,
        series,
        sources,
        top_used,
        category_since,
        category_series: category.points,
        category_incomplete: category.incomplete,
    })
}

/// 清空全部统计数据（S01）：总量、分类日桶与缺口在同一事务删除；
/// 统计开关与内容记录不受影响。
#[tauri::command]
pub async fn clear_clipboard_statistics(
    app: AppHandle,
    db: State<'_, DatabaseState>,
) -> Result<()> {
    let pool = db.pool().await;
    let gaps = app.try_state::<metrics::CategoryGapRegistry>();
    metrics::clear_metrics(&pool, gaps.as_deref()).await
}

/// 启动时修剪过期日桶（lib.rs 调用）；失败只记日志。
pub async fn prune_metrics_on_startup(pool: &sqlx::SqlitePool) {
    if let Err(err) = metrics::prune_metrics(pool).await {
        log::warn!("prune daily metrics failed (ignored): {err}");
    }
}

/// 存储占用分项（S03）：数据库（主文件+wal+shm）、图片原图、缩略图、
/// 应用图标、文件图标与其余资源缓存；以及测量时间。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageBreakdown {
    pub database_bytes: u64,
    pub origin_images_bytes: u64,
    pub thumbnail_bytes: u64,
    pub app_icons_bytes: u64,
    pub file_icons_bytes: u64,
    pub other_resources_bytes: u64,
}

/// 读取存储分项占用（只读，不执行任何清理）。
#[tauri::command]
pub async fn get_storage_breakdown(app: AppHandle) -> Result<StorageBreakdown> {
    let resources = crate::core::paths::resources_dir(&app)?;

    let origin = dir_size_lossy(&resources.join("clipboard-images").join("origin"));
    let thumbnails = dir_size_lossy(&resources.join("clipboard-images").join("thumbnails"));
    let app_icons = dir_size_lossy(&resources.join("app-icons"));
    let file_icons = dir_size_lossy(&resources.join("file-icons"));

    let counted = origin + thumbnails + app_icons + file_icons;
    let total_resources = dir_size_lossy(&resources);
    let other = total_resources.saturating_sub(counted);

    Ok(StorageBreakdown {
        database_bytes: database_bytes(&app)?,
        origin_images_bytes: origin,
        thumbnail_bytes: thumbnails,
        app_icons_bytes: app_icons,
        file_icons_bytes: file_icons,
        other_resources_bytes: other,
    })
}

/// 数据库收缩（S03 独立维护动作）：VACUUM 回收空间。耗时与库大小相关，
/// 不与清理绑定；执行期间阻塞该连接上的其它写入。
#[tauri::command]
pub async fn vacuum_database(db: State<'_, DatabaseState>) -> Result<()> {
    let pool = db.pool().await;
    sqlx::query("VACUUM")
        .execute(&pool)
        .await
        .map_err(|err| crate::core::AppError::Other(anyhow::anyhow!("{err}")))?;
    crate::db::items::bump_write_epoch();
    Ok(())
}

fn database_bytes(app: &AppHandle) -> Result<u64> {
    let db_path = crate::db::db_path(app)?;
    let mut total = file_size_lossy(std::path::Path::new(&db_path));
    for suffix in ["-wal", "-shm"] {
        total += file_size_lossy(std::path::Path::new(&format!(
            "{}{suffix}",
            db_path.display()
        )));
    }
    Ok(total)
}

fn file_size_lossy(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// 递归统计目录大小；不存在按 0；单文件 IO 失败跳过。
fn dir_size_lossy(path: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total += dir_size_lossy(&entry.path());
        } else {
            total += meta.len();
        }
    }
    total
}
