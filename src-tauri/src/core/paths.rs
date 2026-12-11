//! app data 目录解析的单一入口。
//!
//! 所有持久化位置都从这里取根，集中三件本来散落各模块的事：
//! - `app_local_data_dir().context(...)` 这段解析样板（原先在 settings/window/db/storage/app_store 各写一份）；
//! - `db/`、`resources/`、`config/`、`state/` 这些语义目录名；
//! - 开发 / 生产环境的数据隔离：dev 数据落 `dev/`、release 数据落 `prod/`，互不污染，
//!   便于后续导入导出 / 备份 / 迁移按环境整目录操作。
//! - 自定义数据目录：`<app_local_data>/<env>/storage.json` 始终作为启动锚点，
//!   启动时由 bootstrap manifest 选择活动数据根，本次运行只在显式切换时更新。
//!
//! 启动时准备 bootstrap manifest。各调用方按需创建自己的内容目录，图片和图标仍按需落盘。
//! 叶子文件名（`clipboard.db` /
//! `settings.json` 等）仍由各模块自己拥有——要统一的是「根在哪」。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::core::Result;

/// SQLite 主库与 WAL / SHM sidecar 所在目录名，挂在 [`app_data_dir`] 下。
const DB_DIR: &str = "db";
/// 资源文件（图片、应用图标）的公共父目录名，挂在 [`app_data_dir`] 下。
const RESOURCES_DIR: &str = "resources";
/// 用户配置目录名，挂在 [`app_data_dir`] 下。
const CONFIG_DIR: &str = "config";
/// 本机运行状态目录名，挂在 [`app_data_dir`] 下。
const STATE_DIR: &str = "state";
/// 固定留在 `<app_local_data>/<env>` 的 bootstrap manifest 文件名。
const STORAGE_MANIFEST_FILENAME: &str = "storage.json";
/// 写入真实数据根的 identity manifest 文件名，用于识别 EcoPaste 数据目录。
const STORAGE_IDENTITY_FILENAME: &str = ".ecopaste-storage.json";
/// 用户选择父目录后创建的数据子目录名。
const CUSTOM_DATA_DIR_NAME: &str = "EcoPasteData";
/// 存储 manifest 格式版本。
const STORAGE_MANIFEST_VERSION: u16 = 1;

/// 开发环境数据子目录名（`tauri dev`）。
const DEV_ENV_DIR: &str = "dev";
/// 生产环境数据子目录名（`tauri build`）。
const PROD_ENV_DIR: &str = "prod";

