pub mod apps;
pub mod benches;
pub mod file_icons;
pub mod formats;
pub mod groups;
pub mod init;
pub mod items;
pub mod metrics;
pub mod models;
pub mod operations;
pub mod path;
pub mod recycle;
pub mod state;
pub mod sync;
pub(crate) mod sync_files;
pub(crate) mod sync_scope;

pub use init::init;
pub use path::db_path;
pub use state::DatabaseState;

#[cfg(test)]
pub(crate) mod test_support {
    use std::str::FromStr;

    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::SqlitePool;

    /// 仓储层单测用的内存库连接池：单连接（保证所有查询命中同一个 in-memory DB）+
    /// 开启外键（验证 `ON DELETE SET NULL`）+ 跑完整 `migrations`。
    pub async fn memory_pool() -> SqlitePool {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .expect("valid sqlite url")
            .foreign_keys(true);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("failed to open in-memory sqlite");

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .expect("failed to run migrations on in-memory sqlite");

        pool
    }

    /// 文件库临时目录（测试结束自动删除）。
    pub(crate) struct TempDbDir(pub std::path::PathBuf);

    impl TempDbDir {
        pub(crate) fn new(tag: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("ecopaste-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("failed to create temp db dir");
            Self(path)
        }

        pub(crate) fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDbDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
}

/// 真实升级路径闭环：模拟存量用户库（0001-0008 带数据）升级到完整迁移集，
/// 验证 0009 的 FTS rebuild 不丢检索能力、拼音列归一、触发器继续维护。
#[cfg(test)]
mod upgrade_tests {
    use super::test_support::TempDbDir;
    use sqlx::migrate::Migrator;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sqlx::SqlitePool;
    use std::path::Path;
    use std::str::FromStr;

    /// 拷贝 `migrations/` 中文件名小于 `up_to` 前缀的迁移到目标目录。
    fn copy_migrations_up_to(dst: &Path, up_to: &str) {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        std::fs::create_dir_all(dst).unwrap();
        for entry in std::fs::read_dir(&src).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sql") && name.as_str() < up_to {
                std::fs::copy(entry.path(), dst.join(&name)).unwrap();
            }
        }
    }

    async fn file_pool(dir: &Path) -> SqlitePool {
        let url = format!("sqlite://{}?mode=rwc", dir.join("upgrade.db").display());
        let options = SqliteConnectOptions::from_str(&url)
            .expect("valid sqlite url")
            .foreign_keys(true);
        SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("failed to open file sqlite")
    }

    #[tokio::test]
    async fn legacy_database_upgrades_through_0009_without_losing_search() {
        let temp = TempDbDir::new("upgrade");

        // 旧库：仅 0001-0008。
        let old_dir = temp.path().join("old-migrations");
        copy_migrations_up_to(&old_dir, "0009");
        let old_migrator = Migrator::new(Path::new(&old_dir)).await.unwrap();
        let pool = file_pool(temp.path()).await;
        old_migrator.run(&pool).await.unwrap();

        // 造存量数据（绕过仓储层，直接模拟历史写入状态）：
        // 1) 中文行，pinyin 为 NULL（未回填的存量行）；
        // 2) 中文行，pinyin 已有值；
        // 3) 英文行，pinyin 为 NULL（处理后无拼音的历史表示）。
        for (id, text, pinyin) in [
            ("legacy-null", "南京长江大桥", None::<&str>),
            (
                "legacy-value",
                "重庆火锅底料",
                Some("chongqing huoguo diliao\ncqhgd"),
            ),
            ("legacy-english", "quarterly report", None),
        ] {
            sqlx::query(
                "INSERT INTO clipboard_items (id, kind, content, content_hash, search_text, \
                 pinyin, platform, created_at, updated_at) \
                 VALUES (?, 'text', ?, ?, ?, ?, 'windows', ?, ?)",
            )
            .bind(id)
            .bind(text)
            .bind(format!("hash-{id}"))
            .bind(text)
            .bind(pinyin)
            .bind("2026-10-01T00:00:00Z")
            .bind("2026-10-01T00:00:00Z")
            .execute(&pool)
            .await
            .unwrap();
        }

        // 升级前基线：旧 FTS（两列）能按正文检索。
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '\"quarterly\"*'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            hits, 1,
            "baseline FTS must index search_text before upgrade"
        );

        // 应用完整迁移集（补 0009）。
        let full_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let full_migrator = Migrator::new(full_dir.as_path()).await.unwrap();
        full_migrator.run(&pool).await.unwrap();

        // 1) 拼音 NULL 归一为 ''（P03 约定）。
        let nulls: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items WHERE pinyin IS NULL")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(nulls, 0);

