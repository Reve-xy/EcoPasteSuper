//! 备份相关命令：导出 `.ecopastebak` 与接收壳识别。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::backup::{
    BackupContainerMode, BackupReceiveSource, BackupReceivedPayload, ExportHistoryBackupOptions,
    ExportHistoryBackupResult, ImportHistoryBackupInput, ImportHistoryBackupOptions,
    ImportHistoryBackupResult,
};
use crate::core::{AppError, Result};
use crate::db::DatabaseState;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InspectHistoryBackupInput {
    pub path: String,
    #[serde(default)]
    pub source: Option<BackupReceiveSourceInput>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupReceiveSourceInput {
    DragDrop,
    OpenFile,
}

impl From<BackupReceiveSourceInput> for BackupReceiveSource {
    fn from(value: BackupReceiveSourceInput) -> Self {
        match value {
            BackupReceiveSourceInput::DragDrop => BackupReceiveSource::DragDrop,
            BackupReceiveSourceInput::OpenFile => BackupReceiveSource::OpenFile,
        }
    }
}

/// 导出当前历史数据为 `.ecopastebak` 备份包。
#[tauri::command]
pub async fn export_history_backup(
    app: AppHandle,
    target_path: String,
    options: ExportHistoryBackupOptions,
) -> Result<ExportHistoryBackupResult> {
    crate::backup::export_history_backup(&app, target_path, options).await
}

/// 识别备份文件并广播给偏好页；不解密、不导入。
#[tauri::command]
pub async fn inspect_history_backup(
    app: AppHandle,
    input: InspectHistoryBackupInput,
) -> Result<BackupContainerMode> {
    let path = PathBuf::from(input.path);
    let mode = crate::backup::inspect_backup_file(&path)
        .map_err(|err| crate::i18n::commands::localize(err, crate::i18n::current_language(&app)))?;
    let source = input
        .source
        .map(BackupReceiveSource::from)
        .unwrap_or(BackupReceiveSource::DragDrop);

    crate::backup::emit_received_backup(&app, path, source)?;

    Ok(mode)
}

/// 取走偏好窗口重建前暂存的备份接收事件。偏好窗口空闲销毁后再触发备份打开时，
/// 事件无法 push 给尚未挂载的前端，改由前端重建后主动拉取。无暂存时返回 `null`。
#[tauri::command]
pub async fn take_pending_backup() -> Option<BackupReceivedPayload> {
    crate::backup::take_pending_backup()
}

/// 导入 `.ecopastebak` 备份包；合并立即写入，覆盖热替换当前数据。
#[tauri::command]
pub async fn import_history_backup(
    app: AppHandle,
    db: tauri::State<'_, DatabaseState>,
    input: ImportHistoryBackupInput,
    options: ImportHistoryBackupOptions,
) -> Result<ImportHistoryBackupResult> {
    crate::backup::import_history_backup(&app, &db, input, options).await
}

use crate::backup::s3::{S3BackupConfig, S3ConfigView};

/// 立即备份的结果。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S3BackupOutcome {
    pub file_name: String,
    pub total_bytes: u64,
}
/// 读取 S3 备份配置；密钥与密码以掩码返回（空串 + has 标记），不回传明文。
#[tauri::command]
pub async fn get_s3_backup_config(app: AppHandle) -> Result<S3ConfigView> {
    use crate::backup::{s3, sync};

    let config = crate::backup::s3::load_config(&app);

    Ok(S3ConfigView {
        configured: crate::backup::s3::validate_config(&config).is_ok(),
        provider: if config.provider == "webdav" {
            "webdav".to_owned()
        } else {
            "s3".to_owned()
        },
        endpoint: config.endpoint.clone(),
        region: config.region.clone(),
        bucket: config.bucket.clone(),
        prefix: config.prefix.clone(),
        webdav_url: config.webdav_url.clone(),
        webdav_username: config.webdav_username.clone(),
        retention_count: config.retention_count,
        interval_hours: config.interval_hours,
        last_backup_at: config.last_backup_at.clone(),
        last_backup_failed: config.last_backup_failed,
        last_backup_attempt_at: config.last_backup_attempt(),
        has_access_key: !config.access_key_id.is_empty(),
        has_secret_key: !config.secret_access_key.is_empty(),
        has_webdav_password: !config.webdav_password.is_empty(),
        has_password: !config.backup_password.is_empty(),
        sync_interval_hours: config.sync_interval_hours,
        last_sync_at: config.last_sync_at.clone(),
        last_sync_failed: config.last_sync_failed,
        last_sync_attempt_at: config.last_sync_attempt_at.clone(),
        last_sync_error: config.last_sync_error.clone(),
        sync_scope: config.sync_scope.clone(),
        s3_ready: s3::validate_connection(&config, s3::CloudProvider::S3).is_ok(),
        webdav_ready: s3::validate_connection(&config, s3::CloudProvider::Webdav).is_ok(),
        target_settings: config.target_settings_view(),
        sync_running: sync::is_running(),
        last_sync_summary: sync::last_summary(&app, &config)?,
        automation: config.automation_view(),
    })
}