/// 当前环境的数据子目录名：dev 构建走 `dev/`，release 构建走 `prod/`。
/// `cfg!(dev)` 是 Tauri 在 `tauri dev` 时注入的 cfg，与各模块原先选文件名后缀用的判定同源。
const fn env_dir() -> &'static str {
    if cfg!(dev) {
        DEV_ENV_DIR
    } else {
        PROD_ENV_DIR
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageLocation {
    pub current_path: String,
    pub default_path: String,
    pub is_custom: bool,
    /// 自定义数据目录暂时不可用、本次运行回落到默认目录时为 true。
    pub fallback_active: bool,
    /// 暂时不可用的自定义数据目录路径；未处于回落状态时为 `None`。
    pub unavailable_path: Option<String>,
}

/// 持有本次运行实际打开的数据根。磁盘指向和活动目录在回落期间可以不同。
pub struct StoragePaths {
    default_dir: PathBuf,
    active: Mutex<ActiveStorage>,
    /// 同时保护切换前读取的活动目录和切换后的清理，避免两次迁移使用同一个旧路径。
    pub(crate) switch_lock: tokio::sync::Mutex<()>,
}

struct ActiveStorage {
    directory: PathBuf,
    unavailable_path: Option<PathBuf>,
}

impl StoragePaths {
    fn load(default_dir: PathBuf) -> Result<Self> {
        let active = resolve_data_dir(&default_dir)?;

        Ok(Self {
            default_dir,
            active: Mutex::new(active),
            switch_lock: tokio::sync::Mutex::new(()),
        })
    }

    fn directory(&self) -> PathBuf {
        self.active
            .lock()
            .expect("storage paths poisoned")
            .directory
            .clone()
    }

    /// 持久化并发布显式切换。写入失败时保留原来的活动目录和回落状态。
    pub fn commit(&self, directory: PathBuf) -> Result<()> {
        write_storage_identity(&directory)?;
        write_storage_manifest(
            &storage_manifest_path(&self.default_dir),
            &storage_manifest(directory.clone()),
        )?;
        *self.active.lock().expect("storage paths poisoned") = ActiveStorage {
            directory,
            unavailable_path: None,
        };

        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageManifest {
    version: u16,
    environment: String,
    data_dir: PathBuf,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StorageIdentity {
    version: u16,
    environment: String,
    created_at: DateTime<Utc>,
}

/// 在数据库和各持久化仓库初始化之前确定本次运行使用的数据根。
pub fn init(app: &AppHandle) -> Result<()> {
    let dir = app
        .path()
        .app_local_data_dir()
        .context("failed to resolve app local data dir")?;
    app.manage(StoragePaths::load(dir.join(env_dir()))?);

    Ok(())
}

/// 默认数据根。未启用自定义数据目录时，真实数据仍落在 `<app_local_data>/<env>`。
pub fn default_data_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(app.state::<StoragePaths>().default_dir.clone())
}

/// 用户选择父目录后创建 EcoPaste 自有数据子目录。
pub fn custom_data_dir(parent: &Path) -> PathBuf {
    parent.join(CUSTOM_DATA_DIR_NAME).join(env_dir())
}

/// 返回当前真实数据根、默认数据根，以及是否处于自定义目录。
pub fn storage_location(app: &AppHandle) -> Result<StorageLocation> {
    let paths = app.state::<StoragePaths>();
    let active = paths.active.lock().expect("storage paths poisoned");
    let fallback_active = active.unavailable_path.is_some();

    Ok(StorageLocation {
        // 回落状态下指向仍是自定义目录，「还原默认目录」必须可用。
        is_custom: fallback_active || active.directory != paths.default_dir,
        current_path: active.directory.to_string_lossy().into_owned(),
        default_path: paths.default_dir.to_string_lossy().into_owned(),
        fallback_active,
        unavailable_path: active
            .unavailable_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned()),
    })
}

/// `<data_root>`：当前环境所有持久化位置的根；其下按语义拆分为 db、resources、
/// config 与 state。
pub fn app_data_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(app.state::<StoragePaths>().directory())
}

/// 根据 bootstrap manifest 决定本次运行的数据根。
///
/// 自定义目录不可用时不改写 manifest，只回落到默认目录并置回落状态。盘符变化、移动硬盘
/// 未接入这类暂时性故障很常见；一旦改写指向，用户之后「切回原目录」会被当成迁移目标。
fn resolve_data_dir(default: &Path) -> Result<ActiveStorage> {
    let manifest_path = storage_manifest_path(default);

    let manifest = match read_storage_manifest(&manifest_path) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => {
            let manifest = storage_manifest(default.to_path_buf());
            write_storage_manifest(&manifest_path, &manifest)?;
            manifest
        }
        Err(err) => {
            log::warn!("storage manifest unreadable, using default data dir: {err}");
            let manifest = storage_manifest(default.to_path_buf());
            write_storage_manifest(&manifest_path, &manifest)?;
            manifest
        }
    };

    if manifest.environment != env_dir() || manifest.version != STORAGE_MANIFEST_VERSION {
        log::warn!("storage manifest metadata mismatch, using default data dir");
        let manifest = storage_manifest(default.to_path_buf());
        write_storage_manifest(&manifest_path, &manifest)?;

        return Ok(ActiveStorage {
            directory: manifest.data_dir,
            unavailable_path: None,
        });
    }

    let unavailable_reason = if manifest.data_dir == default {
        None
    } else {
        storage_dir_invalid_reason(&manifest.data_dir)
    };
    let Some(reason) = unavailable_reason else {
        return Ok(ActiveStorage {
            directory: manifest.data_dir,
            unavailable_path: None,
        });
    };

    log::warn!(
        "storage data dir {:?} {reason}, falling back to default data dir for this session (manifest kept)",
        manifest.data_dir
    );

    Ok(ActiveStorage {
        directory: default.to_path_buf(),
        unavailable_path: Some(manifest.data_dir),
    })
}

/// 自定义数据目录不可用的原因；可用时返回 `None`。
fn storage_dir_invalid_reason(data_dir: &Path) -> Option<String> {
    if !data_dir.exists() {
        return Some("is missing".to_owned());
    }

    match has_valid_storage_identity(data_dir) {
        Ok(true) => None,
        Ok(false) => Some("identity mismatch".to_owned()),
        Err(err) => Some(format!("identity unreadable: {err}")),
    }
}

/// 当前是否因自定义数据目录不可用而回落到了默认目录。
pub fn is_storage_fallback_active(app: &AppHandle) -> bool {
    app.state::<StoragePaths>()
        .active
        .lock()
        .expect("storage paths poisoned")
        .unavailable_path
        .is_some()
}

