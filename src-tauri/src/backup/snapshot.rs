use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, SqlitePool};
use tauri::{AppHandle, Manager};

use super::{BackupExportMode, BackupSourcePaths, ExportHistoryBackupOptions};
use crate::clipboard::ImageStore;
use crate::core::{paths, Result};
use crate::db::sync_scope::{append_filter, RecordRange, SyncCategory, SyncScope};
use crate::i18n::commands::{localize, Key};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SnapshotMode {
    #[default]
    Full,
    Lite,
    Categories,
    Favorites,
}

impl SnapshotMode {
    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Self::Full => "",
            Self::Lite => "--lite",
            Self::Categories => "--categories",
            Self::Favorites => "--favorites",
        }
    }

    pub(crate) fn from_stem(stem: &str) -> Self {
        [Self::Lite, Self::Categories, Self::Favorites]
            .into_iter()
            .find(|mode| stem.ends_with(mode.suffix()))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "mode",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SnapshotPlan {
    #[default]
    Full,
    Lite,
    Categories {
        categories: Vec<SyncCategory>,
        #[serde(default)]
        favorites_only: bool,
    },
    Favorites,
}

impl SnapshotPlan {
    pub(crate) fn mode(&self) -> SnapshotMode {
        match self {
            Self::Full => SnapshotMode::Full,
            Self::Lite => SnapshotMode::Lite,
            Self::Categories { .. } => SnapshotMode::Categories,
            Self::Favorites => SnapshotMode::Favorites,
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !matches!(self, Self::Categories { categories, .. } if categories.is_empty() || categories.len() > SyncCategory::ALL.len())
    }

    /// A full snapshot can restore the entire data root. Other modes select live history only.
    fn scope(&self) -> Option<SyncScope> {
        match self {
            Self::Full => None,
            Self::Lite => Some(SyncScope {
                range: RecordRange::Categories,
                categories: SyncCategory::ALL
                    .into_iter()
                    .filter(|category| {
                        !matches!(category, SyncCategory::Image | SyncCategory::Files)
                    })
                    .collect(),
                ..SyncScope::default()
            }),
            Self::Categories {
                categories,
                favorites_only,
            } => Some(SyncScope {
                range: RecordRange::Categories,
                categories: categories.clone(),
                favorites_only: *favorites_only,
                ..SyncScope::default()
            }),
            Self::Favorites => Some(SyncScope {
                favorites_only: true,
                ..SyncScope::default()
            }),
        }
    }
}

/// Export selected data into the existing encrypted container. A partial backup uses a fresh
/// database so unselected history, search indexes and cached resources never enter its payload.
pub(super) async fn export(
    app: &AppHandle,
    target: &Path,
    password: &str,
    plan: &SnapshotPlan,
) -> Result<()> {
    let storage = app.state::<paths::StoragePaths>();
    let _storage = storage.switch_lock.lock().await;
    let live = super::backup_source_paths(app)?;
    let pool = app.state::<crate::db::DatabaseState>().pool().await;
    let temp = tempfile::tempdir().context("create snapshot workspace")?;
    let options = ExportHistoryBackupOptions {
        mode: BackupExportMode::Encrypted,
        password: Some(password.to_owned()),
    };
    let scope = plan.scope();
    let db_path = temp.path().join(super::DB_FILENAME);
    let (counts, sources) = if let Some(scope) = scope {
        let dest = crate::db::init::init_in(temp.path()).await?;
        let sources = BackupSourcePaths {
            db_path: paths::db_dir(temp.path()).join(super::DB_FILENAME),
            resources_dir: temp.path().join("snapshot-resources"),
            settings_path: temp.path().join(super::SETTINGS_FILENAME),
        };
        let stage = async {
            copy_history(&dest, &live.db_path, &scope).await?;
            copy_images(app, &dest, &live.resources_dir, &sources.resources_dir).await?;
            super::load_counts(&dest).await
        }
        .await;
        dest.close().await;
        if !sources.resources_dir.exists() {
            std::fs::create_dir(&sources.resources_dir).context("create snapshot resources")?;
        }
        (stage?, sources)
    } else {
        sqlx::query("VACUUM INTO ?")
            .bind(db_path.to_string_lossy().as_ref())
            .execute(&pool)
            .await
            .context("copy consistent snapshot database")?;
        let sources = BackupSourcePaths { db_path, ..live };
        let copied = super::open_backup_db(&sources.db_path).await?;
        let counts = super::load_counts(&copied).await;
        copied.close().await;
        (counts?, sources)
    };

    let lang = crate::i18n::current_language(app);
    let manifest = super::build_manifest(
        app,
        chrono::Utc::now(),
        options.mode,
        counts,
        super::dir_size(&sources.resources_dir)?,
    )?;
    let target = target.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let payload = temp.path().join("payload.zip");
        super::write_payload_zip(&sources, &payload, &manifest, &target)?;
        super::write_container(
            &target,
            &payload,
            options.mode,
            super::validate_password_options(&options)?,
        )?;
        Ok(())
    })
    .await
    .context("snapshot export worker")?
    .map_err(|err| localize(err, lang))
}

