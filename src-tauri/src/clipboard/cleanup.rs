//! 历史清理后台任务：按 `clipboard.history.retention` + `maxCount` 定期裁剪。
//!
//! 启动即跑一次；之后按用户设置的清理周期触发，每次都从 `SettingsStore` 取最新配置——
//! 用户在偏好里调时长 / 上限后不必重启即可生效。置顶与收藏项一律保留（由 [`cleanup_history`] 保证）。

use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::storage::ImageStore;
use super::watcher::CLIPBOARD_UPDATED_EVENT;
use crate::core::{paths::StoragePaths, AppError, Result};
use crate::db::items::{
    self, cleanup_history, CleanupCandidates, CleanupOutcome, HistoryCleanupRule,
};
use crate::db::DatabaseState;
use crate::i18n::commands::{label, Key};
use crate::settings::{History, Retention, RetentionUnit, Settings, SettingsStore};

/// 调度器检查设置与到期状态的频率；真正清理只在用户设置周期到期后执行。
const SCHEDULER_TICK_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HistoryLimitChange {
    Retention(Retention),
    MaxCount(u32),
}

impl HistoryLimitChange {
    fn current(&self, history: &History) -> Self {
        match self {
            Self::Retention(_) => Self::Retention(history.retention.clone()),
            Self::MaxCount(_) => Self::MaxCount(history.max_count),
        }
    }

    fn patch(&self) -> Value {
        json!({ "clipboard": { "history": self } })
    }

