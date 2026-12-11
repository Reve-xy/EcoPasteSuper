//! 加密的同步配置文件。配置明文只在内存中使用。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::TryRng;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

use super::s3::{CloudProvider, PortableCloudConfig};
use super::{app_error, app_error_value, password_cipher};
use crate::core::Result;
use crate::device_transfer::PortableDeviceConfig;
use crate::i18n::commands::Key;

// V1 的布局固定为 magic + salt + nonce + 经过认证的 JSON 密文。
// 派生参数也是 V1 的一部分，不从文件读取。
const MAGIC: &[u8] = b"ECOPASTESYNC1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const MAX_FILE_BYTES: usize = 64 * 1024;
const MIN_PASSWORD_CHARS: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ConfigKind {
    S3,
    Webdav,
    DeviceTransfer,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", content = "config", rename_all = "camelCase")]
pub(crate) enum SyncConfigFile {
    Cloud(PortableCloudConfig),
    DeviceTransfer(PortableDeviceConfig),
}

impl SyncConfigFile {
    fn kind(&self) -> ConfigKind {
        match self {
            Self::Cloud(config) => match config.connection.provider() {
                CloudProvider::S3 => ConfigKind::S3,
                CloudProvider::Webdav => ConfigKind::Webdav,
            },
            Self::DeviceTransfer(_) => ConfigKind::DeviceTransfer,
        }
    }
}

/// 在目标目录写入并刷盘密文，再原子替换配置文件。
pub(crate) fn export(path: &Path, config: &SyncConfigFile, password: &str) -> Result<()> {
    validate_password(password)?;
    let plain = Zeroizing::new(
        serde_json::to_vec(config).map_err(|_| app_error_value(Key::SyncConfigFileInvalid))?,
    );
    if MAGIC.len() + SALT_LEN + NONCE_LEN + plain.len() + TAG_LEN > MAX_FILE_BYTES {
        return app_error(Key::SyncConfigFileTooLarge);
    }

    let mut salt = [0; SALT_LEN];
    let mut nonce = [0; NONCE_LEN];
    let sealed = (|| -> anyhow::Result<Vec<u8>> {
        rand::rngs::SysRng.try_fill_bytes(&mut salt)?;
        rand::rngs::SysRng.try_fill_bytes(&mut nonce)?;
        cipher(password, &salt)?
            .encrypt(&XNonce::from(nonce), authenticated(&plain))
            .map_err(|_| anyhow::anyhow!("configuration encryption failed"))
    })()
    .map_err(|error| {
        log::warn!("could not encrypt sync configuration: {error:#}");
        app_error_value(Key::SyncConfigWriteFailed)
    })?;

    write_file(path, &salt, &nonce, &sealed).map_err(|error| {
        log::warn!("could not write sync configuration: {error:#}");
        app_error_value(Key::SyncConfigWriteFailed)
    })
}

/// 读取有限大小的文件，认证后再解码并验证配置类型。
pub(crate) fn import(path: &Path, kind: ConfigKind, password: &str) -> Result<SyncConfigFile> {
    validate_password(password)?;
    let mut bytes = Vec::new();
    let read = (|| -> std::io::Result<()> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::other("configuration path is not a file"));
        }
        File::open(path)?
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        Ok(())
    })();
    read.map_err(|error| {
        log::warn!("could not read sync configuration: {error:#}");
        app_error_value(Key::SyncConfigReadFailed)
    })?;
    if bytes.len() > MAX_FILE_BYTES {
        return app_error(Key::SyncConfigFileTooLarge);
    }
    let (salt, tail) = bytes
        .strip_prefix(MAGIC)
        .and_then(<[u8]>::split_first_chunk::<SALT_LEN>)
        .ok_or_else(|| app_error_value(Key::SyncConfigFileInvalid))?;
    let (nonce, sealed) = tail
        .split_first_chunk::<NONCE_LEN>()
        .filter(|(_, sealed)| sealed.len() > TAG_LEN)
        .ok_or_else(|| app_error_value(Key::SyncConfigFileInvalid))?;

    let plain = Zeroizing::new(
        cipher(password, salt)?
            .decrypt(&XNonce::from(*nonce), authenticated(sealed))
            .map_err(|_| app_error_value(Key::SyncConfigUnlockFailed))?,
    );
    let config: SyncConfigFile =
        serde_json::from_slice(&plain).map_err(|_| app_error_value(Key::SyncConfigFileInvalid))?;
    if config.kind() != kind {
        return app_error(Key::SyncConfigKindMismatch);
    }
    Ok(config)
}

fn validate_password(password: &str) -> Result<()> {
    if password.trim().is_empty() || password.chars().count() < MIN_PASSWORD_CHARS {
        return app_error(Key::SyncConfigPasswordTooShort);
    }
    Ok(())
}

fn cipher(password: &str, salt: &[u8; SALT_LEN]) -> Result<XChaCha20Poly1305> {
    password_cipher(password, salt, 64 * 1024, 3, 1)
}