        // 2) rebuild 后正文检索不回退。
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '\"quarterly\"*'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1);

        // 3) rebuild 后拼音列进入索引：值行按全拼子串命中。
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{pinyin} : \"huoguo\"'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1);

        // 4) 列过滤表达式仍按检索列前缀命中（trigram 最短 3 字符，取 3 字前缀）。
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{search_text note} : \"南京长\"*'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1);

        // 5) 升级后新写入由新触发器维护（含拼音列）。
        sqlx::query(
            "INSERT INTO clipboard_items (id, kind, content, content_hash, search_text, \
             pinyin, platform, created_at, updated_at) \
             VALUES ('after-upgrade', 'text', '北京欢迎你', 'hash-after', '北京欢迎你', \
                     'beijinghuanyingni\nbhyn', 'windows', ?, ?)",
        )
        .bind("2026-10-02T00:00:00Z")
        .bind("2026-10-02T00:00:00Z")
        .execute(&pool)
        .await
        .unwrap();
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{pinyin} : \"huanyingni\"'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1);

        // 6) 升级后 UPDATE 检索列仍重建索引；元数据 UPDATE 不动 FTS。
        let before: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE clipboard_items SET is_favorite = 1 WHERE id = 'after-upgrade'")
            .execute(&pool)
            .await
            .unwrap();
        let after: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after - before, 1, "metadata update must not touch FTS");

        sqlx::query("UPDATE clipboard_items SET note = '升级备注内容' WHERE id = 'after-upgrade'")
            .execute(&pool)
            .await
            .unwrap();
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{note} : \"升级备注\"'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1, "note update must rebuild FTS");

        // 迁移版本表推进到最新。
        let version: i64 = sqlx::query_scalar(
            "SELECT version FROM _sqlx_migrations ORDER BY version DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        // 与 migrations 目录最大版本保持一致（目录新增迁移时自动跟随）。
        let latest = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
            .unwrap()
            .flatten()
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.split("_").next())
                    .and_then(|prefix| prefix.parse::<i64>().ok())
            })
            .max()
            .unwrap();
        assert_eq!(version, latest);

        pool.close().await;
    }

    /// 0013 分类日桶：旧库（0012）升级只新增分类表，不回补历史分类；
    /// 旧总量与剪贴板内容保留，升级后新事件开始记录分类。
    #[tokio::test]
    async fn legacy_database_upgrades_to_category_metrics_without_backfill() {
        let temp = TempDbDir::new("upgrade-category");

        // 旧库：0001-0012。
        let old_dir = temp.path().join("old-migrations");
        copy_migrations_up_to(&old_dir, "0013");
        let old_migrator = Migrator::new(Path::new(&old_dir)).await.unwrap();
        let pool = file_pool(temp.path()).await;
        old_migrator.run(&pool).await.unwrap();

        // 造旧数据：剪贴板条目 + 已有采集总量（无分类）。
        sqlx::query(
            "INSERT INTO clipboard_items (id, kind, content, content_hash, search_text, \
             platform, created_at, updated_at) \
             VALUES ('legacy-item', 'text', 'legacy', 'hash-legacy', 'legacy', \
                     'windows', '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO clipboard_daily_metrics \
             (metric_date, metric, source_app_id, count, bytes, created_at, updated_at) \
             VALUES ('2026-10-01', 'capture_event', NULL, 9, 100, '2026-10-01T00:00:00Z', '2026-10-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap();

        // 应用完整迁移集（补 0013）。
        let full_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let full_migrator = Migrator::new(full_dir.as_path()).await.unwrap();
        full_migrator.run(&pool).await.unwrap();

        // 旧数据保留。
        let items: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        let totals: i64 =
            sqlx::query_scalar("SELECT COALESCE(SUM(count), 0) FROM clipboard_daily_metrics")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((items, totals), (1, 9));

        // 新分类表存在且为空：历史分类不伪造。
        let categories: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_daily_category_metrics")
                .fetch_one(&pool)
                .await
                .unwrap();
        let gaps: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_category_metrics_gaps")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!((categories, gaps), (0, 0));

        // 升级后查询：分类起点为 None，序列全部不可用。
        let since = crate::db::metrics::category_metrics_since(&pool)
            .await
            .unwrap();
        assert!(since.is_none());

        // 升级后新事件正常记录分类。
        crate::db::metrics::record_capture_event(&pool, None, 5, false, "text", None)
            .await
            .unwrap();
        let bucket: i64 = sqlx::query_scalar(
            "SELECT capture_count FROM clipboard_daily_category_metrics WHERE category = 'text'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(bucket, 1);

        pool.close().await;
    }

    /// 一次性真机验证（手动运行）：对真实 dev 库的只读副本执行 FTS 与排序
    /// 计划检查，确认 0009 rebuild 后真实数据可检索。
    #[tokio::test]
    #[ignore = "one-off real dev db verification"]
    async fn verify_real_dev_db_fts() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::str::FromStr;

        let url = std::env::var("ECOPASTE_REAL_DB").expect("set ECOPASTE_REAL_DB");
        let opts = SqliteConnectOptions::from_str(&format!("sqlite://{url}?mode=ro"))
            .unwrap()
            .read_only(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();

        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        let fts_all: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM clipboard_items_fts")
            .fetch_one(&pool)
            .await
            .unwrap();
        let text_hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{search_text note} : \"nan\"*'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let pinyin_hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '{pinyin} : \"nan\"'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let plans: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "EXPLAIN QUERY PLAN SELECT id FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
        )
        .fetch_all(&pool)
        .await
        .unwrap();

        println!(
            "items={total} fts_rows={fts_all} text_hits={text_hits} pinyin_hits={pinyin_hits}"
        );
        for (_, _, _, detail) in &plans {
            println!("plan: {detail}");
        }
        assert!(fts_all >= total, "fts should cover all items after rebuild");

        pool.close().await;
    }
}