/// 写入真实数据根 identity manifest，供迁移目标目录校验。
pub fn write_storage_identity(data_dir: &Path) -> Result<()> {
    fs::create_dir_all(data_dir)
        .with_context(|| format!("failed to create storage dir at {data_dir:?}"))?;
    let identity = StorageIdentity {
        version: STORAGE_MANIFEST_VERSION,
        environment: env_dir().to_owned(),
        created_at: Utc::now(),
    };
    let path = data_dir.join(STORAGE_IDENTITY_FILENAME);
    let json =
        serde_json::to_string_pretty(&identity).context("failed to serialize storage identity")?;

    fs::write(&path, json).with_context(|| format!("failed to write storage identity {path:?}"))?;
    Ok(())
}

/// 目录里是否存在本仓库写入的 identity manifest。
pub fn has_storage_identity(data_dir: &Path) -> bool {
    data_dir.join(STORAGE_IDENTITY_FILENAME).exists()
}

/// 校验目标目录是否可作为 EcoPaste 数据根：空目录允许使用，已有 identity 时必须匹配。
pub fn validate_storage_target(data_dir: &Path) -> Result<()> {
    let identity_path = data_dir.join(STORAGE_IDENTITY_FILENAME);
    if identity_path.exists() {
        let content = fs::read_to_string(&identity_path)
            .with_context(|| format!("failed to read storage identity {identity_path:?}"))?;
        let identity: StorageIdentity =
            serde_json::from_str(&content).context("failed to parse storage identity")?;
        if identity.version == STORAGE_MANIFEST_VERSION && identity.environment == env_dir() {
            return Ok(());
        }

        return Err(anyhow::anyhow!("目标目录不是当前环境的 EcoPaste 数据目录").into());
    }

    if data_dir.exists()
        && fs::read_dir(data_dir)
            .with_context(|| format!("failed to read storage target {data_dir:?}"))?
            .next()
            .is_some()
    {
        return Err(anyhow::anyhow!("目标 EcoPaste 数据目录已存在且不是有效数据目录").into());
    }

    Ok(())
}

/// `<app_data_dir>/db`：SQLite 主库与 sidecar 的目录。
pub fn db_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(DB_DIR)
}

/// `<app_data_dir>/resources`：图片、应用图标等资源文件的公共父目录。
pub fn resources_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(resources_dir_in(&app_data_dir(app)?))
}

pub(crate) fn resources_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join(RESOURCES_DIR)
}

/// `<app_data_dir>/config`：用户偏好配置目录。
pub fn config_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(config_dir_in(&app_data_dir(app)?))
}

pub(crate) fn config_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join(CONFIG_DIR)
}

/// `<app_data_dir>/state`：窗口位置等本机运行状态目录。
pub fn state_dir(app: &AppHandle) -> Result<PathBuf> {
    Ok(state_dir_in(&app_data_dir(app)?))
}

pub(crate) fn state_dir_in(data_dir: &Path) -> PathBuf {
    data_dir.join(STATE_DIR)
}

fn storage_manifest_path(bootstrap: &Path) -> PathBuf {
    bootstrap.join(STORAGE_MANIFEST_FILENAME)
}

fn storage_manifest(data_dir: PathBuf) -> StorageManifest {
    StorageManifest {
        version: STORAGE_MANIFEST_VERSION,
        environment: env_dir().to_owned(),
        data_dir,
        updated_at: Utc::now(),
    }
}

fn read_storage_manifest(path: &Path) -> Result<Option<StorageManifest>> {
    if !path.exists() {
        return Ok(None);
    }

    let content = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    Ok(Some(
        serde_json::from_str(&content).with_context(|| format!("failed to parse {path:?}"))?,
    ))
}

fn write_storage_manifest(path: &Path, manifest: &StorageManifest) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create manifest dir at {parent:?}"))?;
    }

    let json =
        serde_json::to_string_pretty(manifest).context("failed to serialize storage manifest")?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json).with_context(|| format!("failed to write {tmp:?}"))?;
    fs::rename(&tmp, path).with_context(|| format!("failed to promote {tmp:?} to {path:?}"))?;
    Ok(())
}