/// 保存 S3 备份配置；敏感字段传空串表示保留旧值（前端“已配置”态不重输）。
#[tauri::command]
pub async fn set_s3_backup_config(app: AppHandle, patch: S3BackupConfig) -> Result<()> {
    let gate = crate::backup::sync::config_guard(&app)?;
    crate::backup::s3::merge_save(&app, &patch, crate::i18n::current_language(&app))?;
    drop(gate);
    crate::backup::sync::notify(&app);
    Ok(())
}

#[tauri::command]
pub async fn update_cloud_sync(
    app: AppHandle,
    change: crate::backup::s3::CloudSyncChange,
) -> Result<S3ConfigView> {
    let gate = crate::backup::sync::config_guard(&app)?;
    crate::backup::s3::update_cloud_sync(&app, change, crate::i18n::current_language(&app))?;
    drop(gate);
    notify_cloud_settings_changed(&app);
    get_s3_backup_config(app).await
}

pub(super) fn notify_cloud_settings_changed(app: &AppHandle) {
    if let Err(error) = crate::tray::rebuild_menu(app) {
        log::warn!("refresh tray after cloud configuration changed: {error}");
    }
    crate::backup::sync::notify(app);
}

#[tauri::command]
pub async fn test_cloud_sync_connection(
    app: AppHandle,
    connection: crate::backup::s3::CloudConnection,
) -> Result<u64> {
    let lang = crate::i18n::current_language(&app);
    crate::backup::s3::test_cloud_connection(&app, connection, lang).await
}

/// 断开指定云端目标。旧调用省略目标时断开当前目标。
#[tauri::command]
pub async fn clear_s3_backup_config(
    app: AppHandle,
    provider: Option<crate::backup::s3::CloudProvider>,
) -> Result<()> {
    let gate = crate::backup::sync::config_guard(&app)?;
    crate::backup::s3::clear_config(&app, provider, crate::i18n::current_language(&app))?;
    drop(gate);
    notify_cloud_settings_changed(&app);
    Ok(())
}

/// 连通性测试：用传入配置（可含未保存的新值）LIST 一次，返回耗时毫秒。
#[tauri::command]
pub async fn test_s3_connection(app: AppHandle, config: S3BackupConfig) -> Result<u64> {
    let mut resolved = config;
    // 敏感字段为空时用已存值补齐，支持“改端点后直接测试”。
    let saved = crate::backup::s3::load_config(&app);
    if resolved.backup_password.is_empty() {
        resolved.backup_password = saved
            .options_for(resolved.active_provider())
            .backup_password
            .clone();
    }
    if resolved.access_key_id.is_empty() {
        resolved.access_key_id = saved.access_key_id;
    }
    if resolved.secret_access_key.is_empty() {
        resolved.secret_access_key = saved.secret_access_key;
    }
    if resolved.webdav_password.is_empty() {
        resolved.webdav_password = saved.webdav_password;
    }
    let lang = crate::i18n::current_language(&app);
    // 先按当前语言报出缺填的字段，再触网。
    crate::backup::s3::validate_config(&resolved)
        .map_err(|err| AppError::Clipboard(err.message(lang)))?;
    crate::backup::s3::test_connection(&resolved, lang).await
}

