//! 来源应用仓储：以 macOS bundle id / Windows exe 路径作主键去重，
//! 同 id 二次入库走「保留 created_at、刷新 name/icon_file/updated_at」语义——
//! 应用改名或换图标时无需重建条目，引用方（`clipboard_items.source_app_id`）天然跟着更新。

use anyhow::Context;
use chrono::Utc;
use sqlx::{QueryBuilder, Sqlite, SqliteExecutor, SqlitePool};

use crate::core::Result;
use crate::db::models::{ClipboardApp, Platform};

const SELECT_APP: &str = "SELECT id, name, icon_file, platform, created_at, updated_at \
     FROM clipboard_apps";
const PACKAGE_FILTER_PREFIX: &str = "windows-package:";

/// WindowsApps 路径里的包全名含版本和架构。按包系列及包内 EXE 路径归并，
/// 保留同一包内不同程序以及普通同名 EXE 的独立身份。
pub(crate) fn packaged_filter_id(path: &str) -> Option<String> {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let mut parts = path.split(['\\', '/']);
    let drive = parts.next()?.as_bytes();
    if !matches!(drive, [letter, b':'] if letter.is_ascii_alphabetic()) {
        return None;
    }
    let parent = parts.next()?;
    let apps_folder = if parent.eq_ignore_ascii_case("Program Files") {
        parts.next()?
    } else {
        parent
    };
    if !apps_folder.eq_ignore_ascii_case("WindowsApps") {
        return None;
    }

    let full_name = parts.next()?;
    let mut package = full_name.split('_');
    let name = package.next()?;
    let version = package.next()?;
    let architecture = package.next()?;
    let _resource_id = package.next()?;
    let publisher = package.next()?;
    let mut version = version.split('.');
    if package.next().is_some()
        || !(3..=50).contains(&name.len())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        || !(0..4).all(|_| {
            version
                .next()
                .and_then(|part| part.parse::<u16>().ok())
                .is_some()
        })
        || version.next().is_some()
        || !matches!(
            architecture.to_ascii_lowercase().as_str(),
            "x86" | "x64" | "arm" | "arm64" | "neutral" | "x86a64"
        )
        || publisher.len() != 13
        || !publisher.bytes().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }

    let relative = parts.collect::<Vec<_>>();
    if relative
        .iter()
        .any(|part| part.is_empty() || matches!(*part, "." | ".."))
    {
        return None;
    }
    let executable = relative.join("/").to_lowercase();
    if !executable.ends_with(".exe") {
        return None;
    }

    Some(format!("{PACKAGE_FILTER_PREFIX}{name}_{publisher}/{executable}").to_lowercase())
}

/// 普通来源沿用原始应用 id。包系列筛选在查询时解析成已登记的历史来源，
/// 避免变更已有剪贴板记录、忽略配置或备份里的应用 id。
pub(super) async fn resolve_filter_ids<'executor>(
    executor: impl SqliteExecutor<'executor>,
    filter_id: Option<&str>,
) -> Result<Option<Vec<String>>> {
    let Some(filter_id) = filter_id else {
        return Ok(None);
    };
    if !filter_id.starts_with(PACKAGE_FILTER_PREFIX) {
        return Ok(Some(vec![filter_id.to_owned()]));
    }

    let ids = sqlx::query_scalar::<_, String>(
        "SELECT id FROM clipboard_apps WHERE platform = ? ORDER BY id",
    )
    .bind(Platform::Windows)
    .fetch_all(executor)
    .await
    .context("failed to resolve clipboard app filter")?;

    Ok(Some(
        ids.into_iter()
            .filter(|id| packaged_filter_id(id).as_deref() == Some(filter_id))
            .collect(),
    ))
}

/// 按 id 查单条记录。
#[allow(dead_code)]
pub async fn find_app_by_id(pool: &SqlitePool, id: &str) -> Result<Option<ClipboardApp>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_APP);
    qb.push(" WHERE id = ").push_bind(id.to_owned());
    let row = qb
        .build_query_as::<ClipboardApp>()
        .fetch_optional(pool)
        .await
        .context("failed to find clipboard app by id")?;
    Ok(row)
}

/// 按 id 列表批量取——给前端渲染卡片时一次性补齐 icon/name 用。
/// 空列表直接返回空结果，避免拼出 `IN ()` 这种非法 SQL。
pub async fn list_apps_by_ids(pool: &SqlitePool, ids: &[String]) -> Result<Vec<ClipboardApp>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_APP);
    qb.push(" WHERE id IN (");
    let mut sep = qb.separated(", ");
    for id in ids {
        sep.push_bind(id.clone());
    }
    qb.push(")");
    let rows = qb
        .build_query_as::<ClipboardApp>()
        .fetch_all(pool)
        .await
        .context("failed to list clipboard apps by ids")?;
    Ok(rows)
}

/// 列出全部已知应用（监听过程中捕获、手动添加或默认忽略物化的应用）。
/// 名称按大小写不敏感升序，给前端过滤选择 UI 一个稳定顺序。
pub async fn list_all_apps(pool: &SqlitePool) -> Result<Vec<ClipboardApp>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_APP);
    qb.push(" ORDER BY name COLLATE NOCASE ASC, id ASC");
    let rows = qb
        .build_query_as::<ClipboardApp>()
        .fetch_all(pool)
        .await
        .context("failed to list all clipboard apps")?;
    Ok(rows)
}

