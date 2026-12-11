use crate::i18n::keys::CommandKey as Key;

/// 返回美式英文 Tauri 命令错误根因文案。
pub fn label(key: Key) -> &'static str {
    match key {
        Key::CaptureSizeInvalid => "Enter a whole number of MB from 0 to 4294967295. Use 0 for no limit.",
        Key::DragSourceFilesMissing => "The dragged source files no longer exist",
        Key::DragImageMissing => "The image file no longer exists",
        Key::DragTextEmpty => "Text content is empty",
        #[cfg(target_os = "linux")]
        Key::DragTextUnavailable => "Copy and paste text on Linux",
        #[cfg(target_os = "linux")]
        Key::ClipboardFilePathUnavailable => "This file path is unavailable on this Linux device",
        Key::ExternalUrlUnsupported => "Only links starting with http or https can be opened",
        #[cfg(target_os = "windows")]
        Key::ClipboardBusy => "The system clipboard is in use by another program",
        #[cfg(target_os = "windows")]
        Key::ClipboardImageUnreadable => "The saved image is damaged and can't be decoded",
        #[cfg(target_os = "windows")]
        Key::ClipboardImageWriteFailed => "The image can't be written to the system clipboard",
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandIntegrationUnavailable => "GNOME Wayland integration is unavailable. Check Diagnostics",
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandClipboardWriteFailed => {
            "GNOME did not accept the clipboard write. Retry from the EcoPasteSuper window"
        }
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandManualPasteRequired => "Check the clipboard, then paste in the destination window",
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandSetupFailed => "Could not set up GNOME Wayland integration",
        Key::EditSensitiveTextHidden => "This sensitive text is hidden",
        Key::EditTextUnavailable => "This text entry is no longer available",
        Key::PasteQueueItemMissing => "The entry no longer exists and was removed from the paste queue",
        Key::PasteTargetUnavailable => "The content was copied. Select the destination and paste it manually",
        #[cfg(target_os = "macos")]
        Key::PastePermissionMissing => "The content was copied. Paste it manually or grant EcoPasteSuper Accessibility permission to enable automatic paste",
        Key::CloudEndpointRequired => "Enter the endpoint, starting with http:// or https://",
        Key::CloudBucketRequired => "Enter the bucket",
        Key::CloudCredentialsRequired => "Enter the access key ID and secret key",
        Key::CloudWebdavEndpointRequired => {
            "Enter the WebDAV server URL, starting with http:// or https://"
        }
        Key::CloudWebdavCredentialsRequired => "Enter the WebDAV username and app password",
        Key::CloudBackupPasswordTooShort => "The backup password needs at least 8 characters",
        Key::CloudConnectionFailed => "Can't reach the cloud storage",
        Key::CloudSyncBusy => "Wait for the current sync or storage operation to finish",
        Key::CloudSyncScopeInvalid => "Choose at least one category and check the automatic sync interval",
        Key::CloudScheduleInvalid => "Enter a valid interval, daily time, or Cron expression",
        Key::CloudSnapshotInvalid => "Choose at least one category and check the snapshot contents",
        Key::CloudBackupBusy => "A cloud backup is already running",
        Key::CloudTargetChanged => "The sync target changed. Reopen settings and try again",
        Key::CloudPreferencesInvalid => "The cloud preferences are invalid. Upload them again",
        Key::CloudPreferencesMissing => "No preferences have been uploaded to this target",
        Key::CloudPreferencesChanged => "Cloud preferences changed. Preview them again before applying",
        Key::CloudSyncDataTooLarge => "The sync data exceeds the size limit",
        Key::SyncConfigFileInvalid => "The sync configuration file is invalid or uses an unsupported version",
        Key::SyncConfigFileTooLarge => "The sync configuration file exceeds 64 KB",
        Key::SyncConfigKindMismatch => "Choose a configuration file for this connection type",
        Key::SyncConfigPasswordTooShort => "The configuration file password needs at least 12 characters",
        Key::SyncConfigReadFailed => "Could not read the configuration file. Check its path and permissions",
        Key::SyncConfigStoredUnavailable => "Could not read saved credentials. Check the system credential store",
        Key::SyncConfigUnlockFailed => "The configuration file password is wrong or the file is damaged",
        Key::SyncConfigWriteFailed => "Could not create the configuration file. Check the destination and write permissions",
        Key::CloudSyncFileUpload => "Couldn't upload the original files",
        Key::CloudSyncFileDownload => "Couldn't restore the original files",
        Key::CloudSyncFileLimit => "The cloud file archive exceeds 64 MiB",
        Key::CloudSyncFileFolder => "The receiving device's Downloads folder is unavailable",
        Key::BackupPasswordRequired => "Enter the backup password",
        Key::BackupPasswordTooShort => "The backup password needs at least 8 characters",
        Key::BackupPlainWithPassword => "A plain backup can't include a password",
        Key::BackupTargetRequired => "Select where to save the backup",
        Key::BackupExtensionMismatch => "Unexpected backup file extension, expected",
        Key::BackupFileRequired => "Select a .ecopastebak backup file",
        Key::BackupFileInvalid => "Not a valid EcoPaste backup file",
        Key::BackupHeaderInvalid => "The backup file header is invalid",
        Key::EncryptedHeaderInvalid => "The encrypted backup header is invalid",
        Key::BackupEncryptionUnsupported => "This backup encryption format isn't supported yet",
        Key::BackupFormatVersionUnsupported => "This backup format version isn't supported yet",
        Key::BackupPasswordWrong => "The backup password is wrong or the file is damaged",
        Key::BackupManifestMissing => "The backup file is missing manifest.json",
        Key::BackupDatabaseMissing => "The backup file is missing the history database",
        Key::BackupDatabaseInvalid => "The backup database is damaged or incompatible",
        Key::BackupSettingsMissing => "The backup file is missing the settings file",
        Key::BackupSettingsInvalid => "The preferences in the backup are invalid or could not be written",
        Key::HistoryCleanupChanged => "Retention settings or cleanup candidates changed. Enter the limit again to review the new result.",
        Key::SyncObjectInvalid => "The sync object format is invalid",
        Key::SyncHeaderInvalid => "The sync object header is invalid",
        Key::SyncListFailed => "Failed to list sync changes",
        Key::TransferInvalidSettings => "Check the device name, listening port and push rules. Up to five devices can be saved",
        Key::TransferInvalidAddress => "Enter the receiver's local IPv4 address and port",
        Key::TransferInvalidToken => "The access token is invalid. Copy it again from the receiving device",
        Key::TransferInvalidPairing => "Paste the complete pairing information copied from the receiving device",
        Key::TransferMissingDevice => "Add and select a destination device first",
        Key::TransferMissingContent => "The original content or file is no longer available",
        Key::TransferDisabled => "The receiver or data directory is unavailable",
        Key::TransferUnreachable => "Could not reach the device. Check the local network and receiver service",
        Key::TransferPortUnavailable => "The listening port is unavailable. Try another port",
        Key::TransferRejected => "The device rejected the content. Check its capture types and limits",
        Key::TransferUnreadable => "The transfer data or a cross-platform filename is invalid",
        Key::TransferTooLarge => "The transfer exceeds 64 MiB or the receiving device's capture limit",
        Key::TransferBusy => "Device transfer is busy. Try again in a moment",
        Key::TransferInternal => "Could not read or save transfer content or credentials",
        Key::SyncImageStoreUnavailable => "Image storage for sync is unavailable",
        Key::SyncImageDownloadFailed => "Failed to download a synced image",
        Key::SyncImageReadFailed => "Failed to read a synced image",
        Key::CloudListFailed => "Failed to list cloud backups",
        Key::CloudUploadFailed => "Failed to upload the cloud backup",
        Key::CloudDownloadFailed => "Failed to download the cloud backup",
        Key::CloudReadFailed => "Failed to read the cloud backup",
        Key::CloudDeleteFailed => "Failed to delete the cloud backup",
    }
}