/// 立即备份：导出（强制加密）→ 上传 → 保留策略清旧。返回对象键与字节数。
/// `op_id` 由前端生成并透传到全部进度事件，旧任务的事件不会影响新弹窗。
#[tauri::command]
pub async fn s3_backup_now(
    app: AppHandle,
    op_id: Option<String>,
    plan: Option<crate::backup::s3::SnapshotPlan>,
) -> Result<S3BackupOutcome> {
    let (key, bytes) = crate::backup::s3::backup_now(&app, op_id.as_deref(), plan).await?;
    {
        use tauri::Emitter;
        let _ = app.emit(
            crate::backup::s3::S3_PROGRESS_EVENT,
            serde_json::json!({"stage": "done", "progress": 100, "opId": op_id}),
        );
    }

    Ok(S3BackupOutcome {
        file_name: key,
        total_bytes: bytes,
    })
}

/// 立即增量同步：推送本机变更、拉取并合并其它设备的变更；返回统计供 toast 展示。
/// `busy = true` 表示已有一轮同步在途（手动 / 定时共用互斥），本次未执行。
#[tauri::command]
pub async fn sync_clipboard_now(app: AppHandle) -> Result<crate::backup::sync::SyncNowResult> {
    crate::backup::sync::sync_now(&app).await
}

/// 列出远端备份（时间倒序）。
#[tauri::command]
pub async fn list_s3_backups(app: AppHandle) -> Result<Vec<crate::backup::s3::S3BackupEntry>> {
    crate::backup::s3::list_backups(&app, crate::i18n::current_language(&app)).await
}

#[tauri::command]
pub async fn upload_cloud_preferences(
    app: AppHandle,
    provider: crate::backup::s3::CloudProvider,
) -> Result<()> {
    use crate::backup::profile;
    profile::upload(&app, provider)
        .await
        .map_err(|error| profile::translate(&app, error))
}

#[tauri::command]
pub async fn preview_cloud_preferences(
    app: AppHandle,
    provider: crate::backup::s3::CloudProvider,
) -> Result<crate::backup::profile::Preview> {
    use crate::backup::profile;
    profile::preview(&app, provider)
        .await
        .map_err(|error| profile::translate(&app, error))
}

#[tauri::command]
pub async fn apply_cloud_preferences(
    app: AppHandle,
    provider: crate::backup::s3::CloudProvider,
    revision: String,
    sections: Vec<crate::backup::profile::PreferenceSection>,
) -> Result<()> {
    use crate::backup::profile;
    profile::apply(&app, provider, &revision, &sections)
        .await
        .map_err(|error| profile::translate(&app, error))
}

/// 下载远端备份并用已存密码导入；strategy 决定合并或覆盖。
#[tauri::command]
pub async fn restore_s3_backup(
    app: AppHandle,
    db: tauri::State<'_, DatabaseState>,
    file_name: String,
    strategy: crate::backup::BackupImportStrategy,
    op_id: Option<String>,
    restore_settings: Option<bool>,
) -> Result<crate::backup::ImportHistoryBackupResult> {
    use tauri::Emitter;
    let _ = app.emit(
        crate::backup::s3::S3_PROGRESS_EVENT,
        serde_json::json!({"stage": "download", "progress": 30, "opId": op_id}),
    );
    let config = crate::backup::s3::load_config(&app);
    let path = crate::backup::s3::download_backup(
        &config,
        crate::i18n::current_language(&app),
        &file_name,
    )
    .await?;

    let input = crate::backup::ImportHistoryBackupInput {
        path: path.to_string_lossy().into_owned(),
        password: Some(config.backup_password),
    };
    let options = crate::backup::ImportHistoryBackupOptions {
        strategy,
        restore_settings: restore_settings.unwrap_or_default(),
    };

    let _ = app.emit(
        crate::backup::s3::S3_PROGRESS_EVENT,
        serde_json::json!({"stage": "import", "progress": 70, "opId": op_id}),
    );
    let result = crate::backup::import_history_backup(&app, &db, input, options).await;
    // 失败不发「done」——否则进度条在报错的同时显示完成。改发 error 阶段让前端收起进度。
    let stage = if result.is_ok() { "done" } else { "error" };
    let _ = app.emit(
        crate::backup::s3::S3_PROGRESS_EVENT,
        serde_json::json!({"stage": stage, "progress": 100, "opId": op_id}),
    );

    std::fs::remove_file(&path).ok();
    result
}

/// 删除远端备份。
#[tauri::command]
pub async fn delete_s3_backup(app: AppHandle, file_name: String) -> Result<()> {
    crate::backup::s3::delete_backup(&app, crate::i18n::current_language(&app), &file_name).await
}
