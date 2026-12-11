//! 使用统计的最小本地日聚合（S01，方案 §11.6）+ 分类采集日桶。
//!
//! 只存「日期 × 指标 × 来源应用」与「日期 × 内容类别」的计数，不保存正文；
//! 记录失败只记日志，绝不阻断采集 / 复制 / 粘贴主流程。统计从首次记录
//! 起累计（`MIN(metric_date)` 即历史起点），关闭统计停止新增，清空删除全部行。
//!
//! 分类日桶从新功能首次写入起才准确：更早的日期不回补、不估算，查询返回
//! 「不可用」而不是零。总量与分类计数在同一事务写入；失败日期进入缺口
//! 集合（进程内 + 持久化），查询把缺口日期标记为不可用。

use anyhow::Context;
use chrono::Local;
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::HashSet;

use super::items::TimeWindow;
use super::models::{ClipboardKind, ClipboardSubKind};
use crate::core::Result;

/// 日桶保留天数；启动时修剪更早的行。
const METRIC_RETENTION_DAYS: i64 = 365;

/// 指标名（与 migration 0010 注释一致）。
pub const METRIC_CAPTURE: &str = "capture_event";
pub const METRIC_NEW_ITEM: &str = "new_item";
pub const METRIC_DUPLICATE: &str = "duplicate_capture";
pub const METRIC_IN_APP_COPY: &str = "in_app_copy";
pub const METRIC_PASTE: &str = "paste_trigger";

/// 由条目类型映射采集分类（与数据页内容类型统计的 12 类一致）：
/// `image` / `files` 直接取 kind，`text` 有已知子类型时用子类型，否则 `text`。
pub fn capture_category(kind: ClipboardKind, sub_kind: Option<ClipboardSubKind>) -> &'static str {
    match kind {
        ClipboardKind::Image => "image",
        ClipboardKind::Files => "files",
        ClipboardKind::Text => sub_kind.map(sub_kind_category).unwrap_or("text"),
    }
}

fn sub_kind_category(sub_kind: ClipboardSubKind) -> &'static str {
    match sub_kind {
        ClipboardSubKind::Rtf => "rtf",
        ClipboardSubKind::Html => "html",
        ClipboardSubKind::Url => "url",
        ClipboardSubKind::Email => "email",
        ClipboardSubKind::Color => "color",
        ClipboardSubKind::Path => "path",
        ClipboardSubKind::Code => "code",
        ClipboardSubKind::Command => "command",
        ClipboardSubKind::Markdown => "markdown",
    }
}

/// 进程内统计缺口集合：写入失败时先记内存，数据库恢复可写后落库到
/// `clipboard_category_metrics_gaps`。异常退出可能丢失，因此缺口只是
/// 「已检测到」的下界。随 Tauri State 管理，全进程一份。
#[derive(Default)]
pub struct CategoryGapRegistry {
    pending: std::sync::Mutex<HashSet<String>>,
}

impl CategoryGapRegistry {
    /// 记录一个缺口日期，同时丢弃超过保留期的旧日期。
    pub fn mark_gap(&self, date: String) {
        let cutoff = (Local::now() - chrono::Duration::days(METRIC_RETENTION_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|item| item.as_str() >= cutoff.as_str());
            pending.insert(date);
        }
    }

    /// 当前进程内缺口日期快照。
    pub fn pending_dates(&self) -> HashSet<String> {
        self.pending
            .lock()
            .map(|pending| pending.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 落库成功后移除对应日期。
    fn remove_pending(&self, dates: &HashSet<String>) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|date| !dates.contains(date));
        }
    }

    /// 清空（统计清空时同步进程内状态）。
    pub fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }
}

/// 累加一条日指标（UPSERT，幂等递增）。
pub async fn record_metric(
    pool: &SqlitePool,
    metric: &str,
    source_app_id: Option<&str>,
    count: i64,
    bytes: i64,
) -> Result<()> {
    let now = chrono::Utc::now();
    let date = Local::now().format("%Y-%m-%d").to_string();

    let mut conn = pool
        .acquire()
        .await
        .context("failed to acquire connection for daily metric")?;
    upsert_metric(&mut *conn, &date, metric, source_app_id, count, bytes, now).await?;
    Ok(())
}

