use std::fs;
use std::path::Path;

use anyhow::Context;
use sqlx::SqlitePool;
use tempfile::{Builder, TempDir};

use super::{
    app_error_detail_value, copy_dir_all, copy_file_to, open_backup_db, CONFIG_ARCHIVE_DIR,
    DB_ARCHIVE_DIR, DB_FILENAME, RESOURCES_ARCHIVE_DIR, SETTINGS_FILENAME,
};
use crate::core::{paths, Result};
use crate::db::DatabaseState;
use crate::i18n::commands::Key;
use crate::settings::{Settings, SettingsStore};

const PENDING_RESTORE: &str = ".ecopaste-restore-pending";
const PREVIOUS_RESTORE: &str = "before-last-overwrite";

pub(super) struct PreparedOverwrite {
    staged: TempDir,
    settings: Settings,
}

/// 在活动数据目录所在卷准备新库、资源和设置。校验或迁移失败只影响暂存目录。
pub(super) async fn prepare(source: &Path, live: &Path) -> Result<PreparedOverwrite> {
    let staged = Builder::new()
        .prefix(".ecopaste-restore-")
        .tempdir_in(live)
        .context("failed to stage backup on the data volume")?;
    let config = paths::config_dir_in(staged.path());
    fs::create_dir(&config).context("failed to prepare restored settings directory")?;
    let settings = SettingsStore::stage_backup_settings(
        &source.join(CONFIG_ARCHIVE_DIR).join(SETTINGS_FILENAME),
        &config.join(SETTINGS_FILENAME),
    )
    .map_err(|err| app_error_detail_value(Key::BackupSettingsInvalid, err))?;

    let database = paths::db_dir(staged.path()).join(DB_FILENAME);
    copy_file_to(&source.join(DB_ARCHIVE_DIR).join(DB_FILENAME), &database)?;
    validate_database(&database)
        .await
        .map_err(|err| app_error_detail_value(Key::BackupDatabaseInvalid, err))?;
    let pool = crate::db::init::init_in(staged.path())
        .await
        .map_err(|err| app_error_detail_value(Key::BackupDatabaseInvalid, err))?;
    pool.close().await;

    let resources = source.join(RESOURCES_ARCHIVE_DIR);
    if resources
        .try_exists()
        .context("failed to check backup resources")?
    {
        let target = paths::resources_dir_in(staged.path());
        fs::create_dir(&target).context("failed to prepare restored resource directory")?;
        copy_dir_all(&resources, &target)?;
    }

    Ok(PreparedOverwrite { staged, settings })
}

/// 防止空文件或不属于 EcoPaste 的数据库在迁移时被当作新库。
async fn validate_database(path: &Path) -> Result<()> {
    let pool = open_backup_db(path).await?;
    let result = async {
        let expected_tables = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_schema WHERE type = 'table' \
             AND name IN ('clipboard_items', '_sqlx_migrations')",
        )
        .fetch_one(&pool)
        .await
        .context("failed to read backup database schema")?;
        let integrity = sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
            .fetch_one(&pool)
            .await
            .context("failed to check backup database integrity")?;
        if expected_tables != 2 || integrity != "ok" {
            return Err(anyhow::anyhow!("invalid backup database: {integrity}").into());
        }

        Ok(())
    }
    .await;
    pool.close().await;
    result
}

impl PreparedOverwrite {
    /// 切换失败时恢复原文件和连接池，调用方收到原本的恢复错误。
    pub(super) async fn replace(
        &self,
        live: &Path,
        db: &DatabaseState,
        store: &SettingsStore,
    ) -> Result<()> {
        let mut overwrite_error = None;
        db.close_and_replace(|| async {
            let err = match self.install(live, store).await {
                Ok(pool) => return Ok(pool),
                Err(err) => err,
            };
            let restored = async {
                recover_pending_overwrite(live)?;
                crate::db::init::init_in(live).await
            }
            .await;
            match restored {
                Ok(pool) => {
                    overwrite_error = Some(err);
                    Ok(pool)
                }
                Err(rollback) => Err(anyhow::Error::new(rollback)
                    .context(format!(
                        "backup restore failed ({err}); reopening original data failed"
                    ))
                    .into()),
            }
        })
        .await?;

        overwrite_error.map_or(Ok(()), Err)
    }