fn authenticated(msg: &[u8]) -> Payload<'_, '_> {
    Payload { msg, aad: MAGIC }
}

fn write_file(path: &Path, salt: &[u8], nonce: &[u8], sealed: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(MAGIC)?;
    temp.write_all(salt)?;
    temp.write_all(nonce)?;
    temp.write_all(sealed)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const PASSWORD: &str = "config-test-password-测";

    fn cloud_file(connection: Value) -> Value {
        json!({
            "kind": "cloud",
            "config": {
                "connection": connection,
                "prefix": "department/team",
                "backupPassword": "cloud-fixture-password",
                "syncScope": { "range": "categories", "categories": ["plainText", "html"],
                    "favoritesOnly": true, "fileContents": false },
                "syncIntervalHours": 6
            }
        })
    }

    fn s3_file() -> Value {
        cloud_file(json!({
            "provider": "s3", "endpoint": "https://s3.example.test", "region": "us-east-1",
            "bucket": "fixtures", "accessKeyId": "fixture-access-key",
            "secretAccessKey": "fixture-secret-key"
        }))
    }

    #[test]
    fn each_configuration_type_round_trips_without_plaintext() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile.ecopastesync");
        let cases = [
            (ConfigKind::S3, s3_file(), "fixture-secret-key"),
            (
                ConfigKind::Webdav,
                cloud_file(json!({
                    "provider": "webdav", "url": "https://dav.example.test/dav/",
                    "username": "fixture-user", "password": "dav-fixture-password"
                })),
                "dav-fixture-password",
            ),
            (
                ConfigKind::DeviceTransfer,
                json!({
                    "kind": "deviceTransfer",
                    "config": {
                        "port": 41234, "autoCopy": true, "mode": "categories",
                        "categories": ["plainText", "html"], "target": "11111111111111111111111111111111",
                        "peers": [{
                            "id": "11111111111111111111111111111111", "name": "Fixture peer",
                            "address": "http://127.0.0.1:41234/api/device-transfer/v1",
                            "token": "a".repeat(64)
                        }]
                    }
                }),
                "aaaaaaaaaaaaaaaa",
            ),
        ];
        for (kind, payload, secret) in cases {
            let config = serde_json::from_value::<SyncConfigFile>(payload.clone()).unwrap();
            export(&path, &config, PASSWORD).unwrap();
            let encrypted = fs::read(&path).unwrap();
            assert!(encrypted.starts_with(MAGIC));
            assert!(!encrypted
                .windows(secret.len())
                .any(|part| part == secret.as_bytes()));

            let decoded = import(&path, kind, PASSWORD).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), payload);
        }
    }

    #[test]
    fn exports_use_fresh_randomness_and_import_rejects_wrong_password_type_and_tampering() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile.ecopastesync");
        let config = serde_json::from_value::<SyncConfigFile>(s3_file()).unwrap();
        export(&path, &config, PASSWORD).unwrap();
        let first = fs::read(&path).unwrap();

        export(&path, &config, PASSWORD).unwrap();
        let mut second = fs::read(&path).unwrap();
        assert_ne!(
            &first[MAGIC.len()..MAGIC.len() + SALT_LEN],
            &second[MAGIC.len()..MAGIC.len() + SALT_LEN]
        );
        assert_ne!(first, second);

        let wrong = import(&path, ConfigKind::S3, "different-password")
            .err()
            .unwrap();
        assert_eq!(
            wrong.to_string(),
            app_error_value(Key::SyncConfigUnlockFailed).to_string()
        );
        let mismatch = import(&path, ConfigKind::Webdav, PASSWORD).err().unwrap();
        assert_eq!(
            mismatch.to_string(),
            app_error_value(Key::SyncConfigKindMismatch).to_string()
        );

        *second.last_mut().unwrap() ^= 1;
        fs::write(&path, second).unwrap();
        let tampered = import(&path, ConfigKind::S3, PASSWORD).err().unwrap();
        assert_eq!(
            tampered.to_string(),
            app_error_value(Key::SyncConfigUnlockFailed).to_string()
        );
    }

    #[test]
    fn short_password_keeps_previous_file_and_invalid_headers_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("profile.ecopastesync");
        let config = serde_json::from_value::<SyncConfigFile>(s3_file()).unwrap();
        fs::write(&path, b"previous data").unwrap();
        assert!(export(&path, &config, "too-short").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"previous data");
        assert!(import(&path, ConfigKind::S3, PASSWORD).is_err());

        fs::write(&path, MAGIC).unwrap();
        assert!(import(&path, ConfigKind::S3, PASSWORD).is_err());
        fs::write(&path, vec![0; MAX_FILE_BYTES + 1]).unwrap();
        let oversized = import(&path, ConfigKind::S3, PASSWORD).err().unwrap();
        assert_eq!(
            oversized.to_string(),
            app_error_value(Key::SyncConfigFileTooLarge).to_string()
        );
    }
}