/// 记录失败不影响主流程的包装：失败只记日志。
pub async fn record_metric_best_effort(
    pool: &SqlitePool,
    metric: &str,
    source_app_id: Option<&str>,
    count: i64,
    bytes: i64,
) {
    if let Err(err) = record_metric(pool, metric, source_app_id, count, bytes).await {
        log::warn!("record metric {metric} failed (ignored): {err}");
    }
}

/// 在同一事务中写入一次采集事件：capture_event 总量、新增 / 重复指标与
/// 分类日桶一起提交或一起失败，保证可记录范围内总量与分类数不出现半套。
/// 失败时当天记入缺口集合（数据库持续不可写时缺口只保留在进程内）。
pub async fn record_capture_event(
    pool: &SqlitePool,
    source_app_id: Option<&str>,
    bytes: i64,
    deduplicated: bool,
    category: &str,
    gaps: Option<&CategoryGapRegistry>,
) -> Result<()> {
    let now = chrono::Utc::now();
    let date = Local::now().format("%Y-%m-%d").to_string();

    let execute = async {
        let mut tx = pool
            .begin()
            .await
            .context("failed to begin stats transaction")?;

        upsert_metric(
            &mut *tx,
            &date,
            METRIC_CAPTURE,
            source_app_id,
            1,
            bytes,
            now,
        )
        .await?;
        let (metric, metric_bytes) = if deduplicated {
            (METRIC_DUPLICATE, 0)
        } else {
            (METRIC_NEW_ITEM, bytes)
        };
        upsert_metric(&mut *tx, &date, metric, source_app_id, 1, metric_bytes, now).await?;

        sqlx::query(
            "INSERT INTO clipboard_daily_category_metrics \
                 (metric_date, category, capture_count, created_at, updated_at) \
                 VALUES (?, ?, 1, ?, ?) \
                 ON CONFLICT (metric_date, category) \
                 DO UPDATE SET capture_count = capture_count + 1, updated_at = excluded.updated_at",
        )
        .bind(&date)
        .bind(category)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await
        .context("failed to record daily category metric")?;

        tx.commit()
            .await
            .context("failed to commit stats transaction")?;
        Ok::<(), crate::core::AppError>(())
    };

    if let Err(err) = execute.await {
        if let Some(registry) = gaps {
            registry.mark_gap(date);
        }
        return Err(err);
    }

    if let Some(registry) = gaps {
        persist_pending_gaps(pool, registry).await;
    }
    Ok(())
}

/// 采集统计写入的失败不阻断包装：失败只记日志（缺口已由上层函数登记）。
pub async fn record_capture_event_best_effort(
    pool: &SqlitePool,
    source_app_id: Option<&str>,
    bytes: i64,
    deduplicated: bool,
    category: &str,
    gaps: Option<&CategoryGapRegistry>,
) {
    if let Err(err) =
        record_capture_event(pool, source_app_id, bytes, deduplicated, category, gaps).await
    {
        log::warn!("record capture stats failed (ignored): {err}");
    }
}

/// 把进程内缺口落库（UPSERT，幂等）；数据库仍不可写时保留在进程内待重试。
async fn persist_pending_gaps(pool: &SqlitePool, registry: &CategoryGapRegistry) {
    let pending = registry.pending_dates();
    if pending.is_empty() {
        return;
    }

    let now = chrono::Utc::now();
    for date in &pending {
        let result = sqlx::query(
            "INSERT INTO clipboard_category_metrics_gaps (metric_date, created_at, updated_at) \
             VALUES (?, ?, ?) \
             ON CONFLICT (metric_date) DO UPDATE SET updated_at = excluded.updated_at",
        )
        .bind(date)
        .bind(now)
        .bind(now)
        .execute(pool)
        .await;

        if result.is_err() {
            return;
        }
    }
    registry.remove_pending(&pending);
}

async fn upsert_metric(
    conn: impl sqlx::Executor<'_, Database = sqlx::Sqlite>,
    date: &str,
    metric: &str,
    source_app_id: Option<&str>,
    count: i64,
    bytes: i64,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO clipboard_daily_metrics (metric_date, metric, source_app_id, count, bytes, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (metric_date, metric, source_app_id) \
         DO UPDATE SET count = count + excluded.count, bytes = bytes + excluded.bytes, updated_at = excluded.updated_at",
    )
    .bind(date)
    .bind(metric)
    .bind(source_app_id)
    .bind(count)
    .bind(bytes)
    .bind(now)
    .bind(now)
    .execute(conn)
    .await
    .with_context(|| format!("failed to record daily metric {metric}"))?;
    Ok(())
}

