use anyhow::Context;
use chrono::{DateTime, Utc};
use object_store::path::Path as StorePath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use super::s3::{self, CloudProvider, S3BackupConfig};
use crate::core::{paths, AppError, Result};
use crate::i18n::commands::{localize, Key};
use crate::settings::{Appearance, Capture, Display, OcrProvider, SettingsStore, Shortcuts};

const MAX_PROFILE_BYTES: usize = 1024 * 1024;
const PROFILE_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PreferenceSection {
    Appearance,
    Capture,
    Shortcuts,
}

const SECTIONS: [PreferenceSection; 3] = [
    PreferenceSection::Appearance,
    PreferenceSection::Capture,
    PreferenceSection::Shortcuts,
];

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    version: u16,
    uploaded_at: DateTime<Utc>,
    device: String,
    appearance: Appearance,
    display: Display,
    capture: Capture,
    shortcuts: Shortcuts,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    revision: String,
    uploaded_at: DateTime<Utc>,
    device: String,
    sections: [PreferenceSection; 3],
}

impl Profile {
    fn from_store(store: &SettingsStore) -> Self {
        let settings = store.snapshot();
        let mut capture = settings.clipboard.capture;
        if matches!(
            capture.ocr_provider,
            OcrProvider::Baidu | OcrProvider::Zhipu
        ) {
            capture.ocr_provider = OcrProvider::System;
        }
        Self {
            version: PROFILE_VERSION,
            uploaded_at: Utc::now(),
            device: s3::device_name(),
            appearance: settings.appearance,
            display: settings.clipboard.display,
            capture,
            shortcuts: settings.shortcuts,
        }
    }

    /// Apply only the selected portable fields, keeping account and device state local.
    fn patch(&self, sections: &[PreferenceSection]) -> serde_json::Value {
        let mut patch = serde_json::json!({});
        if sections.contains(&PreferenceSection::Appearance) {
            patch["appearance"] = serde_json::json!(self.appearance);
            patch["clipboard"]["display"] = serde_json::json!(self.display);
        }
        if sections.contains(&PreferenceSection::Capture) {
            let mut capture = serde_json::json!(self.capture);
            if matches!(
                self.capture.ocr_provider,
                OcrProvider::Baidu | OcrProvider::Zhipu
            ) {
                capture
                    .as_object_mut()
                    .expect("capture object")
                    .remove("ocrProvider");
            }
            patch["clipboard"]["capture"] = capture;
        }
        if sections.contains(&PreferenceSection::Shortcuts) {
            let mut shortcuts = serde_json::json!(self.shortcuts);
            shortcuts
                .as_object_mut()
                .expect("shortcut object")
                .remove("winV");
            patch["shortcuts"] = shortcuts;
        }
        patch
    }
}

fn target(app: &AppHandle, provider: CloudProvider) -> Result<S3BackupConfig> {
    let config = s3::load_config(app);
    if config.active_provider() != provider {
        return super::app_error(Key::CloudTargetChanged);
    }
    s3::validate_config(&config)
        .map_err(|error| AppError::Clipboard(error.message(crate::i18n::current_language(app))))?;
    Ok(config)
}

fn key(config: &S3BackupConfig) -> StorePath {
    StorePath::from(format!(
        "{}/preferences/v1.enc",
        super::sync::sync_prefix(config)
    ))
}

pub(crate) async fn upload(app: &AppHandle, provider: CloudProvider) -> Result<()> {
    let _cloud = super::sync::config_guard(app)?;
    let config = target(app, provider)?;
    let data = serde_json::to_vec(&Profile::from_store(&app.state::<SettingsStore>()))
        .context("serialize portable preferences")?;
    let client = s3::build_client(&config)?;
    let sealed = seal(data, config.backup_password.clone(), MAX_PROFILE_BYTES).await?;
    client
        .put(&key(&config), PutPayload::from(sealed))
        .await
        .map_err(|err| super::app_error_detail_value(Key::CloudUploadFailed, err))?;
    Ok(())
}

