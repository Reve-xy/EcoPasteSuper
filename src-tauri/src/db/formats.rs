//! 条目的附加富文本表示：一次复制同时带 HTML 和 RTF 时，主内容之外的那一份，以及 RTF 的原始字节。
//!
//! 写回时与主内容一并写入剪贴板，由目标程序自选格式。

use anyhow::Context;
use chrono::Utc;
use sqlx::{SqliteConnection, SqlitePool};

use crate::core::Result;
use crate::db::models::{ClipboardItem, ClipboardKind};

/// HTML 片段原文，UTF-8。
pub const FORMAT_HTML: &str = "html";
/// RTF 原始字节。
pub const FORMAT_RTF: &str = "rtf";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ItemFormat {
    pub format: String,
    #[serde(with = "base64_bytes")]
    pub data: Vec<u8>,
}

mod base64_bytes {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)
    }
}

/// 为刚插入的条目写入附加格式；空列表直接返回。
#[cfg(test)]
pub async fn insert_item_formats(
    pool: &SqlitePool,
    item_id: &str,
    formats: &[ItemFormat],
) -> Result<()> {
    if formats.is_empty() {
        return Ok(());
    }

    let mut tx = pool
        .begin()
        .await
        .context("failed to begin clipboard item formats transaction")?;
    insert_item_formats_exec(&mut tx, item_id, formats).await?;
    tx.commit()
        .await
        .context("failed to commit clipboard item formats")?;

    Ok(())
}

/// 在条目的写事务中保存附加格式。
pub(super) async fn insert_item_formats_exec(
    connection: &mut SqliteConnection,
    item_id: &str,
    formats: &[ItemFormat],
) -> Result<()> {
    let now = Utc::now();
    for format in formats {
        sqlx::query(
            "INSERT INTO clipboard_item_formats (item_id, format, data, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(item_id)
        .bind(format.format.as_str())
        .bind(format.data.as_slice())
        .bind(now)
        .bind(now)
        .execute(&mut *connection)
        .await
        .context("failed to insert clipboard item format")?;
    }
    Ok(())
}

/// 读取条目的附加格式；没有时返回空列表。
pub async fn find_item_formats(pool: &SqlitePool, item_id: &str) -> Result<Vec<ItemFormat>> {
    let rows = sqlx::query_as::<_, (String, Vec<u8>)>(
        "SELECT format, data FROM clipboard_item_formats WHERE item_id = ? ORDER BY format",
    )
    .bind(item_id)
    .fetch_all(pool)
    .await
    .context("failed to query clipboard item formats")?;

    Ok(rows
        .into_iter()
        .map(|(format, data)| ItemFormat { format, data })
        .collect())
}

/// 读取文本类条目的附加格式。其它类型的条目没有附加格式，不查库。
pub async fn find_item_formats_for(
    pool: &SqlitePool,
    item: &ClipboardItem,
) -> Result<Vec<ItemFormat>> {
    if item.kind != ClipboardKind::Text {
        return Ok(Vec::new());
    }

    find_item_formats(pool, &item.id).await
}

/// 清掉条目的附加格式。主内容被编辑后它们已经对不上，必须一并丢弃。
pub async fn delete_item_formats<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    item_id: &str,
) -> Result<()> {
    sqlx::query("DELETE FROM clipboard_item_formats WHERE item_id = ?")
        .bind(item_id)
        .execute(executor)
        .await
        .context("failed to delete clipboard item formats")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::items::{content_hash, delete_item, insert_item};
    use crate::db::models::Platform;
    use crate::db::test_support::memory_pool;

    fn text_item(content: &str) -> ClipboardItem {
        let now = Utc::now();

        ClipboardItem {
            id: uuid::Uuid::new_v4().to_string(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, content),
            content: content.to_owned(),
            search_text: Some(content.to_owned()),
            summary: Some(content.to_owned()),
            file_types: None,
            size: Some(content.len() as i64),
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: now,
            updated_at: now,
            sync_rev: None,
            expires_at: None,
            source_app_name: None,
            source_app_icon_file: None,
            source_app_icon_path: None,
            image_thumbnail_path: None,
            file_entries: None,
            files_preview_kind: None,
            available_actions: Vec::new(),
            color_preview: None,
            display_created_at: String::new(),
        }
    }

    fn html(data: &[u8]) -> ItemFormat {
        ItemFormat {
            format: FORMAT_HTML.to_owned(),
            data: data.to_vec(),
        }
    }

    fn rtf(data: &[u8]) -> ItemFormat {
        ItemFormat {
            format: FORMAT_RTF.to_owned(),
            data: data.to_vec(),
        }
    }

    #[tokio::test]
    async fn item_formats_round_trip_and_cascade_on_item_delete() {
        let pool = memory_pool().await;
        let item = text_item("hello");
        insert_item(&pool, &item).await.unwrap();

        insert_item_formats(&pool, &item.id, &[]).await.unwrap();
        assert!(find_item_formats(&pool, &item.id).await.unwrap().is_empty());

        // 含非 UTF-8 字节的 RTF 必须原样存取。
        let formats = vec![html(b"<b>hello</b>"), rtf(b"{\\rtf1 \xd6\xd0\xce\xc4}")];
        insert_item_formats(&pool, &item.id, &formats)
            .await
            .unwrap();
        assert_eq!(find_item_formats(&pool, &item.id).await.unwrap(), formats);

        delete_item(&pool, &item.id).await.unwrap();
        assert!(find_item_formats(&pool, &item.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn delete_item_formats_clears_only_the_target_item() {
        let pool = memory_pool().await;
        let (first, second) = (text_item("first"), text_item("second"));
        insert_item(&pool, &first).await.unwrap();
        insert_item(&pool, &second).await.unwrap();
        insert_item_formats(&pool, &first.id, &[html(b"one")])
            .await
            .unwrap();
        insert_item_formats(&pool, &second.id, &[html(b"two")])
            .await
            .unwrap();

        delete_item_formats(&pool, &first.id).await.unwrap();

        assert!(find_item_formats(&pool, &first.id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            find_item_formats(&pool, &second.id).await.unwrap(),
            vec![html(b"two")]
        );
    }

    #[tokio::test]
    async fn formats_are_looked_up_only_for_text_items() {
        let pool = memory_pool().await;
        let mut image_item = text_item("image.png");
        image_item.kind = ClipboardKind::Image;
        let text = text_item("text");
        insert_item(&pool, &image_item).await.unwrap();
        insert_item(&pool, &text).await.unwrap();
        insert_item_formats(&pool, &image_item.id, &[html(b"stale")])
            .await
            .unwrap();

        // 即便库里残留了数据，非文本条目也不带附加格式。
        assert!(find_item_formats_for(&pool, &image_item)
            .await
            .unwrap()
            .is_empty());
        assert!(find_item_formats_for(&pool, &text)
            .await
            .unwrap()
            .is_empty());
    }
}