/// 修剪超过保留期的日桶与缺口；返回删除行数。
pub async fn prune_metrics(pool: &SqlitePool) -> Result<u64> {
    let cutoff = (Local::now() - chrono::Duration::days(METRIC_RETENTION_DAYS))
        .format("%Y-%m-%d")
        .to_string();

    let metrics = sqlx::query("DELETE FROM clipboard_daily_metrics WHERE metric_date < ?")
        .bind(&cutoff)
        .execute(pool)
        .await
        .context("failed to prune daily metrics")?;
    let categories =
        sqlx::query("DELETE FROM clipboard_daily_category_metrics WHERE metric_date < ?")
            .bind(&cutoff)
            .execute(pool)
            .await
            .context("failed to prune daily category metrics")?;
    let gaps = sqlx::query("DELETE FROM clipboard_category_metrics_gaps WHERE metric_date < ?")
        .bind(&cutoff)
        .execute(pool)
        .await
        .context("failed to prune category metrics gaps")?;
    Ok(metrics.rows_affected() + categories.rows_affected() + gaps.rows_affected())
}

/// 同一事务中清空全部统计（总量、分类日桶与持久化缺口），并清除进程内缺口；
/// 统计开关本身与剪贴板记录不受影响。
pub async fn clear_metrics(pool: &SqlitePool, gaps: Option<&CategoryGapRegistry>) -> Result<()> {
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin clear stats transaction")?;

    sqlx::query("DELETE FROM clipboard_daily_metrics")
        .execute(&mut *tx)
        .await
        .context("failed to clear daily metrics")?;
    sqlx::query("DELETE FROM clipboard_daily_category_metrics")
        .execute(&mut *tx)
        .await
        .context("failed to clear daily category metrics")?;
    sqlx::query("DELETE FROM clipboard_category_metrics_gaps")
        .execute(&mut *tx)
        .await
        .context("failed to clear category metrics gaps")?;

    tx.commit()
        .await
        .context("failed to commit clear stats transaction")?;
    if let Some(registry) = gaps {
        registry.clear();
    }
    Ok(())
}

/// 统计历史起点（首条记录日期）；无数据返回 None（页面显示「尚未累计」）。
pub async fn metrics_since_date(pool: &SqlitePool) -> Result<Option<String>> {
    let since: Option<(String,)> =
        sqlx::query_as("SELECT MIN(metric_date) FROM clipboard_daily_metrics")
            .fetch_optional(pool)
            .await
            .context("failed to read metrics since date")?;
    Ok(and_then_tuple(since))
}

fn and_then_tuple(row: Option<(String,)>) -> Option<String> {
    row.and_then(|(date,)| (!date.is_empty()).then_some(date))
}

/// 分类统计的保守最早可靠时间（首条分类日桶的 `created_at`）；
/// 无数据返回 None。清空或修剪后该起点会后移，同一天更早的时间不假定为零。
pub async fn category_metrics_since(pool: &SqlitePool) -> Result<Option<String>> {
    let since: Option<(String,)> = sqlx::query_as(
        "SELECT MIN(created_at) FROM clipboard_daily_category_metrics WHERE capture_count > 0",
    )
    .fetch_optional(pool)
    .await
    .context("failed to read category metrics since")?;
    Ok(and_then_tuple(since))
}

/// 单日数据的可靠程度：完整 / 仅起点之后（当天可能不完整）/ 不可用（不能画成零）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DayCoverage {
    Complete,
    Partial,
    Unavailable,
}

/// 日序列行：日期 → 各指标计数（缺省 0）。缺口日期 coverage 为不可用，
/// 前端须断开总量线而不是落到零。
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyMetricPoint {
    pub date: String,
    pub capture_event: i64,
    pub new_item: i64,
    pub duplicate_capture: i64,
    pub in_app_copy: i64,
    pub paste_trigger: i64,
    pub coverage: DayCoverage,
}