    /// 只有本次改动的一项可以触发立即清理；另一项仍按原来的调度运行。
    fn tightening(&self, history: &History, at: DateTime<Utc>) -> Option<HistoryCleanupRule> {
        match self {
            Self::Retention(retention) => {
                let cutoff = retention_cutoff(retention, at)?;
                retention_cutoff(&history.retention, at)
                    .is_none_or(|previous| cutoff > previous)
                    .then_some(HistoryCleanupRule::OlderThan(cutoff))
            }
            Self::MaxCount(count) => (*count > 0
                && (history.max_count == 0 || *count < history.max_count))
                .then_some(HistoryCleanupRule::KeepLatest(*count)),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryCleanupPreview {
    change: HistoryLimitChange,
    previous: HistoryLimitChange,
    checked_at: DateTime<Utc>,
    candidates: CleanupCandidates,
}

/// 读取本次改动的候选集合及当前规则，由前端在需要时征询用户。
pub(crate) async fn preview_limit(
    app: &AppHandle,
    change: HistoryLimitChange,
) -> Result<HistoryCleanupPreview> {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let history = app.state::<SettingsStore>().snapshot().clipboard.history;
    let checked_at = Utc::now();
    let candidates = if let Some(rule) = change.tightening(&history, checked_at) {
        let pool = app.state::<DatabaseState>().pool().await;
        let mut connection = pool
            .acquire()
            .await
            .context("failed to acquire history database")?;
        items::preview_history_cleanup(&mut connection, rule).await?
    } else {
        CleanupCandidates::default()
    };

    Ok(HistoryCleanupPreview {
        previous: change.current(&history),
        change,
        checked_at,
        candidates,
    })
}

/// 在同一写事务内核对候选集合并删除。规则或候选记录变化时要求重新预览。
pub(crate) async fn apply_limit(
    app: &AppHandle,
    preview: HistoryCleanupPreview,
) -> Result<Settings> {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let store = app.state::<SettingsStore>();
    let before = store.snapshot();
    let stale = || {
        AppError::Clipboard(
            label(before.appearance.language, Key::HistoryCleanupChanged).to_owned(),
        )
    };
    if preview.change.current(&before.clipboard.history) != preview.previous
        || preview.checked_at > Utc::now()
    {
        return Err(stale());
    }

    let Some(rule) = preview
        .change
        .tightening(&before.clipboard.history, preview.checked_at)
    else {
        let next = store.update(preview.change.patch())?;
        crate::commands::emit_settings_updated(app, &next);
        return Ok(next);
    };

    let pool = app.state::<DatabaseState>().pool().await;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin history cleanup")?;
    if items::preview_history_cleanup(&mut tx, rule).await? != preview.candidates {
        return Err(stale());
    }
    let outcome = if preview.candidates.count == 0 {
        CleanupOutcome::default()
    } else {
        items::delete_history_candidates(&mut tx, rule).await?
    };

    // 设置落盘失败时 SQLite 回滚；SQL 提交失败时还原刚才那一项设置。
    let next = store.update(preview.change.patch())?;
    if let Err(err) = tx.commit().await {
        if let Err(rollback) = store.update(preview.previous.patch()) {
            log::error!("restore history limit after cleanup failure: {rollback}");
        }
        return Err(anyhow::Error::new(err)
            .context("failed to commit history cleanup")
            .into());
    }

    if outcome.removed > 0 {
        items::bump_write_epoch();
        publish_cleanup(app, &outcome);
    }
    crate::commands::emit_settings_updated(app, &next);

    Ok(next)
}

/// 启动历史清理后台任务：启动立即清理一次，之后按设置周期到点清理。
pub fn spawn(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        process_expired_once(&app).await;
        run_once(&app).await;
        let mut last_cleanup_at = Instant::now();
        let mut ticker = tokio::time::interval(SCHEDULER_TICK_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;

        loop {
            ticker.tick().await;
            process_expired_once(&app).await;
            let Some(interval) = cleanup_interval(&app) else {
                continue;
            };

            if last_cleanup_at.elapsed() < interval {
                continue;
            }

            run_once(&app).await;
            last_cleanup_at = Instant::now();
        }
    });
}

async fn process_expired_once(app: &AppHandle) {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let pool = app.state::<DatabaseState>().pool().await;
    match crate::db::recycle::process_expired(&pool).await {
        Ok(outcome) if outcome.removed > 0 => {
            remove_images(app, &outcome.image_files);
            if let Err(err) = app.emit(
                CLIPBOARD_UPDATED_EVENT,
                json!({ "cleanup": outcome.removed }),
            ) {
                log::warn!("emit expiry event failed: {err}");
            }
        }
        Ok(_) => {}
        Err(err) => log::warn!("process expired items failed: {err}"),
    }
    if let Some(store) = app.try_state::<ImageStore>() {
        if let Err(err) = crate::db::recycle::prune_recycle(&pool, &store).await {
            log::warn!("prune recycle bin failed: {err}");
        }
    }
}

/// 按当前设置定期清理历史。
async fn run_once(app: &AppHandle) {
    let paths = app.state::<StoragePaths>();
    let _guard = paths.switch_lock.lock().await;
    let history = match app.try_state::<SettingsStore>() {
        Some(store) => store.snapshot().clipboard.history,
        None => return,
    };

    let cutoff = retention_cutoff(&history.retention, Utc::now());
    let max = (history.max_count > 0).then_some(history.max_count);

    if cutoff.is_none() && max.is_none() {
        return;
    }

    let pool = app.state::<DatabaseState>().pool().await;
    match cleanup_history(&pool, cutoff, max).await {
        Ok(outcome) if outcome.removed == 0 => {}
        Ok(outcome) => publish_cleanup(app, &outcome),
        Err(err) => log::warn!("history cleanup failed: {err}"),
    }
}

fn publish_cleanup(app: &AppHandle, outcome: &CleanupOutcome) {
    remove_images(app, &outcome.image_files);
    log::info!("history cleanup removed {} item(s)", outcome.removed);
    if let Err(err) = app.emit(
        CLIPBOARD_UPDATED_EVENT,
        json!({ "cleanup": outcome.removed }),
    ) {
        log::warn!("emit cleanup event failed: {err}");
    }
}

/// 读取当前清理周期。`0` 表示关闭周期性清理。
fn cleanup_interval(app: &AppHandle) -> Option<Duration> {
    let store = app.try_state::<SettingsStore>()?;
    let hours = store.snapshot().clipboard.history.cleanup_interval_hours;

    if hours == 0 {
        return None;
    }

    Some(Duration::from_secs(u64::from(hours) * 60 * 60))
}

/// 删除被清理图片记录的落盘文件（原图 + 缩略图）。`ImageStore` 未注册或单个文件删除失败
/// 都只记日志、不阻断——清理本身已成功，残留文件最坏只是占用磁盘，不影响功能。
fn remove_images(app: &AppHandle, file_names: &[String]) {
    if file_names.is_empty() {
        return;
    }
    let Some(store) = app.try_state::<ImageStore>() else {
        log::warn!(
            "image store unavailable; skip removing {} image file(s)",
            file_names.len()
        );
        return;
    };
    for file_name in file_names {
        if let Err(err) = store.remove(file_name) {
            log::warn!("remove cleaned image {file_name} failed: {err}");
        }
    }
}

/// `Retention` → 绝对截止时间。`Forever` 或 `value == 0` 表示禁用。
/// 月份近似按 30 天处理（与前端展示口径一致，不引日历库）。
fn retention_cutoff(r: &Retention, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if r.value == 0 {
        return None;
    }
    let hours_per_unit = match r.unit {
        RetentionUnit::Forever => return None,
        RetentionUnit::Hours => 1,
        RetentionUnit::Days => 24,
        RetentionUnit::Weeks => 24 * 7,
        RetentionUnit::Months => 24 * 30,
    };
    now.checked_sub_signed(ChronoDuration::try_hours(
        i64::from(r.value) * hours_per_unit,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).unwrap()
    }

    #[test]
    fn only_tightened_history_limit_can_clean_immediately() {
        let retention = |value| Retention {
            value,
            unit: RetentionUnit::Days,
        };
        let current = History {
            retention: retention(30),
            max_count: 2,
            cleanup_interval_hours: 0,
        };
        assert!(HistoryLimitChange::Retention(retention(60))
            .tightening(&current, now())
            .is_none());
        assert!(HistoryLimitChange::MaxCount(5)
            .tightening(&current, now())
            .is_none());
        assert!(HistoryLimitChange::MaxCount(0)
            .tightening(&current, now())
            .is_none());
        assert!(matches!(
            HistoryLimitChange::Retention(retention(7)).tightening(&current, now()),
            Some(HistoryCleanupRule::OlderThan(_))
        ));
        assert!(matches!(
            HistoryLimitChange::MaxCount(1).tightening(&current, now()),
            Some(HistoryCleanupRule::KeepLatest(1))
        ));
        assert!(retention_cutoff(
            &Retention {
                value: u32::MAX,
                unit: RetentionUnit::Months
            },
            now()
        )
        .is_none());
    }

    #[test]
    fn retention_cutoff_returns_none_when_disabled() {
        assert!(retention_cutoff(
            &Retention {
                value: 0,
                unit: RetentionUnit::Days
            },
            now()
        )
        .is_none());
        assert!(retention_cutoff(
            &Retention {
                value: 7,
                unit: RetentionUnit::Forever
            },
            now()
        )
        .is_none());
    }

    #[test]
    fn retention_cutoff_subtracts_by_unit() {
        let n = now();
        assert_eq!(
            retention_cutoff(
                &Retention {
                    value: 2,
                    unit: RetentionUnit::Hours
                },
                n
            ),
            Some(n - ChronoDuration::hours(2))
        );
        assert_eq!(
            retention_cutoff(
                &Retention {
                    value: 3,
                    unit: RetentionUnit::Days
                },
                n
            ),
            Some(n - ChronoDuration::days(3))
        );
        assert_eq!(
            retention_cutoff(
                &Retention {
                    value: 1,
                    unit: RetentionUnit::Weeks
                },
                n
            ),
            Some(n - ChronoDuration::weeks(1))
        );
        assert_eq!(
            retention_cutoff(
                &Retention {
                    value: 1,
                    unit: RetentionUnit::Months
                },
                n
            ),
            Some(n - ChronoDuration::days(30))
        );
    }
}
