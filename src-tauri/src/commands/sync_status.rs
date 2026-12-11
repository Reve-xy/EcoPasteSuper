//! 同步状态与执行记录命令（Y01）。
//! 后端状态事实来源：云端配置（last_sync_at / attempt / failed）+ 当前目标的 SyncState
//! （设备 / 游标 / 拉取进度），窗口重建后可重新读取。

use serde::Serialize;
use tauri::AppHandle;

use crate::core::Result;

/// 同步状态摘要（Y01）：主窗口紧凑状态与详情页共用一份事实。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusView {
    pub configured: bool,
    pub last_sync_at: Option<String>,
    pub last_sync_attempt_at: Option<String>,
    pub last_sync_failed: bool,
    /// 上次同步失败的可读原因；失败标记存在期间持久可见。
    pub last_sync_error: Option<String>,
    /// 下次定时同步的判定：距上次成功的间隔与设置周期。
    pub interval_hours: u32,
    pub sync_due_now: bool,
    pub device_id: Option<String>,
    pub next_push_seq: u64,
    pub pulled_devices: usize,
}

/// 读取同步状态（不触网）：汇总当前云端配置和该目标的本地进度。
#[tauri::command]
pub async fn get_clipboard_sync_status(app: AppHandle) -> Result<SyncStatusView> {
    let config = crate::backup::s3::load_config(&app);
    let configured = crate::backup::s3::validate_config(&config).is_ok();

    let sync_due_now = crate::backup::s3::sync_due(&config, chrono::Utc::now());
    let state = if configured {
        crate::backup::sync::load_state(&app, &config)?
    } else {
        Default::default()
    };

    Ok(SyncStatusView {
        configured,
        last_sync_at: config.last_sync_at.clone(),
        last_sync_attempt_at: config.last_sync_attempt_at.clone(),
        last_sync_failed: config.last_sync_failed,
        last_sync_error: config.last_sync_error.clone(),
        interval_hours: config.sync_interval_hours,
        sync_due_now,
        device_id: state.device_id.clone(),
        next_push_seq: state.next_push_seq,
        pulled_devices: state.pulled.len(),
    })
}
