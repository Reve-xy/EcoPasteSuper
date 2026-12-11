use anyhow::Context;
use blake3::Hasher;
use chrono::{DateTime, Datelike, Local, LocalResult, NaiveDate, TimeZone, Utc};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

/// 列表摘要最大字符数；与 ingest 层口径一致。
const SUMMARY_MAX_CHARS: usize = 256;
use sqlx::{QueryBuilder, Sqlite, SqliteConnection, SqliteExecutor, SqlitePool};

use super::formats::{insert_item_formats_exec, ItemFormat};
use super::sync::next_sync_rev;
use crate::core::{AppError, Result};
use crate::db::models::{
    ClipboardGroupFilter, ClipboardItem, ClipboardItemQuery, ClipboardItemSort, ClipboardKind,
    ClipboardPageAnchor, ClipboardSubKind, ClipboardTextFilter,
};

pub(super) const SELECT_ITEM: &str = "SELECT id, kind, sub_kind, code_language, group_id, source_app_id, content, \
     content_hash, search_text, summary, file_types, size, width, height, use_count, favorite_order, \
     is_favorite, is_pinned, is_sensitive, platform, note, created_at, updated_at, sync_rev FROM clipboard_items";

/// 列表/单条刷新场景的精简 SELECT：text 类型条目的 `content` 与 `search_text` 一律置空，
/// 由前端用 `summary` 渲染。HTML/RTF/长纯文本可能很大（用户复制整段文档），
/// 整段过 IPC + 进 DOM 是这条链路最昂贵的一环；image/files 的 content 是
/// 文件名 / 路径列表，保留原值。预览/写回走 [`find_item_by_id`] 拿完整 content。
///
/// LEFT JOIN `clipboard_apps` 顺带把来源应用名 / 图标文件名带回，前端直接渲染，
/// 不再额外发 list_clipboard_apps + get_clipboard_app_icon_path 请求。
const LIST_SELECT_ITEM: &str = "SELECT clipboard_items.id, clipboard_items.kind, \
     clipboard_items.sub_kind, clipboard_items.code_language, clipboard_items.group_id, clipboard_items.source_app_id, \
     CASE WHEN clipboard_items.kind = 'text' THEN '' ELSE clipboard_items.content END AS content, \
     clipboard_items.content_hash, \
     CASE WHEN clipboard_items.kind = 'text' THEN NULL ELSE clipboard_items.search_text END AS search_text, \
     clipboard_items.summary, clipboard_items.file_types, clipboard_items.size, \
     clipboard_items.width, clipboard_items.height, clipboard_items.use_count, \
     clipboard_items.favorite_order, clipboard_items.is_favorite, clipboard_items.is_pinned, \
     clipboard_items.is_sensitive, \
     clipboard_items.platform, clipboard_items.note, \
     clipboard_items.created_at, clipboard_items.updated_at, clipboard_items.expires_at, \
     clipboard_apps.name AS source_app_name, \
     clipboard_apps.icon_file AS source_app_icon_file \
     FROM clipboard_items \
     LEFT JOIN clipboard_apps ON clipboard_apps.id = clipboard_items.source_app_id";

/// 入库去重的结果：`id` 为生效行的主键（命中时是已有行，未命中时是新插入行），
/// `deduplicated` 表示是否命中了已有内容（命中则只 `use_count + 1` 未插入新行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertResult {
    pub id: String,
    pub deduplicated: bool,
}

/// 计算去重指纹：`blake3("<kind>:<content>")`。
/// 加 `kind` 前缀，避免 text 与 files 恰好同串内容被误判为重复。
/// text 直接哈希内容串即可；image/files 的 `content` 是落盘引用/路径，
/// 调用方持有原始字节时可改为对原始内容字节哈希后写入 `content_hash`。
pub fn content_hash(kind: ClipboardKind, content: &str) -> String {
    let mut hasher = Hasher::new();
    hasher.update(kind_tag(kind).as_bytes());
    hasher.update(b":");
    hasher.update(content.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// 拼音索引的源文本上限(按字符计):截断到摘要级别,超长全文对检索无增益、徒增存储。
const PINYIN_SOURCE_MAX_CHARS: usize = 128;

/// 分词窗口上限,与词典导出的词长上限一致(见 scripts/export_pinyin_dict.py)。
const PINYIN_MAX_WORD_CHARS: usize = 8;

/// 多音字读音组合(笛卡尔积)的变体上限:超过后只保留靠前的组合继续拼接,
/// 极端多音字长句退化为近似索引而非精确全集。词典命中的词不参与展开,不受此限。
const PINYIN_MAX_VARIANTS: usize = 16;

/// 含多音字的词组词典(pypinyin MIT 导出,约 4.5 万词):词 → 每字标注读音。
/// 分词命中即采用词典读音,这是多音字正音的关键(长江→chang、重庆→chong);
/// 进程内首次生成拼音时解析一次。
static PHRASE_PINYIN: LazyLock<HashMap<&'static str, Vec<&'static str>>> = LazyLock::new(|| {
    include_str!("pinyin_phrases.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut parts = line.split(' ');
            let word = parts.next()?;
            let readings: Vec<&str> = parts.collect();
            // 防御:读音数与字数不一致的行直接丢弃。
            (readings.len() == word.chars().count()).then_some((word, readings))
        })
        .collect()
});

/// 生成拼音检索索引:每个读音变体一行「全拼」,再每变体一行「首字母缩写」。
/// 正音策略(pinyin-pro 同类思路):正向最长匹配分词——命中词组词典的词直接用
/// 词典标注读音;词典外的字逐字取字典读音,多音字展开全部组合(有上限)。
/// 无汉字(纯 ASCII / 符号)返回 None。
pub(super) fn build_pinyin_index(text: &str) -> Option<String> {
    use pinyin::ToPinyinMulti;

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    let chars: Vec<char> = trimmed.chars().take(PINYIN_SOURCE_MAX_CHARS).collect();

    // 读数组合变体 (全拼, 首字母),随分词推进累积。
    let mut variants: Vec<(String, String)> = vec![(String::new(), String::new())];
    let mut has_hanzi = false;
    let mut index = 0;

    while index < chars.len() {
        // 正向最长匹配:从最长窗口往短找词典词。
        let mut matched: Option<(usize, &Vec<&'static str>)> = None;
        let window_end = (index + PINYIN_MAX_WORD_CHARS).min(chars.len());
        for end in (index + 2..=window_end).rev() {
            let word: String = chars[index..end].iter().collect();
            if let Some(readings) = PHRASE_PINYIN.get(word.as_str()) {
                matched = Some((end, readings));
                break;
            }
        }

        if let Some((end, readings)) = matched {
            // 词典读音是权威标注,不参与变体展开。
            has_hanzi = true;
            for (full, initials) in variants.iter_mut() {
                for plain in readings {
                    full.push_str(plain);
                    initials.push_str(&plain[..1]);
                }
            }
            index = end;
            continue;
        }

        // 未命中词典:单字处理,多音字展开全部读音。
        let ch = chars[index];
        index += 1;
        let Some(multi) = ch.to_pinyin_multi() else {
            continue;
        };
        has_hanzi = true;

        let mut readings: Vec<(String, String)> = Vec::new();
        for pinyin in multi {
            let pair = (pinyin.plain().to_owned(), pinyin.first_letter().to_owned());
            if !readings.contains(&pair) {
                readings.push(pair);
            }
        }

        if variants.len() >= PINYIN_MAX_VARIANTS {
            // 超上限:剩余汉字统一按常用读音续写,保持确定性。
            let (plain, initial) = &readings[0];
            for (full, initials) in variants.iter_mut() {
                full.push_str(plain);
                initials.push_str(initial);
            }
            continue;
        }

        let mut next = Vec::with_capacity(variants.len() * readings.len());
        for (full, initials) in &variants {
            for (plain, initial) in &readings {
                let mut next_full = full.clone();
                next_full.push_str(plain);
                let mut next_initials = initials.clone();
                next_initials.push_str(initial);
                next.push((next_full, next_initials));
            }
        }
        variants = next;
    }

    if !has_hanzi {
        return None;
    }

    // 全部变体的全拼行 + 首字母行,各自独立做子串匹配;行间去重。
    let mut lines: Vec<String> = Vec::new();
    for (full, initials) in &variants {
        for line in [full, initials] {
            if !lines.iter().any(|existing| existing == line) {
                lines.push(line.clone());
            }
        }
    }

    Some(lines.join("\n"))
}

fn kind_tag(kind: ClipboardKind) -> &'static str {
    match kind {
        ClipboardKind::Text => "text",
        ClipboardKind::Image => "image",
        ClipboardKind::Files => "files",
    }
}

/// 串行化「按内容哈希查重 → 插入」。系统对一次复制会连发多个变更通知，
/// 两次采集并发入库时都查不到对方尚未落库的记录，会各插一条形成重复条目。
static UPSERT_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
pub async fn upsert_item(pool: &SqlitePool, item: &ClipboardItem) -> Result<UpsertResult> {
    upsert_item_with_formats(pool, item, &[]).await
}

/// 按内容去重。新条目与其附加格式一起提交，避免同步读到尚未写完的记录。
pub async fn upsert_item_with_formats(
    pool: &SqlitePool,
    item: &ClipboardItem,
    formats: &[ItemFormat],
) -> Result<UpsertResult> {
    let _gate = UPSERT_GATE.lock().await;

    if let Some(existing) = find_item_by_content_hash(pool, &item.content_hash).await? {
        record_item_reuse(pool, &existing.id, item.is_sensitive, item.updated_at).await?;
        return Ok(UpsertResult {
            id: existing.id,
            deduplicated: true,
        });
    }

    if formats.is_empty() {
        insert_item(pool, item).await?;
    } else {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .context("failed to begin clipboard item insert")?;
        insert_item_exec(&mut tx, item).await?;
        insert_item_formats_exec(&mut tx, &item.id, formats).await?;
        tx.commit()
            .await
            .context("failed to commit clipboard item")?;
        bump_write_epoch();
    }
    Ok(UpsertResult {
        id: item.id.clone(),
        deduplicated: false,
    })
}

/// 按 `content_hash` 查最近一条同内容记录（命中 `idx_clipboard_items_content_hash` 索引）。
pub async fn find_item_by_content_hash<'e>(
    executor: impl SqliteExecutor<'e>,
    hash: &str,
) -> Result<Option<ClipboardItem>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_ITEM);
    qb.push(" WHERE content_hash = ")
        .push_bind(hash.to_owned())
        .push(" ORDER BY created_at DESC LIMIT 1");

    let item = qb
        .build_query_as::<ClipboardItem>()
        .fetch_optional(executor)
        .await
        .context("failed to find clipboard item by content_hash")?;
    Ok(item)
}

/// 插入一条剪贴板记录（不做去重；采集入库请走 [`upsert_item_with_formats`]）。
pub async fn insert_item(pool: &SqlitePool, item: &ClipboardItem) -> Result<()> {
    let mut connection = pool
        .acquire()
        .await
        .context("failed to open clipboard database")?;
    insert_item_exec(&mut connection, item).await?;
    bump_write_epoch();
    Ok(())
}