    /// 关闭旧连接池后调用。直到库和设置均可用时才移除回滚标记。
    async fn install(&self, live: &Path, store: &SettingsStore) -> Result<SqlitePool> {
        let pending = live.join(PENDING_RESTORE);
        fs::create_dir(&pending).context("failed to reserve backup rollback directory")?;
        let staged = self.staged.path();
        swap_entry(
            &paths::db_dir(staged),
            &paths::db_dir(live),
            &pending.join(DB_ARCHIVE_DIR),
        )?;
        let resources = paths::resources_dir_in(staged);
        if resources.exists() {
            swap_entry(
                &resources,
                &paths::resources_dir_in(live),
                &pending.join(RESOURCES_ARCHIVE_DIR),
            )?;
        }

        let pool = crate::db::init::init_in(live).await?;
        let result = store.install_restored_settings(self.settings.clone(), |path| {
            swap_entry(
                &paths::config_dir_in(staged).join(SETTINGS_FILENAME),
                path,
                &pending.join(SETTINGS_FILENAME),
            )?;
            commit_overwrite(live, staged, &pending)
        });
        if let Err(err) = result {
            pool.close().await;
            return Err(err);
        }

        Ok(pool)
    }
}

/// 同卷改名是提交点。保留最近一次覆盖前的库和被替换的文件，旧的回退副本随暂存目录清理。
fn commit_overwrite(live: &Path, staged: &Path, pending: &Path) -> Result<()> {
    let state = paths::state_dir_in(live);
    fs::create_dir_all(&state).context("failed to prepare retained backup directory")?;
    let previous = state.join(PREVIOUS_RESTORE);
    let retired = staged.join(PREVIOUS_RESTORE);
    if previous
        .try_exists()
        .context("failed to check previous backup")?
    {
        fs::rename(&previous, &retired).context("failed to rotate previous backup")?;
    }
    if let Err(err) = fs::rename(pending, &previous) {
        if retired.exists() {
            if let Err(rollback) = fs::rename(&retired, &previous) {
                log::error!("failed to restore the previous rollback copy: {rollback}");
            }
        }
        return Err(anyhow::Error::new(err)
            .context("failed to commit restored data")
            .into());
    }

    Ok(())
}

fn swap_entry(staged: &Path, live: &Path, saved: &Path) -> Result<()> {
    if live
        .try_exists()
        .with_context(|| format!("failed to check {live:?}"))?
    {
        fs::rename(live, saved).with_context(|| format!("failed to safeguard {live:?}"))?;
    } else {
        fs::File::create(saved.with_extension("missing"))
            .and_then(|file| file.sync_all())
            .with_context(|| format!("failed to record missing {live:?}"))?;
    }
    fs::rename(staged, live).with_context(|| format!("failed to install {live:?}"))?;

    Ok(())
}

/// 恢复失败时立即调用，或下次启动时恢复上次中断的覆盖导入。原数据恢复前一直保存在回滚目录。
pub(crate) fn recover_pending_overwrite(live: &Path) -> Result<()> {
    let pending = live.join(PENDING_RESTORE);
    if !pending
        .try_exists()
        .context("failed to check pending restore")?
    {
        return Ok(());
    }

    for (target, name) in [
        (
            paths::config_dir_in(live).join(SETTINGS_FILENAME),
            SETTINGS_FILENAME,
        ),
        (paths::resources_dir_in(live), RESOURCES_ARCHIVE_DIR),
        (paths::db_dir(live), DB_ARCHIVE_DIR),
    ] {
        let saved = pending.join(name);
        let missing = saved.with_extension("missing");
        if saved
            .try_exists()
            .context("failed to check rollback entry")?
        {
            remove_entry(&target)?;
            fs::rename(&saved, &target).with_context(|| format!("failed to restore {target:?}"))?;
        } else if missing
            .try_exists()
            .context("failed to check rollback marker")?
        {
            remove_entry(&target)?;
            fs::remove_file(&missing).with_context(|| format!("failed to clear {missing:?}"))?;
        }
    }

    fs::remove_dir(&pending).context("failed to clear pending restore")?;
    Ok(())
}