/// Populate only related groups, apps and alternate formats inside one SQLite read snapshot.
async fn copy_history(dest: &SqlitePool, live: &Path, scope: &SyncScope) -> Result<()> {
    let mut connection = dest.acquire().await.context("acquire snapshot database")?;
    sqlx::query("ATTACH DATABASE ? AS live")
        .bind(live.to_string_lossy().as_ref())
        .execute(&mut *connection)
        .await
        .context("attach live history for snapshot")?;
    let mut tx = sqlx::Connection::begin(&mut *connection)
        .await
        .context("begin snapshot transaction")?;
    sqlx::query("CREATE TEMP TABLE selected_snapshot_items (id TEXT PRIMARY KEY)")
        .execute(&mut *tx)
        .await
        .context("stage snapshot selection")?;
    let mut select = QueryBuilder::new(
        "INSERT INTO selected_snapshot_items SELECT id FROM live.clipboard_items WHERE 1=1",
    );
    append_filter(&mut select, scope.lanes());
    select
        .build()
        .execute(&mut *tx)
        .await
        .context("select snapshot items")?;
    for statement in [
        "INSERT OR REPLACE INTO main.clipboard_groups SELECT groups.* FROM live.clipboard_groups groups WHERE groups.id IN (SELECT item.group_id FROM live.clipboard_items item WHERE item.id IN (SELECT id FROM temp.selected_snapshot_items))",
        "INSERT INTO main.clipboard_apps SELECT apps.id, apps.name, NULL, apps.platform, apps.created_at, apps.updated_at FROM live.clipboard_apps apps WHERE apps.id IN (SELECT item.source_app_id FROM live.clipboard_items item WHERE item.id IN (SELECT id FROM temp.selected_snapshot_items))",
        "INSERT INTO main.clipboard_items SELECT item.* FROM live.clipboard_items item WHERE item.id IN (SELECT id FROM temp.selected_snapshot_items)",
        "INSERT INTO main.clipboard_item_formats SELECT formats.* FROM live.clipboard_item_formats formats WHERE formats.item_id IN (SELECT id FROM temp.selected_snapshot_items)",
    ] {
        sqlx::query(statement).execute(&mut *tx).await.context("copy selected history")?;
    }
    tx.commit().await.context("commit snapshot")?;
    sqlx::query("DETACH DATABASE live")
        .execute(&mut *connection)
        .await
        .context("detach live history")?;
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&mut *connection)
        .await
        .context("checkpoint selected history")?;
    Ok(())
}