/// 删除未被历史记录引用的来源应用，返回实际删除的应用 id。
pub async fn delete_unreferenced_apps(pool: &SqlitePool, ids: &[String]) -> Result<Vec<String>> {
    let mut deleted = Vec::new();

    for id in ids {
        let result = sqlx::query(
            "DELETE FROM clipboard_apps \
             WHERE id = ? \
               AND NOT EXISTS (SELECT 1 FROM clipboard_items WHERE source_app_id = ? LIMIT 1)",
        )
        .bind(id)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to delete unreferenced clipboard app")?;

        if result.rows_affected() > 0 {
            deleted.push(id.clone());
        }
    }

    Ok(deleted)
}

/// upsert：id 已存在则只刷新 name / icon_file / updated_at；不存在则全量插入。
/// 显式分两路而非依赖 `INSERT OR REPLACE`：后者会重置 created_at 与（潜在的）外键级联。
pub async fn upsert_app(pool: &SqlitePool, app: &ClipboardApp) -> Result<()> {
    let now = Utc::now();
    let updated = sqlx::query(
        "UPDATE clipboard_apps SET name = ?, icon_file = ?, updated_at = ? WHERE id = ?",
    )
    .bind(app.name.as_str())
    .bind(app.icon_file.as_deref())
    .bind(now)
    .bind(app.id.as_str())
    .execute(pool)
    .await
    .context("failed to update clipboard app")?;

    if updated.rows_affected() > 0 {
        return Ok(());
    }

    sqlx::query(
        "INSERT INTO clipboard_apps (id, name, icon_file, platform, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(app.id.as_str())
    .bind(app.name.as_str())
    .bind(app.icon_file.as_deref())
    .bind(app.platform)
    .bind(app.created_at)
    .bind(app.updated_at)
    .execute(pool)
    .await
    .context("failed to insert clipboard app")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::memory_pool;
    use chrono::DateTime;

    #[test]
    fn packaged_filter_identity_ignores_version_but_keeps_publisher_and_program() {
        let old =
            r"C:\Program Files\WindowsApps\Example.Chat_1.0.0.0_x64__123456789abcd\app\Chat.exe";
        let upgraded = r"\\?\D:\WindowsApps\EXAMPLE.Chat_2.0.0.0_arm64__123456789ABCD\App\chat.EXE";
        let other_program =
            r"C:\WindowsApps\Example.Chat_2.0.0.0_x64__123456789abcd\tools\Chat.exe";
        let other_publisher =
            r"C:\WindowsApps\Example.Chat_2.0.0.0_x64__123456789abce\app\Chat.exe";
        let portable = r"C:\Portable\Example.Chat_2.0.0.0_x64__123456789abcd\app\Chat.exe";
        let invalid = r"C:\WindowsApps\Example.Chat_latest_x64__123456789abcd\app\Chat.exe";
        let key = packaged_filter_id(old);

        assert_eq!(
            key.as_deref(),
            Some("windows-package:example.chat_123456789abcd/app/chat.exe")
        );
        assert_eq!(packaged_filter_id(upgraded), key);
        assert_ne!(packaged_filter_id(other_program), key);
        assert_ne!(packaged_filter_id(other_publisher), key);
        assert_eq!(packaged_filter_id(portable), None);
        assert_eq!(packaged_filter_id(invalid), None);
    }

    fn sample_app(id: &str) -> ClipboardApp {
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        ClipboardApp {
            id: id.to_owned(),
            name: format!("name-{id}"),
            icon_file: Some(format!("{id}.png")),
            platform: Platform::Macos,
            created_at: ts,
            updated_at: ts,
        }
    }

    #[tokio::test]
    async fn insert_then_find_roundtrip() {
        let pool = memory_pool().await;
        let app = sample_app("com.example.foo");
        upsert_app(&pool, &app).await.unwrap();

        let got = find_app_by_id(&pool, &app.id).await.unwrap().unwrap();
        assert_eq!(got.id, app.id);
        assert_eq!(got.name, "name-com.example.foo");
        assert_eq!(got.icon_file.as_deref(), Some("com.example.foo.png"));
    }

    #[tokio::test]
    async fn upsert_refreshes_name_and_icon_but_keeps_created_at() {
        let pool = memory_pool().await;
        let mut app = sample_app("com.example.bar");
        upsert_app(&pool, &app).await.unwrap();
        let first = find_app_by_id(&pool, &app.id).await.unwrap().unwrap();

        // 同 id 再写：改名、换图标。
        app.name = "renamed".to_owned();
        app.icon_file = Some("other.png".to_owned());
        upsert_app(&pool, &app).await.unwrap();

        let after = find_app_by_id(&pool, &app.id).await.unwrap().unwrap();
        assert_eq!(after.name, "renamed");
        assert_eq!(after.icon_file.as_deref(), Some("other.png"));
        // created_at 不变；updated_at 刷新（>= 原值，避免时间精度抖动）。
        assert_eq!(after.created_at, first.created_at);
        assert!(after.updated_at >= first.updated_at);
    }

    #[tokio::test]
    async fn find_missing_returns_none() {
        let pool = memory_pool().await;
        assert!(find_app_by_id(&pool, "nope").await.unwrap().is_none());
    }
}