pub(super) async fn insert_item_exec(
    connection: &mut SqliteConnection,
    item: &ClipboardItem,
) -> Result<()> {
    // sync_rev：显式值（同步合并带入远端版本）优先，否则取本地单调版本，供增量同步推送。
    let sync_rev = match item.sync_rev {
        Some(rev) => rev,
        None => next_sync_rev(&mut *connection).await?,
    };

    sqlx::query(
        "INSERT INTO clipboard_items \
         (id, kind, sub_kind, code_language, group_id, source_app_id, content, content_hash, search_text, \
          summary, file_types, size, width, height, use_count, favorite_order, is_favorite, is_pinned, is_sensitive, platform, note, \
          created_at, updated_at, sync_rev, pinyin) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(item.id.as_str())
    .bind(item.kind)
    .bind(item.sub_kind)
    .bind(item.code_language.as_deref())
    .bind(item.group_id.as_deref())
    .bind(item.source_app_id.as_deref())
    .bind(item.content.as_str())
    .bind(item.content_hash.as_str())
    .bind(item.search_text.as_deref())
    .bind(item.summary.as_deref())
    .bind(item.file_types.as_deref())
    .bind(item.size)
    .bind(item.width)
    .bind(item.height)
    .bind(item.use_count)
    .bind(item.favorite_order)
    .bind(item.is_favorite)
    .bind(item.is_pinned)
    .bind(item.is_sensitive)
    .bind(item.platform)
    .bind(item.note.as_deref())
    .bind(item.created_at)
    .bind(item.updated_at)
    .bind(sync_rev)
        .bind(stored_pinyin(item.search_text.as_deref().unwrap_or("")))
    .execute(connection)
    .await
    .context("failed to insert clipboard item")?;
    Ok(())
}

/// 仅返回项的轻量查询：生产路径走 [`query_items_page`]（顺带返回 total），
/// 本函数留给单元测试做断言。
#[cfg(test)]
pub async fn query_items(pool: &SqlitePool, q: &ClipboardItemQuery) -> Result<Vec<ClipboardItem>> {
    let source_app_ids = super::apps::resolve_filter_ids(pool, q.source_app_id.as_deref()).await?;
    fetch_items(
        pool,
        q,
        KeywordFilter::from_keyword(q.keyword.as_deref()),
        source_app_ids.as_deref(),
    )
    .await
}

/// 列表 + 总数一次返回，供命令层组装 [`ClipboardItemPage`]：
/// 一次 IPC 拿到「本页项 / 当前过滤下的总数 / 是否还有下一页」。
/// `keyword` 按字符长度分流：≥3 走 FTS5（trigram 分词），1–2 走 `LIKE '%kw%'`
/// （兜底短词；trigram 索引最短 3 字符，对 1–2 字符词永远 0 命中）。
/// 总数走有界缓存（P04）：同一查询翻页时复用，写纪元 + TTL 双重失效。
pub async fn query_items_page(
    pool: &SqlitePool,
    q: &ClipboardItemQuery,
) -> Result<(Vec<ClipboardItem>, i64)> {
    let keyword = KeywordFilter::from_keyword(q.keyword.as_deref());
    let source_app_ids = super::apps::resolve_filter_ids(pool, q.source_app_id.as_deref()).await?;
    let items = fetch_items(pool, q, keyword.clone(), source_app_ids.as_deref()).await?;
    let total = fetch_items_count_cached(pool, q, &keyword, source_app_ids.as_deref()).await?;
    Ok((items, total))
}

/// 在同一 SQLite 读快照中定位锚点并读取周围一页，使页偏移与条目下标一致。
pub async fn query_items_around_anchor(
    pool: &SqlitePool,
    query: &ClipboardItemQuery,
    anchor_id: &str,
) -> Result<Option<(Vec<ClipboardItem>, i64, ClipboardPageAnchor)>> {
    let keyword = KeywordFilter::from_keyword(query.keyword.as_deref());
    let mut tx = pool
        .begin()
        .await
        .context("failed to begin clipboard read")?;
    let source_app_ids =
        super::apps::resolve_filter_ids(&mut *tx, query.source_app_id.as_deref()).await?;
    let mut rank: QueryBuilder<Sqlite> = QueryBuilder::new(
        "SELECT item_index, total FROM (SELECT clipboard_items.id, COUNT(*) OVER () AS total, \
         ROW_NUMBER() OVER (ORDER BY ",
    );
    push_list_order(&mut rank, query.sort);
    rank.push(") - 1 AS item_index FROM clipboard_items WHERE 1 = 1");
    push_filter_clauses(&mut rank, query, &keyword, source_app_ids.as_deref());
    rank.push(") WHERE id = ").push_bind(anchor_id);

    let found = rank
        .build_query_as::<(i64, i64)>()
        .fetch_optional(&mut *tx)
        .await
        .context("failed to locate clipboard list anchor")?;
    let Some((index, total)) = found else {
        return Ok(None);
    };

    let limit = query.limit.max(1);
    let offset = (index - limit / 2).max(0);
    let page_query = ClipboardItemQuery {
        limit,
        offset,
        ..query.clone()
    };
    let items = fetch_items(&mut *tx, &page_query, keyword, source_app_ids.as_deref()).await?;
    tx.commit()
        .await
        .context("failed to finish clipboard read")?;
    Ok(Some((items, total, ClipboardPageAnchor { index, offset })))
}

/// 进程内写纪元：内容变更后递增，用于分页计数缓存失效（P04）。
static WRITE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 任何影响列表计数 / 过滤命中的变更后调用。
pub(crate) fn bump_write_epoch() {
    WRITE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// 计数缓存条目上限与最长驻留时间（TTL 是兜底：即使某条写路径遗漏递增，
/// 计数最多陈旧 30 秒，不会长期漂移）。
const COUNT_CACHE_CAPACITY: usize = 32;
const COUNT_CACHE_TTL_SECS: u64 = 30;

static COUNT_CACHE: std::sync::Mutex<Vec<(String, u64, std::time::Instant, i64)>> =
    std::sync::Mutex::new(Vec::new());

/// 计数缓存键：过滤条件的规范化序列（不含 limit / offset——分页共享同一键）。
fn count_cache_key(
    q: &ClipboardItemQuery,
    keyword: &KeywordFilter,
    source_app_ids: Option<&[String]>,
) -> String {
    format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
        q.kind,
        q.group,
        q.group_id,
        q.favorite,
        q.pinned,
        keyword,
        source_app_ids,
        q.created_after.map(|t| t.to_rfc3339()),
        q.created_before.map(|t| t.to_rfc3339()),
        q.sort,
        q.text_filter,
    )
}

/// 带缓存的计数：命中（同键 + 同写纪元 + 未过 TTL）直接复用；未命中查库后入缓存。
async fn fetch_items_count_cached(
    pool: &SqlitePool,
    q: &ClipboardItemQuery,
    keyword: &KeywordFilter,
    source_app_ids: Option<&[String]>,
) -> Result<i64> {
    let key = count_cache_key(q, keyword, source_app_ids);
    let epoch = WRITE_EPOCH.load(std::sync::atomic::Ordering::Relaxed);
    let now = std::time::Instant::now();

    if let Ok(cache) = COUNT_CACHE.lock() {
        if let Some((_, cached_epoch, at, total)) = cache
            .iter()
            .find(|(cached_key, _, _, _)| *cached_key == key)
        {
            if *cached_epoch == epoch && now.duration_since(*at).as_secs() < COUNT_CACHE_TTL_SECS {
                return Ok(*total);
            }
        }
    }

    let total = fetch_items_count(pool, q, keyword.clone(), source_app_ids).await?;

    if let Ok(mut cache) = COUNT_CACHE.lock() {
        cache.retain(|(cached_key, cached_epoch, at, _)| {
            cached_key != &key
                && *cached_epoch == epoch
                && now.duration_since(*at).as_secs() < COUNT_CACHE_TTL_SECS
        });
        cache.push((key, epoch, now, total));
        if cache.len() > COUNT_CACHE_CAPACITY {
            cache.remove(0);
        }
    }

    Ok(total)
}

/// 按冻结的查询条件收集当前筛选结果的全部 id（不加载正文，`limit` / `offset` 忽略），
/// 供「全选筛选结果」后的批量操作使用；范围由后端定义，与列表查询共用过滤逻辑。
pub async fn list_item_ids(pool: &SqlitePool, q: &ClipboardItemQuery) -> Result<Vec<String>> {
    let keyword = KeywordFilter::from_keyword(q.keyword.as_deref());
    let source_app_ids = super::apps::resolve_filter_ids(pool, q.source_app_id.as_deref()).await?;
    let mut qb: QueryBuilder<Sqlite> =
        QueryBuilder::new("SELECT clipboard_items.id FROM clipboard_items WHERE 1 = 1");
    push_filter_clauses(&mut qb, q, &keyword, source_app_ids.as_deref());
    qb.push(" ORDER BY clipboard_items.created_at DESC");

    let ids = qb
        .build_query_scalar::<String>()
        .fetch_all(pool)
        .await
        .context("failed to list clipboard item ids")?;
    Ok(ids)
}

/// 按 `id` 查找单条记录，不存在时返回 `None`。
pub async fn find_item_by_id<'e>(
    executor: impl SqliteExecutor<'e>,
    id: &str,
) -> Result<Option<ClipboardItem>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(SELECT_ITEM);
    qb.push(" WHERE id = ").push_bind(id.to_owned());

    let item = qb
        .build_query_as::<ClipboardItem>()
        .fetch_optional(executor)
        .await
        .context("failed to find clipboard item by id")?;
    Ok(item)
}

/// 按 `id` 查找单条记录的「列表视图」副本——与 [`fetch_items`] 走同款 [`LIST_SELECT_ITEM`] 裁剪：
/// text 类型条目的 `content` / `search_text` 一律置空，由前端用 `summary` 渲染。
/// 供前端响应 `clipboard://updated` 事件时按 id 拉取使用，避免事件驱动刷新整页 refetch
/// 时回传整段 HTML/RTF。需要完整 `content` 的写回 / 预览路径请走 [`find_item_by_id`]。
pub async fn find_item_for_list_by_id(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<ClipboardItem>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(LIST_SELECT_ITEM);
    qb.push(" WHERE clipboard_items.id = ")
        .push_bind(id.to_owned());

    let item = qb
        .build_query_as::<ClipboardItem>()
        .fetch_optional(pool)
        .await
        .context("failed to find clipboard item (list view) by id")?;
    Ok(item)
}

/// 翻转 `is_favorite`（收藏 / 取消收藏），返回翻转后的新状态。
pub async fn toggle_item_favorite(pool: &SqlitePool, id: &str) -> Result<bool> {
    let new_value: bool = sqlx::query_scalar(
        "UPDATE clipboard_items SET is_favorite = NOT is_favorite, sync_rev = ? WHERE id = ? RETURNING is_favorite",
    )
    .bind(next_sync_rev(pool).await?)
    .bind(id)
    .fetch_one(pool)
    .await
    .context("failed to toggle clipboard item favorite")?;
    bump_write_epoch();
    Ok(new_value)
}

/// 当条目尚未收藏时将其设为收藏，并返回是否发生了转换。
pub async fn mark_item_favorite(pool: &SqlitePool, id: &str) -> Result<bool> {
    let changed = sqlx::query(
        "UPDATE clipboard_items SET is_favorite = 1, sync_rev = ? WHERE id = ? AND is_favorite = 0",
    )
    .bind(next_sync_rev(pool).await?)
    .bind(id)
    .execute(pool)
    .await
    .context("failed to mark clipboard item favorite")?
    .rows_affected()
        > 0;
    if changed {
        bump_write_epoch();
    }
    Ok(changed)
}

/// 翻转 `is_pinned`（置顶 / 取消置顶），返回翻转后的新状态。
pub async fn toggle_item_pinned(pool: &SqlitePool, id: &str) -> Result<bool> {
    let new_value: bool = sqlx::query_scalar(
        "UPDATE clipboard_items SET is_pinned = NOT is_pinned, sync_rev = ? WHERE id = ? RETURNING is_pinned",
    )
    .bind(next_sync_rev(pool).await?)
    .bind(id)
    .fetch_one(pool)
    .await
    .context("failed to toggle clipboard item pinned")?;
    bump_write_epoch();
    Ok(new_value)
}

/// 补写条目的 `search_text`（仅当该列仍为 NULL 时生效），返回是否实际写入。
/// 图片 OCR 后补文本用：FTS 触发器随 UPDATE 自动同步索引；不刷新 `updated_at`。
/// `mark_sensitive` 为 true 时同时置 `is_sensitive = 1`——OCR 文本命中敏感
/// 规则且用户允许收集敏感内容时调用，展示层据此脱敏。
pub async fn update_item_search_text(
    pool: &SqlitePool,
    id: &str,
    search_text: &str,
    mark_sensitive: bool,
) -> Result<bool> {
    let result = if mark_sensitive {
        sqlx::query(
            "UPDATE clipboard_items SET search_text = ?, pinyin = ?, is_sensitive = 1 \
             WHERE id = ? AND search_text IS NULL",
        )
        .bind(search_text)
        .bind(stored_pinyin(search_text))
        .bind(id)
        .execute(pool)
        .await
    } else {
        sqlx::query(
            "UPDATE clipboard_items SET search_text = ?, pinyin = ? WHERE id = ? AND search_text IS NULL",
        )
        .bind(search_text)
        .bind(stored_pinyin(search_text))
        .bind(id)
        .execute(pool)
        .await
    }
    .context("failed to update clipboard item search_text")?;
    bump_write_epoch();
    Ok(result.rows_affected() > 0)
}

/// 归一化拼音存储值（写入路径统一使用）：
/// `NULL` = 尚未处理（回填扫描的唯一条件）；`''` = 已处理但无拼音（纯 ASCII /
/// 数字 / 空文本）。检索侧 `pinyin LIKE '%kw%'` 对空串永不命中，语义不变。
/// 若直接存 NULL 表示「无拼音」，这些行会永远满足回填条件，每次启动被
/// 重复读取和写入（C07）。
pub(super) fn stored_pinyin(text: &str) -> String {
    build_pinyin_index(text).unwrap_or_default()
}

/// 为拼音列为 NULL 的存量行补生成索引;返回回填行数。启动后台任务调用。
/// 仅按 search_text 生成(文本纯文 / 文件名 / 图片 OCR 文本),与写入侧口径一致。
///
/// 分批（500 行 / 批）+ 有限事务：单批一个事务提交，不长期占用写锁；
/// NULL → 值 / '' 的落库即处理标记，中断后已提交批次不会重做（天然游标）。
pub async fn backfill_pinyin(pool: &SqlitePool) -> Result<u64> {
    const BACKFILL_BATCH: i64 = 500;

    let mut filled = 0u64;

    loop {
        let rows = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT id, search_text FROM clipboard_items WHERE pinyin IS NULL LIMIT ?",
        )
        .bind(BACKFILL_BATCH)
        .fetch_all(pool)
        .await
        .context("failed to fetch rows for pinyin backfill")?;

        if rows.is_empty() {
            return Ok(filled);
        }

        let mut tx = pool
            .begin()
            .await
            .context("failed to begin pinyin backfill transaction")?;

        for (id, search_text) in &rows {
            sqlx::query("UPDATE clipboard_items SET pinyin = ? WHERE id = ? AND pinyin IS NULL")
                .bind(stored_pinyin(search_text.as_deref().unwrap_or("")))
                .bind(id)
                .execute(&mut *tx)
                .await
                .context("failed to update pinyin during backfill")?;
        }

        tx.commit()
            .await
            .context("failed to commit pinyin backfill batch")?;

        filled += rows.len() as u64;

        if (rows.len() as i64) < BACKFILL_BATCH {
            return Ok(filled);
        }
    }
}

/// 更新备注，传 `None` 清空备注。
pub async fn update_item_note(pool: &SqlitePool, id: &str, note: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE clipboard_items SET note = ?, sync_rev = ? WHERE id = ?")
        .bind(note)
        .bind(next_sync_rev(pool).await?)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to update clipboard item note")?;
    bump_write_epoch();
    Ok(())
}

/// 更新条目所属分组；不刷新 `updated_at`，避免污染最近使用排序。
pub async fn update_item_group(pool: &SqlitePool, id: &str, group_id: Option<&str>) -> Result<()> {
    sqlx::query("UPDATE clipboard_items SET group_id = ?, sync_rev = ? WHERE id = ?")
        .bind(group_id)
        .bind(next_sync_rev(pool).await?)
        .bind(id)
        .execute(pool)
        .await
        .context("failed to update clipboard item group")?;
    bump_write_epoch();
    Ok(())
}

/// `use_count + 1` 并刷新 `updated_at`（命中去重时复用）。
pub async fn increment_item_use_count(pool: &SqlitePool, id: &str) -> Result<()> {
    record_item_reuse(pool, id, false, Utc::now()).await
}

/// 重新采集识别出的敏感标记随去重结果保存，普通复用不解除原标记。
async fn record_item_reuse(
    pool: &SqlitePool,
    id: &str,
    mark_sensitive: bool,
    used_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "UPDATE clipboard_items SET use_count = use_count + 1, updated_at = MAX(updated_at, ?), sync_rev = ?, \
         is_sensitive = is_sensitive OR ? WHERE id = ?",
    )
    .bind(used_at)
    .bind(next_sync_rev(pool).await?)
    .bind(mark_sensitive)
    .bind(id)
    .execute(pool)
    .await
    .context("failed to increment clipboard item use_count")?;
    Ok(())
}

/// 删除单条记录。若删除的是图片记录，返回其落盘文件名（`<hash>.png`），供调用方删图；
/// 否则返回 `None`。记录不存在时也返回 `None`。删除会登记同步墓碑。
///
/// image 去重指纹源自 PNG 字节、落盘文件名即字节哈希，故库里同图至多一行，
/// 删行后该文件必为孤儿，调用方可直接删，无需引用计数。
#[cfg(test)]
pub async fn delete_item(pool: &SqlitePool, id: &str) -> Result<Option<String>> {
    let row = sqlx::query_as::<_, (String, ClipboardKind, String)>(
        "DELETE FROM clipboard_items WHERE id = ? RETURNING id, kind, content",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .context("failed to delete clipboard item")?;
    bump_write_epoch();

    let Some((deleted_id, kind, content)) = row else {
        return Ok(None);
    };

    record_tombstones_exec(pool, &[deleted_id]).await?;
    Ok(image_file_name(kind, content))
}

/// 取被删行里需要连带删除的图片文件名：kind 为 image 时 `content` 即文件名，否则 `None`。
pub(super) fn image_file_name(kind: ClipboardKind, content: String) -> Option<String> {
    (kind == ClipboardKind::Image).then_some(content)
}

/// 为本机删除的条目登记同步墓碑（幂等）。支持在删除事务内调用。
pub(super) async fn record_tombstones_exec<'e, E>(executor: E, ids: &[String]) -> Result<()>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    if ids.is_empty() {
        return Ok(());
    }

    let now = Utc::now();
    let mut qb = QueryBuilder::<Sqlite>::new(
        "INSERT INTO sync_tombstones (id, deleted_at, created_at) VALUES ",
    );
    let mut separated = qb.separated(", ");
    for id in ids {
        // 元组之间的分隔符由第一个 "(" 承担(separated);元组内部的 "(" 与 "," 走
        // unseparated 变体,拼出 (?, ?, ?), (?, ?, ?)。
        separated.push("(");
        separated.push_bind_unseparated(id.clone());
        separated.push_unseparated(", ");
        separated.push_bind_unseparated(now);
        separated.push_unseparated(", ");
        separated.push_bind_unseparated(now);
        separated.push_unseparated(")");
    }

    qb.push(
        " ON CONFLICT(id) DO UPDATE SET deleted_at = excluded.deleted_at \
              WHERE excluded.deleted_at > sync_tombstones.deleted_at",
    );
    qb.build()
        .execute(executor)
        .await
        .context("failed to record sync tombstones")?;
    Ok(())
}

