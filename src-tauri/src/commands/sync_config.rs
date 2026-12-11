use std::path::Path;

use anyhow::Context;
use tauri::{AppHandle, Manager};
use zeroize::Zeroizing;

use super::backup::notify_cloud_settings_changed;
use crate::backup::config_file::{self, ConfigKind, SyncConfigFile};
use crate::backup::s3::{self, CloudProvider};
use crate::core::Result;
use crate::device_transfer::DeviceTransfer;
use crate::i18n::{commands::localize, current_language};

#[tauri::command]
pub async fn export_sync_config(
    app: AppHandle,
    kind: ConfigKind,
    path: String,
    password: String,
) -> Result<()> {
    let language = current_language(&app);
    let password = Zeroizing::new(password);
    tauri::async_runtime::spawn_blocking(move || {
        let file = match kind {
            ConfigKind::S3 => {
                SyncConfigFile::Cloud(s3::export_config_file(&app, CloudProvider::S3, language)?)
            }
            ConfigKind::Webdav => SyncConfigFile::Cloud(s3::export_config_file(
                &app,
                CloudProvider::Webdav,
                language,
            )?),
            ConfigKind::DeviceTransfer => {
                SyncConfigFile::DeviceTransfer(app.state::<DeviceTransfer>().export_config_file())
            }
        };
        config_file::export(Path::new(&path), &file, &password)
    })
    .await
    .context("sync configuration export task failed")?
    .map_err(|error| localize(error, language))
}

#[tauri::command]
pub async fn import_sync_config(
    app: AppHandle,
    kind: ConfigKind,
    path: String,
    password: String,
    restore_cloud_settings: bool,
) -> Result<()> {
    let language = current_language(&app);
    let password = Zeroizing::new(password);
    let file = tauri::async_runtime::spawn_blocking(move || {
        config_file::import(Path::new(&path), kind, &password)
    })
    .await
    .context("sync configuration import task failed")?
    .map_err(|error| localize(error, language))?;
    match file {
        SyncConfigFile::Cloud(file) => {
            let gate = crate::backup::sync::config_guard(&app)?;
            s3::import_config_file(&app, file, restore_cloud_settings, language)
                .map_err(|error| localize(error, language))?;
            drop(gate);
            notify_cloud_settings_changed(&app);
        }
        SyncConfigFile::DeviceTransfer(file) => {
            app.state::<DeviceTransfer>()
                .import_config_file(&app, file)
                .await
                .map_err(|error| error.localized(language))?;
        }
    }
    Ok(())
}
