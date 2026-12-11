//! P01 性能基线 harness（方案 §6 P01）：仅覆盖 **SQL 层** 耗时。
//! IPC、命令组装、首批渲染、图片加载与桌面端到端响应需在参考机上另行测量，
//! 本模块不冒充桌面基线。运行方式（默认 `#[ignore]`，不进常规测试）：
//!
//! ```text
//! cargo test --lib p01_sql_baseline -- --ignored --nocapture
//! ```
//!
//! 数据构成：混合中英文（含多音字）、每第 10 条长文本（约 2000 字符）、
//! 图片 / 文件类型记录、时间戳分布在一年内、use_count 1-50、约 5% 收藏、
//! 2% 置顶。介质：内存 SQLite（单连接，与仓储层单测一致）；磁盘库数值需
//! 在参考机上复测。

#[cfg(test)]
mod p01_baseline {
    use crate::db::items::{content_hash, insert_item};
    use crate::db::models::{ClipboardItem, ClipboardKind, ClipboardSubKind, Platform};
    use crate::db::test_support::memory_pool;
    use chrono::DateTime;
    use sqlx::SqlitePool;
    use std::time::Instant;

    const WARMUP: usize = 5;
    const SAMPLES: usize = 30;

    /// 简易确定性伪随机（LCG）：合成数据可复现。
    struct Lcg(u64);

    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 16
        }

        fn next_i64(&mut self, bound: i64) -> i64 {
            (self.next_u64() % bound as u64) as i64
        }
    }

    const ZH_SENTENCES: [&str; 8] = [
        "会议纪要：南京长江大桥项目进入收尾阶段",
        "重庆火锅底料配方与采购清单",
        "银行利率调整通知，请查收附件",
        "成长型思维在团队管理中的实践",
        "上海的天气最近多雨，出行带伞",
        "西安兵马俑一日游行程安排",
        "广州早茶推荐：虾饺、凤爪、肠粉",
        "深圳前海自贸区注册流程说明",
    ];

    const EN_WORDS: [&str; 8] = [
        "quarterly report attachment",
        "deploy checklist review",
        "invoice number pending",
        "meeting notes summary",
        "release candidate build",
        "database migration plan",
        "design review feedback",
        "oncall rotation schedule",
    ];

    fn synthetic_item(index: usize, rand: &mut Lcg) -> ClipboardItem {
        let base = DateTime::from_timestamp(1_730_000_000, 0).unwrap();
        let created = base + chrono::Duration::seconds(rand.next_i64(365 * 86_400));
        let updated = created + chrono::Duration::seconds(rand.next_i64(86_400));

        let long = index.is_multiple_of(10);
        let is_image = index % 7 == 3;
        let is_files = !is_image && index % 11 == 5;

        let (kind, content): (ClipboardKind, String) = if is_image {
            (
                ClipboardKind::Image,
                format!("img{:012x}.png", rand.next_u64()),
            )
        } else if is_files {
            (
                ClipboardKind::Files,
                format!("C:\\data\\report-{index}\\summary.pdf"),
            )
        } else if long {
            (
                ClipboardKind::Text,
                format!(
                    "{} {}",
                    ZH_SENTENCES[index % 8],
                    "附录数据段落重复填充。".repeat(90)
                ),
            )
        } else if index.is_multiple_of(2) {
            (
                ClipboardKind::Text,
                format!("{} #{}", ZH_SENTENCES[index % 8], index),
            )
        } else {
            (
                ClipboardKind::Text,
                format!("{} #{}", EN_WORDS[index % 8], index),
            )
        };

        let search_text = match kind {
            ClipboardKind::Image => None,
            _ => Some(content.clone()),
        };

        ClipboardItem {
            id: format!("bench-{index:07}"),
            kind,
            sub_kind: if index.is_multiple_of(13) {
                Some(ClipboardSubKind::Code)
            } else {
                None
            },
            code_language: None,
            group_id: None,
            source_app_id: None,
            content_hash: content_hash(kind, &content),
            content,
            search_text,
            summary: None,
            file_types: None,
            size: Some((rand.next_u64() % 20_000) as i64),
            width: None,
            height: None,
            use_count: 1 + rand.next_i64(50),
            favorite_order: None,
            is_favorite: index.is_multiple_of(20),
            is_pinned: index.is_multiple_of(50),
            is_sensitive: false,
            platform: Platform::Windows,
            note: if index.is_multiple_of(9) {
                Some("备注".to_owned())
            } else {
                None
            },
            created_at: created,
            updated_at: updated,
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

    async fn seed(pool: &SqlitePool, count: usize) {
        let mut rand = Lcg(0x5EED_2026_1027);
        for index in 0..count {
            insert_item(pool, &synthetic_item(index, &mut rand))
                .await
                .unwrap();
        }
    }

    /// 常规计时：预热 WARMUP 次后采样 SAMPLES 次，返回 (P50, P95) 毫秒。
    async fn measure(pool: &SqlitePool, sql: &str) -> (f64, f64) {
        for _ in 0..WARMUP {
            sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
                .fetch_all(pool)
                .await
                .unwrap();
        }

        let mut samples = Vec::with_capacity(SAMPLES);
        for _ in 0..SAMPLES {
            let start = Instant::now();
            sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
                .fetch_all(pool)
                .await
                .unwrap();
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());

        let p50 = samples[SAMPLES / 2];
        let p95 = samples[(SAMPLES * 95 / 100).min(SAMPLES - 1)];
        (p50, p95)
    }

    fn print_row(name: &str, (p50, p95): (f64, f64)) {
        println!("| {name} | {p50:.3} | {p95:.3} |");
    }

    fn explain(pool_name: &str, detail: &str) {
        println!("  plan[{pool_name}]: {detail}");
    }

    #[tokio::test]
    #[ignore = "P01 基准：数据构造耗时较长，按需手动运行"]
    async fn p01_sql_baseline() {
        println!("# P01 SQL 基线（内存 SQLite / 单连接 / sqlx 0.9）");
        println!();
        println!("环境说明：内存数据库热缓存；数值仅代表 SQL 层，不代表 IPC / 渲染 / 桌面端到端。");
        println!();

        for count in [10_000, 50_000, 100_000] {
            let pool = memory_pool().await;
            let start = Instant::now();
            seed(&pool, count).await;
            println!(
                "## {count} 条（构造耗时 {:.1}s）",
                start.elapsed().as_secs_f64()
            );
            println!();
            println!("| 场景 | P50 (ms) | P95 (ms) |");
            println!("| --- | --- | --- |");

            let deep_offset = count.saturating_sub(1_000);

            print_row(
                "默认排序首屏 30 条",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                &format!("默认排序深分页 OFFSET {deep_offset}"),
                measure(
                    &pool,
                    &format!("SELECT id, summary FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30 OFFSET {deep_offset}"),
                )
                .await,
            );
            print_row(
                "创建时间排序首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items ORDER BY is_pinned DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                "使用频率排序首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items ORDER BY is_pinned DESC, use_count DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                "FTS 中文 3 字（会议纪）首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items WHERE rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '\"会议纪\"*') ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                "LIKE 中文 2 字（南京）首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items WHERE (search_text LIKE '%南京%' ESCAPE '\\' OR note LIKE '%南京%' ESCAPE '\\') ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                "拼音英文（nanjing）首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items WHERE (rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '({search_text note} : \"nanjing\"* OR {pinyin} : \"nanjing\")')) ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
                )
                .await,
            );
            print_row(
                "英文关键词（report）首屏",
                measure(
                    &pool,
                    "SELECT id, summary FROM clipboard_items WHERE (rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '\"report\"*') OR pinyin LIKE '%report%') ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30",
                )
                .await,
            );

            // 计数场景（P04 关注项）
            print_row(
                "FTS 计数（会议纪）",
                measure(
                    &pool,
                    "SELECT COUNT(*) FROM clipboard_items WHERE rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '\"会议纪\"*')",
                )
                .await,
            );
            print_row(
                "拼音计数（nanjing）",
                measure(
                    &pool,
                    "SELECT COUNT(*) FROM clipboard_items WHERE (rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '({search_text note} : \"nanjing\"* OR {pinyin} : \"nanjing\")'))",
                )
                .await,
            );

            // 执行计划证据：默认排序不再临时排序；拼音 OR 是否全表扫描。
            let default_plan: Vec<(i64, i64, i64, String)> =
                sqlx::query_as("EXPLAIN QUERY PLAN SELECT id FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            for (_, _, _, detail) in &default_plan {
                explain("default-sort", detail);
            }

            let pinyin_plan: Vec<(i64, i64, i64, String)> =
                sqlx::query_as("EXPLAIN QUERY PLAN SELECT id FROM clipboard_items WHERE (rowid IN (SELECT rowid FROM clipboard_items_fts WHERE clipboard_items_fts MATCH '({search_text note} : \"nanjing\"* OR {pinyin} : \"nanjing\")')) LIMIT 30")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
            for (_, _, _, detail) in &pinyin_plan {
                explain("pinyin-or", detail);
            }

            println!();
            pool.close().await;
        }
    }

    /// P02 前后对照：同一环境、同一数据下「无排序索引（0008 前）」与
    /// 「有排序索引（0008 后）」的默认排序首屏耗时，并断言两者的首屏
    /// 结果与顺序完全一致（索引只消除临时排序，不改变语义）。
    #[tokio::test]
    #[ignore = "P02 对照基准：数据构造耗时较长，按需手动运行"]
    async fn p02_sort_index_before_after() {
        let pool = memory_pool().await;
        let start = Instant::now();
        seed(&pool, 50_000).await;
        println!(
            "# P02 排序索引前后对照（50,000 条 / 内存 SQLite）构造 {:.1}s",
            start.elapsed().as_secs_f64()
        );
        println!();

        let sql = "SELECT id FROM clipboard_items ORDER BY is_pinned DESC, updated_at DESC, created_at DESC LIMIT 30";

        let with_index = measure(&pool, sql).await;
        let ids_with_index: Vec<String> = sqlx::query_scalar(sql).fetch_all(&pool).await.unwrap();

        for index in [
            "idx_clipboard_items_sort_updated",
            "idx_clipboard_items_sort_created",
            "idx_clipboard_items_sort_use_count",
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DROP INDEX {index}")))
                .execute(&pool)
                .await
                .unwrap();
        }

        let without_index = measure(&pool, sql).await;
        let ids_without_index: Vec<String> =
            sqlx::query_scalar(sql).fetch_all(&pool).await.unwrap();

        println!("| 条件 | P50 (ms) | P95 (ms) |");
        println!("| --- | --- | --- |");
        print_row("无排序索引（0008 前）", without_index);
        print_row("有排序索引（0008 后）", with_index);

        // 索引不改变结果与顺序。
        assert_eq!(ids_with_index, ids_without_index);
        println!("首屏 30 条结果与顺序：一致 ✓");
    }
}