/// 查询时间窗内的日序列（含空日补零，按日期升序）；`gap_dates` 为已检测到的
/// 统计写入缺口日期，这些日期标记为不可用。
pub async fn daily_series(
    pool: &SqlitePool,
    window: TimeWindow,
    gap_dates: &HashSet<String>,
) -> Result<Vec<DailyMetricPoint>> {
    let (start, end) = window;
    let Some((start, end)) = start.zip(end) else {
        return Ok(Vec::new());
    };

    let start_date = start.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let end_date = end.with_timezone(&Local).format("%Y-%m-%d").to_string();

    #[derive(sqlx::FromRow)]
    struct Row {
        metric_date: String,
        metric: String,
        total: i64,
    }

    let rows: Vec<Row> = sqlx::query_as(
        "SELECT metric_date, metric, SUM(count) AS total FROM clipboard_daily_metrics \
         WHERE metric_date >= ? AND metric_date < ? GROUP BY metric_date, metric",
    )
    .bind(&start_date)
    .bind(&end_date)
    .fetch_all(pool)
    .await
    .context("failed to query daily metric series")?;

    let mut by_date: std::collections::BTreeMap<String, DailyMetricPoint> =
        std::collections::BTreeMap::new();
    for row in rows {
        let point = by_date
            .entry(row.metric_date.clone())
            .or_insert_with(|| DailyMetricPoint {
                date: row.metric_date.clone(),
                capture_event: 0,
                new_item: 0,
                duplicate_capture: 0,
                in_app_copy: 0,
                paste_trigger: 0,
                coverage: DayCoverage::Complete,
            });
        match row.metric.as_str() {
            METRIC_CAPTURE => point.capture_event += row.total,
            METRIC_NEW_ITEM => point.new_item += row.total,
            METRIC_DUPLICATE => point.duplicate_capture += row.total,
            METRIC_IN_APP_COPY => point.in_app_copy += row.total,
            METRIC_PASTE => point.paste_trigger += row.total,
            _ => {}
        }
    }

    // 空日补零，保证序列连续（窗口为左闭右开的本地日期区间）。
    let mut series = Vec::new();
    let Ok(start_naive) = chrono::NaiveDate::parse_from_str(&start_date, "%Y-%m-%d") else {
        return Ok(by_date.into_values().collect());
    };
    let Ok(end_naive) = chrono::NaiveDate::parse_from_str(&end_date, "%Y-%m-%d") else {
        return Ok(by_date.into_values().collect());
    };

    let mut cursor = Some(start_naive);
    while let Some(current) = cursor {
        if current >= end_naive {
            break;
        }

        let key = current.format("%Y-%m-%d").to_string();
        let mut point = by_date.remove(&key).unwrap_or(DailyMetricPoint {
            capture_event: 0,
            date: key,
            duplicate_capture: 0,
            in_app_copy: 0,
            new_item: 0,
            paste_trigger: 0,
            coverage: DayCoverage::Complete,
        });
        if gap_dates.contains(&point.date) {
            point.coverage = DayCoverage::Unavailable;
        }
        series.push(point);
        cursor = current.succ_opt();
    }

    Ok(series)
}

/// 分类日序列点：`counts` 为 null 表示该日无可靠分类数据（不能画成零）。
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryDailyPoint {
    pub date: String,
    pub counts: Option<std::collections::BTreeMap<String, i64>>,
    pub coverage: DayCoverage,
}

/// 分类日序列查询结果：`incomplete` 表示窗口内存在已检测到的写入缺口。
#[derive(Debug)]
pub struct CategorySeries {
    pub points: Vec<CategoryDailyPoint>,
    pub incomplete: bool,
}