fn remove_entry(path: &Path) -> Result<()> {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(anyhow::Error::new(err)
            .context(format!("failed to remove {path:?}"))
            .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Language;

    async fn fixture(root: &Path, value: &str, language: Language) -> (SqlitePool, SettingsStore) {
        let pool = crate::db::init::init_in(root).await.unwrap();
        sqlx::query("CREATE TABLE restore_fixture (value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO restore_fixture (value) VALUES (?)")
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();

        let resources = paths::resources_dir_in(root);
        fs::create_dir_all(&resources).unwrap();
        fs::write(resources.join("marker"), value).unwrap();
        let store = SettingsStore::new_in(&paths::config_dir_in(root)).unwrap();
        store
            .update(serde_json::json!({ "appearance": { "language": language } }))
            .unwrap();
        (pool, store)
    }

    async fn value(pool: &SqlitePool) -> String {
        sqlx::query_scalar("SELECT value FROM restore_fixture")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn overwrite_preflight_rejects_bad_settings_or_database_without_touching_live_data() {
        let live = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let (pool, store) = fixture(live.path(), "local", Language::ZhCN).await;
        let (backup, _) = fixture(source.path(), "backup", Language::EnUS).await;
        backup.close().await;

        let settings_file = paths::config_dir_in(source.path()).join(SETTINGS_FILENAME);
        let original_settings = fs::read(&settings_file).unwrap();
        fs::write(&settings_file, b"{ broken json").unwrap();
        assert!(prepare(source.path(), live.path()).await.is_err());
        fs::write(&settings_file, original_settings).unwrap();
        fs::write(
            paths::db_dir(source.path()).join(DB_FILENAME),
            b"broken sqlite",
        )
        .unwrap();
        assert!(prepare(source.path(), live.path()).await.is_err());

        assert_eq!(value(&pool).await, "local");
        assert_eq!(store.snapshot().appearance.language, Language::ZhCN);
        assert!(!live.path().join(PENDING_RESTORE).exists());
        pool.close().await;
    }

    #[tokio::test]
    async fn overwrite_rolls_back_on_install_failure_and_keeps_original_after_success() {
        let live = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let (pool, store) = fixture(live.path(), "local", Language::ZhCN).await;
        let db = DatabaseState::new(pool);
        let (source_pool, _) = fixture(source.path(), "backup", Language::EnUS).await;
        source_pool.close().await;
        let live_config = paths::config_dir_in(live.path());
        let resources = paths::resources_dir_in(live.path()).join("marker");
        let retained = paths::state_dir_in(live.path()).join(PREVIOUS_RESTORE);

        let broken = prepare(source.path(), live.path()).await.unwrap();
        fs::remove_file(paths::config_dir_in(broken.staged.path()).join(SETTINGS_FILENAME))
            .unwrap();
        assert!(broken.replace(live.path(), &db, &store).await.is_err());
        assert_eq!(value(&db.pool().await).await, "local");
        assert_eq!(fs::read_to_string(&resources).unwrap(), "local");
        assert_eq!(
            SettingsStore::new_in(&live_config)
                .unwrap()
                .snapshot()
                .appearance
                .language,
            Language::ZhCN
        );
        assert_eq!(store.snapshot().appearance.language, Language::ZhCN);
        assert!(!live.path().join(PENDING_RESTORE).exists());

        let prepared = prepare(source.path(), live.path()).await.unwrap();
        prepared.replace(live.path(), &db, &store).await.unwrap();
        assert_eq!(value(&db.pool().await).await, "backup");
        assert_eq!(fs::read_to_string(&resources).unwrap(), "backup");
        assert_eq!(store.snapshot().appearance.language, Language::EnUS);
        let previous_pool = open_backup_db(&retained.join(DB_ARCHIVE_DIR).join(DB_FILENAME))
            .await
            .unwrap();
        assert_eq!(value(&previous_pool).await, "local");
        assert_eq!(
            fs::read_to_string(retained.join(RESOURCES_ARCHIVE_DIR).join("marker")).unwrap(),
            "local"
        );
        assert!(retained.join(SETTINGS_FILENAME).is_file());
        assert!(!live.path().join(PENDING_RESTORE).exists());
        db.pool().await.close().await;
        previous_pool.close().await;
    }
}
