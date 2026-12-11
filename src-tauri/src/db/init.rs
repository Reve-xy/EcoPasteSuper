use std::{borrow::Cow, path::Path};

use anyhow::Context;
use sqlx::migrate::{Migrate, Migration, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{AssertSqlSafe, ConnectOptions, SqlSafeStr, SqlitePool};
use tauri::AppHandle;

use super::path::db_path_in;
use crate::core::Result;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");
const MIGRATIONS_TABLE: &str = "_sqlx_migrations";
// 这些迁移曾在未固定 SQL 行尾的构建中发布。
const LAST_MIGRATION_WITH_LEGACY_EOL: i64 = 14;

pub async fn init(app: &AppHandle) -> Result<SqlitePool> {
    init_in(&crate::core::paths::app_data_dir(app)?).await
}

/// 打开指定数据根里的数据库，允许切换时先验证目标库再发布新路径。
pub(crate) async fn init_in(data_dir: &Path) -> Result<SqlitePool> {
    let path = db_path_in(data_dir)?;

    let options = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .foreign_keys(true)
        .disable_statement_logging();

    let pool = SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .with_context(|| format!("failed to open sqlite database at {path:?}"))?;

    if let Err(err) = migrate(&pool).await {
        pool.close().await;
        return Err(err);
    }

    log::info!("sqlite pool ready at {path:?}");
    Ok(pool)
}

/// 允许旧库中同一份迁移 SQL 的 LF / CRLF 校验和。保留旧库记录，由 SQLx 继续校验其它差异。
async fn migrate(pool: &SqlitePool) -> Result<()> {
    let mut conn = pool
        .acquire()
        .await
        .context("failed to acquire sqlite connection")?;
    conn.ensure_migrations_table(MIGRATIONS_TABLE)
        .await
        .context("failed to open sqlite migration ledger")?;
    let applied = conn
        .list_applied_migrations(MIGRATIONS_TABLE)
        .await
        .context("failed to read sqlite migration ledger")?;
    drop(conn);

    let mut compatible = None;
    for (index, migration) in MIGRATOR.iter().enumerate() {
        if migration.version > LAST_MIGRATION_WITH_LEGACY_EOL {
            break;
        }
        let Some(previous) = applied.iter().find(|row| row.version == migration.version) else {
            continue;
        };
        if previous.checksum != migration.checksum
            && previous.checksum == alternate_checksum(migration)
        {
            let migrations =
                compatible.get_or_insert_with(|| MIGRATOR.iter().cloned().collect::<Vec<_>>());
            migrations[index].checksum = previous.checksum.clone();
        }
    }

    // 只对已应用的条目采用等价校验和，新执行的 SQL 和校验和仍然来自嵌入的迁移。
    let compatible = compatible.map(|migrations| Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    });
    compatible
        .as_ref()
        .unwrap_or(&MIGRATOR)
        .run(pool)
        .await
        .context("failed to run sqlite migrations")?;

    Ok(())
}

fn alternate_checksum(migration: &Migration) -> Cow<'static, [u8]> {
    let original = migration.sql.as_str();
    let alternate = if original.contains("\r\n") {
        original.replace("\r\n", "\n")
    } else {
        original.replace('\n', "\r\n")
    };

    Migration::new(
        migration.version,
        migration.description.clone(),
        migration.migration_type,
        AssertSqlSafe(alternate).into_sql_str(),
        migration.no_tx,
    )
    .checksum
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::TempDbDir;

    /// 用 ECOPASTE_LEGACY_DB_FIXTURE 指定旧版本关闭后的数据库文件，实际升级只在临时副本上进行。
    #[tokio::test]
    #[ignore = "requires an existing legacy database fixture"]
    async fn upgrades_existing_database_fixture() {
        let source = std::env::var_os("ECOPASTE_LEGACY_DB_FIXTURE")
            .expect("set ECOPASTE_LEGACY_DB_FIXTURE to a legacy database file");
        let dir = TempDbDir::new("upgrade-fixture");
        let path = db_path_in(dir.path()).unwrap();
        std::fs::copy(source, &path).unwrap();

        let before = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&path).read_only(true))
            .await
            .unwrap();
        let ledger = |pool: SqlitePool| async move {
            sqlx::query_as::<_, (i64, Vec<u8>)>(
                "SELECT version, checksum FROM _sqlx_migrations ORDER BY version",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let count = |pool: SqlitePool| async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM clipboard_items")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let before_ledger = ledger(before.clone()).await;
        let before_count = count(before.clone()).await;
        before.close().await;

        let after = init_in(dir.path()).await.unwrap();
        let after_ledger = ledger(after.clone()).await;
        assert!(after_ledger.starts_with(&before_ledger));
        assert_eq!(
            after_ledger.last().unwrap().0,
            MIGRATOR.iter().last().unwrap().version
        );
        assert_eq!(count(after.clone()).await, before_count);
        let integrity = sqlx::query_scalar::<_, String>("PRAGMA quick_check(1)")
            .fetch_one(&after)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
        println!(
            "migration entries {} -> {}, clipboard rows preserved ({before_count})",
            before_ledger.len(),
            after_ledger.len()
        );
        after.close().await;
    }

    #[tokio::test]
    async fn upgrades_legacy_migration_line_endings_and_rejects_other_checksums() {
        let dir = TempDbDir::new("migration-eol");
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(db_path_in(dir.path()).unwrap())
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        MIGRATOR.run_to(11, &pool).await.unwrap();
        let migration = &MIGRATOR.iter().as_slice()[3];
        let legacy_checksum = alternate_checksum(migration);
        let set_checksum = |checksum: Vec<u8>| {
            sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
                .bind(checksum)
                .bind(migration.version)
        };
        set_checksum(legacy_checksum.to_vec())
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let pool = init_in(dir.path()).await.unwrap();
        let applied = sqlx::query_as::<_, (i64, Vec<u8>)>(
            "SELECT version, checksum FROM _sqlx_migrations ORDER BY version",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            applied.last().unwrap().0,
            MIGRATOR.iter().last().unwrap().version
        );
        assert_eq!(applied[3].1, legacy_checksum.as_ref());
        set_checksum(vec![0; 48]).execute(&pool).await.unwrap();
        pool.close().await;

        let Err(crate::core::AppError::Other(err)) = init_in(dir.path()).await else {
            panic!("changed migration checksum must be rejected");
        };
        assert!(matches!(
            err.downcast_ref::<sqlx::migrate::MigrateError>(),
            Some(sqlx::migrate::MigrateError::VersionMismatch(4))
        ));
    }
}