/// 查询时间窗内的分类日序列，日期集与 [`daily_series`] 一致。
/// 缺口日期返回不可用；首条当天为部分数据；其余（含首条之前的日子）
/// 与总量线口径一致按零补齐。
pub async fn category_daily_series(
    pool: &SqlitePool,
    window: TimeWindow,
    pending_gaps: &HashSet<String>,
) -> Result<CategorySeries> {
    let (start, end) = window;
    let Some((start, end)) = start.zip(end) else {
        return Ok(CategorySeries {
            points: Vec::new(),
            incomplete: false,
        });
    };

    let start_date = start.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let end_date = end.with_timezone(&Local).format("%Y-%m-%d").to_string();

    // 可靠起点按全表计算，不受查询窗口影响。
    let first_date: Option<(String,)> =
        sqlx::query_as("SELECT MIN(metric_date) FROM clipboard_daily_category_metrics")
            .fetch_optional(pool)
            .await
            .context("failed to read category metrics first date")?;
    let first_date = and_then_tuple(first_date);

    #[derive(sqlx::FromRow)]
    struct Row {
        metric_date: String,
        category: String,
        capture_count: i64,
    }

    let rows: Vec<Row> = sqlx::query_as(
        "SELECT metric_date, category, capture_count FROM clipboard_daily_category_metrics \
         WHERE metric_date >= ? AND metric_date < ?",
    )
    .bind(&start_date)
    .bind(&end_date)
    .fetch_all(pool)
    .await
    .context("failed to query daily category series")?;

    let mut by_date: std::collections::BTreeMap<String, std::collections::BTreeMap<String, i64>> =
        std::collections::BTreeMap::new();
    for row in rows {
        by_date
            .entry(row.metric_date)
            .or_default()
            .insert(row.category, row.capture_count);
    }

    let persisted_gaps: Vec<(String,)> = sqlx::query_as(
        "SELECT metric_date FROM clipboard_category_metrics_gaps \
         WHERE metric_date >= ? AND metric_date < ?",
    )
    .bind(&start_date)
    .bind(&end_date)
    .fetch_all(pool)
    .await
    .context("failed to query category metrics gaps")?;
    let gap_dates: HashSet<String> = persisted_gaps
        .into_iter()
        .map(|(date,)| date)
        .chain(pending_gaps.iter().cloned())
        .collect();

    let Ok(start_naive) = chrono::NaiveDate::parse_from_str(&start_date, "%Y-%m-%d") else {
        return Ok(CategorySeries {
            points: Vec::new(),
            incomplete: false,
        });
    };
    let Ok(end_naive) = chrono::NaiveDate::parse_from_str(&end_date, "%Y-%m-%d") else {
        return Ok(CategorySeries {
            points: Vec::new(),
            incomplete: false,
        });
    };

    let mut points = Vec::new();
    let mut incomplete = false;
    let mut cursor = Some(start_naive);
    while let Some(current) = cursor {
        if current >= end_naive {
            break;
        }

        let key = current.format("%Y-%m-%d").to_string();
        // 缺口判定优先于起点判定：已知缺口的日子即使已有部分计数，
        // 也不能画成确定值。
        let (counts, coverage) = if gap_dates.contains(&key) {
            incomplete = true;
            (None, DayCoverage::Unavailable)
        } else {
            match &first_date {
                None => (None, DayCoverage::Unavailable),
                Some(first) if key == *first => (by_date.remove(&key), DayCoverage::Partial),
                Some(_) => (
                    // 未出现的类别不出现在 counts 里，前端按 0 展示；
                    // 首条之前的日子同样补 0 画线，与总量线口径一致。
                    Some(by_date.remove(&key).unwrap_or_default()),
                    DayCoverage::Complete,
                ),
            }
        };
        points.push(CategoryDailyPoint {
            counts,
            coverage,
            date: key,
        });
        cursor = current.succ_opt();
    }

    Ok(CategorySeries { points, incomplete })
}

/// 来源应用分布（事件口径，top N，其余归「其它」由前端处理）。
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct SourceDistributionRow {
    pub source_app_id: Option<String>,
    pub app_name: Option<String>,
    pub capture_event: i64,
}

/// 常用内容行（当前存量 use_count top N，仅摘要级字段，敏感脱敏由调用方处理）。
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TopUsedRow {
    pub id: String,
    pub kind: String,
    pub summary: Option<String>,
    pub use_count: i64,
    pub is_sensitive: bool,
}

/// 时间窗内的来源应用分布（按采集事件计数）。
/// 使用静态 SQL + bind（与 daily_series 同款）：sqlx 0.9 的 QueryBuilder
/// 动态拼接在本库上产生运行时错误，不再使用。
pub async fn source_distribution(
    pool: &SqlitePool,
    window: TimeWindow,
    limit: i64,
) -> Result<Vec<SourceDistributionRow>> {
    let (start, end) = window;
    let Some((start, end)) = start.zip(end) else {
        return Ok(Vec::new());
    };
    let start_date = start.with_timezone(&Local).format("%Y-%m-%d").to_string();
    let end_date = end.with_timezone(&Local).format("%Y-%m-%d").to_string();

    let rows = sqlx::query_as(
        "SELECT m.source_app_id, a.name AS app_name, SUM(m.count) AS capture_event \
         FROM clipboard_daily_metrics m \
         LEFT JOIN clipboard_apps a ON a.id = m.source_app_id \
         WHERE m.metric = 'capture_event' AND m.metric_date >= ? AND m.metric_date < ? \
         GROUP BY m.source_app_id ORDER BY capture_event DESC LIMIT ?",
    )
    .bind(&start_date)
    .bind(&end_date)
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to query source distribution")?;
    Ok(rows)
}