/// 批量删除的保护守卫：由命令层从设置快照构建，后端在删除前二次校验，
/// 前端缓存的保护开关不作为最终权限来源。保护条件最终写进 DELETE 语句
/// （见 `db::operations::run_guarded_delete`）。
#[derive(Debug, Clone, Copy)]
pub struct BatchDeleteGuard {
    pub allow_delete_favorites: bool,
    pub allow_delete_pinned: bool,
}

/// 同步专用删除：应用远端墓碑时使用，**不**登记本地墓碑（防止删除回环）。
/// 返回删除行数与被删图片文件名。
pub async fn hard_delete_items(pool: &SqlitePool, ids: &[String]) -> Result<(u64, Vec<String>)> {
    if ids.is_empty() {
        return Ok((0, Vec::new()));
    }

    let mut qb: QueryBuilder<Sqlite> =
        QueryBuilder::new("DELETE FROM clipboard_items WHERE id IN (");
    let mut separated = qb.separated(", ");
    for id in ids {
        separated.push_bind(id);
    }
    qb.push(") RETURNING kind, content");

    let rows = qb
        .build_query_as::<(ClipboardKind, String)>()
        .fetch_all(pool)
        .await
        .context("failed to hard delete clipboard items")?;
    bump_write_epoch();
    let removed = rows.len() as u64;
    let image_files = rows
        .into_iter()
        .filter_map(|(kind, content)| image_file_name(kind, content))
        .collect();

    Ok((removed, image_files))
}

/// 批量设置收藏态，返回实际发生转换的 ID，供收藏推送使用。
pub async fn set_items_favorite(
    pool: &SqlitePool,
    ids: &[String],
    favorite: bool,
) -> Result<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rev = next_sync_rev(pool).await?;
    let mut qb = QueryBuilder::<Sqlite>::new("UPDATE clipboard_items SET is_favorite = ");
    qb.push_bind(favorite);
    qb.push(", sync_rev = ").push_bind(rev);
    qb.push(" WHERE is_favorite <> ")
        .push_bind(favorite)
        .push(" AND id IN (");
    let mut separated = qb.separated(", ");
    for id in ids {
        separated.push_bind(id);
    }
    qb.push(") RETURNING id");
    let changed = qb
        .build_query_scalar::<String>()
        .fetch_all(pool)
        .await
        .context("failed to set clipboard item favorites")?;
    if !changed.is_empty() {
        bump_write_epoch();
    }
    Ok(changed)
}

/// 批量更新分组（多选）；`group_id = None` 表示移出分组。
/// 元数据变更不刷新 `updated_at`，返回受影响行数。
pub async fn set_items_group(
    pool: &SqlitePool,
    ids: &[String],
    group_id: Option<&str>,
) -> Result<u64> {
    let rev = next_sync_rev(pool).await?;
    let Some(result) = update_items_by_ids(pool, ids, |qb| {
        qb.push("UPDATE clipboard_items SET group_id = ");
        qb.push_bind(group_id);
        qb.push(", sync_rev = ");
        qb.push_bind(rev);
    })
    .await?
    else {
        return Ok(0);
    };

    Ok(result)
}

/// 按 id 集合执行 UPDATE 的公共骨架：`build` 由调用方拼 SET 子句，这里补 WHERE id IN (...)。
/// `ids` 为空时返回 `None`（不发查询）。
async fn update_items_by_ids(
    pool: &SqlitePool,
    ids: &[String],
    build: impl FnOnce(&mut QueryBuilder<Sqlite>),
) -> Result<Option<u64>> {
    if ids.is_empty() {
        return Ok(None);
    }

    let mut qb = QueryBuilder::<Sqlite>::new("");
    build(&mut qb);
    qb.push(" WHERE id IN (");
    let mut separated = qb.separated(", ");
    for id in ids {
        separated.push_bind(id);
    }
    qb.push(")");

    let result = qb
        .build()
        .execute(pool)
        .await
        .context("failed to update clipboard items by ids")?;
    bump_write_epoch();
    Ok(Some(result.rows_affected()))
}

/// 历史清理的结果：删除行数 + 其中图片记录的落盘文件名（供调用方删图）。
#[derive(Debug, Default)]
pub struct CleanupOutcome {
    pub removed: u64,
    pub image_files: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum HistoryCleanupRule {
    OlderThan(DateTime<Utc>),
    KeepLatest(u32),
}

impl HistoryCleanupRule {
    fn query_args(self) -> (Option<DateTime<Utc>>, i64) {
        match self {
            Self::OlderThan(cutoff) => (Some(cutoff), 0),
            Self::KeepLatest(max_count) => (None, i64::from(max_count)),
        }
    }
}

/// 同一查询同时用于预览和删除。时间相同的记录用 ID 固定排序，避免预览与执行选中不同记录。
macro_rules! history_cleanup_candidates {
    () => {
        "SELECT id FROM clipboard_items \
         WHERE is_pinned = 0 AND is_favorite = 0 AND expires_at IS NULL \
         AND NOT EXISTS (SELECT 1 FROM clipboard_groups \
             WHERE clipboard_groups.id = clipboard_items.group_id AND retention_days IS NOT NULL) \
         AND (?1 IS NULL OR created_at < ?1) \
         ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?2"
    };
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupCandidates {
    pub count: u64,
    pub fingerprint: String,
}

/// 流式校验候选 ID，无需把大量记录放进内存或传给前端。同样数量但不同记录会得到不同摘要。
pub(crate) async fn preview_history_cleanup(
    connection: &mut SqliteConnection,
    rule: HistoryCleanupRule,
) -> Result<CleanupCandidates> {
    let (cutoff, offset) = rule.query_args();
    let mut ids = sqlx::query_scalar::<_, String>(history_cleanup_candidates!())
        .bind(cutoff)
        .bind(offset)
        .fetch(connection);
    let mut count = 0;
    let mut hasher = Hasher::new();

    while let Some(id) = ids
        .try_next()
        .await
        .context("failed to read cleanup candidates")?
    {
        hasher.update(&(id.len() as u64).to_le_bytes());
        hasher.update(id.as_bytes());
        count += 1;
    }

    Ok(CleanupCandidates {
        count,
        fingerprint: hasher.finalize().to_hex().to_string(),
    })
}

/// 删除同一候选集合并在事务内登记同步墓碑。
pub(crate) async fn delete_history_candidates(
    connection: &mut SqliteConnection,
    rule: HistoryCleanupRule,
) -> Result<CleanupOutcome> {
    let (cutoff, offset) = rule.query_args();
    let rows = sqlx::query_as::<_, (String, ClipboardKind, String)>(concat!(
        "DELETE FROM clipboard_items WHERE id IN (",
        history_cleanup_candidates!(),
        ") RETURNING id, kind, CASE WHEN kind = 'image' THEN content ELSE '' END"
    ))
    .bind(cutoff)
    .bind(offset)
    .fetch_all(&mut *connection)
    .await
    .context("failed to cleanup clipboard history")?;
    let ids = rows.iter().map(|(id, _, _)| id.clone()).collect::<Vec<_>>();
    for chunk in ids.chunks(super::operations::OPERATION_BATCH_SIZE) {
        record_tombstones_exec(&mut *connection, chunk).await?;
    }

    let mut outcome = CleanupOutcome::default();
    absorb_rows(&mut outcome, rows);
    Ok(outcome)
}

/// 历史清理：按「时间下限」和「最大条数」删除条目；置顶 / 收藏项一律保留。
/// 返回删除行数与被删图片的文件名。`older_than = None` 跳过时长清理；`max_count = None` 或 `Some(0)` 跳过条数清理。
pub async fn cleanup_history(
    pool: &SqlitePool,
    older_than: Option<chrono::DateTime<chrono::Utc>>,
    max_count: Option<u32>,
) -> Result<CleanupOutcome> {
    let rules = [
        older_than.map(HistoryCleanupRule::OlderThan),
        max_count
            .filter(|count| *count > 0)
            .map(HistoryCleanupRule::KeepLatest),
    ];
    let mut outcome = CleanupOutcome::default();
    if rules.iter().all(Option::is_none) {
        return Ok(outcome);
    }

    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("failed to begin history cleanup")?;
    for rule in rules.into_iter().flatten() {
        let removed = delete_history_candidates(&mut tx, rule).await?;
        outcome.removed += removed.removed;
        outcome.image_files.extend(removed.image_files);
    }
    tx.commit()
        .await
        .context("failed to commit history cleanup")?;
    if outcome.removed > 0 {
        bump_write_epoch();
    }

    Ok(outcome)
}

/// 把一批被删行计入 outcome：累加行数、收集图片文件名。
/// 墓碑 / 清除事件的登记由调用方选择（并控制事务边界）。
fn absorb_rows(outcome: &mut CleanupOutcome, rows: Vec<(String, ClipboardKind, String)>) {
    outcome.removed += rows.len() as u64;

    for (_, kind, content) in rows {
        if let Some(file_name) = image_file_name(kind, content) {
            outcome.image_files.push(file_name);
        }
    }
}

/// 把被删行计入 outcome 并登记逐条墓碑（本地删除已生效，墓碑失败仅记日志）。
/// 编辑条目内容：更新 content / search_text / summary / size 与可选子类型，
/// 刷新 updated_at（内容变化视为一次内容更新）。FTS 由 AFTER UPDATE 触发器自动重建。
/// content_hash 刻意不变以保留去重身份；编辑后的文本再次从外部复制会作为新条目入库。
/// 附加的富文本表示随主内容一起丢弃：它们对应的是编辑前的内容。
pub async fn update_item_content(
    pool: &SqlitePool,
    id: &str,
    content: &str,
    sub_kind: Option<ClipboardSubKind>,
    code_language: Option<&str>,
) -> Result<bool> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(AppError::Clipboard("内容不能为空".to_owned()));
    }

    let summary: Option<String> = Some(trimmed.chars().take(SUMMARY_MAX_CHARS).collect());
    let now = Utc::now();
    let sync_rev = next_sync_rev(pool).await?;
    let mut transaction = pool
        .begin()
        .await
        .context("begin clipboard content update")?;

    let updated = sqlx::query(
        "UPDATE clipboard_items \
         SET content = ?, search_text = ?, summary = ?, size = ?, sub_kind = ?, code_language = ?, \
             updated_at = ?, sync_rev = ?, pinyin = ? \
         WHERE id = ? AND kind = 'text'",
    )
    .bind(content)
    .bind(content)
    .bind(summary)
    .bind(content.len() as i64)
    .bind(sub_kind)
    .bind(code_language)
    .bind(now)
    .bind(sync_rev)
    .bind(stored_pinyin(content))
    .bind(id)
    .execute(&mut *transaction)
    .await
    .context("failed to update clipboard item content")?;
    if updated.rows_affected() == 0 {
        return Ok(false);
    }
    super::formats::delete_item_formats(&mut *transaction, id).await?;
    transaction
        .commit()
        .await
        .context("commit clipboard content update")?;
    bump_write_epoch();
    Ok(true)
}

/// 按类型聚合的统计行：kind + sub_kind 组合为一类。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeStatRow {
    pub kind: ClipboardKind,
    pub sub_kind: Option<ClipboardSubKind>,
    pub count: i64,
    pub total_size: i64,
}

/// 存储统计 / 按类型清理共用的时间范围。Rust 负责把标签解析成 UTC 左闭右开窗口，
/// 「今天 / 本周 / 本月」按本机本地日历边界计算；「最近 N 天」是独立标签（滚动窗口）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum StatsTimeRange {
    All,
    Today,
    ThisWeek,
    ThisMonth,
    LastDays {
        days: u32,
    },
    /// 本地日期 `YYYY-MM-DD`；`start ≤ end`，`end` 当天整日计入（左闭右开）。
    Custom {
        start: String,
        end: String,
    },
}

/// 自定义范围的最大跨度（天）：防止无界区间拖垮聚合 / 清理查询。
const STATS_CUSTOM_MAX_DAYS: i64 = 3660;

/// 解析后的 UTC 查询窗口：`(start, end)` 均为左闭右开边界；`None` 表示该侧不限制。
pub type TimeWindow = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