fn has_valid_storage_identity(data_dir: &Path) -> Result<bool> {
    let identity_path = data_dir.join(STORAGE_IDENTITY_FILENAME);
    if !identity_path.exists() {
        return Ok(false);
    }

    let content = fs::read_to_string(&identity_path)
        .with_context(|| format!("failed to read storage identity {identity_path:?}"))?;
    let identity: StorageIdentity =
        serde_json::from_str(&content).context("failed to parse storage identity")?;
    Ok(identity.version == STORAGE_MANIFEST_VERSION && identity.environment == env_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("ecopaste-storage-paths-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();

            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn empty_storage_target_is_allowed() {
        let temp = TempDir::new();

        validate_storage_target(temp.path()).unwrap();
    }

    #[test]
    fn custom_data_dir_uses_named_data_container() {
        let temp = TempDir::new();

        assert_eq!(
            custom_data_dir(temp.path()),
            temp.path().join("EcoPasteData").join(env_dir())
        );
    }

    #[test]
    fn storage_target_with_matching_identity_is_allowed() {
        let temp = TempDir::new();

        write_storage_identity(temp.path()).unwrap();

        validate_storage_target(temp.path()).unwrap();
    }

    #[test]
    fn storage_target_with_mismatched_identity_is_rejected() {
        let temp = TempDir::new();
        let identity = StorageIdentity {
            version: STORAGE_MANIFEST_VERSION,
            environment: "other".to_owned(),
            created_at: Utc::now(),
        };
        fs::write(
            temp.path().join(STORAGE_IDENTITY_FILENAME),
            serde_json::to_string_pretty(&identity).unwrap(),
        )
        .unwrap();

        assert!(validate_storage_target(temp.path()).is_err());
    }

    #[test]
    fn non_empty_storage_target_without_identity_is_rejected() {
        let temp = TempDir::new();
        fs::write(temp.path().join("random.txt"), "not EcoPaste").unwrap();

        assert!(validate_storage_target(temp.path()).is_err());
    }

    fn write_manifest(bootstrap: &Path, data_dir: &Path) {
        let manifest = StorageManifest {
            version: STORAGE_MANIFEST_VERSION,
            environment: env_dir().to_owned(),
            data_dir: data_dir.to_path_buf(),
            updated_at: Utc::now(),
        };
        write_storage_manifest(&storage_manifest_path(bootstrap), &manifest).unwrap();
    }

    fn read_manifest(bootstrap: &Path) -> StorageManifest {
        let content = fs::read_to_string(storage_manifest_path(bootstrap)).unwrap();

        serde_json::from_str(&content).unwrap()
    }

    #[test]
    fn missing_custom_data_dir_falls_back_without_rewriting_manifest() {
        let temp = TempDir::new();
        let bootstrap = temp.path().join("bootstrap");
        let custom = temp.path().join("EcoPasteData").join(env_dir());
        write_manifest(&bootstrap, &custom);

        let resolved = resolve_data_dir(&bootstrap).unwrap();

        assert_eq!(resolved.directory, bootstrap);
        assert_eq!(resolved.unavailable_path.as_deref(), Some(custom.as_path()));
        assert_eq!(read_manifest(&bootstrap).data_dir, custom);
    }

    #[test]
    fn regression_restored_directory_does_not_change_the_active_root() {
        let temp = TempDir::new();
        let bootstrap = temp.path().join("bootstrap");
        let custom = temp.path().join("custom");
        write_manifest(&bootstrap, &custom);
        let manifest_path = storage_manifest_path(&bootstrap);
        let initial_manifest = fs::read(&manifest_path).unwrap();
        let paths = StoragePaths::load(bootstrap.clone()).unwrap();

        assert_eq!(paths.directory(), bootstrap);
        write_storage_identity(&custom).unwrap();

        assert_eq!(paths.directory(), bootstrap);
        assert_eq!(
            paths.active.lock().unwrap().unavailable_path.as_deref(),
            Some(custom.as_path())
        );
        assert_eq!(fs::read(manifest_path).unwrap(), initial_manifest);
        assert_eq!(StoragePaths::load(bootstrap).unwrap().directory(), custom);

        paths.commit(custom.clone()).unwrap();

        assert_eq!(paths.directory(), custom);
        assert_eq!(paths.active.lock().unwrap().unavailable_path, None);
    }

    #[test]
    fn custom_data_dir_with_mismatched_identity_falls_back_without_rewriting_manifest() {
        let temp = TempDir::new();
        let bootstrap = temp.path().join("bootstrap");
        let custom = temp.path().join("EcoPasteData").join(env_dir());
        fs::create_dir_all(&custom).unwrap();
        fs::write(custom.join("unrelated.txt"), "not ecopaste").unwrap();
        write_manifest(&bootstrap, &custom);

        let resolved = resolve_data_dir(&bootstrap).unwrap();

        assert_eq!(resolved.directory, bootstrap);
        assert_eq!(resolved.unavailable_path.as_deref(), Some(custom.as_path()));
        assert_eq!(read_manifest(&bootstrap).data_dir, custom);
    }

    #[test]
    fn valid_custom_data_dir_is_used_at_startup() {
        let temp = TempDir::new();
        let bootstrap = temp.path().join("bootstrap");
        let custom = temp.path().join("EcoPasteData").join(env_dir());
        write_storage_identity(&custom).unwrap();
        write_manifest(&bootstrap, &custom);

        let resolved = resolve_data_dir(&bootstrap).unwrap();

        assert_eq!(resolved.directory, custom);
        assert_eq!(resolved.unavailable_path, None);
    }
}
