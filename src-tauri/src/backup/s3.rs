//! S3 兼容云端备份：配置 / 凭据存取 / 上传下载 / 保留策略。
//!
//! 端到端加密模型：上传内容永远是现有导出管线产出的加密 `.ecopastebak`
//! （Argon2id + XChaCha20-Poly1305），S3 侧只存密文；AK/SK 仅授权访问桶，
//! 备份密码独立保护内容。两套连接分别存入系统凭据库，普通设置随应用保存。

use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, Utc};
use object_store::aws::AmazonS3Builder;
use object_store::path::Path as StorePath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

pub use super::schedule::Schedule;
use super::schedule::{timestamp, SavedSchedule};
pub use super::snapshot::{SnapshotMode, SnapshotPlan};
use super::{app_error_detail_value, app_error_value};
use super::{snapshot, webdav};
use crate::core::{AppError, Result};
use crate::db::sync_scope::SyncScope;
use crate::i18n::commands::{localize, Key};
use crate::settings::Language;

mod storage;

/// 沿用已发布的凭据命名，旧版整份配置从 default 账户读取。
const KEYRING_SERVICE: &str = "EcoPasteSuper.S3Backup";
/// 备份 / 恢复进度事件；前端常量见 `src/constants/events.ts` 的 `TAURI_EVENT.S3_PROGRESS`。
pub const S3_PROGRESS_EVENT: &str = "s3://progress";
static CONFIG_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
static BACKUP_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const MAX_SYNC_INTERVAL_HOURS: u32 = 168;

/// 云端配置不完备的原因。文案在命令入口按当前语言翻译，调度等内部调用方只关心是否可用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigError {
    S3EndpointRequired,
    S3BucketRequired,
    S3CredentialsRequired,
    WebdavEndpointRequired,
    WebdavCredentialsRequired,
    BackupPasswordTooShort,
}

impl ConfigError {
    /// 返回面向用户的根因文案。
    pub(crate) fn message(self, lang: crate::settings::Language) -> String {
        use crate::i18n::commands::{label, Key};

        let key = match self {
            Self::S3EndpointRequired => Key::CloudEndpointRequired,
            Self::S3BucketRequired => Key::CloudBucketRequired,
            Self::S3CredentialsRequired => Key::CloudCredentialsRequired,
            Self::WebdavEndpointRequired => Key::CloudWebdavEndpointRequired,
            Self::WebdavCredentialsRequired => Key::CloudWebdavCredentialsRequired,
            Self::BackupPasswordTooShort => Key::CloudBackupPasswordTooShort,
        };

        label(lang, key).to_owned()
    }
}

/// 读取配置的回传视图：敏感字段掩码化（空串 + has 标记）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S3ConfigView {
    pub configured: bool,
    pub provider: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub webdav_url: String,
    pub webdav_username: String,
    pub retention_count: u32,
    pub interval_hours: u32,
    pub last_backup_at: Option<String>,
    pub last_backup_failed: bool,
    pub last_backup_attempt_at: Option<String>,
    pub has_access_key: bool,
    pub has_secret_key: bool,
    pub has_webdav_password: bool,
    pub has_password: bool,
    pub sync_interval_hours: u32,
    pub last_sync_at: Option<String>,
    pub last_sync_failed: bool,
    pub last_sync_attempt_at: Option<String>,
    pub last_sync_error: Option<String>,
    pub sync_scope: SyncScope,
    pub s3_ready: bool,
    pub webdav_ready: bool,
    pub target_settings: CloudTargetSettingsView,
    pub sync_running: bool,
    pub last_sync_summary: Option<super::sync::SyncSummary>,
    pub automation: CloudAutomationView,
}
/// 云同步运行时配置，包含两套目标和当前目标的投影。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct S3BackupConfig {
    /// 云端 provider：`"s3"`（默认，兼容旧配置）或 `"webdav"`。
    pub provider: String,
    /// S3 兼容端点，如 https://<account>.r2.cloudflarestorage.com 或 http://127.0.0.1:9000。
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// 对象键前缀（模拟子目录），如 ecopaste/。
    pub prefix: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// WebDAV 端点，如 https://dav.jianguoyun.com/dav/（provider = webdav 时生效）。
    pub webdav_url: String,
    /// WebDAV 用户名（坚果云为邮箱，应用密码走 `webdav_password`）。
    pub webdav_username: String,
    /// WebDAV 应用密码（空串 = 保留旧值，与 secret 同一合并语义）。
    pub webdav_password: String,
    /// 备份内容加密密码（与导出密码同一体系）；自动备份静默使用。
    pub backup_password: String,
    /// 远端最多保留份数；0 = 不限制。
    pub retention_count: u32,
    /// 自动备份间隔（小时）；0 = 关闭自动备份。
    pub interval_hours: u32,
    /// 上次成功备份时间（RFC3339）；调度与 UI 状态展示用。
    pub last_backup_at: Option<String>,
    /// 上次调度备份是否失败（托盘警示）。
    pub last_backup_failed: bool,
    /// 增量同步自动间隔（小时）；0 = 仅手动同步。
    pub sync_interval_hours: u32,
    pub sync_scope: SyncScope,
    /// 上次同步**成功**时间（RFC3339）；调度到期计算以此为准，失败不覆盖。
    pub last_sync_at: Option<String>,
    /// 上次同步是否失败（托盘警示）。
    pub last_sync_failed: bool,
    /// 上次同步尝试时间（RFC3339），无论成败都更新；与成功时间分开表达。
    pub last_sync_attempt_at: Option<String>,
    /// 上次同步失败的可读原因（截断）；成功时清空。供状态展示持久可见。
    pub last_sync_error: Option<String>,
    /// 缺失表示旧版共用设置。顶层字段保留为当前目标的快照，供备份和同步流程读用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) provider_settings: Option<CloudProviderSettings>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CloudOptions {
    pub prefix: String,
    pub backup_password: String,
    pub retention_count: u32,
    pub interval_hours: u32,
    pub sync_interval_hours: u32,
    pub sync_scope: SyncScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_schedule: Option<SavedSchedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sync_schedule: Option<SavedSchedule>,
    snapshot: SnapshotPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    backup_status: Option<BackupStatus>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct BackupStatus {
    destination: String,
    attempt: Option<String>,
    success: Option<String>,
    failed: bool,
}

impl CloudOptions {
    fn from_active(config: &S3BackupConfig) -> Self {
        Self {
            prefix: config.prefix.clone(),
            backup_password: config.backup_password.clone(),
            retention_count: config.retention_count,
            interval_hours: config.interval_hours,
            sync_interval_hours: config.sync_interval_hours,
            sync_scope: config.sync_scope.clone(),
            ..Self::default()
        }
    }

    fn project(self, config: &mut S3BackupConfig) {
        config.prefix = self.prefix;
        config.backup_password = self.backup_password;
        config.retention_count = self.retention_count;
        config.interval_hours = self.interval_hours;
        config.sync_interval_hours = self.sync_interval_hours;
        config.sync_scope = self.sync_scope;
    }