/// 把时间范围解析成 UTC 左闭右开窗口。日历标签取 `now` 所在本地日的边界，
/// 保证跨午夜 / 跨月的记录不重不漏；解析失败（非法日期 / 起止倒置 / 超最大跨度）返回可读错误。
pub fn resolve_stats_window(range: &StatsTimeRange, now: DateTime<Local>) -> Result<TimeWindow> {
    match range {
        StatsTimeRange::All => Ok((None, None)),
        StatsTimeRange::Today => {
            let date = now.date_naive();
            let start = local_midnight(now, date)?;
            let end = local_midnight(now, next_date(date)?)?;
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::ThisWeek => {
            let date = now.date_naive();
            //周一为一周起点（num_days_from_monday：周一=0）。
            let monday =
                date - chrono::Duration::days(i64::from(date.weekday().num_days_from_monday()));
            let start = local_midnight(now, monday)?;
            let end = local_midnight(now, next_date(monday + chrono::Duration::days(6))?)?;
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::ThisMonth => {
            let date = now.date_naive();
            let first = NaiveDate::from_ymd_opt(date.year(), date.month(), 1)
                .ok_or_else(|| AppError::Clipboard("无法确定本月起始日".to_owned()))?;
            let (next_year, next_month) = if date.month() == 12 {
                (date.year() + 1, 1)
            } else {
                (date.year(), date.month() + 1)
            };
            let next_first = NaiveDate::from_ymd_opt(next_year, next_month, 1)
                .ok_or_else(|| AppError::Clipboard("无法确定下月起始日".to_owned()))?;
            let start = local_midnight(now, first)?;
            let end = local_midnight(now, next_first)?;
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::LastDays { days } => {
            let end = now.with_timezone(&Utc);
            let start = end - chrono::Duration::days(i64::from(*days));
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::Custom { start, end } => {
            let start_date = parse_local_date(start, "开始日期格式应为 YYYY-MM-DD")?;
            let end_date = parse_local_date(end, "结束日期格式应为 YYYY-MM-DD")?;
            if end_date < start_date {
                return Err(AppError::Clipboard("结束日期不能早于开始日期".to_owned()));
            }

            let span_days = (end_date - start_date).num_days() + 1;
            if span_days > STATS_CUSTOM_MAX_DAYS {
                return Err(AppError::Clipboard(format!(
                    "自定义范围不能超过 {STATS_CUSTOM_MAX_DAYS} 天"
                )));
            }

            let start_at = local_midnight(now, start_date)?;
            let end_at = local_midnight(now, next_date(end_date)?)?;
            Ok((Some(start_at), Some(end_at)))
        }
    }
}

/// 使用统计（趋势图）专用窗口：口径为「已记录的采集事件」，
/// 所有有界范围都**包含今天**且不产生未来日期——
/// 近 N 天 = 今天及前 N-1 天；本周 = 周一到今天；本月 = 1 日到今天。
/// `resolve_stats_window` 的「本周 / 本月补齐整周 / 整月」语义供存储统计等
/// 存量筛选继续使用，两者互不影响。
pub fn resolve_usage_window(range: &StatsTimeRange, now: DateTime<Local>) -> Result<TimeWindow> {
    match range {
        StatsTimeRange::All | StatsTimeRange::Custom { .. } | StatsTimeRange::Today => {
            resolve_stats_window(range, now)
        }
        StatsTimeRange::LastDays { days } => {
            let date = now.date_naive();
            let start_date = date - chrono::Duration::days(i64::from((*days).max(1)) - 1);
            let start = local_midnight(now, start_date)?;
            let end = local_midnight(now, next_date(date)?)?;
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::ThisWeek => {
            let date = now.date_naive();
            let monday =
                date - chrono::Duration::days(i64::from(date.weekday().num_days_from_monday()));
            let start = local_midnight(now, monday)?;
            let end = local_midnight(now, next_date(date)?)?;
            Ok((Some(start), Some(end)))
        }
        StatsTimeRange::ThisMonth => {
            let date = now.date_naive();
            let first = NaiveDate::from_ymd_opt(date.year(), date.month(), 1)
                .ok_or_else(|| AppError::Clipboard("无法确定本月起始日".to_owned()))?;
            let start = local_midnight(now, first)?;
            let end = local_midnight(now, next_date(date)?)?;
            Ok((Some(start), Some(end)))
        }
    }
}

/// 本地日期次日；溢出（0-9999 边界）返回可读错误。
pub(crate) fn next_date(date: NaiveDate) -> Result<NaiveDate> {
    date.succ_opt()
        .ok_or_else(|| AppError::Clipboard("日期超出可计算范围".to_owned()))
}

/// 解析 `YYYY-MM-DD` 本地日期。
fn parse_local_date(raw: &str, error_message: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
        .map_err(|_| AppError::Clipboard(error_message.to_owned()))
}

/// 取本地日期零点并换算为 UTC。夏令时等边界下取最早可行时刻；无法确定时向后探测一小时。
pub(crate) fn local_midnight(anchor: DateTime<Local>, date: NaiveDate) -> Result<DateTime<Utc>> {
    let Some(naive) = date.and_hms_opt(0, 0, 0) else {
        return Err(AppError::Clipboard("无法确定本地日期零点".to_owned()));
    };

    for hour in 0..3 {
        let candidate = naive + chrono::Duration::hours(hour);
        match anchor.timezone().from_local_datetime(&candidate) {
            LocalResult::Single(at) => return Ok(at.with_timezone(&Utc)),
            LocalResult::Ambiguous(earliest, _) => return Ok(earliest.with_timezone(&Utc)),
            LocalResult::None => continue,
        }
    }

    Err(AppError::Clipboard("本地时区边界无法解析".to_owned()))
}

/// 按类型聚合：`favorites_only` 只统计收藏；`window` 为左闭右开时间窗（None 侧不限制）。
/// 静态 SQL + bind（与 source_distribution 同款）：sqlx 0.9 的 QueryBuilder 动态拼接
/// 在真库上产生运行时错误；动态部分只有可信常量，值全部走绑定参数。
pub async fn stats_by_type(
    pool: &SqlitePool,
    favorites_only: bool,
    window: TimeWindow,
) -> Result<Vec<TypeStatRow>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        kind: ClipboardKind,
        sub_kind: Option<ClipboardSubKind>,
        count: i64,
        total_size: i64,
    }

    let mut sql = String::from(
        "SELECT kind, sub_kind, COUNT(*) AS count, COALESCE(SUM(size), 0) AS total_size \
         FROM clipboard_items WHERE 1 = 1",
    );
    if favorites_only {
        sql.push_str(" AND is_favorite = 1");
    }
    let (start, end) = window;
    if start.is_some() {
        sql.push_str(" AND created_at >= ?");
    }
    if end.is_some() {
        sql.push_str(" AND created_at < ?");
    }
    sql.push_str(" GROUP BY kind, sub_kind ORDER BY total_size DESC");

    // AssertSqlSafe 声明已审计：动态部分只有可信常量，值全部走绑定参数。
    let mut query = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(sql));
    if let Some(start) = start {
        query = query.bind(start);
    }
    if let Some(end) = end {
        query = query.bind(end);
    }

    let rows = query
        .fetch_all(pool)
        .await
        .context("failed to stats by type")?;

    Ok(rows
        .into_iter()
        .map(|row| TypeStatRow {
            kind: row.kind,
            sub_kind: row.sub_kind,
            count: row.count,
            total_size: row.total_size,
        })
        .collect())
}

pub(super) const PLAIN_TEXT_FILTER: &str = "text:plain";

pub(super) struct StorageTypeFilter {
    pub kind: ClipboardKind,
    pub sub_kind: Option<ClipboardSubKind>,
    pub plain_only: bool,
}

/// 类型过滤条件：`"kind"` 或 `"kind:subKind"` 形式的字符串。
pub(super) fn parse_type_filters(types: &[String]) -> Result<Vec<StorageTypeFilter>> {
    types
        .iter()
        .map(|raw| {
            let (kind_part, sub_part) = match raw.split_once(':') {
                Some((k, s)) => (k, Some(s)),
                None => (raw.as_str(), None),
            };

            let kind = match kind_part {
                "text" => ClipboardKind::Text,
                "image" => ClipboardKind::Image,
                "files" => ClipboardKind::Files,
                _ => {
                    return Err(AppError::Clipboard(format!(
                        "unknown storage stat type: {raw}"
                    )))
                }
            };

            let sub_kind = match sub_part {
                Some("plain") if kind == ClipboardKind::Text => None,
                Some(s) => Some(
                    serde_json::from_value::<ClipboardSubKind>(serde_json::Value::String(
                        s.to_owned(),
                    ))
                    .map_err(|_| AppError::Clipboard(format!("unknown sub kind: {s}")))?,
                ),
                None => None,
            };

            Ok(StorageTypeFilter {
                kind,
                sub_kind,
                plain_only: raw == PLAIN_TEXT_FILTER,
            })
        })
        .collect()
}

/// 清空记录，返回删除行数与被删图片文件名；未显式删除的收藏 / 置顶项会保留。
/// 删除行与清除事件同事务。
pub async fn clear_items(
    pool: &SqlitePool,
    delete_favorites: bool,
    delete_pinned: bool,
) -> Result<CleanupOutcome> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("DELETE FROM clipboard_items");

    let mut has_condition = false;
    if !delete_favorites {
        qb.push(" WHERE is_favorite = 0");
        has_condition = true;
    }
    if !delete_pinned {
        qb.push(if has_condition { " AND " } else { " WHERE " });
        qb.push("is_pinned = 0");
    }
    qb.push(" RETURNING id, kind, content");

    let mut tx = pool
        .begin()
        .await
        .context("failed to begin clear-items transaction")?;
    let rows = qb
        .build_query_as::<(String, ClipboardKind, String)>()
        .fetch_all(&mut *tx)
        .await
        .context("failed to clear clipboard items")?;
    bump_write_epoch();

    let mut outcome = CleanupOutcome::default();
    absorb_rows(&mut outcome, rows);

    // 清空属于大批量删除,以清除事件表达,不逐条记墓碑。
    if outcome.removed > 0 {
        let predicate = super::sync::PurgePredicate::Clear {
            keep_favorite: !delete_favorites,
            keep_pinned: !delete_pinned,
        };
        super::sync::record_purge_event_exec(&mut *tx, &predicate).await?;
    }

    tx.commit().await.context("failed to commit clear items")?;

    Ok(outcome)
}

/// 关键词过滤分流：≥3 字符走 FTS5（trigram），1–2 字符走 LIKE 兜底，空 / 仅空白不过滤。
#[derive(Debug, Clone, PartialEq, Eq)]
enum KeywordFilter {
    None,
    /// `clipboard_items_fts MATCH ?` 的表达式，已含前缀通配。
    Fts(String),
    /// 已转义 `% _ \` 的关键词；下游统一拼成 `%<kw>%` 多列模糊匹配。
    Like(String),
}

impl KeywordFilter {
    /// 按字符数（非字节）判定走 FTS 还是 LIKE。CJK 一个字符也算 1，
    /// 与 trigram 的 3 字符门槛保持一致。
    ///
    /// 注意：门槛按**每个空白分词**判定，而非整串字符数。trigram 索引对 <3 字符的
    /// token 永远 0 命中，而 FTS5 表达式里多 token 之间默认是 AND —— 只要有一个短词，
    /// 整条表达式就被拖成 0 结果（例如 `a b` 会生成 `"a"* "b"*`，二者皆 <3 字符）。
    /// 因此仅当所有分词均 ≥3 字符时才走 FTS，否则降级到 LIKE 兜底。
    fn from_keyword(keyword: Option<&str>) -> Self {
        let Some(trimmed) = keyword.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::None;
        };

        let fts_viable = trimmed
            .split_whitespace()
            .all(|token| token.chars().count() >= 3);

        if fts_viable {
            if let Some(expr) = build_fts_expr(trimmed) {
                return Self::Fts(expr);
            }
        }

        Self::Like(escape_like(trimmed))
    }
}

