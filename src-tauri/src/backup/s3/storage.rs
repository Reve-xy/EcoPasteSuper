//! Cloud policies and status are local app data. Connection details use one keyring record per target.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::{
    credential_service, decode_config, CloudConnection, CloudOptions, CloudProvider,
    CloudProviderSettings, S3BackupConfig,
};

const LEGACY_ACCOUNT: &str = "default";
const CONFIG_FILENAME: &str = "cloud-sync.json";

pub(super) struct ConfigStore {
    path: PathBuf,
    service: String,
}

/// Stage a replacement in the other slot so a failed file write keeps the previous credentials.
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Slot {
    A,
    B,
}

impl Slot {
    fn account(self, provider: CloudProvider) -> &'static str {
        match (provider, self) {
            (CloudProvider::S3, Self::A) => "s3-a",
            (CloudProvider::S3, Self::B) => "s3-b",
            (CloudProvider::Webdav, Self::A) => "webdav-a",
            (CloudProvider::Webdav, Self::B) => "webdav-b",
        }
    }

    fn alternate(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct TargetCredential {
    connection: CloudConnection,
    prefix: String,
    backup_password: String,
}

impl TargetCredential {
    fn from_config(config: &S3BackupConfig, provider: CloudProvider) -> Option<Self> {
        let connection = CloudConnection::from_saved(config, provider);
        let options = config.options_for(provider);
        let empty = CloudConnection::from_saved(&S3BackupConfig::default(), provider);
        if connection == empty && options.prefix.is_empty() && options.backup_password.is_empty() {
            return None;
        }

        Some(Self {
            connection,
            prefix: options.prefix.clone(),
            backup_password: options.backup_password.clone(),
        })
    }
}

#[derive(Deserialize, Serialize)]
struct LocalTarget {
    slot: Option<Slot>,
    options: CloudOptions,
}

impl LocalTarget {
    fn from_config(config: &S3BackupConfig, provider: CloudProvider) -> Self {
        let mut options = config.options_for(provider).into_owned();
        options.prefix.clear();
        options.backup_password.clear();
        Self {
            slot: None,
            options,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalConfig {
    active_provider: CloudProvider,
    s3: LocalTarget,
    webdav: LocalTarget,
    last_backup_at: Option<String>,
    last_backup_failed: bool,
    last_sync_at: Option<String>,
    last_sync_failed: bool,
    last_sync_attempt_at: Option<String>,
    last_sync_error: Option<String>,
}

impl LocalConfig {
    fn from_config(config: &S3BackupConfig) -> Self {
        Self {
            active_provider: config.active_provider(),
            s3: LocalTarget::from_config(config, CloudProvider::S3),
            webdav: LocalTarget::from_config(config, CloudProvider::Webdav),
            last_backup_at: config.last_backup_at.clone(),
            last_backup_failed: config.last_backup_failed,
            last_sync_at: config.last_sync_at.clone(),
            last_sync_failed: config.last_sync_failed,
            last_sync_attempt_at: config.last_sync_attempt_at.clone(),
            last_sync_error: config.last_sync_error.clone(),
        }
    }

    fn slot(&self, provider: CloudProvider) -> Option<Slot> {
        match provider {
            CloudProvider::S3 => self.s3.slot,
            CloudProvider::Webdav => self.webdav.slot,
        }
    }
}

impl ConfigStore {
    pub(super) fn new(app: &AppHandle) -> Result<Self> {
        Ok(Self {
            // Credentials and the selected target stay with this installation when history moves.
            path: crate::core::paths::default_data_dir(app)?.join(CONFIG_FILENAME),
            service: credential_service(&app.config().identifier, cfg!(dev)).into_owned(),
        })
    }

    fn entry(&self, account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, account).context("failed to open cloud credential")
    }

    fn read_local(&self) -> Result<Option<LocalConfig>> {
        match fs::File::open(&self.path) {
            Ok(file) => serde_json::from_reader(std::io::BufReader::new(file))
                .map(Some)
                .map_err(|_| anyhow::anyhow!("stored cloud settings could not be decoded")),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("failed to read cloud settings"),
        }
    }

    /// Read the published slots, or the previous release's single entry before the first save.
    pub(super) fn read(&self) -> Result<S3BackupConfig> {
        let Some(mut stored) = self.read_local()? else {
            return match self.entry(LEGACY_ACCOUNT)?.get_password() {
                Ok(json) => decode_config(&Zeroizing::new(json)),
                Err(keyring::Error::NoEntry) => Ok(S3BackupConfig::default()),
                Err(error) => Err(error).context("failed to read previous cloud credentials"),
            };
        };
        let mut config = S3BackupConfig {
            last_backup_at: stored.last_backup_at,
            last_backup_failed: stored.last_backup_failed,
            last_sync_at: stored.last_sync_at,
            last_sync_failed: stored.last_sync_failed,
            last_sync_attempt_at: stored.last_sync_attempt_at,
            last_sync_error: stored.last_sync_error,
            ..Default::default()
        };
        for (provider, target) in [
            (CloudProvider::S3, &mut stored.s3),
            (CloudProvider::Webdav, &mut stored.webdav),
        ] {
            let Some(slot) = target.slot else {
                continue;
            };
            let json = Zeroizing::new(
                self.entry(slot.account(provider))?
                    .get_password()
                    .with_context(|| format!("failed to read {} credential", provider.name()))?,
            );
            let saved: TargetCredential = serde_json::from_str(&json)
                .map_err(|_| anyhow::anyhow!("stored cloud credential could not be decoded"))?;
            ensure!(
                saved.connection.provider() == provider,
                "stored cloud credential has an unexpected provider"
            );
            saved.connection.apply(&mut config);
            target.options.prefix = saved.prefix;
            target.options.backup_password = saved.backup_password;
        }
        config.provider_settings = Some(CloudProviderSettings {
            s3: stored.s3.options,
            webdav: stored.webdav.options,
        });
        config.select_provider(stored.active_provider);
        Ok(config)
    }

    /// Publish both settings and credential pointers together. Settings-only edits reuse both slots.
    pub(super) fn save(&self, previous: &S3BackupConfig, next: &S3BackupConfig) -> Result<()> {
        let published = self.read_local()?;
        let mut local = LocalConfig::from_config(next);
        let mut staged = Vec::new();
        let mut obsolete = Vec::new();
        let commit = (|| {
            for (provider, target) in [
                (CloudProvider::S3, &mut local.s3),
                (CloudProvider::Webdav, &mut local.webdav),
            ] {
                let current = published.as_ref().and_then(|config| config.slot(provider));
                let credential = TargetCredential::from_config(next, provider);
                if current.is_some()
                    && credential == TargetCredential::from_config(previous, provider)
                {
                    target.slot = current;
                    continue;
                }
                if let Some(credential) = credential {
                    let slot = current.map_or(Slot::A, Slot::alternate);
                    let account = slot.account(provider);
                    let json = Zeroizing::new(serde_json::to_string(&credential)?);
                    staged.push(account);
                    self.entry(account)?.set_password(&json).with_context(|| {
                        format!("failed to save {} credential", provider.name())
                    })?;
                    target.slot = Some(slot);
                }
                if let Some(slot) = current {
                    obsolete.push(slot.account(provider));
                }
            }
            self.write_local(&local)
        })();
        if commit.is_ok() {
            if published.is_none() {
                obsolete.push(LEGACY_ACCOUNT);
            }
            self.remove_accounts(obsolete);
        } else {
            self.remove_accounts(staged);
        }
        commit
    }

    /// Replace the local settings only after the full document is on disk.
    fn write_local(&self, local: &LocalConfig) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("missing cloud settings directory")?;
        fs::create_dir_all(parent).context("failed to create cloud settings directory")?;
        let mut file = NamedTempFile::new_in(parent).context("failed to stage cloud settings")?;
        serde_json::to_writer(&mut file, local).context("failed to encode cloud settings")?;
        file.as_file()
            .sync_all()
            .context("failed to flush cloud settings")?;
        file.persist(&self.path)
            .context("failed to publish cloud settings")?;
        Ok(())
    }

    fn remove_accounts(&self, accounts: Vec<&str>) {
        for account in accounts {
            if let Err(error) =
                self.entry(account)
                    .and_then(|entry| match entry.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                        Err(error) => Err(error.into()),
                    })
            {
                log::warn!("failed to remove an unused cloud credential: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_records_hold_only_their_target_and_local_settings_have_no_credentials() {
        let mut config = decode_config(
            r#"{"provider":"webdav","endpoint":"https://s3.example.test","bucket":"qa",
                "accessKeyId":"s3-test-id","secretAccessKey":"s3-test-secret",
                "webdavUrl":"https://dav.example.test","webdavUsername":"dav-test-user",
                "webdavPassword":"dav-test-password","prefix":"original-directory",
                "backupPassword":"old-content-secret",
                "syncIntervalHours":24,"retentionCount":4}"#,
        )
        .unwrap();
        let mut s3 = config.options_for(CloudProvider::S3).into_owned();
        s3.prefix = "s3-dir".into();
        s3.backup_password = "s3-content-secret".into();
        config.save_options(CloudProvider::S3, s3);
        // Status and scheduling can grow without consuming space in either OS credential.
        config.last_sync_error = Some("x".repeat(8 * 1024));

        let local = LocalConfig::from_config(&config);
        let file = serde_json::to_string(&local).unwrap();
        for sensitive in [
            "s3-test-id",
            "s3-test-secret",
            "dav-test-user",
            "dav-test-password",
            "old-content-secret",
            "s3-content-secret",
            "original-directory",
        ] {
            assert!(!file.contains(sensitive));
        }
        assert!(file.len() > 8 * 1024);
        assert_eq!(local.webdav.options.retention_count, 4);
        assert_eq!(local.s3.options.sync_interval_hours, 24);

        let s3 = serde_json::to_string(
            &TargetCredential::from_config(&config, CloudProvider::S3).unwrap(),
        )
        .unwrap();
        let dav = serde_json::to_string(
            &TargetCredential::from_config(&config, CloudProvider::Webdav).unwrap(),
        )
        .unwrap();
        assert!(s3.contains("s3-content-secret") && s3.contains("s3-dir"));
        assert!(!s3.contains("dav-test-password"));
        assert!(dav.contains("dav-test-password") && dav.contains("original-directory"));
        assert!(!dav.contains("s3-test-secret"));
    }
}