    fn apply_automation(&mut self, input: CloudAutomationInput) {
        let now = Utc::now();
        if self.backup_schedule.as_ref().map_or_else(
            || Schedule::from_hours(self.interval_hours) != input.backup,
            |saved| saved.schedule != input.backup,
        ) {
            self.interval_hours = input.backup.legacy_hours();
            self.backup_schedule = Some(SavedSchedule {
                schedule: input.backup,
                enabled_at: now,
            });
        }
        if self.sync_schedule.as_ref().map_or_else(
            || Schedule::from_hours(self.sync_interval_hours) != input.sync,
            |saved| saved.schedule != input.sync,
        ) {
            self.sync_interval_hours = input.sync.legacy_hours();
            self.sync_schedule = Some(SavedSchedule {
                schedule: input.sync,
                enabled_at: now,
            });
        }
        self.snapshot = input.snapshot;
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAutomationInput {
    backup: Schedule,
    sync: Schedule,
    snapshot: SnapshotPlan,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudAutomationView {
    #[serde(flatten)]
    settings: CloudAutomationInput,
    next_backup_at: Option<DateTime<Utc>>,
    next_sync_at: Option<DateTime<Utc>>,
}

impl CloudAutomationInput {
    fn from_options(options: &CloudOptions) -> Self {
        Self {
            backup: options.backup_schedule.as_ref().map_or_else(
                || Schedule::from_hours(options.interval_hours),
                |saved| saved.schedule.clone(),
            ),
            sync: options.sync_schedule.as_ref().map_or_else(
                || Schedule::from_hours(options.sync_interval_hours),
                |saved| saved.schedule.clone(),
            ),
            snapshot: options.snapshot.clone(),
        }
    }

    fn validate(&self, lang: Language) -> Result<()> {
        let now = Utc::now();
        if !self.backup.valid(now) || !self.sync.valid(now) {
            return Err(localize(app_error_value(Key::CloudScheduleInvalid), lang));
        }
        validate_snapshot(&self.snapshot, lang)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct CloudProviderSettings {
    s3: CloudOptions,
    webdav: CloudOptions,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudOptionsView {
    prefix: String,
    has_password: bool,
    retention_count: u32,
    interval_hours: u32,
    sync_interval_hours: u32,
}

impl From<&CloudOptions> for CloudOptionsView {
    fn from(options: &CloudOptions) -> Self {
        Self {
            prefix: options.prefix.clone(),
            has_password: !options.backup_password.is_empty(),
            retention_count: options.retention_count,
            interval_hours: options.interval_hours,
            sync_interval_hours: options.sync_interval_hours,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CloudTargetSettingsView {
    s3: CloudOptionsView,
    webdav: CloudOptionsView,
}

impl S3BackupConfig {
    /// 旧配置中用过的连接继承原目录和密码，未配置的另一种连接从默认设置开始。
    pub(crate) fn options_for(&self, provider: CloudProvider) -> Cow<'_, CloudOptions> {
        if let Some(settings) = &self.provider_settings {
            return Cow::Borrowed(match provider {
                CloudProvider::S3 => &settings.s3,
                CloudProvider::Webdav => &settings.webdav,
            });
        }
        if self.active_provider() == provider || validate_connection(self, provider).is_ok() {
            Cow::Owned(CloudOptions::from_active(self))
        } else {
            Cow::Owned(CloudOptions::default())
        }
    }

    fn initialize_provider_settings(&mut self) {
        if self.provider_settings.is_none() {
            self.provider_settings = Some(CloudProviderSettings {
                s3: self.options_for(CloudProvider::S3).into_owned(),
                webdav: self.options_for(CloudProvider::Webdav).into_owned(),
            });
            if self.last_backup_at.is_some() || self.last_backup_failed {
                let provider = self.active_provider();
                let mut options = self.options_for(provider).into_owned();
                options.backup_status = Some(BackupStatus {
                    destination: sync_destination(self).to_hex().to_string(),
                    attempt: self.last_backup_at.clone(),
                    success: self.last_backup_at.clone(),
                    failed: self.last_backup_failed,
                });
                self.save_options(provider, options);
            }
        }
    }

    fn save_options(&mut self, provider: CloudProvider, options: CloudOptions) {
        self.initialize_provider_settings();
        if self.active_provider() == provider {
            options.clone().project(self);
        }
        let settings = self
            .provider_settings
            .as_mut()
            .expect("initialized cloud settings");
        match provider {
            CloudProvider::S3 => settings.s3 = options,
            CloudProvider::Webdav => settings.webdav = options,
        }
    }

    fn select_provider(&mut self, provider: CloudProvider) {
        self.options_for(provider).into_owned().project(self);
        self.provider = provider.name().to_owned();
    }

    pub(crate) fn active_provider(&self) -> CloudProvider {
        if self.provider == "webdav" {
            CloudProvider::Webdav
        } else {
            CloudProvider::S3
        }
    }

    pub(crate) fn target_settings_view(&self) -> CloudTargetSettingsView {
        CloudTargetSettingsView {
            s3: self.options_for(CloudProvider::S3).as_ref().into(),
            webdav: self.options_for(CloudProvider::Webdav).as_ref().into(),
        }
    }

    pub(crate) fn automation_view(&self) -> CloudAutomationView {
        let now = Utc::now();
        CloudAutomationView {
            settings: CloudAutomationInput::from_options(
                self.options_for(self.active_provider()).as_ref(),
            ),
            next_backup_at: next_backup(self, now),
            next_sync_at: next_sync(self, now),
        }
    }

    pub(crate) fn last_backup_attempt(&self) -> Option<String> {
        self.options_for(self.active_provider())
            .backup_status
            .as_ref()
            .filter(|report| report.destination == sync_destination(self).to_hex().as_str())
            .and_then(|report| report.attempt.clone())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CloudProvider {
    S3,
    Webdav,
}

impl CloudProvider {
    fn name(self) -> &'static str {
        match self {
            Self::S3 => "s3",
            Self::Webdav => "webdav",
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(
    tag = "provider",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum CloudConnection {
    S3 {
        endpoint: String,
        bucket: String,
        region: String,
        access_key_id: String,
        secret_access_key: String,
    },
    Webdav {
        url: String,
        username: String,
        password: String,
    },
}

impl CloudConnection {
    fn from_saved(config: &S3BackupConfig, provider: CloudProvider) -> Self {
        match provider {
            CloudProvider::S3 => Self::S3 {
                endpoint: config.endpoint.clone(),
                bucket: config.bucket.clone(),
                region: config.region.clone(),
                access_key_id: config.access_key_id.clone(),
                secret_access_key: config.secret_access_key.clone(),
            },
            CloudProvider::Webdav => Self::Webdav {
                url: config.webdav_url.clone(),
                username: config.webdav_username.clone(),
                password: config.webdav_password.clone(),
            },
        }
    }

    pub(super) fn provider(&self) -> CloudProvider {
        match self {
            Self::S3 { .. } => CloudProvider::S3,
            Self::Webdav { .. } => CloudProvider::Webdav,
        }
    }

    fn has_credentials(&self) -> bool {
        match self {
            Self::S3 {
                access_key_id,
                secret_access_key,
                ..
            } => !access_key_id.is_empty() && !secret_access_key.is_empty(),
            Self::Webdav { password, .. } => !password.is_empty(),
        }
    }

    /// 填充所编辑的连接。空白凭据沿用已保存值。
    fn apply(self, next: &mut S3BackupConfig) -> CloudProvider {
        match self {
            Self::S3 {
                endpoint,
                bucket,
                region,
                access_key_id,
                secret_access_key,
            } => {
                next.endpoint = endpoint.trim().to_owned();
                next.bucket = bucket.trim().to_owned();
                next.region = region.trim().to_owned();
                if !access_key_id.is_empty() {
                    next.access_key_id = access_key_id;
                }
                if !secret_access_key.is_empty() {
                    next.secret_access_key = secret_access_key;
                }
                CloudProvider::S3
            }
            Self::Webdav {
                url,
                username,
                password,
            } => {
                next.webdav_url = url.trim().to_owned();
                next.webdav_username = username.trim().to_owned();
                if !password.is_empty() {
                    next.webdav_password = password;
                }
                CloudProvider::Webdav
            }
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortableCloudConfig {
    pub(super) connection: CloudConnection,
    prefix: String,
    backup_password: String,
    sync_scope: SyncScope,
    sync_interval_hours: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    automation: Option<Box<CloudAutomationInput>>,
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CloudSyncChange {
    SaveConnection {
        connection: CloudConnection,
    },
    SaveTarget {
        connection: CloudConnection,
        prefix: String,
        backup_password: String,
    },
    SelectProvider {
        provider: CloudProvider,
    },
    #[serde(alias = "saveShared")]
    SaveStorage {
        provider: Option<CloudProvider>,
        prefix: String,
        backup_password: String,
    },
    SaveScope {
        provider: Option<CloudProvider>,
        scope: SyncScope,
        interval_hours: u32,
    },
    SaveAutomation {
        provider: CloudProvider,
        automation: CloudAutomationInput,
    },
}

/// 读取配置；未配置或存储暂不可用时返回默认视图。
pub fn load_config(app: &AppHandle) -> S3BackupConfig {
    let _gate = CONFIG_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    read_config(app).unwrap_or_default()
}

fn read_config(app: &AppHandle) -> anyhow::Result<S3BackupConfig> {
    storage::ConfigStore::new(app)?.read()
}

fn decode_config(json: &str) -> anyhow::Result<S3BackupConfig> {
    let mut config: S3BackupConfig = serde_json::from_str(json)
        .map_err(|_| anyhow::anyhow!("stored cloud configuration could not be decoded"))?;
    config.initialize_provider_settings();
    config.select_provider(config.active_provider());
    Ok(config)
}

/// 写入和导出须区分未设置与存储暂不可用，避免用默认配置覆盖原连接。
fn read_config_for_transfer(app: &AppHandle) -> Result<S3BackupConfig> {
    read_config(app).map_err(|error| {
        log::warn!("could not read stored cloud configuration: {error:#}");
        app_error_value(Key::SyncConfigStoredUnavailable)
    })
}

/// 快照只包含指定连接和便于迁移的云同步设置。
pub(crate) fn export_config_file(
    app: &AppHandle,
    provider: CloudProvider,
    lang: Language,
) -> Result<PortableCloudConfig> {
    let _gate = CONFIG_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let config = read_config_for_transfer(app)?;
    validate_connection(&config, provider)
        .map_err(|error| AppError::Clipboard(error.message(lang)))?;
    let options = config.options_for(provider).into_owned();
    let automation = CloudAutomationInput::from_options(&options);
    Ok(PortableCloudConfig {
        connection: CloudConnection::from_saved(&config, provider),
        prefix: options.prefix,
        backup_password: options.backup_password,
        sync_scope: options.sync_scope,
        sync_interval_hours: options.sync_interval_hours,
        automation: Some(Box::new(automation)),
    })
}

/// 校验后一次写入对应连接与选中的云同步设置。
pub(crate) fn import_config_file(
    app: &AppHandle,
    imported: PortableCloudConfig,
    restore_cloud_settings: bool,
    lang: Language,
) -> Result<()> {
    let _gate = CONFIG_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let previous = read_config_for_transfer(app)?;
    let mut next = previous.clone();
    apply_imported_config(&mut next, imported, restore_cloud_settings, lang)?;
    save_destination_change(app, &previous, &mut next)
}

fn apply_imported_config(
    config: &mut S3BackupConfig,
    imported: PortableCloudConfig,
    restore_cloud_settings: bool,
    lang: Language,
) -> Result<()> {
    if !imported.connection.has_credentials() {
        return Err(app_error_value(Key::SyncConfigFileInvalid));
    }
    config.initialize_provider_settings();
    let had_target = validate_connection(config, config.active_provider()).is_ok();
    let provider = imported.connection.apply(config);
    validate_connection(config, provider)
        .map_err(|error| AppError::Clipboard(error.message(lang)))?;
    let mut options = config.options_for(provider).into_owned();
    if !imported.backup_password.is_empty() {
        validate_backup_password(&imported.backup_password)
            .map_err(|error| AppError::Clipboard(error.message(lang)))?;
    }
    options.prefix = imported.prefix.trim().trim_matches('/').to_owned();
    options.backup_password = imported.backup_password;
    if restore_cloud_settings {
        validate_sync_settings(&imported.sync_scope, imported.sync_interval_hours, lang)?;
        options.sync_scope = imported.sync_scope;
        options.sync_interval_hours = imported.sync_interval_hours;
        if let Some(automation) = imported.automation {
            automation.validate(lang)?;
            options.apply_automation(*automation);
        } else {
            options.sync_schedule = None;
        }
    }
    config.save_options(provider, options);
    if !had_target {
        config.select_provider(provider);
    }
    Ok(())
}

/// 正式版沿用已发布的条目；开发版按 bundle 标识隔离，不回读正式版凭据。
fn credential_service(identifier: &str, dev: bool) -> Cow<'static, str> {
    if dev {
        Cow::Owned(format!("{KEYRING_SERVICE}.dev.{identifier}"))
    } else {
        Cow::Borrowed(KEYRING_SERVICE)
    }
}

fn save_config(app: &AppHandle, previous: &S3BackupConfig, next: &S3BackupConfig) -> Result<()> {
    Ok(storage::ConfigStore::new(app)?.save(previous, next)?)
}

/// 旧备份表单的字段应用到表单选中的目标，空密码沿用该目标已保存的密码。
pub fn merge_save(
    app: &AppHandle,
    patch: &S3BackupConfig,
    lang: crate::settings::Language,
) -> Result<S3BackupConfig> {
    let _gate = CONFIG_GATE.lock().unwrap_or_else(|err| err.into_inner());
    let previous = read_config_for_transfer(app).map_err(|error| localize(error, lang))?;
    let mut current = previous.clone();
    let provider = patch.active_provider();
    CloudConnection::from_saved(patch, provider).apply(&mut current);
    let mut options = current.options_for(provider).into_owned();
    if !patch.backup_password.is_empty() {
        options.backup_password = patch.backup_password.clone();
    }
    options.prefix = patch.prefix.trim().trim_matches('/').to_owned();
    options.retention_count = patch.retention_count;
    if options.interval_hours != patch.interval_hours {
        options.backup_schedule = None;
    }
    if options.sync_interval_hours != patch.sync_interval_hours {
        options.sync_schedule = None;
    }
    options.interval_hours = patch.interval_hours;
    options.sync_interval_hours = patch.sync_interval_hours;
    current.save_options(provider, options);
    current.select_provider(provider);
    validate_config(&current).map_err(|err| AppError::Clipboard(err.message(lang)))?;

    save_destination_change(app, &previous, &mut current)?;
    Ok(current)
}

/// 云同步页面只更新选中目标的连接、存储或同步范围。
pub fn update_cloud_sync(app: &AppHandle, change: CloudSyncChange, lang: Language) -> Result<()> {
    let _gate = CONFIG_GATE.lock().unwrap_or_else(|err| err.into_inner());
    let previous = read_config_for_transfer(app).map_err(|error| localize(error, lang))?;
    let mut next = previous.clone();
    apply_cloud_change(&mut next, change, lang)?;
    save_destination_change(app, &previous, &mut next)
}

fn apply_cloud_change(
    next: &mut S3BackupConfig,
    change: CloudSyncChange,
    lang: Language,
) -> Result<()> {
    let invalid = |error: ConfigError| AppError::Clipboard(error.message(lang));
    next.initialize_provider_settings();
    match change {
        CloudSyncChange::SaveConnection { connection } => {
            let provider = connection.apply(next);
            validate_connection(next, provider).map_err(invalid)?;
        }
        CloudSyncChange::SaveTarget {
            connection,
            prefix,
            backup_password,
        } => {
            let provider = connection.apply(next);
            validate_connection(next, provider).map_err(invalid)?;
            apply_storage_options(next, provider, &prefix, backup_password).map_err(invalid)?;
        }
        CloudSyncChange::SelectProvider { provider } => {
            validate_connection(next, provider).map_err(invalid)?;
            next.select_provider(provider);
        }
        CloudSyncChange::SaveStorage {
            provider,
            prefix,
            backup_password,
        } => {
            let provider = provider.unwrap_or_else(|| next.active_provider());
            apply_storage_options(next, provider, &prefix, backup_password).map_err(invalid)?;
        }
        CloudSyncChange::SaveScope {
            provider,
            scope,
            interval_hours,
        } => {
            validate_sync_settings(&scope, interval_hours, lang)?;
            let provider = provider.unwrap_or_else(|| next.active_provider());
            let mut options = next.options_for(provider).into_owned();
            options.sync_scope = scope;
            options.sync_interval_hours = interval_hours;
            if options
                .sync_schedule
                .as_ref()
                .is_some_and(|saved| saved.schedule.legacy_hours() != interval_hours)
            {
                options.sync_schedule = None;
            }
            next.save_options(provider, options);
        }
        CloudSyncChange::SaveAutomation {
            provider,
            automation,
        } => {
            automation.validate(lang)?;
            let mut options = next.options_for(provider).into_owned();
            options.apply_automation(automation);
            next.save_options(provider, options);
        }
    }
    Ok(())
}

/// 应用单个服务的存放路径和加密密码。留空的密码沿用该服务已保存的值。
fn apply_storage_options(
    config: &mut S3BackupConfig,
    provider: CloudProvider,
    prefix: &str,
    backup_password: String,
) -> std::result::Result<(), ConfigError> {
    let mut options = config.options_for(provider).into_owned();
    if !backup_password.is_empty() {
        options.backup_password = backup_password;
    }
    validate_backup_password(&options.backup_password)?;
    options.prefix = prefix.trim().trim_matches('/').to_owned();
    config.save_options(provider, options);
    Ok(())
}

fn validate_sync_settings(scope: &SyncScope, interval_hours: u32, lang: Language) -> Result<()> {
    if !scope.valid() || interval_hours > MAX_SYNC_INTERVAL_HOURS {
        return Err(localize(app_error_value(Key::CloudSyncScopeInvalid), lang));
    }
    Ok(())
}

fn save_destination_change(
    app: &AppHandle,
    previous: &S3BackupConfig,
    next: &mut S3BackupConfig,
) -> Result<()> {
    if sync_destination(previous) != sync_destination(next) {
        super::sync::preserve_legacy_report(app, previous)?;
        let report = super::sync::load_report(app, next)?.unwrap_or_default();
        next.last_sync_at = report.last_success;
        next.last_sync_attempt_at = report.attempt;
        next.last_sync_failed = report.error.is_some();
        next.last_sync_error = report.error;
        let options = next.options_for(next.active_provider());
        let backup = options
            .backup_status
            .as_ref()
            .filter(|status| status.destination == sync_destination(next).to_hex().as_str());
        let success = backup.and_then(|status| status.success.clone());
        let failed = backup.is_some_and(|status| status.failed);
        next.last_backup_at = success;
        next.last_backup_failed = failed;
    }
    save_config(app, previous, next)
}

/// 测试当前表单的连接，不修改正在使用的目标，也不需要已经设置加密密码。
pub async fn test_cloud_connection(
    app: &AppHandle,
    connection: CloudConnection,
    lang: Language,
) -> Result<u64> {
    let mut config = load_config(app);
    let provider = connection.apply(&mut config);
    validate_connection(&config, provider).map_err(|err| AppError::Clipboard(err.message(lang)))?;
    config.select_provider(provider);
    test_connection(&config, lang).await
}

/// 断开指定目标并清空其本机凭据和设置。
pub fn clear_config(
    app: &AppHandle,
    provider: Option<CloudProvider>,
    lang: Language,
) -> Result<()> {
    let _gate = CONFIG_GATE.lock().unwrap_or_else(|err| err.into_inner());
    let previous = read_config_for_transfer(app).map_err(|error| localize(error, lang))?;
    let provider = provider.unwrap_or_else(|| previous.active_provider());
    let mut next = previous.clone();
    match provider {
        CloudProvider::S3 => {
            next.endpoint.clear();
            next.region.clear();
            next.bucket.clear();
            next.access_key_id.clear();
            next.secret_access_key.clear();
        }
        CloudProvider::Webdav => {
            next.webdav_url.clear();
            next.webdav_username.clear();
            next.webdav_password.clear();
        }
    }
    next.save_options(provider, CloudOptions::default());
    save_destination_change(app, &previous, &mut next)
}

/// 配置完备性校验（不触网）：按 provider 分派，备份 / 调度判定共用。
pub(crate) fn validate_config(config: &S3BackupConfig) -> std::result::Result<(), ConfigError> {
    validate_connection(config, config.active_provider())?;
    validate_backup_password(&config.backup_password)
}

pub(crate) fn validate_connection(
    config: &S3BackupConfig,
    provider: CloudProvider,
) -> std::result::Result<(), ConfigError> {
    if matches!(provider, CloudProvider::Webdav) {
        return validate_webdav(config);
    }
    if !valid_endpoint(&config.endpoint) {
        return Err(ConfigError::S3EndpointRequired);
    }
    if config.bucket.is_empty() {
        return Err(ConfigError::S3BucketRequired);
    }
    if config.access_key_id.is_empty() || config.secret_access_key.is_empty() {
        return Err(ConfigError::S3CredentialsRequired);
    }
    Ok(())
}

/// WebDAV 连接的完备性校验（不触网）。
fn validate_webdav(config: &S3BackupConfig) -> std::result::Result<(), ConfigError> {
    if !valid_endpoint(&config.webdav_url) {
        return Err(ConfigError::WebdavEndpointRequired);
    }
    if config.webdav_username.is_empty() || config.webdav_password.is_empty() {
        return Err(ConfigError::WebdavCredentialsRequired);
    }
    Ok(())
}

/// 云端端点为 HTTP(S) 基础 URL。身份凭据由专用字段配置。
fn valid_endpoint(endpoint: &str) -> bool {
    url::Url::parse(endpoint).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

/// 有效命名空间只取活跃 provider 的端点、账户、桶与对象前缀。
pub(crate) fn sync_destination(config: &S3BackupConfig) -> blake3::Hash {
    let (provider, endpoint, account, bucket) = if config.provider == "webdav" {
        ("webdav", &config.webdav_url, &config.webdav_username, "")
    } else {
        (
            "s3",
            &config.endpoint,
            &config.access_key_id,
            config.bucket.as_str(),
        )
    };
    let endpoint = url::Url::parse(endpoint)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| endpoint.clone());
    let prefix = object_prefix(config);
    let mut hasher = blake3::Hasher::new();
    for part in [
        provider,
        endpoint.trim_end_matches('/'),
        account,
        bucket,
        prefix.as_ref(),
    ] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }

    hasher.finalize()
}

/// 用开始任务时的目标和凭据校验状态回写，避免覆盖执行期间的配置修改。
pub(crate) fn update_status(
    app: &AppHandle,
    expected: &S3BackupConfig,
    update: impl FnOnce(&mut S3BackupConfig),
) -> Result<()> {
    let _gate = CONFIG_GATE.lock().unwrap_or_else(|err| err.into_inner());
    let previous = read_config(app)?;
    let mut current = previous.clone();
    if !same_binding(&current, expected) {
        return Ok(());
    }
    update(&mut current);
    save_config(app, &previous, &current)
}

fn same_binding(current: &S3BackupConfig, expected: &S3BackupConfig) -> bool {
    let same_credential = match current.active_provider() {
        CloudProvider::S3 => current.secret_access_key == expected.secret_access_key,
        CloudProvider::Webdav => current.webdav_password == expected.webdav_password,
    };
    same_credential
        && current.backup_password == expected.backup_password
        && sync_destination(current) == sync_destination(expected)
}

/// 每个云目标的加密密码下限。
fn validate_backup_password(password: &str) -> std::result::Result<(), ConfigError> {
    if password.chars().count() < 8 {
        return Err(ConfigError::BackupPasswordTooShort);
    }

    Ok(())
}

/// 构建 object_store 客户端：按 provider 分派到 S3 兼容或 WebDAV 实现，
/// 备份 / 增量同步协议层共用同一 trait。
/// prefix 不在客户端构造时拼接：调用方在每次对象操作时传入完整 key
///（S3 与 WebDAV 的 object_store 语义一致），避免与配置前缀双重叠加。
pub(crate) fn build_client(config: &S3BackupConfig) -> Result<std::sync::Arc<dyn ObjectStore>> {
    validate_config(config)
        .map_err(|err| AppError::Other(anyhow::anyhow!("cloud config incomplete: {err:?}")))?;
    build_connection(config)
}

fn build_connection(config: &S3BackupConfig) -> Result<std::sync::Arc<dyn ObjectStore>> {
    validate_connection(config, config.active_provider())
        .map_err(|err| AppError::Other(anyhow::anyhow!("cloud config incomplete: {err:?}")))?;
    if config.provider == "webdav" {
        return webdav::build_client(
            &config.webdav_url,
            &config.webdav_username,
            &config.webdav_password,
        )
        .map_err(|err| AppError::Other(anyhow::anyhow!("WebDAV: {err}")));
    }

    let builder = AmazonS3Builder::new()
        .with_endpoint(&config.endpoint)
        .with_bucket_name(&config.bucket)
        .with_access_key_id(&config.access_key_id)
        .with_secret_access_key(&config.secret_access_key)
        .with_allow_http(config.endpoint.starts_with("http://"));

    let builder = if config.region.is_empty() {
        builder.with_region("auto")
    } else {
        builder.with_region(&config.region)
    };

    let store = builder
        .build()
        .map_err(|err| AppError::Other(anyhow::anyhow!("S3 client: {err}")))?;

    Ok(std::sync::Arc::new(store))
}

/// 连通性测试：LIST 一次前缀，返回耗时毫秒。失败文案按 `lang` 翻译，后接技术细节便于排查。
pub async fn test_connection(
    config: &S3BackupConfig,
    lang: crate::settings::Language,
) -> Result<u64> {
    let client = build_connection(config)?;
    let prefix = object_prefix(config);
    let started = std::time::Instant::now();

    match client.list_with_delimiter(Some(&prefix)).await {
        Ok(_) => Ok(started.elapsed().as_millis() as u64),
        Err(err) => {
            let reason = crate::i18n::commands::label(
                lang,
                crate::i18n::commands::Key::CloudConnectionFailed,
            );

            Err(AppError::Other(anyhow::anyhow!("{reason}：{err}")))
        }
    }
}

/// 本机设备名（备份文件名前缀，多设备互不覆盖）。
pub fn device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|name| name.to_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown-device".to_owned())
        .replace(['/', '\\', ':', ' ', '.'], "-")
}

/// 生成备份对象键：`<prefix>/<设备名>-<时间戳>.ecopastebak`。
fn backup_object_key(prefix: &str, mode: SnapshotMode) -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f");
    let device = device_name();
    let ext = super::BACKUP_EXTENSION;
    let suffix = mode.suffix();

    let joined = if prefix.is_empty() {
        format!("{device}-{stamp}{suffix}.{ext}")
    } else {
        format!("{prefix}/{device}-{stamp}{suffix}.{ext}")
    };

    joined.replace('\\', "/")
}

/// 前缀的 StorePath 形态。
fn object_prefix(config: &S3BackupConfig) -> StorePath {
    if config.prefix.is_empty() {
        StorePath::from("/")
    } else {
        StorePath::from(format!("{}/", config.prefix).as_str())
    }
}

/// 远端备份条目。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct S3BackupEntry {
    pub file_name: String,
    pub size: u64,
    /// 最后修改时间（RFC3339）。
    pub last_modified: String,
    /// 从文件名解析出的设备名；解析失败为 null。
    pub device: Option<String>,
    pub mode: SnapshotMode,
}

/// 列出远端备份（按时间倒序）。
pub async fn list_backups(app: &AppHandle, lang: Language) -> Result<Vec<S3BackupEntry>> {
    let config = load_config(app);
    let client = build_client(&config)?;
    list_with_client(&config, &client)
        .await
        .map_err(|err| localize(err, lang))
}

fn list_err(err: object_store::Error) -> AppError {
    app_error_detail_value(Key::CloudListFailed, err)
}

/// Listing returns object-store paths that are already encoded. Keep them opaque so a
/// directory containing special characters resolves to the same object during restore.
fn snapshot_location(config: &S3BackupConfig, key: &str) -> Result<StorePath> {
    let path = StorePath::parse(key).map_err(|_| app_error_value(Key::CloudSnapshotInvalid))?;
    let root = object_prefix(config);
    let direct_child = path
        .prefix_match(&root)
        .is_some_and(|mut segments| segments.next().is_some() && segments.next().is_none());
    if direct_child && path.extension() == Some(super::BACKUP_EXTENSION) {
        Ok(path)
    } else {
        super::app_error(Key::CloudSnapshotInvalid)
    }
}

/// 从 `<设备名>-<时间戳>.ecopastebak` 解析设备名。
fn parse_device(stem: &str, mode: SnapshotMode) -> Option<String> {
    let stem = stem.strip_suffix(mode.suffix())?;
    let (device_and_date, _) = stem.rsplit_once('-')?;
    let (device, _) = device_and_date.rsplit_once('-')?;
    Some(device.to_owned())
}

/// 备份进度事件：stage ∈ export / upload / retention / download；progress 0-100（None = 不确定）。
/// `op_id` 来自发起方；定时备份没有任务 id，传 None。前端弹窗只认自己任务的进度。
fn emit_progress(app: &AppHandle, op_id: Option<&str>, stage: &str, progress: Option<u8>) {
    use tauri::Emitter;

    if let Err(err) = app.emit(
        S3_PROGRESS_EVENT,
        serde_json::json!({ "stage": stage, "progress": progress, "opId": op_id }),
    ) {
        log::warn!("emit s3 progress failed: {err}");
    }
}

/// 导出（强制加密）到临时文件并上传；成功后按保留策略清旧并刷新 last_backup_at。
/// 返回对象键与字节数。
pub async fn backup_now(
    app: &AppHandle,
    op_id: Option<&str>,
    plan: Option<SnapshotPlan>,
) -> Result<(String, u64)> {
    let lang = crate::i18n::current_language(app);
    let _gate = BACKUP_GATE
        .try_lock()
        .map_err(|_| localize(app_error_value(Key::CloudBackupBusy), lang))?;
    let config = load_config(app);
    let plan = plan.unwrap_or_else(|| {
        config
            .options_for(config.active_provider())
            .snapshot
            .clone()
    });
    validate_snapshot(&plan, lang)?;
    run_backup(app, &config, &plan, op_id)
        .await
        .map_err(|err| localize(err, lang))
}

fn validate_snapshot(plan: &SnapshotPlan, lang: Language) -> Result<()> {
    if !plan.valid() {
        return Err(localize(app_error_value(Key::CloudSnapshotInvalid), lang));
    }
    Ok(())
}

async fn run_backup(
    app: &AppHandle,
    config: &S3BackupConfig,
    plan: &SnapshotPlan,
    op_id: Option<&str>,
) -> Result<(String, u64)> {
    let result = async {
        let client = build_client(config)?;
        let temp = tempfile::tempdir().context("create upload workspace")?;
        let target = temp
            .path()
            .join(format!("snapshot.{}", super::BACKUP_EXTENSION));
        emit_progress(app, op_id, "export", Some(10));
        snapshot::export(app, &target, &config.backup_password, plan).await?;
        let bytes = tokio::fs::read(&target).await.context("read temp backup")?;
        emit_progress(app, op_id, "upload", Some(60));
        let uploaded = upload_backup(config, &client, bytes, plan.mode()).await?;
        emit_progress(app, op_id, "retention", Some(90));
        apply_retention(config, &client).await;
        Ok(uploaded)
    }
    .await;

    if validate_config(config).is_ok() {
        record_backup_status(app, config, result.is_ok());
    }
    result
}

/// 把加密容器上传到配置的备份目录。
async fn upload_backup(
    config: &S3BackupConfig,
    client: &std::sync::Arc<dyn ObjectStore>,
    bytes: Vec<u8>,
    mode: SnapshotMode,
) -> Result<(String, u64)> {
    let len = bytes.len() as u64;
    let key = StorePath::from(backup_object_key(&config.prefix, mode));
    client
        .put(&key, PutPayload::from(bytes))
        .await
        .map_err(|err| app_error_detail_value(Key::CloudUploadFailed, err))?;
    Ok((key.to_string(), len))
}

/// 保留策略：超出份数时删除最旧的备份；失败仅记日志。
async fn apply_retention(config: &S3BackupConfig, client: &std::sync::Arc<dyn ObjectStore>) {
    let keep = config.retention_count;
    if keep == 0 {
        return;
    }

    let entries = match list_with_client(config, client).await {
        Ok(entries) => entries,
        Err(err) => {
            log::warn!("s3 retention list failed: {err}");
            return;
        }
    };

    if entries.len() <= keep as usize {
        return;
    }

    for stale in &entries[keep as usize..] {
        let Ok(path) = snapshot_location(config, &stale.file_name) else {
            continue;
        };
        if let Err(err) = client.delete(&path).await {
            log::warn!("s3 retention delete {} failed: {err}", stale.file_name);
        }
    }
}

/// 用给定客户端列备份（保留策略内部复用）。
async fn list_with_client(
    config: &S3BackupConfig,
    client: &std::sync::Arc<dyn ObjectStore>,
) -> Result<Vec<S3BackupEntry>> {
    let prefix = object_prefix(config);

    let mut entries = Vec::new();
    let listing = client
        .list_with_delimiter(Some(&prefix))
        .await
        .map_err(list_err)?;
    for meta in listing.objects {
        let file_name = meta.location.filename().unwrap_or_default().to_owned();
        let Some((stem, super::BACKUP_EXTENSION)) = file_name.rsplit_once('.') else {
            continue;
        };
        let mode = SnapshotMode::from_stem(stem);

        entries.push(S3BackupEntry {
            file_name: meta.location.to_string(),
            size: meta.size,
            last_modified: meta.last_modified.to_rfc3339(),
            device: parse_device(stem, mode),
            mode,
        });
    }

    entries.sort_by(|a, b| b.last_modified.cmp(&a.last_modified));
    Ok(entries)
}

/// 下载远端备份到临时文件，返回本地路径。
pub async fn download_backup(
    config: &S3BackupConfig,
    lang: Language,
    file_name: &str,
) -> Result<PathBuf> {
    let client = build_client(config)?;
    let path = snapshot_location(config, file_name).map_err(|err| localize(err, lang))?;
    download_with_client(&client, &path)
        .await
        .map_err(|err| localize(err, lang))
}

async fn download_with_client(
    client: &std::sync::Arc<dyn ObjectStore>,
    path: &StorePath,
) -> Result<PathBuf> {
    let payload = client
        .get(path)
        .await
        .map_err(|err| app_error_detail_value(Key::CloudDownloadFailed, err))?
        .bytes()
        .await
        .map_err(|err| app_error_detail_value(Key::CloudReadFailed, err))?;

    let temp = std::env::temp_dir().join(format!(
        "ecopaste-s3-restore-{}.{}",
        uuid::Uuid::new_v4(),
        super::BACKUP_EXTENSION
    ));
    std::fs::write(&temp, payload.as_ref())
        .map_err(|err| AppError::Other(anyhow::anyhow!("write temp restore: {err}")))?;

    Ok(temp)
}

/// 删除远端备份。
pub async fn delete_backup(app: &AppHandle, lang: Language, file_name: &str) -> Result<()> {
    let config = load_config(app);
    let client = build_client(&config)?;
    let path = snapshot_location(&config, file_name).map_err(|err| localize(err, lang))?;

    client
        .delete(&path)
        .await
        .map_err(|err| localize(app_error_detail_value(Key::CloudDeleteFailed, err), lang))
}

/// Store a completed attempt on the target used for upload, even after a provider switch.
fn save_backup_status(app: &AppHandle, expected: &S3BackupConfig, success: bool) -> Result<()> {
    let _gate = CONFIG_GATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let previous = read_config(app)?;
    let mut current = previous.clone();
    let provider = expected.active_provider();
    let mut target = current.clone();
    target.select_provider(provider);
    if !same_binding(&target, expected) {
        return Ok(());
    }

    let mut options = current.options_for(provider).into_owned();
    let destination = sync_destination(expected).to_hex().to_string();
    let mut status = options
        .backup_status
        .take()
        .filter(|status| status.destination == destination)
        .unwrap_or_else(|| BackupStatus {
            destination,
            ..BackupStatus::default()
        });
    let now = Utc::now().to_rfc3339();
    status.attempt = Some(now.clone());
    if success {
        status.success = Some(now);
    }
    status.failed = !success;
    if current.active_provider() == provider {
        current.last_backup_at = status.success.clone();
        current.last_backup_failed = status.failed;
    }
    options.backup_status = Some(status);
    current.save_options(provider, options);
    save_config(app, &previous, &current)
}

fn record_backup_status(app: &AppHandle, expected: &S3BackupConfig, success: bool) {
    if let Err(error) = save_backup_status(app, expected, success) {
        log::warn!("persist cloud backup status failed: {error:#}");
    }
    super::sync::notify(app);
    if let Err(error) = crate::tray::rebuild_menu(app) {
        log::warn!("refresh tray after cloud backup failed: {error:#}");
    }
}

fn legacy_next(
    hours: u32,
    success: Option<&str>,
    attempt: Option<&str>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if hours == 0 {
        return None;
    }
    let due = timestamp(success).map_or(now, |at| at + chrono::Duration::hours(i64::from(hours)));
    Some(timestamp(attempt).map_or(due, |at| due.max(at + chrono::Duration::minutes(1))))
}

fn next_backup(config: &S3BackupConfig, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    validate_config(config).ok()?;
    let options = config.options_for(config.active_provider());
    let attempt = config.last_backup_attempt();
    if let Some(schedule) = &options.backup_schedule {
        return schedule.next(attempt.as_deref().or(config.last_backup_at.as_deref()));
    }
    legacy_next(
        config.interval_hours,
        config.last_backup_at.as_deref(),
        attempt.as_deref(),
        now,
    )
}

fn next_sync(config: &S3BackupConfig, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    validate_config(config).ok()?;
    let options = config.options_for(config.active_provider());
    if let Some(schedule) = &options.sync_schedule {
        let attempt = if config.last_sync_failed {
            &config.last_sync_attempt_at
        } else {
            &config.last_sync_at
        };
        return schedule.next(attempt.as_deref());
    }
    legacy_next(
        config.sync_interval_hours,
        config.last_sync_at.as_deref(),
        config.last_sync_attempt_at.as_deref(),
        now,
    )
}

fn backup_due(config: &S3BackupConfig, now: DateTime<Utc>) -> bool {
    next_backup(config, now).is_some_and(|due| due <= now)
}

pub(crate) fn sync_due(config: &S3BackupConfig, now: DateTime<Utc>) -> bool {
    next_sync(config, now).is_some_and(|due| due <= now)
}

/// Run both schedules against the selected target at minute resolution.
pub fn spawn_scheduler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            if let Err(error) = super::sync::sync_scheduled(&app).await {
                log::warn!("scheduled sync failed: {error:#}");
            }
            let Ok(_gate) = BACKUP_GATE.try_lock() else {
                continue;
            };
            let config = load_config(&app);
            if !backup_due(&config, Utc::now()) {
                continue;
            }
            let plan = config
                .options_for(config.active_provider())
                .snapshot
                .clone();
            if let Err(error) = run_backup(&app, &config, &plan, None).await {
                log::warn!("scheduled cloud backup failed: {error:#}");
            }
        }
    });
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_credentials_keep_production_key_and_isolate_development_bundles() {
        let production = credential_service("com.reve.ecp-paste-super", false);
        assert_eq!(production, KEYRING_SERVICE);
        let development = credential_service("com.reve.ecp-paste-super", true);
        assert_ne!(development, production);
        assert_ne!(
            development,
            credential_service("com.reve.ecp-paste-super.qa", true)
        );
    }

    #[test]
    fn cloud_connection_edits_do_not_change_the_active_provider() {
        let mut config = S3BackupConfig {
            provider: "s3".into(),
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "clipboard".into(),
            access_key_id: "local-test-id".into(),
            secret_access_key: "local-test-key".into(),
            last_sync_at: Some("2026-12-02T01:00:00Z".into()),
            ..Default::default()
        };
        let old_destination = sync_destination(&config);
        let lang = Language::EnUS;
        apply_cloud_change(
            &mut config,
            CloudSyncChange::SaveConnection {
                connection: CloudConnection::Webdav {
                    url: "http://127.0.0.1:19080/dav/".into(),
                    username: "tester".into(),
                    password: "test-password".into(),
                },
            },
            lang,
        )
        .unwrap();
        assert_eq!(config.provider, "s3");
        assert_eq!(sync_destination(&config), old_destination);
        assert!(config.last_sync_at.is_some());
        assert!(validate_connection(&config, CloudProvider::Webdav).is_ok());
        apply_cloud_change(
            &mut config,
            CloudSyncChange::SelectProvider {
                provider: CloudProvider::Webdav,
            },
            lang,
        )
        .unwrap();
        assert_eq!(config.provider, "webdav");
        assert_ne!(sync_destination(&config), old_destination);
        assert_eq!(config.secret_access_key, "local-test-key");
        assert!(validate_config(&config).is_err());

        apply_cloud_change(
            &mut config,
            CloudSyncChange::SaveStorage {
                provider: Some(CloudProvider::Webdav),
                prefix: "/cross-pc/".into(),
                backup_password: "test-encryption-password".into(),
            },
            lang,
        )
        .unwrap();
        assert_eq!(config.prefix, "cross-pc");
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn sync_destination_tracks_only_the_effective_namespace() {
        let base = S3BackupConfig {
            endpoint: "https://s3.example.com".into(),
            bucket: "history".into(),
            access_key_id: "account".into(),
            prefix: "shared/history".into(),
            ..Default::default()
        };
        let credential_rotation = S3BackupConfig {
            provider: "s3".into(),
            endpoint: "https://S3.example.com:443/".into(),
            prefix: "/shared/history/".into(),
            secret_access_key: "new-key".into(),
            webdav_url: "https://ignored.example.com".into(),
            backup_password: "new-password".into(),
            ..base.clone()
        };
        assert_eq!(
            sync_destination(&base),
            sync_destination(&credential_rotation)
        );
        for other in [
            S3BackupConfig {
                bucket: "other".into(),
                ..base.clone()
            },
            S3BackupConfig {
                endpoint: "https://other.example.com".into(),
                ..base.clone()
            },
            S3BackupConfig {
                access_key_id: "other-account".into(),
                ..base.clone()
            },
            S3BackupConfig {
                prefix: "other".into(),
                ..base.clone()
            },
            S3BackupConfig {
                provider: "webdav".into(),
                ..base.clone()
            },
        ] {
            assert_ne!(sync_destination(&base), sync_destination(&other));
        }
    }

    #[tokio::test]
    async fn webdav_only_config_can_schedule_backup_and_restore_a_history() {
        use crate::backup::{
            current_platform, extract_payload_zip, merge_history, open_backup_db,
            read_backup_payload, seal_bytes, validate_extracted_payload, write_payload_zip,
            BackupManifest, BackupSourcePaths, ManifestEncryption, FORMAT_VERSION,
        };
        use crate::clipboard::{build_item, ClipboardPayload, ImageStore, TextPayload};
        use crate::db::{items, test_support::memory_pool};
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

        let server = webdav::test_server::TestServer::start();
        let now = chrono::Utc::now();
        let mut config = S3BackupConfig {
            provider: "webdav".into(),
            webdav_url: server.endpoint(),
            webdav_username: "test-user".into(),
            webdav_password: "test-app-password".into(),
            backup_password: "test-backup-password".into(),
            prefix: "test/history".into(),
            interval_hours: 6,
            sync_interval_hours: 6,
            ..Default::default()
        };
        assert!(sync_due(&config, now));
        assert!(backup_due(&config, now));
        config.last_sync_at = Some(now.to_rfc3339());
        assert!(!sync_due(&config, now));
        config.webdav_password.clear();
        assert!(!sync_due(&config, now + chrono::Duration::hours(7)));
        assert!(build_client(&config).is_err());
        config.webdav_password = "test-app-password".into();
        assert!(sync_due(&config, now + chrono::Duration::hours(7)));
        let client = build_client(&config).unwrap();

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let paths = BackupSourcePaths {
            db_path: root.join("clipboard.db"),
            resources_dir: root.join("resources"),
            settings_path: root.join("settings.json"),
        };
        std::fs::write(
            &paths.settings_path,
            serde_json::to_vec(&crate::settings::Settings::default()).unwrap(),
        )
        .unwrap();
        let source = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&paths.db_path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&source).await.unwrap();
        let item = build_item(
            &ImageStore::for_test(paths.resources_dir.clone()),
            &ClipboardPayload::Text(TextPayload {
                text: "backup text".into(),
                html: None,
                rtf: None,
            }),
        )
        .unwrap()
        .unwrap();
        items::insert_item(&source, &item).await.unwrap();
        source.close().await;
        let manifest = BackupManifest {
            format_version: FORMAT_VERSION,
            app_name: "EcoPaste".into(),
            app_version: "1.2.0".into(),
            exported_at: now,
            platform: current_platform().to_owned(),
            encryption: ManifestEncryption::Password,
            item_count: 1,
            text_count: 1,
            image_count: 0,
            files_count: 0,
            resource_bytes: 0,
        };
        let payload_path = root.join("payload.zip");
        write_payload_zip(
            &paths,
            &payload_path,
            &manifest,
            &root.join("backup.ecopastebak"),
        )
        .unwrap();
        let payload = std::fs::read(payload_path).unwrap();
        let sealed = seal_bytes(&payload, &config.backup_password).unwrap();
        let (key, len) = upload_backup(&config, &client, sealed, SnapshotMode::Full)
            .await
            .unwrap();
        let backups = list_with_client(&config, &client).await.unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].file_name, key);
        assert_eq!(backups[0].size, len);

        let location = snapshot_location(&config, &key).unwrap();
        let downloaded = download_with_client(&client, &location).await.unwrap();
        let decrypted = read_backup_payload(&downloaded, Some(&config.backup_password));
        std::fs::remove_file(downloaded).unwrap();
        let extracted = extract_payload_zip(&decrypted.unwrap()).unwrap();
        validate_extracted_payload(extracted.path(), true).unwrap();
        let backup = open_backup_db(&extracted.path().join("db/clipboard.db"))
            .await
            .unwrap();
        let restored = memory_pool().await;
        let (tx, outcome) = merge_history(&restored, &backup).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(outcome.imported_items, 1);
        assert_eq!(
            items::find_item_by_id(&restored, &item.id)
                .await
                .unwrap()
                .unwrap()
                .content,
            "backup text"
        );
        backup.close().await;
    }

    #[test]
    fn object_key_contains_device_and_extension() {
        let key = backup_object_key("ecopaste", SnapshotMode::Favorites);
        assert!(key.starts_with("ecopaste/"));
        assert!(key.ends_with("--favorites.ecopastebak"));
        assert!(key.contains(&device_name()));
    }

    #[test]
    fn object_key_without_prefix_has_no_slash_head() {
        let key = backup_object_key("", SnapshotMode::Full);
        assert!(!key.starts_with('/'));
        assert!(key.ends_with(".ecopastebak"));
    }

    #[test]
    fn parses_device_from_file_name() {
        assert_eq!(
            parse_device("DESKTOP-ABC-20260101-120000--lite", SnapshotMode::Lite).as_deref(),
            Some("DESKTOP-ABC")
        );
        assert_eq!(parse_device("no-extension", SnapshotMode::Full), None);
    }

    #[test]
    fn snapshot_location_preserves_encoded_keys_and_checks_the_selected_prefix() {
        let config = S3BackupConfig {
            prefix: "dir~name/path".into(),
            ..Default::default()
        };
        let key = StorePath::from("dir~name/path/test--favorites.ecopastebak");
        assert_eq!(snapshot_location(&config, key.as_ref()).unwrap(), key);
        assert!(snapshot_location(&config, "another-target/test.ecopastebak").is_err());
    }

    #[test]
    fn validate_requires_all_fields() {
        assert!(validate_config(&S3BackupConfig::default()).is_err());

        let config = S3BackupConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "b".into(),
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            backup_password: "12345678".into(),
            ..S3BackupConfig::default()
        };
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn schedule_due_logic() {
        let base = S3BackupConfig {
            endpoint: "http://127.0.0.1:9000".into(),
            bucket: "b".into(),
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            backup_password: "12345678".into(),
            interval_hours: 6,
            ..S3BackupConfig::default()
        };
        let now = chrono::Utc::now();
        assert!(backup_due(&base, now));

        // 刚备份过 → not due
        let mut fresh = base.clone();
        fresh.last_backup_at = Some(now.to_rfc3339());
        assert!(!backup_due(&fresh, now));

        // 7 小时前 → due
        let mut stale = base;
        stale.last_backup_at = Some((now - chrono::Duration::hours(7)).to_rfc3339());
        assert!(backup_due(&stale, now));
    }

    #[test]
    fn importing_cloud_profile_updates_only_its_target_and_optionally_its_scope() {
        let make_profile = || PortableCloudConfig {
            connection: CloudConnection::Webdav {
                url: "https://dav.example.test/collection/".to_owned(),
                username: "imported-account".to_owned(),
                password: "fixture-dav-key".to_owned(),
            },
            prefix: " imported/subfolder/ ".to_owned(),
            backup_password: "fixture-cloud-password".to_owned(),
            sync_scope: SyncScope {
                favorites_only: true,
                ..SyncScope::default()
            },
            sync_interval_hours: 12,
            automation: None,
        };
        let mut current = S3BackupConfig {
            provider: "s3".to_owned(),
            endpoint: "https://s3.example.test".to_owned(),
            bucket: "original".to_owned(),
            access_key_id: "fixture-ak".to_owned(),
            secret_access_key: "fixture-sk".to_owned(),
            prefix: "current-location".to_owned(),
            backup_password: "current-password".to_owned(),
            ..S3BackupConfig::default()
        };
        apply_imported_config(&mut current, make_profile(), false, Language::ZhCN).unwrap();
        assert_eq!(current.provider, "s3");
        assert_eq!(current.secret_access_key, "fixture-sk");
        assert_eq!(current.webdav_password, "fixture-dav-key");
        assert_eq!(current.prefix, "current-location");
        assert_eq!(current.backup_password, "current-password");
        assert_eq!(current.sync_interval_hours, 0);
        let webdav = current.options_for(CloudProvider::Webdav);
        assert_eq!(webdav.prefix, "imported/subfolder");
        assert_eq!(webdav.backup_password, "fixture-cloud-password");
        assert_eq!(webdav.sync_interval_hours, 0);
        assert!(!webdav.sync_scope.favorites_only);

        apply_imported_config(&mut current, make_profile(), true, Language::ZhCN).unwrap();
        assert_eq!(current.secret_access_key, "fixture-sk");
        assert_eq!(current.prefix, "current-location");
        assert_eq!(current.backup_password, "current-password");
        let webdav = current.options_for(CloudProvider::Webdav);
        assert!(webdav.sync_scope.favorites_only);
        assert_eq!(webdav.sync_interval_hours, 12);

        let mut fresh = S3BackupConfig::default();
        apply_imported_config(&mut fresh, make_profile(), true, Language::ZhCN).unwrap();
        assert_eq!(fresh.provider, "webdav");
        assert!(validate_config(&fresh).is_ok());

        let mut incomplete = make_profile();
        if let CloudConnection::Webdav { password, .. } = &mut incomplete.connection {
            password.clear();
        }
        assert!(apply_imported_config(&mut current, incomplete, false, Language::ZhCN).is_err());
        assert_eq!(current.webdav_password, "fixture-dav-key");
    }

    #[test]
    fn old_cloud_settings_migrate_once_and_each_target_keeps_its_own_storage_and_schedule() {
        let legacy = r#"{
            "provider": "webdav",
            "endpoint": "https://s3.example.test", "bucket": "history",
            "accessKeyId": "test-ak", "secretAccessKey": "test-sk",
            "webdavUrl": "https://dav.example.test/dav", "webdavUsername": "user",
            "webdavPassword": "test-dav-login", "prefix": "original",
            "backupPassword": "legacy-content-password", "retentionCount": 7,
            "syncIntervalHours": 6, "syncScope": {"favoritesOnly": true}
        }"#;
        let mut config = decode_config(legacy).unwrap();
        let prior_destination = sync_destination(&config);
        let lang = Language::EnUS;
        let s3 = config.options_for(CloudProvider::S3);
        assert_eq!(s3.prefix, "original");
        assert_eq!(s3.backup_password, "legacy-content-password");
        assert_eq!(s3.retention_count, 7);

        apply_cloud_change(
            &mut config,
            CloudSyncChange::SaveStorage {
                provider: Some(CloudProvider::S3),
                prefix: "s3-only".to_owned(),
                backup_password: "s3-content-password".to_owned(),
            },
            lang,
        )
        .unwrap();
        apply_cloud_change(
            &mut config,
            CloudSyncChange::SaveScope {
                provider: Some(CloudProvider::S3),
                scope: SyncScope::default(),
                interval_hours: 24,
            },
            lang,
        )
        .unwrap();
        assert_eq!(config.prefix, "original");
        assert_eq!(config.backup_password, "legacy-content-password");
        assert_eq!(config.sync_interval_hours, 6);
        assert!(config.sync_scope.favorites_only);
        assert_eq!(sync_destination(&config), prior_destination);

        config = decode_config(&serde_json::to_string(&config).unwrap()).unwrap();
        config.select_provider(CloudProvider::S3);
        assert_eq!(config.prefix, "s3-only");
        assert_eq!(config.backup_password, "s3-content-password");
        assert_eq!(config.sync_interval_hours, 24);
        assert!(!config.sync_scope.favorites_only);
        config.select_provider(CloudProvider::Webdav);
        assert_eq!(sync_destination(&config), prior_destination);

        let only_s3 = decode_config(
            r#"{"provider":"s3","prefix":"existing","backupPassword":"old-s3-password"}"#,
        )
        .unwrap();
        let new_webdav = only_s3.options_for(CloudProvider::Webdav);
        assert!(new_webdav.prefix.is_empty() && new_webdav.backup_password.is_empty());
    }
}