/// 把用户关键词拆成 FTS5 表达式（如 `foo bar` -> `{search_text note} : "foo"* ...`）。
/// 双引号包裹 + 转义，避免关键词中的 FTS5 语法字符被当作运算符。空白关键词返回 `None`。
///
/// 纯字母（整个关键词仅 ASCII 字母，与旧 `OR pinyin LIKE` 的触发条件一致）时，
/// 额外附加拼音列的 trigram **子串**项 `{pinyin} : "tok"`——与旧 `LIKE %kw%`
/// 语义等价，但走 FTS 索引而非全表扫描（P04 / C09）。拼音列只存 ASCII，
/// 非 ASCII 关键词即使附加也永不命中，故不附加。
fn build_fts_expr(keyword: &str) -> Option<String> {
    let pinyin_substring = keyword.chars().all(|c| c.is_ascii_alphabetic());

    let expr = keyword
        .split_whitespace()
        .map(|token| {
            let quoted = format!("\"{}\"", token.replace('"', "\"\""));
            if pinyin_substring {
                format!("({{search_text note}} : {quoted}* OR {{pinyin}} : {quoted})")
            } else {
                format!("{{search_text note}} : {quoted}*")
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    (!expr.is_empty()).then_some(expr)
}

/// 转义 LIKE 的特殊字符（`\ % _`），配合 SQL 端 `ESCAPE '\\'`。
fn escape_like(keyword: &str) -> String {
    let mut out = String::with_capacity(keyword.len());
    for ch in keyword.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// 拼装查询：过滤（含可选关键词匹配） + 排序（置顶恒前置） + 分页。
/// 所有 bind 均传入拥有所有权/Copy 的值，避免 `QueryBuilder` 借用 `q` 引发的生命周期问题。
async fn fetch_items<'executor>(
    executor: impl sqlx::SqliteExecutor<'executor>,
    q: &ClipboardItemQuery,
    keyword: KeywordFilter,
    source_app_ids: Option<&[String]>,
) -> Result<Vec<ClipboardItem>> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new(LIST_SELECT_ITEM);
    qb.push(" WHERE 1 = 1");
    push_filter_clauses(&mut qb, q, &keyword, source_app_ids);

    qb.push(" ORDER BY ");
    push_list_order(&mut qb, q.sort);
    qb.push(" LIMIT ").push_bind(q.limit);
    qb.push(" OFFSET ").push_bind(q.offset);

    let items = qb
        .build_query_as::<ClipboardItem>()
        .fetch_all(executor)
        .await
        .context("failed to query clipboard items")?;
    Ok(items)
}

/// 列表与锚点定位共享排序，末尾在时间相同时保持顺序稳定。
fn push_list_order(qb: &mut QueryBuilder<Sqlite>, sort: ClipboardItemSort) {
    qb.push("clipboard_items.is_pinned DESC, ");
    match sort {
        ClipboardItemSort::CreatedAt => {
            qb.push("clipboard_items.created_at DESC");
        }
        ClipboardItemSort::UpdatedAt => {
            qb.push("clipboard_items.updated_at DESC, clipboard_items.created_at DESC");
        }
        ClipboardItemSort::UseCount => {
            qb.push("clipboard_items.use_count DESC, clipboard_items.created_at DESC");
        }
        // 手动排序权重优先，未排过的（NULL）沉底并按时间序保持稳定。
        ClipboardItemSort::FavoriteOrder => {
            qb.push(
                "CASE WHEN clipboard_items.favorite_order IS NULL THEN 1 ELSE 0 END, \
                 clipboard_items.favorite_order DESC, clipboard_items.updated_at DESC",
            );
        }
    }
    qb.push(", clipboard_items.rowid ASC");
}

/// 统计满足同样过滤条件的总条数（不参与排序 / 分页），与 [`fetch_items`] 共用 [`push_filter_clauses`]。
async fn fetch_items_count(
    pool: &SqlitePool,
    q: &ClipboardItemQuery,
    keyword: KeywordFilter,
    source_app_ids: Option<&[String]>,
) -> Result<i64> {
    let mut qb: QueryBuilder<Sqlite> = QueryBuilder::new("SELECT COUNT(*) FROM clipboard_items");
    qb.push(" WHERE 1 = 1");
    push_filter_clauses(&mut qb, q, &keyword, source_app_ids);

    let row: (i64,) = qb
        .build_query_as()
        .fetch_one(pool)
        .await
        .context("failed to count filtered clipboard items")?;
    Ok(row.0)
}

/// 把当前查询的过滤条件追加到 `qb`（不含 ORDER BY / LIMIT / OFFSET），供列表查询与计数共用。
fn push_filter_clauses(
    qb: &mut QueryBuilder<Sqlite>,
    q: &ClipboardItemQuery,
    keyword: &KeywordFilter,
    source_app_ids: Option<&[String]>,
) {
    match keyword {
        KeywordFilter::None => {}
        // 拼音匹配已并入 FTS 表达式（`{pinyin} : kw` 子串项），不再有
        // `OR pinyin LIKE`——那会让计划退化为全表扫描（C09）。
        KeywordFilter::Fts(expr) => {
            qb.push(
                " AND clipboard_items.rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH ",
            )
            .push_bind(expr.clone())
            .push(")");
        }
        KeywordFilter::Like(kw) => {
            // FTS 索引覆盖 search_text / note 两列，LIKE 兜底也跟齐，
            // 让 1–2 字符短词的命中范围与长词一致；纯字母短词（如首字母
            // "nj"）仍按拼音列 LIKE 匹配——短词无 trigram 索引可用。
            let pattern = format!("%{kw}%");
            let pinyin_keyword = q
                .keyword
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphabetic()))
                .map(|s| format!("%{}%", s.to_lowercase()));

            match &pinyin_keyword {
                Some(pinyin_pattern) => {
                    qb.push(" AND ((clipboard_items.search_text LIKE ")
                        .push_bind(pattern.clone())
                        .push(" ESCAPE '\\' OR clipboard_items.note LIKE ")
                        .push_bind(pattern)
                        .push(" ESCAPE '\\') OR clipboard_items.pinyin LIKE ")
                        .push_bind(pinyin_pattern.clone())
                        .push(")");
                }
                None => {
                    qb.push(" AND (clipboard_items.search_text LIKE ")
                        .push_bind(pattern.clone())
                        .push(" ESCAPE '\\' OR clipboard_items.note LIKE ")
                        .push_bind(pattern)
                        .push(" ESCAPE '\\')");
                }
            }
        }
    }

    // group（UI Tab）覆盖显式 kind / favorite；为 None 时回退到显式字段（单测使用）。
    let (effective_kind, effective_favorite) = match q.group {
        Some(ClipboardGroupFilter::All) => (None, None),
        Some(ClipboardGroupFilter::Text) => (Some(ClipboardKind::Text), None),
        Some(ClipboardGroupFilter::Image) => (Some(ClipboardKind::Image), None),
        Some(ClipboardGroupFilter::Files) => (Some(ClipboardKind::Files), None),
        Some(ClipboardGroupFilter::Favorite) => (None, Some(true)),
        None => (q.kind, q.favorite),
    };
    if let Some(kind) = effective_kind {
        qb.push(" AND clipboard_items.kind = ").push_bind(kind);
    }
    if let Some(text_filter) = q.text_filter {
        qb.push(" AND clipboard_items.kind = ")
            .push_bind(ClipboardKind::Text);
        match text_filter {
            ClipboardTextFilter::Link => {
                qb.push(" AND clipboard_items.sub_kind = ")
                    .push_bind(ClipboardSubKind::Url);
            }
            ClipboardTextFilter::RichText => {
                qb.push(" AND clipboard_items.sub_kind IN (")
                    .push_bind(ClipboardSubKind::Html)
                    .push(", ")
                    .push_bind(ClipboardSubKind::Rtf)
                    .push(")");
            }
        }
    }
    if let Some(group_id) = &q.group_id {
        qb.push(" AND clipboard_items.group_id = ")
            .push_bind(group_id.clone());
    }
    if let Some(favorite) = effective_favorite {
        qb.push(" AND clipboard_items.is_favorite = ")
            .push_bind(favorite);
    }
    if let Some(pinned) = q.pinned {
        qb.push(" AND clipboard_items.is_pinned = ")
            .push_bind(pinned);
    }
    match source_app_ids {
        None => {}
        Some([]) => {
            qb.push(" AND 0");
        }
        Some([id]) => {
            qb.push(" AND clipboard_items.source_app_id = ")
                .push_bind(id.clone());
        }
        Some(ids) => {
            qb.push(" AND clipboard_items.source_app_id IN (");
            let mut values = qb.separated(", ");
            for id in ids {
                values.push_bind(id.clone());
            }
            qb.push(")");
        }
    }
    if let Some(created_after) = q.created_after {
        qb.push(" AND clipboard_items.created_at >= ")
            .push_bind(created_after);
    }
    if let Some(created_before) = q.created_before {
        qb.push(" AND clipboard_items.created_at <= ")
            .push_bind(created_before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::apps;
    use crate::db::groups::insert_group;
    use crate::db::models::{ClipboardGroup, ClipboardKind, Platform};
    use crate::db::test_support::memory_pool;
    use chrono::DateTime;

    /// 回归：统计行必须以 camelCase 序列化，前端按 `totalSize` / `subKind` 消费，
    /// 蛇形字段曾让真机大盘渲染拿到 undefined 直接白屏。
    #[test]
    fn type_stat_row_serializes_camel_case() {
        let row = TypeStatRow {
            kind: ClipboardKind::Text,
            sub_kind: None,
            count: 2,
            total_size: 128,
        };
        let json = serde_json::to_string(&row).unwrap();

        assert!(json.contains("\"totalSize\":128"), "{json}");
        assert!(json.contains("\"subKind\":null"), "{json}");
        assert!(!json.contains("total_size"), "{json}");
    }

    fn sample_item(id: &str) -> ClipboardItem {
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let content = format!("content-{id}");
        ClipboardItem {
            id: id.to_owned(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, &content),
            content,
            search_text: None,
            summary: None,
            file_types: None,
            size: None,
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: ts,
            updated_at: ts,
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

    #[tokio::test]
    async fn editing_full_text_keeps_indentation_trailing_newline_and_content_id() {
        let pool = memory_pool().await;
        let item = sample_item("full-edit");
        insert_item(&pool, &item).await.unwrap();
        let updated = format!("  {}\n  最后一行  \n", "正文".repeat(260));

        update_item_content(&pool, &item.id, &updated, None, None)
            .await
            .unwrap();

        let saved = find_item_by_id(&pool, &item.id).await.unwrap().unwrap();
        assert_eq!(saved.content, updated);
        assert_eq!(saved.search_text.as_deref(), Some(updated.as_str()));
        assert_eq!(saved.summary.unwrap().chars().count(), SUMMARY_MAX_CHARS);
        assert_eq!(saved.content_hash, item.content_hash);
    }

    #[tokio::test]
    async fn deduplicated_sensitive_item_keeps_the_new_flag_on_later_reuse() {
        let pool = memory_pool().await;
        let mut item = sample_item("sensitive-recapture");
        insert_item(&pool, &item).await.unwrap();

        item.is_sensitive = true;
        assert!(upsert_item(&pool, &item).await.unwrap().deduplicated);
        increment_item_use_count(&pool, &item.id).await.unwrap();

        let item = find_item_by_id(&pool, &item.id).await.unwrap().unwrap();
        assert!(item.is_sensitive);
        assert_eq!(item.use_count, 3);
    }

    fn ids(items: &[ClipboardItem]) -> Vec<&str> {
        items.iter().map(|item| item.id.as_str()).collect()
    }

    #[tokio::test]
    async fn grouped_source_filter_matches_all_versions_in_pages_anchors_and_selection() {
        let pool = memory_pool().await;
        let old = r"C:\WindowsApps\Example.Chat_1.0.0.0_x64__123456789abcd\app\Chat.exe";
        let new = r"C:\WindowsApps\Example.Chat_2.0.0.0_x64__123456789abcd\app\Chat.exe";
        let different = r"C:\Tools\Chat.exe";
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();

        for (record, app_path) in [("old", old), ("new", new), ("different", different)] {
            let app = crate::db::models::ClipboardApp {
                id: app_path.to_owned(),
                name: "Chat".to_owned(),
                icon_file: None,
                platform: Platform::Windows,
                created_at: ts,
                updated_at: ts,
            };
            apps::upsert_app(&pool, &app).await.unwrap();
            let mut item = sample_item(record);
            item.platform = Platform::Windows;
            item.source_app_id = Some(app.id);
            insert_item(&pool, &item).await.unwrap();
        }

        let grouped = ClipboardItemQuery {
            source_app_id: Some(apps::packaged_filter_id(old).unwrap()),
            limit: 1,
            ..Default::default()
        };
        let (first, total) = query_items_page(&pool, &grouped).await.unwrap();
        assert_eq!(total, 2);
        assert_eq!(first.len(), 1);

        let (second, total) = query_items_page(
            &pool,
            &ClipboardItemQuery {
                offset: 1,
                ..grouped.clone()
            },
        )
        .await
        .unwrap();
        assert_eq!(total, 2);
        let mut both = [first[0].id.as_str(), second[0].id.as_str()];
        both.sort_unstable();
        assert_eq!(both, ["new", "old"]);

        let (anchored, total, anchor) = query_items_around_anchor(&pool, &grouped, "new")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ids(&anchored), ["new"]);
        assert_eq!(total, 2);
        assert_eq!(anchor.index, anchor.offset);
        let mut selected = list_item_ids(&pool, &grouped).await.unwrap();
        selected.sort_unstable();
        assert_eq!(selected, ["new", "old"]);

        let exact = ClipboardItemQuery {
            source_app_id: Some(old.to_owned()),
            ..grouped
        };
        assert_eq!(ids(&query_items(&pool, &exact).await.unwrap()), ["old"]);
    }

    #[tokio::test]
    async fn query_filters_by_source_app_and_created_time() {
        let pool = memory_pool().await;
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let app = crate::db::models::ClipboardApp {
            id: "app-1".to_owned(),
            name: "App One".to_owned(),
            icon_file: None,
            platform: Platform::Macos,
            created_at: ts,
            updated_at: ts,
        };
        crate::db::apps::upsert_app(&pool, &app).await.unwrap();

        let mut from_app = sample_item("from-app");
        from_app.source_app_id = Some("app-1".to_owned());
        from_app.created_at = DateTime::from_timestamp(1_700_001_000, 0).unwrap();
        let mut other_app = sample_item("other-app");
        other_app.created_at = DateTime::from_timestamp(1_699_999_000, 0).unwrap();
        insert_item(&pool, &from_app).await.unwrap();
        insert_item(&pool, &other_app).await.unwrap();
        insert_item(&pool, &sample_item("no-app")).await.unwrap();

        // source_app_id 过滤
        let q = ClipboardItemQuery {
            source_app_id: Some("app-1".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["from-app"]);

        // created_after 过滤（other-app 早于界线）
        let q = ClipboardItemQuery {
            created_after: Some(DateTime::from_timestamp(1_700_000_500, 0).unwrap()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["from-app"]);

        // created_before 过滤
        let q = ClipboardItemQuery {
            created_before: Some(DateTime::from_timestamp(1_700_000_500, 0).unwrap()),
            ..Default::default()
        };
        assert_eq!(
            ids(&query_items(&pool, &q).await.unwrap()),
            ["no-app", "other-app"]
        );

        // 两个时间界线组合
        let q = ClipboardItemQuery {
            created_after: Some(DateTime::from_timestamp(1_699_999_500, 0).unwrap()),
            created_before: Some(DateTime::from_timestamp(1_700_000_500, 0).unwrap()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["no-app"]);
    }

    #[tokio::test]
    async fn insert_and_find_by_id_roundtrip() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        let found = find_item_by_id(&pool, "a")
            .await
            .unwrap()
            .expect("item should exist");
        assert_eq!(found.id, "a");
        assert_eq!(found.content, "content-a");
        assert_eq!(found.kind, ClipboardKind::Text);
        assert_eq!(found.use_count, 1);

        assert!(find_item_by_id(&pool, "missing").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn upsert_inserts_when_content_is_new() {
        let pool = memory_pool().await;
        let result = upsert_item(&pool, &sample_item("a")).await.unwrap();
        assert_eq!(
            result,
            UpsertResult {
                id: "a".to_owned(),
                deduplicated: false,
            }
        );
        assert_eq!(
            find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .use_count,
            1
        );
    }

    #[tokio::test]
    async fn upsert_dedups_same_content_bumping_use_count() {
        let pool = memory_pool().await;
        let first = sample_item("first");
        upsert_item(&pool, &first).await.unwrap();

        // 不同 id，但内容相同 → content_hash 相同 → 命中去重，不插入新行。
        let mut dup = sample_item("second");
        dup.content = first.content.clone();
        dup.content_hash = first.content_hash.clone();
        let result = upsert_item(&pool, &dup).await.unwrap();

        assert_eq!(
            result,
            UpsertResult {
                id: "first".to_owned(),
                deduplicated: true,
            }
        );
        // 仍只有一行，且命中行 use_count 累加到 2。
        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        assert_eq!(ids(&all), ["first"]);
        assert_eq!(all[0].use_count, 2);
        assert!(find_item_by_id(&pool, "second").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn delayed_capture_uses_observation_time_for_recent_sort() {
        let pool = memory_pool().await;
        let mut old = sample_item("old");
        let start = old.updated_at;
        upsert_item(&pool, &old).await.unwrap();
        let mut new = sample_item("new");
        new.updated_at = start + chrono::Duration::seconds(2);
        upsert_item(&pool, &new).await.unwrap();
        old.updated_at = start + chrono::Duration::seconds(1);
        upsert_item(&pool, &old).await.unwrap();
        let latest_old = find_item_by_id(&pool, &old.id)
            .await
            .unwrap()
            .unwrap()
            .updated_at;
        assert_eq!(latest_old, old.updated_at);
        assert!(latest_old < new.updated_at);
        let recent = ClipboardItemQuery {
            sort: crate::db::models::ClipboardItemSort::UpdatedAt,
            ..Default::default()
        };
        assert_eq!(
            ids(&query_items(&pool, &recent).await.unwrap()),
            ["new", "old"]
        );
        old.updated_at = start;
        upsert_item(&pool, &old).await.unwrap();
        assert_eq!(
            find_item_by_id(&pool, &old.id)
                .await
                .unwrap()
                .unwrap()
                .updated_at,
            latest_old
        );
    }

    #[tokio::test]
    async fn preview_cleanup_candidates_matches_cleanup_history() {
        let pool = memory_pool().await;
        for id in ["a", "b", "c", "d"] {
            upsert_item(&pool, &sample_item(id)).await.unwrap();
        }
        let mut favorite = sample_item("fav");
        favorite.is_favorite = true;
        insert_item(&pool, &favorite).await.unwrap();
        let mut pinned = sample_item("pin");
        pinned.is_pinned = true;
        insert_item(&pool, &pinned).await.unwrap();

        let cutoff = Utc::now();
        let mut connection = pool.acquire().await.unwrap();
        let rule = HistoryCleanupRule::KeepLatest(2);
        let before = preview_history_cleanup(&mut connection, rule)
            .await
            .unwrap();
        assert_eq!(before.count, 2);
        assert_eq!(
            preview_history_cleanup(&mut connection, HistoryCleanupRule::OlderThan(cutoff))
                .await
                .unwrap()
                .count,
            4
        );
        drop(connection);

        mark_item_favorite(&pool, "a").await.unwrap();
        insert_item(&pool, &sample_item("0")).await.unwrap();
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let after = preview_history_cleanup(&mut tx, rule).await.unwrap();
        assert_eq!(after.count, before.count);
        assert_ne!(after.fingerprint, before.fingerprint);
        assert_eq!(
            delete_history_candidates(&mut tx, rule)
                .await
                .unwrap()
                .removed,
            after.count
        );
        tx.commit().await.unwrap();

        let cutoff = Utc::now();
        assert_eq!(
            cleanup_history(&pool, Some(cutoff), Some(1))
                .await
                .unwrap()
                .removed,
            2
        );
        assert!(find_item_by_id(&pool, "a").await.unwrap().is_some());
        assert!(find_item_by_id(&pool, "fav").await.unwrap().is_some());
        assert!(find_item_by_id(&pool, "pin").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn upsert_dedups_concurrent_captures_of_one_copy() {
        let pool = memory_pool().await;
        let first = sample_item("first");
        let mut second = sample_item("second");
        second.content = first.content.clone();
        second.content_hash = first.content_hash.clone();

        // 系统对一次复制会连发多个变更通知：两次采集并发入库同一内容时只能留下一条记录，
        // 否则用户会看到一次复制出现两条相同的条目。
        let (left, right) = tokio::join!(
            tokio::spawn({
                let pool = pool.clone();
                async move { upsert_item(&pool, &first).await }
            }),
            tokio::spawn({
                let pool = pool.clone();
                async move { upsert_item(&pool, &second).await }
            }),
        );

        left.unwrap().unwrap();
        right.unwrap().unwrap();

        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();

        assert_eq!(ids(&all), ["first"]);
        assert_eq!(all[0].use_count, 2);
    }

    #[tokio::test]
    async fn upsert_keeps_distinct_content_separate() {
        let pool = memory_pool().await;
        upsert_item(&pool, &sample_item("a")).await.unwrap();
        upsert_item(&pool, &sample_item("b")).await.unwrap();

        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn query_default_sorts_by_updated_at() {
        assert_eq!(
            ClipboardItemQuery::default().sort,
            ClipboardItemSort::UpdatedAt
        );
    }

    #[test]
    fn content_hash_is_stable_and_kind_scoped() {
        // 同 kind 同内容 → 同哈希（稳定、可去重）。
        assert_eq!(
            content_hash(ClipboardKind::Text, "hello"),
            content_hash(ClipboardKind::Text, "hello")
        );
        // 内容不同 → 哈希不同。
        assert_ne!(
            content_hash(ClipboardKind::Text, "hello"),
            content_hash(ClipboardKind::Text, "world")
        );
        // 内容相同但 kind 不同 → 哈希不同（kind 前缀隔离）。
        assert_ne!(
            content_hash(ClipboardKind::Text, "same"),
            content_hash(ClipboardKind::Files, "same")
        );
    }

    #[tokio::test]
    async fn query_filters_by_kind() {
        let pool = memory_pool().await;
        let mut text = sample_item("text");
        text.kind = ClipboardKind::Text;
        let mut image = sample_item("image");
        image.kind = ClipboardKind::Image;
        insert_item(&pool, &text).await.unwrap();
        insert_item(&pool, &image).await.unwrap();

        let q = ClipboardItemQuery {
            kind: Some(ClipboardKind::Image),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["image"]);
    }

    #[tokio::test]
    async fn text_filters_share_list_count_and_selection_conditions() {
        let pool = memory_pool().await;
        let ts = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let keyword = uuid::Uuid::new_v4().simple().to_string();
        let group = ClipboardGroup {
            id: "test-group".to_owned(),
            name: "Test group".to_owned(),
            icon: "i-lets-icons:folder".to_owned(),
            is_hidden: false,
            retention_days: None,
            sort_order: 0,
            created_at: ts,
            updated_at: ts,
        };
        insert_group(&pool, &group).await.unwrap();
        let app = crate::db::models::ClipboardApp {
            id: "test-app".to_owned(),
            name: "Test app".to_owned(),
            icon_file: None,
            platform: Platform::Macos,
            created_at: ts,
            updated_at: ts,
        };
        crate::db::apps::upsert_app(&pool, &app).await.unwrap();

        for (id, sub_kind, in_group, from_app, matches_keyword) in [
            ("link", Some(ClipboardSubKind::Url), true, true, true),
            ("html", Some(ClipboardSubKind::Html), true, true, true),
            ("rtf", Some(ClipboardSubKind::Rtf), true, true, true),
            (
                "other-group",
                Some(ClipboardSubKind::Html),
                false,
                true,
                true,
            ),
            ("other-app", Some(ClipboardSubKind::Url), true, false, true),
            (
                "other-keyword",
                Some(ClipboardSubKind::Rtf),
                true,
                true,
                false,
            ),
            ("plain", None, true, true, true),
        ] {
            let mut item = sample_item(id);
            item.sub_kind = sub_kind;
            item.group_id = in_group.then(|| group.id.clone());
            item.source_app_id = from_app.then(|| app.id.clone());
            item.search_text = matches_keyword.then(|| keyword.clone());
            insert_item(&pool, &item).await.unwrap();
        }

        for (filter, expected) in [("link", vec!["link"]), ("richText", vec!["html", "rtf"])] {
            let query: ClipboardItemQuery = serde_json::from_value(serde_json::json!({
                "groupId": group.id,
                "sourceAppId": app.id,
                "keyword": keyword,
                "limit": 1,
                "textFilter": filter,
            }))
            .unwrap();
            let (rows, total) = query_items_page(&pool, &query).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert!(expected.contains(&rows[0].id.as_str()));
            assert_eq!(total, expected.len() as i64);
            let mut selected = list_item_ids(&pool, &query).await.unwrap();
            selected.sort();
            assert_eq!(selected, expected);
        }
    }

    #[tokio::test]
    async fn query_filters_by_favorite_and_pinned() {
        let pool = memory_pool().await;
        let plain = sample_item("plain");
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        let mut pin = sample_item("pin");
        pin.is_pinned = true;
        for item in [&plain, &fav, &pin] {
            insert_item(&pool, item).await.unwrap();
        }

        let favs = query_items(
            &pool,
            &ClipboardItemQuery {
                favorite: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(ids(&favs), ["fav"]);

        let pins = query_items(
            &pool,
            &ClipboardItemQuery {
                pinned: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(ids(&pins), ["pin"]);
    }

    #[tokio::test]
    async fn query_filters_by_group() {
        let pool = memory_pool().await;
        let group = ClipboardGroup {
            id: "g1".to_owned(),
            name: "G1".to_owned(),
            icon: "i-lets-icons:folder".to_owned(),
            is_hidden: false,
            retention_days: None,
            sort_order: 0,
            created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            updated_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        };
        insert_group(&pool, &group).await.unwrap();

        let mut grouped = sample_item("grouped");
        grouped.group_id = Some("g1".to_owned());
        insert_item(&pool, &grouped).await.unwrap();
        insert_item(&pool, &sample_item("ungrouped")).await.unwrap();

        let q = ClipboardItemQuery {
            group_id: Some("g1".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["grouped"]);
    }

    #[tokio::test]
    async fn update_item_group_does_not_refresh_updated_at() {
        let pool = memory_pool().await;
        let group = ClipboardGroup {
            id: "g1".to_owned(),
            name: "G1".to_owned(),
            icon: "i-lets-icons:folder".to_owned(),
            is_hidden: false,
            retention_days: None,
            sort_order: 0,
            created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            updated_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        };
        insert_group(&pool, &group).await.unwrap();

        let item = sample_item("item");
        let original_updated_at = item.updated_at;
        insert_item(&pool, &item).await.unwrap();

        update_item_group(&pool, "item", Some("g1")).await.unwrap();

        let moved = find_item_by_id(&pool, "item").await.unwrap().unwrap();
        assert_eq!(moved.group_id, Some("g1".to_owned()));
        assert_eq!(moved.updated_at, original_updated_at);
    }

    #[tokio::test]
    async fn query_orders_pinned_first_then_by_sort() {
        let pool = memory_pool().await;
        let mut a = sample_item("a");
        a.created_at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        a.updated_at = DateTime::from_timestamp(1_700_000_010, 0).unwrap();
        a.use_count = 9;
        let mut b = sample_item("b");
        b.created_at = DateTime::from_timestamp(1_700_000_010, 0).unwrap();
        b.updated_at = DateTime::from_timestamp(1_700_000_020, 0).unwrap();
        b.is_pinned = true;
        b.use_count = 1;
        let mut c = sample_item("c");
        c.created_at = DateTime::from_timestamp(1_700_000_020, 0).unwrap();
        c.updated_at = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        c.use_count = 5;
        for item in [&a, &b, &c] {
            insert_item(&pool, item).await.unwrap();
        }

        // 置顶项 b 恒前置；其余按时间倒序 c(20) > a(0)。
        let by_time = query_items(
            &pool,
            &ClipboardItemQuery {
                sort: ClipboardItemSort::CreatedAt,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(ids(&by_time), ["b", "c", "a"]);

        // 置顶项 b 恒前置；其余按更新时间倒序 a(10) > c(0)。
        let by_updated = query_items(
            &pool,
            &ClipboardItemQuery {
                sort: ClipboardItemSort::UpdatedAt,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(ids(&by_updated), ["b", "a", "c"]);

        // 置顶项 b 恒前置；其余按使用次数倒序 a(9) > c(5)。
        let by_use = query_items(
            &pool,
            &ClipboardItemQuery {
                sort: ClipboardItemSort::UseCount,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(ids(&by_use), ["b", "a", "c"]);
    }

    #[tokio::test]
    async fn anchored_page_follows_rank_after_insertions_and_uses_current_filter() {
        let pool = memory_pool().await;
        let mut pinned = sample_item("pinned");
        pinned.is_pinned = true;
        pinned.search_text = Some("anchorable pinned".to_owned());
        insert_item(&pool, &pinned).await.unwrap();

        let mut anchor_item = sample_item("anchor");
        anchor_item.search_text = Some("anchorable original".to_owned());
        insert_item(&pool, &anchor_item).await.unwrap();

        for index in 1..=95 {
            let mut item = sample_item(&format!("newer-{index}"));
            item.updated_at += chrono::Duration::seconds(index);
            item.search_text = Some("anchorable newer".to_owned());
            insert_item(&pool, &item).await.unwrap();
        }
        insert_item(&pool, &sample_item("unmatched")).await.unwrap();

        let query = ClipboardItemQuery {
            keyword: Some("anchorable".to_owned()),
            limit: 7,
            ..Default::default()
        };
        let (page, total, anchor) = query_items_around_anchor(&pool, &query, &anchor_item.id)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(total, 97);
        assert_eq!(anchor.index, 96);
        assert_eq!(anchor.offset, 93);
        assert_eq!(
            page[(anchor.index - anchor.offset) as usize].id,
            anchor_item.id
        );
        assert!(query_items_around_anchor(&pool, &query, "unmatched")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn query_paginates_with_limit_and_offset() {
        let pool = memory_pool().await;
        for n in 0..5i64 {
            let mut item = sample_item(&format!("id{n}"));
            item.created_at = DateTime::from_timestamp(1_700_000_000 + n, 0).unwrap();
            insert_item(&pool, &item).await.unwrap();
        }

        let page = |limit, offset| ClipboardItemQuery {
            limit,
            offset,
            ..Default::default()
        };
        // created_at 倒序：id4, id3, id2, id1, id0
        assert_eq!(
            ids(&query_items(&pool, &page(2, 0)).await.unwrap()),
            ["id4", "id3"]
        );
        assert_eq!(
            ids(&query_items(&pool, &page(2, 2)).await.unwrap()),
            ["id2", "id1"]
        );
        assert_eq!(
            ids(&query_items(&pool, &page(2, 4)).await.unwrap()),
            ["id0"]
        );
    }

    #[tokio::test]
    async fn search_fts_matches_prefix_across_columns() {
        let pool = memory_pool().await;
        let mut a = sample_item("a");
        a.content = "hello rustacean".to_owned();
        a.search_text = Some("hello rustacean".to_owned());
        let mut b = sample_item("b");
        b.content = "goodbye world".to_owned();
        b.search_text = Some("searchable token".to_owned());
        let mut c = sample_item("c");
        c.content = "plain".to_owned();
        c.note = Some("annotated".to_owned());
        for item in [&a, &b, &c] {
            insert_item(&pool, item).await.unwrap();
        }

        let search = |kw: &str| ClipboardItemQuery {
            keyword: Some(kw.to_owned()),
            ..Default::default()
        };
        assert_eq!(
            ids(&query_items(&pool, &search("rust")).await.unwrap()),
            ["a"]
        );
        assert_eq!(
            ids(&query_items(&pool, &search("token")).await.unwrap()),
            ["b"]
        );
        assert_eq!(
            ids(&query_items(&pool, &search("annot")).await.unwrap()),
            ["c"]
        );
        assert!(query_items(&pool, &search("zzz")).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn search_fts_still_applies_filters() {
        let pool = memory_pool().await;
        let mut x = sample_item("x");
        x.content = "shared text".to_owned();
        x.search_text = Some("shared text".to_owned());
        x.is_favorite = true;
        let mut y = sample_item("y");
        y.content = "shared note".to_owned();
        y.search_text = Some("shared note".to_owned());
        insert_item(&pool, &x).await.unwrap();
        insert_item(&pool, &y).await.unwrap();

        let q = ClipboardItemQuery {
            keyword: Some("shared".to_owned()),
            favorite: Some(true),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["x"]);
    }

    #[tokio::test]
    async fn toggle_favorite_and_pinned_flip_flags() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        toggle_item_favorite(&pool, "a").await.unwrap();
        assert!(
            find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .is_favorite
        );
        toggle_item_favorite(&pool, "a").await.unwrap();
        assert!(
            !find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .is_favorite
        );

        toggle_item_pinned(&pool, "a").await.unwrap();
        assert!(
            find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .is_pinned
        );
        toggle_item_pinned(&pool, "a").await.unwrap();
        assert!(
            !find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .is_pinned
        );
    }

    #[tokio::test]
    async fn update_search_text_backfills_and_syncs_fts() {
        let pool = memory_pool().await;
        let mut image = sample_item("img");
        image.kind = ClipboardKind::Image;
        image.content = "abc.png".to_owned();
        image.content_hash = content_hash(ClipboardKind::Image, &image.content);
        image.search_text = None;
        insert_item(&pool, &image).await.unwrap();

        let mut text = sample_item("text");
        text.search_text = Some("original".to_owned());
        insert_item(&pool, &text).await.unwrap();

        assert!(
            update_item_search_text(&pool, "img", "ocr hello text", false)
                .await
                .unwrap()
        );
        // 已有值（含首次补写后的）不覆盖。
        assert!(!update_item_search_text(&pool, "img", "second pass", false)
            .await
            .unwrap());
        assert!(
            !update_item_search_text(&pool, "text", "should not overwrite", false)
                .await
                .unwrap()
        );

        // FTS 触发器随 UPDATE 同步，补写的文本立即可检索。
        let q = ClipboardItemQuery {
            keyword: Some("ocr hello".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["img"]);
    }

    /// OCR 命中敏感规则的文本按设置分流：允许收集时写入并标记 is_sensitive。
    #[tokio::test]
    async fn update_item_search_text_marks_sensitive() {
        let pool = memory_pool().await;
        let mut image = sample_item("shot");
        image.kind = ClipboardKind::Image;
        image.content = "abcd0000.png".to_owned();
        image.content_hash = content_hash(ClipboardKind::Image, &image.content);
        image.search_text = None;
        insert_item(&pool, &image).await.unwrap();

        assert!(update_item_search_text(
            &pool,
            "shot",
            "sk-live-abcdefghijklmnopqrstuvwxyz012345",
            true,
        )
        .await
        .unwrap());

        let (is_sensitive,): (bool,) =
            sqlx::query_as("SELECT is_sensitive FROM clipboard_items WHERE id = 'shot'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(is_sensitive);
    }

    #[tokio::test]
    async fn update_note_sets_and_clears() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        update_item_note(&pool, "a", Some("my note")).await.unwrap();
        assert_eq!(
            find_item_by_id(&pool, "a")
                .await
                .unwrap()
                .unwrap()
                .note
                .as_deref(),
            Some("my note")
        );

        update_item_note(&pool, "a", None).await.unwrap();
        assert_eq!(
            find_item_by_id(&pool, "a").await.unwrap().unwrap().note,
            None
        );
    }

    #[tokio::test]
    async fn increment_use_count_bumps_count_and_updated_at() {
        let pool = memory_pool().await;
        let item = sample_item("a");
        let original_updated_at = item.updated_at;
        insert_item(&pool, &item).await.unwrap();

        increment_item_use_count(&pool, "a").await.unwrap();

        let after = find_item_by_id(&pool, "a").await.unwrap().unwrap();
        assert_eq!(after.use_count, 2);
        assert!(after.updated_at > original_updated_at);
    }

    #[tokio::test]
    async fn delete_item_removes_row() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();

        // 文本行删除：无图片文件名返回。
        assert_eq!(delete_item(&pool, "a").await.unwrap(), None);
        assert!(find_item_by_id(&pool, "a").await.unwrap().is_none());

        // 记录不存在：同样返回 None，不报错。
        assert_eq!(delete_item(&pool, "missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn delete_image_item_returns_file_name() {
        let pool = memory_pool().await;
        let mut img = sample_item("img");
        img.kind = ClipboardKind::Image;
        img.content = "deadbeef.png".to_owned();
        img.content_hash = content_hash(ClipboardKind::Image, "deadbeef.png");
        insert_item(&pool, &img).await.unwrap();

        // 图片行删除：返回落盘文件名供调用方删图。
        assert_eq!(
            delete_item(&pool, "img").await.unwrap().as_deref(),
            Some("deadbeef.png")
        );
        assert!(find_item_by_id(&pool, "img").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn set_items_favorite_updates_only_given_ids() {
        let pool = memory_pool().await;
        for id in ["a", "b"] {
            insert_item(&pool, &sample_item(id)).await.unwrap();
        }

        assert_eq!(
            set_items_favorite(&pool, &["a".to_owned()], true)
                .await
                .unwrap(),
            ["a"]
        );
        assert!(set_items_favorite(&pool, &["a".to_owned()], true)
            .await
            .unwrap()
            .is_empty());
        assert!(set_items_favorite(&pool, &[], true)
            .await
            .unwrap()
            .is_empty());
        assert!(!mark_item_favorite(&pool, "a").await.unwrap());

        let items = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        let favorite_a = items
            .iter()
            .find(|item| item.id == "a")
            .unwrap()
            .is_favorite;
        let favorite_b = items
            .iter()
            .find(|item| item.id == "b")
            .unwrap()
            .is_favorite;
        assert!(favorite_a);
        assert!(!favorite_b);
    }

    #[tokio::test]
    async fn regression_count_uses_the_replacement_database_immediately() {
        let old = memory_pool().await;
        let replacement = memory_pool().await;
        let keyword = uuid::Uuid::new_v4().simple().to_string();
        for (id, pool) in [
            ("old", &old),
            ("new-a", &replacement),
            ("new-b", &replacement),
        ] {
            let mut item = sample_item(id);
            item.search_text = Some(keyword.clone());
            insert_item(pool, &item).await.unwrap();
        }
        let db = crate::db::DatabaseState::new(old);
        let query = ClipboardItemQuery {
            keyword: Some(keyword),
            ..Default::default()
        };
        assert_eq!(
            query_items_page(&db.pool().await, &query).await.unwrap().1,
            1
        );

        db.close_and_replace(|| async { Ok(replacement) })
            .await
            .unwrap();
        let (items, total) = query_items_page(&db.pool().await, &query).await.unwrap();

        assert_eq!(items.len(), 2);
        assert_eq!(total, 2);
    }

    /// P04：分页计数缓存——不同查询键互不串扰；写操作后立即读到新计数。
    #[tokio::test]
    async fn count_cache_stays_fresh_across_queries_and_writes() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("txt")).await.unwrap();
        let mut image = sample_item("img");
        image.kind = ClipboardKind::Image;
        image.content = "aaaa.png".to_owned();
        image.content_hash = content_hash(ClipboardKind::Image, &image.content);
        insert_item(&pool, &image).await.unwrap();

        let q_all = ClipboardItemQuery::default();
        let q_image = ClipboardItemQuery {
            kind: Some(ClipboardKind::Image),
            ..Default::default()
        };
        assert_eq!(
            query_items_page(&pool, &q_all).await.unwrap().1,
            2,
            "first count"
        );
        assert_eq!(
            query_items_page(&pool, &q_image).await.unwrap().1,
            1,
            "different key must not collide"
        );
        assert_eq!(
            query_items_page(&pool, &q_all).await.unwrap().1,
            2,
            "repeat count (cache path)"
        );

        // 写操作递增纪元：同键查询立即反映删除。
        delete_item(&pool, "img").await.unwrap();
        assert_eq!(
            query_items_page(&pool, &q_image).await.unwrap().1,
            0,
            "count must refresh after write"
        );
        assert_eq!(query_items_page(&pool, &q_all).await.unwrap().1, 1);
    }

    #[tokio::test]
    async fn set_items_group_updates_and_clears() {
        let pool = memory_pool().await;
        for id in ["a", "b"] {
            insert_item(&pool, &sample_item(id)).await.unwrap();
        }
        let group = ClipboardGroup {
            id: "g1".to_owned(),
            name: "Work".to_owned(),
            icon: "i-lets-icons:folder".to_owned(),
            is_hidden: false,
            retention_days: None,
            sort_order: 0,
            created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
            updated_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        };
        insert_group(&pool, &group).await.unwrap();

        assert_eq!(
            set_items_group(&pool, &["a".to_owned(), "b".to_owned()], Some("g1"))
                .await
                .unwrap(),
            2
        );
        let query = ClipboardItemQuery {
            group_id: Some("g1".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &query).await.unwrap()), ["a", "b"]);

        set_items_group(&pool, &["a".to_owned()], None)
            .await
            .unwrap();
        assert_eq!(ids(&query_items(&pool, &query).await.unwrap()), ["b"]);
    }

    #[tokio::test]
    async fn clear_items_optionally_keeps_favorites_and_pinned() {
        let pool = memory_pool().await;
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        fav.created_at = DateTime::from_timestamp(1_700_000_001, 0).unwrap();
        insert_item(&pool, &fav).await.unwrap();
        let mut pin = sample_item("pin");
        pin.is_pinned = true;
        pin.created_at = DateTime::from_timestamp(1_700_000_002, 0).unwrap();
        insert_item(&pool, &pin).await.unwrap();
        let mut both = sample_item("both");
        both.is_favorite = true;
        both.is_pinned = true;
        both.created_at = DateTime::from_timestamp(1_700_000_003, 0).unwrap();
        insert_item(&pool, &both).await.unwrap();
        let mut plain = sample_item("plain");
        plain.created_at = DateTime::from_timestamp(1_700_000_004, 0).unwrap();
        insert_item(&pool, &plain).await.unwrap();

        assert_eq!(clear_items(&pool, false, false).await.unwrap().removed, 1);
        assert_eq!(
            ids(&query_items(&pool, &ClipboardItemQuery::default())
                .await
                .unwrap()),
            ["both", "pin", "fav"]
        );

        assert_eq!(clear_items(&pool, true, false).await.unwrap().removed, 1);
        assert_eq!(
            ids(&query_items(&pool, &ClipboardItemQuery::default())
                .await
                .unwrap()),
            ["both", "pin"]
        );

        assert_eq!(clear_items(&pool, true, true).await.unwrap().removed, 2);
        assert!(query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn cleanup_history_drops_old_items_keeping_pinned_and_favorite() {
        let pool = memory_pool().await;
        let mk = |id: &str, ts: i64, fav: bool, pin: bool| {
            let mut it = sample_item(id);
            it.created_at = DateTime::from_timestamp(ts, 0).unwrap();
            it.is_favorite = fav;
            it.is_pinned = pin;
            it
        };
        let old_plain = mk("old", 1_000, false, false);
        let old_fav = mk("old-fav", 1_000, true, false);
        let old_pin = mk("old-pin", 1_000, false, true);
        let recent = mk("recent", 9_000, false, false);
        for item in [&old_plain, &old_fav, &old_pin, &recent] {
            insert_item(&pool, item).await.unwrap();
        }

        let cutoff = DateTime::from_timestamp(5_000, 0).unwrap();
        let outcome = cleanup_history(&pool, Some(cutoff), None).await.unwrap();
        assert_eq!(outcome.removed, 1);
        assert!(outcome.image_files.is_empty());

        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        // 置顶项恒前置；保留集合：old-pin、old-fav、recent。
        assert_eq!(ids(&all), ["old-pin", "recent", "old-fav"]);
    }

    #[tokio::test]
    async fn cleanup_history_enforces_max_count_keeping_pinned_and_favorite() {
        let pool = memory_pool().await;
        // 五条普通项 + 一条收藏 + 一条置顶；max_count = 2 时仅保留两条最新的普通项。
        for n in 0..5i64 {
            let mut it = sample_item(&format!("p{n}"));
            it.created_at = DateTime::from_timestamp(1_000 + n, 0).unwrap();
            insert_item(&pool, &it).await.unwrap();
        }
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        fav.created_at = DateTime::from_timestamp(500, 0).unwrap();
        insert_item(&pool, &fav).await.unwrap();
        let mut pin = sample_item("pin");
        pin.is_pinned = true;
        pin.created_at = DateTime::from_timestamp(400, 0).unwrap();
        insert_item(&pool, &pin).await.unwrap();

        let outcome = cleanup_history(&pool, None, Some(2)).await.unwrap();
        assert_eq!(outcome.removed, 3); // p0, p1, p2 被删
        assert!(outcome.image_files.is_empty());

        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        assert_eq!(ids(&all), ["pin", "p4", "p3", "fav"]);
    }

    #[tokio::test]
    async fn cleanup_history_no_op_when_both_disabled() {
        let pool = memory_pool().await;
        insert_item(&pool, &sample_item("a")).await.unwrap();
        assert_eq!(cleanup_history(&pool, None, None).await.unwrap().removed, 0);
        assert_eq!(
            cleanup_history(&pool, None, Some(0)).await.unwrap().removed,
            0
        );
        let all = query_items(&pool, &ClipboardItemQuery::default())
            .await
            .unwrap();
        assert_eq!(ids(&all), ["a"]);
    }

    #[tokio::test]
    async fn cleanup_history_collects_deleted_image_file_names() {
        let pool = memory_pool().await;
        // 一条旧图片 + 一条旧文本，都早于 cutoff；只有图片应进入 image_files。
        let mut img = sample_item("img");
        img.kind = ClipboardKind::Image;
        img.content = "cafe1234.png".to_owned();
        img.content_hash = content_hash(ClipboardKind::Image, "cafe1234.png");
        img.created_at = DateTime::from_timestamp(1_000, 0).unwrap();
        let mut txt = sample_item("txt");
        txt.created_at = DateTime::from_timestamp(1_000, 0).unwrap();
        insert_item(&pool, &img).await.unwrap();
        insert_item(&pool, &txt).await.unwrap();

        let cutoff = DateTime::from_timestamp(5_000, 0).unwrap();
        let outcome = cleanup_history(&pool, Some(cutoff), None).await.unwrap();
        assert_eq!(outcome.removed, 2);
        assert_eq!(outcome.image_files, vec!["cafe1234.png".to_owned()]);
    }

    #[test]
    fn keyword_filter_classifies_by_char_length() {
        assert_eq!(KeywordFilter::from_keyword(None), KeywordFilter::None);
        assert_eq!(
            KeywordFilter::from_keyword(Some("   ")),
            KeywordFilter::None
        );

        // 1–2 字符走 LIKE（含 CJK）。
        assert_eq!(
            KeywordFilter::from_keyword(Some("a")),
            KeywordFilter::Like("a".to_owned())
        );
        assert_eq!(
            KeywordFilter::from_keyword(Some("中文")),
            KeywordFilter::Like("中文".to_owned())
        );

        // ≥3 字符走 FTS；纯字母关键词附加拼音子串项（P04），其余仅检索列前缀。
        assert_eq!(
            KeywordFilter::from_keyword(Some("foo")),
            KeywordFilter::Fts("({search_text note} : \"foo\"* OR {pinyin} : \"foo\")".to_owned())
        );
        assert_eq!(
            KeywordFilter::from_keyword(Some("foo bar")),
            KeywordFilter::Fts(
                "{search_text note} : \"foo\"* {search_text note} : \"bar\"*".to_owned()
            )
        );
        assert_eq!(
            KeywordFilter::from_keyword(Some("a\"b")),
            KeywordFilter::Fts("{search_text note} : \"a\"\"b\"*".to_owned())
        );
        assert_eq!(
            KeywordFilter::from_keyword(Some("中文词")),
            KeywordFilter::Fts("{search_text note} : \"中文词\"*".to_owned())
        );
    }

    #[test]
    fn keyword_filter_drops_multi_token_short_words_to_like() {
        // 整串 ≥3 字符，但每个空白分词都 <3 字符：trigram 对 <3 字符 token 永远 0 命中，
        // 且 FTS5 多 token 默认 AND，整条表达式会被任一短词拖成 0 结果 → 必须降级 LIKE。
        assert_eq!(
            KeywordFilter::from_keyword(Some("a b")),
            KeywordFilter::Like("a b".to_owned())
        );
        assert_eq!(
            KeywordFilter::from_keyword(Some("ab cd")),
            KeywordFilter::Like("ab cd".to_owned())
        );
        // 混合长度：只要有一个分词 <3 字符，整条 FTS 表达式就会被拖成 0 命中 → LIKE。
        assert_eq!(
            KeywordFilter::from_keyword(Some("foo b")),
            KeywordFilter::Like("foo b".to_owned())
        );
        // 所有分词均 ≥3 字符仍走 FTS（回归保障，语义不变）。
        assert_eq!(
            KeywordFilter::from_keyword(Some("foo bar baz")),
            KeywordFilter::Fts(
                "{search_text note} : \"foo\"* {search_text note} : \"bar\"* {search_text note} : \"baz\"*"
                    .to_owned()
            )
        );
    }

    #[tokio::test]
    async fn multi_token_short_keyword_falls_back_to_like() {
        let pool = memory_pool().await;
        let mut item = sample_item("short");
        item.content = "ab cd ef".to_owned();
        item.content_hash = content_hash(ClipboardKind::Text, &item.content);
        item.search_text = Some("ab cd ef".to_owned());
        insert_item(&pool, &item).await.unwrap();

        let q = ClipboardItemQuery {
            keyword: Some("ab cd".to_owned()),
            ..Default::default()
        };

        // 旧逻辑按整串字符数（5 ≥ 3）判走 FTS：`"ab"* "cd"*`，两个 token 均 <3 字符，
        // trigram 返回 0 行 → 搜不到刚插入的记录。现按分词长度降级 LIKE `%ab cd%`，命中。
        let found = query_items(&pool, &q).await.unwrap();
        assert_eq!(ids(&found), ["short"]);
    }

    #[test]
    fn escape_like_escapes_special_chars() {
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("c:\\path"), "c:\\\\path");
    }
}

#[cfg(test)]
mod pinyin_tests {
    use super::*;
    use crate::db::models::Platform;
    use crate::db::test_support::memory_pool;

    fn ids(items: &[ClipboardItem]) -> Vec<&str> {
        items.iter().map(|item| item.id.as_str()).collect()
    }

    fn sample_item(id: &str) -> ClipboardItem {
        let ts = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let content = format!("content-{id}");
        ClipboardItem {
            id: id.to_owned(),
            kind: ClipboardKind::Text,
            sub_kind: None,
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(ClipboardKind::Text, &content),
            content,
            search_text: None,
            summary: None,
            file_types: None,
            size: None,
            width: None,
            height: None,
            use_count: 1,
            favorite_order: None,
            is_favorite: false,
            is_pinned: false,
            is_sensitive: false,
            platform: Platform::Macos,
            note: None,
            created_at: ts,
            updated_at: ts,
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

    #[test]
    fn builds_pinyin_full_and_initials() {
        // 词典正音:「南京」「长江」命中的词用标注读音,长=chang(而非单字常用音 zhang)。
        let bridge = build_pinyin_index(" 南京长江大桥 ").unwrap();
        assert!(bridge.contains("nanjingchangjiangdaqiao"));
        assert!(bridge.contains("njcjdq"));
        assert!(!bridge.contains("zhangjiang"));

        // 经典多音字:重庆=chong、银行=hang、大夫=da。
        let chongqing = build_pinyin_index("去重庆吃火锅").unwrap();
        assert!(chongqing.contains("chongqing"));
        assert!(!chongqing.contains("zhongqing"));

        let bank = build_pinyin_index("银行利率").unwrap();
        assert!(bank.contains("yinhang"));

        // 词典外的多音字仍展开全部读音:成长=chengzhang、长辈=zhangbei 均可命中。
        let growth = build_pinyin_index("成长").unwrap();
        assert!(growth.contains("chengzhang"));

        // 纯 ASCII / 空串 / 符号无拼音。
        assert_eq!(build_pinyin_index("hello world"), None);
        assert_eq!(build_pinyin_index("  "), None);
        // 混排文本只取汉字部分。
        let mixed = build_pinyin_index("中文English混合").unwrap();
        assert!(mixed.contains("zhongwenhunhe"));
        assert!(mixed.contains("zwhh"));
    }

    #[tokio::test]
    async fn search_matches_by_full_pinyin_and_initials() {
        let pool = memory_pool().await;
        let mut item = sample_item("nj-item");
        item.content = "南京长江大桥".to_owned();
        item.search_text = Some(item.content.clone());
        item.content_hash = content_hash(ClipboardKind::Text, &item.content);
        insert_item(&pool, &item).await.unwrap();

        // 全拼整词。
        let q = ClipboardItemQuery {
            keyword: Some("nanjing".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["nj-item"]);

        // 词典正音后:正确读音 changjiang 命中;错误读音 zhangjiang 不命中。
        let q = ClipboardItemQuery {
            keyword: Some("changjiang".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["nj-item"]);

        let q = ClipboardItemQuery {
            keyword: Some("zhangjiang".to_owned()),
            ..Default::default()
        };
        assert!(query_items(&pool, &q).await.unwrap().is_empty());

        // 首字母缩写的任意连续子串(正确读音的首字母串)。
        for kw in ["nj", "cj", "cjdq", "njcjdq"] {
            let q = ClipboardItemQuery {
                keyword: Some(kw.to_owned()),
                ..Default::default()
            };
            assert_eq!(
                ids(&query_items(&pool, &q).await.unwrap()),
                ["nj-item"],
                "keyword {kw}"
            );
        }

        // 大小写不敏感。
        let q = ClipboardItemQuery {
            keyword: Some("NanJing".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["nj-item"]);

        // 不相关拼音不命中。
        let q = ClipboardItemQuery {
            keyword: Some("zhongguo".to_owned()),
            ..Default::default()
        };
        assert!(query_items(&pool, &q).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn english_items_still_found_by_plain_text() {
        let pool = memory_pool().await;
        let mut item = sample_item("en-item");
        item.search_text = Some(item.content.clone());
        insert_item(&pool, &item).await.unwrap();

        // sample 内容 content-en-item;FTS 命中原路径,拼音不干扰。
        let q = ClipboardItemQuery {
            keyword: Some("en-item".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["en-item"]);
    }

    #[tokio::test]
    async fn backfill_fills_null_pinyin_rows() {
        let pool = memory_pool().await;
        let mut item = sample_item("backfill");
        item.content = "北京欢迎你".to_owned();
        item.search_text = Some(item.content.clone());
        item.content_hash = content_hash(ClipboardKind::Text, &item.content);
        insert_item(&pool, &item).await.unwrap();

        // 模拟存量行:清掉拼音列后回填。
        sqlx::query("UPDATE clipboard_items SET pinyin = NULL")
            .execute(&pool)
            .await
            .unwrap();

        let filled = backfill_pinyin(&pool).await.unwrap();
        assert_eq!(filled, 1);

        let q = ClipboardItemQuery {
            keyword: Some("beijing".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["backfill"]);
    }

    /// C07：处理后无拼音的行以 `''` 落库，回填只处理一次；
    /// 直接写路径不再制造新的 NULL 行。
    #[tokio::test]
    async fn backfill_is_idempotent_for_no_pinyin_rows() {
        let pool = memory_pool().await;

        // 新写入的纯英文行:插入即标记「已处理、无拼音」（''），不再进入回填。
        let mut en = sample_item("en");
        en.search_text = Some("english only words".to_owned());
        insert_item(&pool, &en).await.unwrap();

        // 中文行正常带拼音值。
        let mut zh = sample_item("zh");
        zh.content = "南京长江".to_owned();
        zh.search_text = Some(zh.content.clone());
        zh.content_hash = content_hash(ClipboardKind::Text, &zh.content);
        insert_item(&pool, &zh).await.unwrap();

        // 模拟升级前的存量行（pinyin 为 NULL）。
        sqlx::query("UPDATE clipboard_items SET pinyin = NULL")
            .execute(&pool)
            .await
            .unwrap();

        let first = backfill_pinyin(&pool).await.unwrap();
        assert_eq!(first, 2);
        // 关键断言：第二次启动不再重复读取 / 写入这些行。
        let second = backfill_pinyin(&pool).await.unwrap();
        assert_eq!(second, 0);

        let en_pinyin: Option<String> =
            sqlx::query_scalar("SELECT pinyin FROM clipboard_items WHERE id = 'en'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(en_pinyin.as_deref(), Some(""));

        let q = ClipboardItemQuery {
            keyword: Some("nanjing".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["zh"]);
    }

    /// C07：超过单批上限的存量行分批回填，全部完成且不重做。
    #[tokio::test]
    async fn backfill_processes_large_batches_completely() {
        let pool = memory_pool().await;

        for index in 0..501 {
            let mut item = sample_item(&format!("legacy-{index}"));
            item.search_text = Some(format!("row {index} content"));
            insert_item(&pool, &item).await.unwrap();
        }
        sqlx::query("UPDATE clipboard_items SET pinyin = NULL")
            .execute(&pool)
            .await
            .unwrap();

        let filled = backfill_pinyin(&pool).await.unwrap();
        assert_eq!(filled, 501);
        assert_eq!(backfill_pinyin(&pool).await.unwrap(), 0);
    }

    /// P04 等价性样本：拼音进 FTS 后，子串命中语义与旧 `OR pinyin LIKE %kw%`
    /// 一致（音节中间的子串也命中）；非纯字母关键词不做拼音匹配。
    #[tokio::test]
    async fn pinyin_fts_matches_substring_inside_syllables() {
        let pool = memory_pool().await;
        let mut item = sample_item("hunan");
        item.content = "湖南的橘子洲头".to_owned();
        item.search_text = Some(item.content.clone());
        item.content_hash = content_hash(ClipboardKind::Text, &item.content);
        insert_item(&pool, &item).await.unwrap();

        let mut en = sample_item("en-doc");
        en.content = "quarterly report".to_owned();
        en.search_text = Some(en.content.clone());
        en.content_hash = content_hash(ClipboardKind::Text, &en.content);
        insert_item(&pool, &en).await.unwrap();

        // 拼音子串（含音节中间子串，对应旧 LIKE %kw%）。
        for kw in ["hunan", "unan", "nan"] {
            let q = ClipboardItemQuery {
                keyword: Some(kw.to_owned()),
                ..Default::default()
            };
            assert_eq!(
                ids(&query_items(&pool, &q).await.unwrap()),
                ["hunan"],
                "keyword {kw}"
            );
        }

        // 检索列前缀命中英文正文。
        let q = ClipboardItemQuery {
            keyword: Some("report".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["en-doc"]);

        // 非纯字母关键词（含数字）不做拼音子串匹配。
        let q = ClipboardItemQuery {
            keyword: Some("2026".to_owned()),
            ..Default::default()
        };
        assert!(query_items(&pool, &q).await.unwrap().is_empty());
    }

    /// C08：元数据变化（收藏 / 置顶 / 使用计数 / 备注）不再重建 FTS 行——
    /// 一次 UPDATE 的 total_changes 增量为 1；检索列变化仍自动重建。
    #[tokio::test]
    async fn metadata_updates_skip_fts_rebuild() {
        let pool = memory_pool().await;
        let mut item = sample_item("fts");
        item.search_text = Some("alpha bravo charlie".to_owned());
        item.note = Some("first note".to_owned());
        insert_item(&pool, &item).await.unwrap();

        let fts_rowid: i64 =
            sqlx::query_scalar("SELECT rowid FROM clipboard_items WHERE id = 'fts'")
                .fetch_one(&pool)
                .await
                .unwrap();

        async fn fts_note(pool: &SqlitePool, rowid: i64) -> String {
            sqlx::query_scalar::<_, String>("SELECT note FROM clipboard_items_fts WHERE rowid = ?")
                .bind(rowid)
                .fetch_one(pool)
                .await
                .unwrap()
        }

        // 收藏切换：仅 1 次行更新，无 FTS delete+insert。
        let before: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        set_items_favorite(&pool, &["fts".to_owned()], true)
            .await
            .unwrap();
        let after: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after - before, 1);
        assert_eq!(fts_note(&pool, fts_rowid).await, "first note");

        // 使用计数自增：同样不触发 FTS 维护。
        let before: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        increment_item_use_count(&pool, "fts").await.unwrap();
        let after: i64 = sqlx::query_scalar("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(after - before, 1);

        // 备注变化（检索列）：FTS 行自动重建为新值。
        update_item_note(&pool, "fts", Some("second note"))
            .await
            .unwrap();
        assert_eq!(fts_note(&pool, fts_rowid).await, "second note");

        // 正文编辑（search_text 变化）：FTS 命中新文本。
        update_item_content(&pool, "fts", "delta echo foxtrot", None, None)
            .await
            .unwrap();
        let q = ClipboardItemQuery {
            keyword: Some("foxtrot".to_owned()),
            ..Default::default()
        };
        assert_eq!(ids(&query_items(&pool, &q).await.unwrap()), ["fts"]);
    }

    /// C06：常用排序查询不再依赖临时 B-tree 排序（索引序扫描）。
    /// 收藏手动排序带 CASE 空值沉底子句，允许临时排序（见 migration 0008 注释）。
    #[tokio::test]
    async fn sort_queries_avoid_temporary_orderby() {
        let pool = memory_pool().await;
        for index in 0..30 {
            insert_item(&pool, &sample_item(&format!("row-{index}")))
                .await
                .unwrap();
        }

        let queries = [
            ("default sort", "SELECT id FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30"),
            ("created sort", "SELECT id FROM clipboard_items ORDER BY is_pinned DESC, created_at DESC LIMIT 30"),
            ("use count sort", "SELECT id FROM clipboard_items ORDER BY is_pinned DESC, use_count DESC, created_at DESC LIMIT 30"),
        ];

        for (name, sql) in queries {
            let explain = sqlx::query_as::<_, (i64, i64, i64, String)>(sqlx::AssertSqlSafe(
                format!("EXPLAIN QUERY PLAN {sql}"),
            ))
            .fetch_all(&pool)
            .await
            .unwrap();

            let detail = explain
                .iter()
                .map(|(_, _, _, detail)| detail.as_str())
                .collect::<Vec<_>>()
                .join(" | ");
            assert!(
                !detail.contains("TEMP B-TREE"),
                "{name} still uses temporary sort: {sql} -> {detail}"
            );
        }
    }

    /// 构造固定本地时区下的锚点时间，避免依赖运行环境时区。
    fn fixed_local(ts: i64) -> DateTime<Local> {
        use chrono::FixedOffset;

        // UTC+8 固定时区：无夏令时，日历边界可静态推演。
        let offset = FixedOffset::east_opt(8 * 3600).unwrap();
        Utc.timestamp_opt(ts, 0)
            .unwrap()
            .with_timezone(&offset)
            .into()
    }

    #[test]
    fn resolve_window_today_uses_local_calendar_boundaries() {
        // 2026-10-27 15:30 UTC+8 → 窗口为本地 10-27 00:00 到 10-28 00:00（左闭右开）。
        let now = fixed_local(1_793_086_200);
        let (start, end) = resolve_stats_window(&StatsTimeRange::Today, now).unwrap();

        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-26T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-27T16:00:00+00:00");
    }

    #[test]
    fn resolve_window_week_and_month_use_calendar_anchors() {
        // 2026-10-27 是周二；本周一为 10-26。
        let now = fixed_local(1_793_086_200);
        let (start, end) = resolve_stats_window(&StatsTimeRange::ThisWeek, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-25T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-11-01T16:00:00+00:00");

        let (start, end) = resolve_stats_window(&StatsTimeRange::ThisMonth, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-09-30T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-31T16:00:00+00:00");
    }

    #[test]
    fn resolve_window_custom_validates_order_and_span() {
        let now = fixed_local(1_793_086_200);

        let (start, end) = resolve_stats_window(
            &StatsTimeRange::Custom {
                start: "2026-10-01".to_owned(),
                end: "2026-10-03".to_owned(),
            },
            now,
        )
        .unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-09-30T16:00:00+00:00");
        // end 当天整日计入：上界为 10-04 零点（本地时区）。
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-03T16:00:00+00:00");

        // 起止倒置拒绝。
        assert!(resolve_stats_window(
            &StatsTimeRange::Custom {
                start: "2026-10-03".to_owned(),
                end: "2026-10-01".to_owned(),
            },
            now,
        )
        .is_err());

        // 超过最大跨度拒绝。
        assert!(resolve_stats_window(
            &StatsTimeRange::Custom {
                start: "2000-01-01".to_owned(),
                end: "2026-10-01".to_owned(),
            },
            now,
        )
        .is_err());

        // 非法日期格式拒绝。
        assert!(resolve_stats_window(
            &StatsTimeRange::Custom {
                start: "2026/10/01".to_owned(),
                end: "2026-10-01".to_owned(),
            },
            now,
        )
        .is_err());
    }

    #[test]
    fn resolve_window_last_days_is_rolling() {
        let now = fixed_local(1_793_086_200);
        let (start, end) =
            resolve_stats_window(&StatsTimeRange::LastDays { days: 7 }, now).unwrap();

        assert_eq!(end.unwrap(), now.with_timezone(&Utc));
        assert_eq!(
            start.unwrap(),
            now.with_timezone(&Utc) - chrono::Duration::days(7)
        );
    }

    /// 使用统计窗口：近 N 天包含今天；本周 / 本月止于今天，不产生未来日期。
    #[test]
    fn resolve_usage_window_includes_today_without_future_dates() {
        // 2026-10-27 15:30 UTC+8（周二）。
        let now = fixed_local(1_793_086_200);

        let (start, end) =
            resolve_usage_window(&StatsTimeRange::LastDays { days: 7 }, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-20T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-27T16:00:00+00:00");

        let (start, end) = resolve_usage_window(&StatsTimeRange::ThisWeek, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-25T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-27T16:00:00+00:00");

        let (start, end) = resolve_usage_window(&StatsTimeRange::ThisMonth, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-09-30T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-27T16:00:00+00:00");

        let (start, end) = resolve_usage_window(&StatsTimeRange::Today, now).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-26T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-27T16:00:00+00:00");

        // 周一当天：本周窗口退化为单日。
        let monday = fixed_local(1_793_086_200 - 86400);
        let (start, end) = resolve_usage_window(&StatsTimeRange::ThisWeek, monday).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-10-25T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-26T16:00:00+00:00");

        // 月初当天：本月窗口退化为单日（2026-10-01 15:30 UTC+8）。
        let first_day = fixed_local(1_790_839_800);
        let (start, end) = resolve_usage_window(&StatsTimeRange::ThisMonth, first_day).unwrap();
        assert_eq!(start.unwrap().to_rfc3339(), "2026-09-30T16:00:00+00:00");
        assert_eq!(end.unwrap().to_rfc3339(), "2026-10-01T16:00:00+00:00");
    }

    #[tokio::test]
    async fn stats_by_type_respects_left_closed_right_open_window() {
        let pool = memory_pool().await;
        let boundary = DateTime::from_timestamp(1_795_929_800, 0).unwrap();

        let mut before = sample_item("before");
        before.created_at = boundary - chrono::Duration::seconds(1);
        before.size = Some(10);
        insert_item(&pool, &before).await.unwrap();

        let mut at_start = sample_item("at-start");
        at_start.created_at = boundary;
        at_start.size = Some(20);
        insert_item(&pool, &at_start).await.unwrap();

        let mut at_end = sample_item("at-end");
        at_end.created_at = boundary + chrono::Duration::days(1);
        at_end.size = Some(40);
        insert_item(&pool, &at_end).await.unwrap();

        let rows = stats_by_type(
            &pool,
            false,
            (Some(boundary), Some(boundary + chrono::Duration::days(1))),
        )
        .await
        .unwrap();

        // 起点计入、终点排除；空 size 按统计口径由聚合兜底为 0。
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].count, 1);
        assert_eq!(rows[0].total_size, 20);
    }

    #[tokio::test]
    async fn list_item_ids_follows_frozen_query_filters() {
        let pool = memory_pool().await;
        let mut fav = sample_item("fav");
        fav.is_favorite = true;
        insert_item(&pool, &fav).await.unwrap();
        insert_item(&pool, &sample_item("plain-1")).await.unwrap();
        let mut img = sample_item("img-1");
        img.kind = ClipboardKind::Image;
        img.content = "aaa111.png".to_owned();
        img.content_hash = content_hash(ClipboardKind::Image, &img.content);
        insert_item(&pool, &img).await.unwrap();

        // favorite=true 的冻结查询只返回收藏项，limit/offset 不生效。
        let q = ClipboardItemQuery {
            favorite: Some(true),
            limit: 1,
            offset: 0,
            ..Default::default()
        };
        assert_eq!(list_item_ids(&pool, &q).await.unwrap(), ["fav"]);

        let q = ClipboardItemQuery {
            kind: Some(ClipboardKind::Image),
            ..Default::default()
        };
        assert_eq!(list_item_ids(&pool, &q).await.unwrap(), ["img-1"]);
    }
}