pub(crate) async fn preview(app: &AppHandle, provider: CloudProvider) -> Result<Preview> {
    let config = target(app, provider)?;
    let (profile, revision) = read(&config).await?;
    Ok(Preview {
        revision,
        uploaded_at: profile.uploaded_at,
        device: profile.device,
        sections: SECTIONS,
    })
}

pub(crate) async fn apply(
    app: &AppHandle,
    provider: CloudProvider,
    revision: &str,
    sections: &[PreferenceSection],
) -> Result<()> {
    if sections.is_empty() || sections.len() > SECTIONS.len() {
        return super::app_error(Key::CloudPreferencesInvalid);
    }
    let _cloud = super::sync::config_guard(app)?;
    let config = target(app, provider)?;
    let (profile, latest) = read(&config).await?;
    if revision != latest {
        return super::app_error(Key::CloudPreferencesChanged);
    }

    let storage = app.state::<paths::StoragePaths>();
    let _storage = storage
        .switch_lock
        .try_lock()
        .map_err(|_| super::app_error_value(Key::CloudSyncBusy))?;
    let (previous, updated) = app
        .state::<SettingsStore>()
        .update_with_previous(profile.patch(sections))?;
    crate::commands::apply_preference_side_effects(
        app,
        &updated,
        previous.shortcuts != updated.shortcuts,
        previous.appearance.language != updated.appearance.language,
    );
    crate::commands::emit_settings_updated(app, &updated);
    Ok(())
}

async fn read(config: &S3BackupConfig) -> Result<(Profile, String)> {
    let client = s3::build_client(config)?;
    let Some(sealed) = get_bytes(client.as_ref(), &key(config), MAX_PROFILE_BYTES).await? else {
        return super::app_error(Key::CloudPreferencesMissing);
    };
    let revision = blake3::hash(&sealed).to_hex().to_string();
    let bytes = unseal(sealed, config.backup_password.clone()).await?;
    let profile: Profile = serde_json::from_slice(&bytes)
        .map_err(|_| super::app_error_value(Key::CloudPreferencesInvalid))?;
    if profile.version != PROFILE_VERSION {
        return super::app_error(Key::CloudPreferencesInvalid);
    }
    Ok((profile, revision))
}

/// Read a small encrypted sync object with an explicit size bound, even without a length header.
pub(super) async fn get_bytes(
    client: &dyn ObjectStore,
    key: &StorePath,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    use futures::TryStreamExt;

    let result = match client.get(key).await {
        Ok(result) => result,
        Err(object_store::Error::NotFound { .. }) => return Ok(None),
        Err(error) => return Err(super::app_error_detail_value(Key::CloudReadFailed, error)),
    };
    if result.meta.size > limit as u64 {
        return super::app_error(Key::CloudSyncDataTooLarge);
    }
    let mut stream = result.into_stream();
    let mut data = Vec::new();
    while let Some(chunk) = stream
        .try_next()
        .await
        .map_err(|error| super::app_error_detail_value(Key::CloudReadFailed, error))?
    {
        if data.len().saturating_add(chunk.len()) > limit {
            return super::app_error(Key::CloudSyncDataTooLarge);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Some(data))
}

pub(super) async fn seal(data: Vec<u8>, password: String, limit: usize) -> Result<Vec<u8>> {
    if data.len() > limit.saturating_sub(128) {
        return super::app_error(Key::CloudSyncDataTooLarge);
    }
    tauri::async_runtime::spawn_blocking(move || super::seal_bytes(&data, &password))
        .await
        .context("seal cloud preferences")?
}

pub(super) async fn unseal(data: Vec<u8>, password: String) -> Result<Vec<u8>> {
    tauri::async_runtime::spawn_blocking(move || super::unseal_bytes(&data, &password))
        .await
        .context("unseal cloud preferences")?
}

pub(crate) fn translate(app: &AppHandle, error: AppError) -> AppError {
    localize(error, crate::i18n::current_language(app))
}