/// 常用内容 top N（当前存量口径；不返回正文）。
pub async fn top_used(pool: &SqlitePool, limit: i64) -> Result<Vec<TopUsedRow>> {
    let rows = sqlx::query_as(
        "SELECT id, kind, summary, use_count, is_sensitive FROM clipboard_items \
         ORDER BY use_count DESC, updated_at DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to query top used items")?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::models::ClipboardSubKind;
    use crate::db::test_support::memory_pool;
    use std::str::FromStr;

    fn window_around(days_back: i64, days_forward: i64) -> TimeWindow {
        (
            Some((Local::now() - chrono::Duration::days(days_back)).with_timezone(&chrono::Utc)),
            Some((Local::now() + chrono::Duration::days(days_forward)).with_timezone(&chrono::Utc)),
        )
    }

    #[tokio::test]
    async fn metrics_upsert_accumulates_and_prunes() {
        let pool = memory_pool().await;

        record_metric(&pool, METRIC_CAPTURE, Some("app-1"), 1, 100)
            .await
            .unwrap();
        record_metric(&pool, METRIC_CAPTURE, Some("app-1"), 2, 50)
            .await
            .unwrap();
        record_metric(&pool, METRIC_NEW_ITEM, None, 1, 150)
            .await
            .unwrap();

        let (count, bytes): (i64, i64) = sqlx::query_as(
            "SELECT count, bytes FROM clipboard_daily_metrics \
             WHERE metric = 'capture_event' AND source_app_id = 'app-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((count, bytes), (3, 150));

        // 起点日期存在。
        assert!(metrics_since_date(&pool).await.unwrap().is_some());

        // 把行挪到保留期外后修剪（三张表一起修剪）。
        let old = (Local::now() - chrono::Duration::days(400))
            .format("%Y-%m-%d")
            .to_string();
        record_capture_event(&pool, None, 10, false, "text", None)
            .await
            .unwrap();
        sqlx::query("UPDATE clipboard_daily_metrics SET metric_date = ?")
            .bind(&old)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE clipboard_daily_category_metrics SET metric_date = ?")
            .bind(&old)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO clipboard_category_metrics_gaps (metric_date, created_at, updated_at) VALUES (?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')")
            .bind(&old)
            .execute(&pool)
            .await
            .unwrap();
        assert!(prune_metrics(&pool).await.unwrap() >= 3);
        assert!(metrics_since_date(&pool).await.unwrap().is_none());
        assert!(category_metrics_since(&pool).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn daily_series_fills_zero_days() {
        let pool = memory_pool().await;
        record_metric(&pool, METRIC_CAPTURE, None, 1, 0)
            .await
            .unwrap();

        let series = daily_series(&pool, window_around(2, 1), &HashSet::new())
            .await
            .unwrap();

        assert_eq!(series.len(), 3, "3 天窗口补零后应有 3 个点");
        assert!(series.iter().any(|point| point.capture_event == 1));
        assert!(series.iter().all(|point| point.new_item == 0));
        assert!(series
            .iter()
            .all(|point| point.coverage == DayCoverage::Complete));
    }

    /// 回归：带窗口的来源分布查询（曾在真库上因 QueryBuilder 动态拼接失败）。
    #[tokio::test]
    async fn source_distribution_with_window_counts_by_app() {
        let pool = memory_pool().await;
        record_metric(&pool, METRIC_CAPTURE, Some("app-1"), 3, 0)
            .await
            .unwrap();
        record_metric(&pool, METRIC_CAPTURE, Some("app-1"), 2, 0)
            .await
            .unwrap();
        record_metric(&pool, METRIC_NEW_ITEM, Some("app-1"), 1, 0)
            .await
            .unwrap();

        let rows = source_distribution(&pool, window_around(1, 1), 10)
            .await
            .unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_app_id.as_deref(), Some("app-1"));
        assert_eq!(rows[0].capture_event, 5, "只累计 capture_event 指标");
        assert!(rows[0].app_name.is_none(), "未注册的应用名称为 NULL");
    }

    #[tokio::test]
    async fn capture_category_maps_kinds_and_sub_kinds() {
        assert_eq!(capture_category(ClipboardKind::Image, None), "image");
        assert_eq!(
            capture_category(ClipboardKind::Files, Some(ClipboardSubKind::Url)),
            "files"
        );
        assert_eq!(capture_category(ClipboardKind::Text, None), "text");
        assert_eq!(
            capture_category(ClipboardKind::Text, Some(ClipboardSubKind::Html)),
            "html"
        );
        assert_eq!(
            capture_category(ClipboardKind::Text, Some(ClipboardSubKind::Markdown)),
            "markdown"
        );
    }

    #[tokio::test]
    async fn capture_event_records_total_and_category_together() {
        let pool = memory_pool().await;

        // 旧总量已存在、分类从未记录：分类序列全部不可用。
        record_metric(&pool, METRIC_CAPTURE, None, 4, 0)
            .await
            .unwrap();
        let series = category_daily_series(&pool, window_around(1, 1), &HashSet::new())
            .await
            .unwrap();
        assert!(!series.points.is_empty());
        assert!(series
            .points
            .iter()
            .all(|point| point.counts.is_none() && point.coverage == DayCoverage::Unavailable));
        assert!(!series.incomplete, "没有缺口时不应标记不完整");
        assert!(category_metrics_since(&pool).await.unwrap().is_none());

        // 文本、图片、HTML 分别计数；同类重复采集累加。
        record_capture_event(&pool, None, 10, false, "text", None)
            .await
            .unwrap();
        record_capture_event(&pool, None, 0, false, "image", None)
            .await
            .unwrap();
        record_capture_event(&pool, None, 0, true, "text", None)
            .await
            .unwrap();
        record_capture_event(&pool, None, 20, false, "html", None)
            .await
            .unwrap();

        let today = Local::now().format("%Y-%m-%d").to_string();
        // SQLite 主键把 NULL 视为互异：无来源的指标按多行存储，聚合口径为 SUM。
        let (total, bytes): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(count), 0), COALESCE(SUM(bytes), 0) \
             FROM clipboard_daily_metrics WHERE metric = 'capture_event'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((total, bytes), (8, 30), "旧总量 4 + 新采集 4 累加");
        let (new_items, duplicates): (i64, i64) = sqlx::query_as(
            "SELECT \
                (SELECT COALESCE(SUM(count), 0) FROM clipboard_daily_metrics WHERE metric = 'new_item'), \
                (SELECT COALESCE(SUM(count), 0) FROM clipboard_daily_metrics WHERE metric = 'duplicate_capture')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((new_items, duplicates), (3, 1));

        let buckets: Vec<(String, i64)> = sqlx::query_as(
            "SELECT category, capture_count FROM clipboard_daily_category_metrics \
             WHERE metric_date = ? ORDER BY category",
        )
        .bind(&today)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            buckets,
            vec![
                ("html".to_owned(), 1),
                ("image".to_owned(), 1),
                ("text".to_owned(), 2),
            ]
        );

        // 补一条更早的首笔分类记录（模拟功能上线首日），验证覆盖语义：
        // 首笔当天部分数据，更早与之后都按零补齐。
        let first_day = (Local::now() - chrono::Duration::days(2))
            .format("%Y-%m-%d")
            .to_string();
        sqlx::query(
            "INSERT INTO clipboard_daily_category_metrics \
             (metric_date, category, capture_count, created_at, updated_at) \
             VALUES (?, 'text', 6, '2026-11-10T08:00:00Z', '2026-11-10T08:00:00Z')",
        )
        .bind(&first_day)
        .execute(&pool)
        .await
        .unwrap();

        let series = category_daily_series(&pool, window_around(3, 1), &HashSet::new())
            .await
            .unwrap();
        assert_eq!(series.points.len(), 4, "today-3、today-2、today-1、today");
        let [before, first, middle, today_point] = &series.points[..] else {
            panic!("expected 4 points");
        };
        assert_eq!(
            before.coverage,
            DayCoverage::Complete,
            "首笔之前的日子与总量线口径一致按 0 画线"
        );
        assert!(before.counts.as_ref().unwrap().is_empty());
        assert_eq!(first.date, first_day);
        assert_eq!(first.coverage, DayCoverage::Partial);
        assert_eq!(first.counts.as_ref().unwrap().get("text"), Some(&6));
        assert_eq!(middle.coverage, DayCoverage::Complete);
        assert!(
            middle.counts.as_ref().unwrap().get("text").is_none(),
            "可靠起点之后未出现的类别不出现在 counts，前端按 0 展示"
        );
        assert_eq!(today_point.date, today);
        assert_eq!(today_point.coverage, DayCoverage::Complete);
        assert_eq!(
            today_point.counts.as_ref().unwrap().get("text"),
            Some(&2),
            "重复采集的去重条目仍计一次采集事件"
        );
        assert!(!series.incomplete);
        assert!(category_metrics_since(&pool).await.unwrap().is_some());
    }

    /// 写入失败（连接池已关闭）不产生半套数据；恢复写入后缺口落库并断线。
    #[tokio::test]
    async fn capture_event_failure_marks_gap_and_recovers() {
        let dir = crate::db::test_support::TempDbDir::new("metrics-gap");
        let url = format!("sqlite://{}?mode=rwc", dir.path().join("gap.db").display());
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url).expect("valid sqlite url");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();

        let registry = CategoryGapRegistry::default();
        record_capture_event(&pool, None, 5, false, "text", Some(&registry))
            .await
            .unwrap();
        assert!(registry.pending_dates().is_empty());

        // 模拟数据库不可写：关闭连接池后写入失败。
        pool.close().await;
        record_capture_event(&pool, None, 5, false, "text", Some(&registry))
            .await
            .unwrap_err();

        let today = Local::now().format("%Y-%m-%d").to_string();
        assert_eq!(registry.pending_dates(), HashSet::from([today.clone()]));

        // 恢复：重新打开同一数据库，写成功时缺口落库。
        let options = sqlx::sqlite::SqliteConnectOptions::from_str(&url).expect("valid sqlite url");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        record_capture_event(&pool, None, 5, false, "text", Some(&registry))
            .await
            .unwrap();
        assert!(registry.pending_dates().is_empty());

        let series = category_daily_series(&pool, window_around(0, 1), &HashSet::new())
            .await
            .unwrap();
        let today_point = series
            .points
            .iter()
            .find(|point| point.date == today)
            .expect("today in series");
        assert_eq!(
            today_point.coverage,
            DayCoverage::Unavailable,
            "缺口日期即使已有部分计数也不可画成确定值"
        );
        assert!(today_point.counts.is_none());
        assert!(series.incomplete, "缺口日期已检测到，应提示统计可能不完整");

        // 恢复后落库计数 = 首次成功 1 + 恢复写入 1；失败那次没有写入半套数据。
        let recorded: i64 = sqlx::query_scalar(
            "SELECT capture_count FROM clipboard_daily_category_metrics WHERE category = 'text'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recorded, 2);

        // 总量线在缺口日期同样断开（缺口已落库，进程内集合为空）。
        let persisted: HashSet<String> = HashSet::from([today]);
        let totals = daily_series(&pool, window_around(0, 1), &persisted)
            .await
            .unwrap();
        assert!(totals
            .iter()
            .any(|point| point.coverage == DayCoverage::Unavailable));
    }

    /// 清空统计同时删除总量、分类与缺口，并复位进程内缺口集合。
    #[tokio::test]
    async fn clear_metrics_resets_all_statistics() {
        let pool = memory_pool().await;
        let registry = CategoryGapRegistry::default();
        registry.mark_gap(Local::now().format("%Y-%m-%d").to_string());

        record_capture_event(&pool, Some("app-1"), 7, false, "url", Some(&registry))
            .await
            .unwrap();

        clear_metrics(&pool, Some(&registry)).await.unwrap();

        let remaining: i64 = sqlx::query_scalar(
            "SELECT \
                (SELECT COUNT(*) FROM clipboard_daily_metrics) + \
                (SELECT COUNT(*) FROM clipboard_daily_category_metrics) + \
                (SELECT COUNT(*) FROM clipboard_category_metrics_gaps)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, 0);
        assert!(registry.pending_dates().is_empty());
        assert!(metrics_since_date(&pool).await.unwrap().is_none());
        assert!(category_metrics_since(&pool).await.unwrap().is_none());
    }
}