async fn copy_images(app: &AppHandle, pool: &SqlitePool, live: &Path, target: &Path) -> Result<()> {
    let images: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT content FROM clipboard_items WHERE kind = 'image'")
            .fetch_all(pool)
            .await
            .context("load selected image paths")?;
    let store = app.state::<ImageStore>();
    let mut copies = Vec::with_capacity(images.len());
    for name in images {
        if name.contains(['/', '\\', ':']) || !name.ends_with(".png") {
            return super::app_error(Key::CloudSnapshotInvalid);
        }
        let source = store.origin_path(&name);
        let relative = source
            .strip_prefix(live)
            .context("image outside resource directory")?;
        copies.push((source.clone(), target.join(relative)));
    }
    tauri::async_runtime::spawn_blocking(move || {
        for (source, target) in copies {
            super::copy_file_to(&source, &target)?;
        }
        Ok(())
    })
    .await
    .context("snapshot image worker")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn partial_snapshot_only_contains_matching_rows_and_formats() {
        let live = tempfile::tempdir().unwrap();
        let pool = crate::db::init::init_in(live.path()).await.unwrap();
        let db = paths::db_dir(live.path()).join(super::super::DB_FILENAME);
        for (id, kind, subtype, favorite, content) in [
            ("text", "text", None, false, "unique-ordinary-text"),
            ("html", "text", Some("html"), true, "unique-keep-html"),
            ("rtf", "text", Some("rtf"), false, "ordinary-rtf"),
            ("image", "image", None, true, "filtered-image-file.png"),
            ("files", "files", None, false, "unique-original-files"),
        ] {
            sqlx::query("INSERT INTO clipboard_items (id, kind, sub_kind, content, search_text, content_hash, is_favorite, platform, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, 'linux', '2026-12-03T00:00:00Z', '2026-12-03T00:00:00Z')")
                .bind(id).bind(kind).bind(subtype).bind(content).bind(content).bind(id).bind(favorite)
                .execute(&pool).await.unwrap();
        }
        for id in ["text", "html"] {
            sqlx::query("INSERT INTO clipboard_item_formats VALUES (?, 'rtf', X'01', '2026-12-03T00:00:00Z', '2026-12-03T00:00:00Z')")
                .bind(id).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO search_bookmarks (id, query, created_at, updated_at) VALUES ('legacy', 'legacy-search', '2026-12-03T00:00:00Z', '2026-12-03T00:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        let plans = [
            (SnapshotPlan::Lite, vec!["html", "rtf", "text"]),
            (SnapshotPlan::Favorites, vec!["html", "image"]),
            (
                SnapshotPlan::Categories {
                    categories: vec![SyncCategory::Html, SyncCategory::PlainText],
                    favorites_only: true,
                },
                vec!["html"],
            ),
        ];
        for (plan, expected) in plans {
            let dir = tempfile::tempdir().unwrap();
            let dest = crate::db::init::init_in(dir.path()).await.unwrap();
            copy_history(&dest, &db, &plan.scope().unwrap())
                .await
                .unwrap();
            let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM clipboard_items ORDER BY id")
                .fetch_all(&dest)
                .await
                .unwrap();
            assert_eq!(ids, expected);
            let formats: Vec<String> =
                sqlx::query_scalar("SELECT item_id FROM clipboard_item_formats ORDER BY item_id")
                    .fetch_all(&dest)
                    .await
                    .unwrap();
            assert_eq!(
                formats,
                expected
                    .iter()
                    .copied()
                    .filter(|id| *id == "text" || *id == "html")
                    .collect::<Vec<_>>()
            );
            let legacy_bookmarks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM search_bookmarks")
                .fetch_one(&dest)
                .await
                .unwrap();
            assert_eq!(legacy_bookmarks, 0);
            dest.close().await;
            let bytes =
                std::fs::read(paths::db_dir(dir.path()).join(super::super::DB_FILENAME)).unwrap();
            assert!(!bytes
                .windows(b"unique-original-files".len())
                .any(|part| part == b"unique-original-files"));
        }
    }
}
