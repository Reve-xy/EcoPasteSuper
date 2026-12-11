//! 把读取到的 [`ClipboardPayload`] 转换为可入库的 [`ClipboardItem`]：
//! 编排子类型识别（[`super::detect`]）与图片落盘（[`super::storage`]）。
//!
//! 文本存储语义（按用户采集顺序在 HTML / RTF / plain 之间择一）：
//! - `content` 存**源表示**（HTML/RTF 原文、或纯文本），供前端渲染与写回；
//! - `search_text` 存**纯文本**（HTML 去标签 / RTF 用 OS 提供的 plain 文本），供 FTS 检索与纯文本粘贴；
//! - 纯文本无富文本时 `sub_kind` 走 url/email/color/path 识别。
//!
//! 图片：落盘原图 + 缩略图，`content` 存文件名 `<sha256>.png`，`content_hash` 仍走
//! [`content_hash(Image, file_name)`]，而 `file_name` 源自 PNG 字节哈希 → 去重对字节敏感。

use chrono::Utc;

use super::detect::{detect_code_language, detect_text_sub_kind};
use super::payload::{ClipboardPayload, TextPayload};
use super::secrets::contains_secret;
use super::storage::ImageStore;
use crate::core::Result;
use crate::db::formats::{ItemFormat, FORMAT_HTML, FORMAT_RTF};
use crate::db::items::content_hash;
use crate::db::models::{ClipboardItem, ClipboardKind, ClipboardSubKind, Platform};
use crate::settings::{Capture, CaptureKind, Sensitive};

/// 列表渲染用摘要的最大字符数（按 Unicode 标量计，不是字节）。
/// 超过此长度的文本会被截断，前端列表只渲染摘要，预览/写回时再读完整 `content`。
pub const SUMMARY_MAX_CHARS: usize = 256;

/// 从纯文本生成列表摘要：trim 后按 [`SUMMARY_MAX_CHARS`] 字符截断。
/// 输入空串返回 `None`。HTML/RTF 也用这个，输入是 OS 同时提供的纯文本，不解析富文本。
fn make_summary(plain: &str) -> Option<String> {
    let trimmed = plain.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(SUMMARY_MAX_CHARS).collect())
}

/// 转换中间产物：决定一条记录的核心字段，其余字段由 [`build_item`] 补齐。
struct Draft {
    kind: ClipboardKind,
    sub_kind: Option<ClipboardSubKind>,
    code_language: Option<String>,
    content: String,
    search_text: Option<String>,
    summary: Option<String>,
    file_types: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    size: Option<i64>,
}

/// files 列表入库时的 `content`：换行连接的路径串（与去重哈希、FTS 检索单一来源）。
fn files_to_content(files: &[String]) -> String {
    files.join("\n")
}

/// 文本载荷 → 草稿。优先级来自用户配置：
/// - html：`content` = HTML 源（`get_html()` 原文，前端 DOMPurify 后渲染），`sub_kind` = Html；
/// - rtf：`content` = RTF 源（`get_rich_text()` 原文），`sub_kind` = Rtf；
/// - 两者的 `search_text` 都直接用 OS 同时提供的纯文本（`get_text()`）——
///   复制富文本时剪贴板本就并存纯文本表示，无需自己解析 HTML/RTF；
/// - plain：被顺序选中时，`content` = 纯文本，`sub_kind` = url/email/color/path 识别，
///   `search_text` 与 content 同串（统一由 FTS 索引 search_text）。
///
/// 一律以 trim 后的纯文本作为「是否有可展示内容」的判据：纯文本为空就直接 `None`，
/// 不管 HTML/RTF 源是否存在（只有样式/空白节点的源对用户没意义，列表也渲染不出来）。
fn draft_from_text(text: &TextPayload, capture: &Capture, plain_only: bool) -> Option<Draft> {
    if !capture.text && !capture.html && !capture.rtf {
        return None;
    }

    let plain = text.text.as_str();
    if plain.trim().is_empty() || crate::device_transfer::is_pairing_text(plain) {
        return None;
    }

    let plain_search = Some(plain.to_owned());
    let summary = make_summary(plain);

    let html = non_empty(&text.html);
    let rtf = non_empty(&text.rtf);

    if !plain_only {
        return match primary_text_kind(capture, html.is_some(), rtf.is_some()) {
            Some(CaptureKind::Html) => html.map(|html| Draft {
                kind: ClipboardKind::Text,
                sub_kind: Some(ClipboardSubKind::Html),
                code_language: None,
                content: html.clone(),
                search_text: plain_search.clone(),
                summary: summary.clone(),
                file_types: None,
                width: None,
                height: None,
                size: Some(count_text_bytes(html)),
            }),
            Some(CaptureKind::Rtf) => rtf.map(|rtf| Draft {
                kind: ClipboardKind::Text,
                sub_kind: Some(ClipboardSubKind::Rtf),
                code_language: None,
                content: rtf.clone(),
                search_text: plain_search.clone(),
                summary: summary.clone(),
                file_types: None,
                width: None,
                height: None,
                size: Some(count_text_bytes(rtf)),
            }),
            Some(CaptureKind::Text) => Some(draft_plain_text(plain, plain_search, summary)),
            _ => None,
        };
    }

    if !capture.text {
        return None;
    }

    Some(draft_plain_text(plain, plain_search, summary))
}

/// 按采集顺序选出作为主内容的文本表示；HTML、RTF 都不存在时落到纯文本。
fn primary_text_kind(capture: &Capture, has_html: bool, has_rtf: bool) -> Option<CaptureKind> {
    capture.ordered_kinds().into_iter().find(|kind| {
        capture.is_enabled(*kind)
            && match kind {
                CaptureKind::Html => has_html,
                CaptureKind::Rtf => has_rtf,
                CaptureKind::Text => true,
                CaptureKind::Files | CaptureKind::Image => false,
            }
    })
}

/// 主内容之外还采集到的富文本表示，写回时与主内容一并写入剪贴板。
///
/// - 主内容是 HTML：附带同时采集到的 RTF 原始字节；
/// - 主内容是 RTF：附带同时采集到的 HTML 和 RTF 原始字节。`content` 里的字符串经过了有损转换，
///   不是合法 UTF-8 的 RTF 直接写回会乱码。
///
/// RTF 只在拿到原始字节时附带，避免把有损转换后的字符串当成 RTF 写回去。
/// 主内容是纯文本、开启「复制为纯文本」或用户关掉了对应采集类型时都不附带。
pub fn collect_rich_formats(
    text: &TextPayload,
    capture: &Capture,
    plain_only: bool,
    rtf_raw: Option<Vec<u8>>,
) -> Vec<ItemFormat> {
    if plain_only {
        return Vec::new();
    }

    let html = non_empty(&text.html).filter(|_| capture.html);
    let rtf = non_empty(&text.rtf).filter(|_| capture.rtf);
    // 原始字节必须与前面读到的 RTF 字符串同源：两次读取之间剪贴板可能已被别的内容改写。
    let rtf_raw = rtf_raw.filter(|raw| {
        !raw.is_empty() && rtf.is_some_and(|rtf| String::from_utf8_lossy(raw) == rtf.as_str())
    });

    let mut formats = Vec::new();
    match primary_text_kind(capture, html.is_some(), rtf.is_some()) {
        Some(CaptureKind::Html) => {
            if let Some(rtf_raw) = rtf_raw {
                formats.push(ItemFormat {
                    format: FORMAT_RTF.to_owned(),
                    data: rtf_raw,
                });
            }
        }
        Some(CaptureKind::Rtf) => {
            if let Some(html) = html {
                formats.push(ItemFormat {
                    format: FORMAT_HTML.to_owned(),
                    data: html.clone().into_bytes(),
                });
            }
            if let Some(rtf_raw) = rtf_raw {
                formats.push(ItemFormat {
                    format: FORMAT_RTF.to_owned(),
                    data: rtf_raw,
                });
            }
        }
        _ => {}
    }

    formats
}

/// 经采集设置选出的伴随格式也参与敏感判断；拒绝时整条记录都不入库。
pub fn apply_companion_secret_policy(
    item: &mut ClipboardItem,
    formats: &[ItemFormat],
    sensitive: &Sensitive,
) -> bool {
    item.is_sensitive |= formats.iter().any(|format| {
        let text = String::from_utf8_lossy(&format.data);
        text != item.content && contains_secret(&text)
    });
    !item.is_sensitive || sensitive.collect_secrets
}

/// 根据纯文本表示生成文本草稿，并执行 URL / 邮箱 / 色值 / 路径 / 代码子类型识别。
fn draft_plain_text(plain: &str, plain_search: Option<String>, summary: Option<String>) -> Draft {
    let sub_kind = detect_text_sub_kind(plain);
    let code_language = match sub_kind {
        Some(ClipboardSubKind::Code) => {
            detect_code_language(plain.trim()).map(|lang| lang.to_owned())
        }
        _ => None,
    };

    Draft {
        kind: ClipboardKind::Text,
        sub_kind,
        code_language,
        content: plain.to_owned(),
        search_text: plain_search,
        summary,
        file_types: None,
        width: None,
        height: None,
        size: Some(count_text_bytes(plain)),
    }
}

fn non_empty(value: &Option<String>) -> Option<&String> {
    value.as_ref().filter(|s| !s.trim().is_empty())
}

/// 文本 size 统一按最终入库内容的 UTF-8 字节数计算。
fn count_text_bytes(text: &str) -> i64 {
    text.len() as i64
}

/// 判断字节数是否超过 MB 设置换算出的限制；`None` 表示不限。
fn exceeds_limit(size: usize, limit: Option<u64>) -> bool {
    limit.is_some_and(|limit| size as u64 > limit)
}

/// 使用默认采集开关把载荷转换为待入库记录。
#[cfg(test)]
pub fn build_item(store: &ImageStore, payload: &ClipboardPayload) -> Result<Option<ClipboardItem>> {
    build_item_with_settings(
        store,
        payload,
        &Capture::default(),
        &Sensitive::default(),
        false,
    )
}

/// 把载荷转换为待入库记录，同时应用内容类型与隐私过滤设置。
pub fn build_item_with_settings(
    store: &ImageStore,
    payload: &ClipboardPayload,
    capture: &Capture,
    sensitive: &Sensitive,
    plain_only: bool,
) -> Result<Option<ClipboardItem>> {
    let mut is_sensitive = false;
    let draft = match payload {
        ClipboardPayload::Text(text) => {
            let Some(draft) = draft_from_text(text, capture, plain_only) else {
                return Ok(None);
            };

            is_sensitive = contains_secret(&text.text)
                || (draft.content != text.text && contains_secret(&draft.content));
            if is_sensitive && !sensitive.collect_secrets {
                return Ok(None);
            }

            Some(draft)
        }
        ClipboardPayload::Files(file_payload) => {
            if !capture.files {
                return Ok(None);
            }

            let files = &file_payload.paths;
            let content = files_to_content(files);
            if content.trim().is_empty() {
                None
            } else {
                // 记录每个路径的类型：d=directory, f=file
                let file_types: Vec<&str> = files
                    .iter()
                    .map(|p| {
                        if std::path::Path::new(p).is_dir() {
                            "d"
                        } else {
                            "f"
                        }
                    })
                    .collect();
                let file_types_str = file_types.join(",");

                // 文件名写入 search_text 供 FTS 命中；列表名由命令层从 content 路径现算，summary 保持为空。
                let basenames = files
                    .iter()
                    .map(|p| {
                        std::path::Path::new(p)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(p.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join("\n");

                Some(Draft {
                    kind: ClipboardKind::Files,
                    sub_kind: None,
                    code_language: None,
                    content,
                    search_text: Some(basenames),
                    summary: None,
                    file_types: Some(file_types_str),
                    width: None,
                    height: None,
                    size: None,
                })
            }
        }
        ClipboardPayload::Image(image) => {
            if !capture.image {
                return Ok(None);
            }
            if exceeds_limit(image.bytes.len(), capture.max_image_bytes()) {
                log::info!(
                    "clipboard image skipped because size {} exceeds limit {:?}",
                    image.bytes.len(),
                    capture.max_image_bytes()
                );
                return Ok(None);
            }

            let stored = store.store(image)?;
            Some(Draft {
                kind: ClipboardKind::Image,
                sub_kind: None,
                code_language: None,
                content: stored.file_name,
                search_text: None,
                summary: None,
                file_types: None,
                width: Some(stored.width),
                height: Some(stored.height),
                size: Some(stored.size),
            })
        }
    };

    let Some(draft) = draft else {
        return Ok(None);
    };
    if draft.kind == ClipboardKind::Text
        && exceeds_limit(draft.content.len(), capture.max_text_bytes())
    {
        log::info!(
            "clipboard text skipped because size {} exceeds limit {:?}",
            draft.content.len(),
            capture.max_text_bytes()
        );
        return Ok(None);
    }

    let now = Utc::now();
    Ok(Some(ClipboardItem {
        id: uuid::Uuid::new_v4().to_string(),
        content_hash: content_hash(draft.kind, &draft.content),
        kind: draft.kind,
        sub_kind: draft.sub_kind,
        code_language: draft.code_language,
        group_id: None,
        source_app_id: None,
        content: draft.content,
        search_text: draft.search_text,
        summary: draft.summary,
        file_types: draft.file_types,
        size: draft.size,
        width: draft.width,
        height: draft.height,
        use_count: 1,
        favorite_order: None,
        is_favorite: false,
        is_pinned: false,
        is_sensitive,
        platform: Platform::current(),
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
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::payload::ImagePayload;

    fn text_payload(text: &str, html: Option<&str>, rtf: Option<&str>) -> ClipboardPayload {
        ClipboardPayload::Text(TextPayload {
            text: text.to_owned(),
            html: html.map(str::to_owned),
            rtf: rtf.map(str::to_owned),
        })
    }

    /// build_item 需要 ImageStore；非图片用例不触图，故指向临时目录即可。
    fn store() -> (TempDir, ImageStore) {
        let dir = TempDir::new();
        let store = ImageStore::for_test(dir.path().join("resources").join("clipboard-images"));
        (dir, store)
    }

    #[test]
    fn plain_text_runs_subtype_detection() {
        let (_d, s) = store();
        let item = build_item(&s, &text_payload("https://example.com", None, None))
            .unwrap()
            .unwrap();
        assert_eq!(item.kind, ClipboardKind::Text);
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Url));
        assert_eq!(item.content, "https://example.com");
        assert_eq!(item.search_text.as_deref(), Some("https://example.com"));
        assert_eq!(item.size, Some(19));
    }

    #[test]
    fn regression_plain_text_preserves_surrounding_whitespace() {
        let (_dir, store) = store();
        let text = "\r\n\thttps://example.com  \t";
        let item = build_item(&store, &text_payload(text, None, None))
            .unwrap()
            .unwrap();

        assert_eq!(item.content, text);
        assert_eq!(item.search_text.as_deref(), Some(text));
        assert_eq!(item.summary.as_deref(), Some("https://example.com"));
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Url));
        assert_eq!(item.size, Some(text.len() as i64));
    }

    #[test]
    fn regression_rich_text_preserves_its_plain_representation() {
        let (_dir, store) = store();
        let plain = "\tHello World\r\n";
        let html = "<b>Hello</b> World";
        let payload = text_payload(plain, Some(html), None);

        let item = build_item(&store, &payload).unwrap().unwrap();
        assert_eq!(item.content, html);
        assert_eq!(item.search_text.as_deref(), Some(plain));

        let plain_item = build_item_with_settings(
            &store,
            &payload,
            &Capture::default(),
            &Sensitive::default(),
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(plain_item.content, plain);
    }

    #[test]
    fn html_keeps_source_as_content_and_plain_as_search() {
        let (_d, s) = store();
        let item = build_item(
            &s,
            &text_payload("Hello World", Some("<b>Hello</b> World"), None),
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Html));
        assert_eq!(item.content, "<b>Hello</b> World");
        // OS 提供的 plain 文本优先作为检索文本。
        assert_eq!(item.search_text.as_deref(), Some("Hello World"));
        assert_eq!(item.size, Some(18));
    }

    #[test]
    fn plain_only_stores_html_payload_as_plain_text() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("Hello World", Some("<b>Hello</b> World"), None),
            &Capture::default(),
            &Sensitive::default(),
            true,
        )
        .unwrap()
        .unwrap();

        assert_eq!(item.sub_kind, None);
        assert_eq!(item.content, "Hello World");
        assert_eq!(item.search_text.as_deref(), Some("Hello World"));
        assert_eq!(item.summary.as_deref(), Some("Hello World"));
    }

    fn rich_text(html: Option<&str>, rtf: Option<&str>) -> TextPayload {
        TextPayload {
            text: "Hello World".to_owned(),
            html: html.map(str::to_owned),
            rtf: rtf.map(str::to_owned),
        }
    }

    fn rtf_format(data: &[u8]) -> ItemFormat {
        ItemFormat {
            format: FORMAT_RTF.to_owned(),
            data: data.to_vec(),
        }
    }

    fn html_format(data: &[u8]) -> ItemFormat {
        ItemFormat {
            format: FORMAT_HTML.to_owned(),
            data: data.to_vec(),
        }
    }

    #[test]
    fn rich_formats_attach_rtf_next_to_html_primary() {
        let text = rich_text(Some("<b>Hello</b>"), Some("{\\rtf1 Hello}"));
        let raw = b"{\\rtf1 Hello}".to_vec();

        let formats = collect_rich_formats(&text, &Capture::default(), false, Some(raw.clone()));

        assert_eq!(formats, vec![rtf_format(&raw)]);
    }

    #[test]
    fn rich_formats_keep_raw_rtf_bytes_that_are_not_utf8() {
        // 含 ANSI 代码页字节的 RTF 读成字符串时是有损的，只有原始字节能原样写回。
        let bytes = b"{\\rtf1 \xd6\xd0\xce\xc4}".to_vec();
        let lossy = String::from_utf8_lossy(&bytes).into_owned();
        let text = rich_text(None, Some(&lossy));

        let formats = collect_rich_formats(&text, &Capture::default(), false, Some(bytes.clone()));

        assert_eq!(formats, vec![rtf_format(&bytes)]);
    }

    #[test]
    fn rich_formats_reject_raw_rtf_from_another_clipboard_write() {
        let text = rich_text(Some("<b>Hello</b>"), Some("{\\rtf1 Hello}"));

        let formats = collect_rich_formats(
            &text,
            &Capture::default(),
            false,
            Some(b"{\\rtf1 other}".to_vec()),
        );

        assert!(formats.is_empty());
    }

    #[test]
    fn rich_formats_attach_html_next_to_rtf_primary() {
        let text = rich_text(Some("<b>Hello</b>"), Some("{\\rtf1 Hello}"));
        // 用户把采集顺序调成 RTF 优先：RTF 是主内容，同时采集到的 HTML 一并附带。
        let capture = Capture {
            order: vec![CaptureKind::Rtf, CaptureKind::Html],
            ..Capture::default()
        };
        let raw = b"{\\rtf1 Hello}".to_vec();

        let formats = collect_rich_formats(&text, &capture, false, Some(raw.clone()));

        assert_eq!(
            formats,
            vec![html_format(b"<b>Hello</b>"), rtf_format(&raw)]
        );
    }

    #[test]
    fn rich_formats_skip_html_when_html_capture_is_off() {
        let text = rich_text(Some("<b>Hello</b>"), Some("{\\rtf1 Hello}"));
        // 关掉 HTML 采集后 RTF 成为主内容，被用户关掉的 HTML 不会再被写回。
        let capture = Capture {
            html: false,
            ..Capture::default()
        };
        let raw = b"{\\rtf1 Hello}".to_vec();

        let formats = collect_rich_formats(&text, &capture, false, Some(raw.clone()));

        assert_eq!(formats, vec![rtf_format(&raw)]);
    }

    #[test]
    fn rich_formats_respect_capture_switches_and_plain_only() {
        let text = rich_text(Some("<b>Hello</b>"), Some("{\\rtf1 Hello}"));
        let raw = b"{\\rtf1 Hello}".to_vec();

        // 关掉 RTF 采集：不附带。
        let capture = Capture {
            rtf: false,
            ..Capture::default()
        };
        assert!(collect_rich_formats(&text, &capture, false, Some(raw.clone())).is_empty());
        // 复制为纯文本：不附带。
        assert!(collect_rich_formats(&text, &Capture::default(), true, Some(raw)).is_empty());
    }

    #[test]
    fn rich_formats_stay_empty_for_plain_text_primary() {
        let text = rich_text(None, None);

        assert!(collect_rich_formats(&text, &Capture::default(), false, None).is_empty());
    }

    #[test]
    fn html_without_os_plain_is_skipped() {
        // 无 OS 纯文本时整条丢弃：列表只能渲染 summary（基于 plain 文本），
        // plain 为空意味着卡片渲染不出有效内容，不入库。
        let (_d, s) = store();
        let item = build_item(&s, &text_payload("", Some("<p>only html</p>"), None)).unwrap();
        assert!(item.is_none());
    }

    #[test]
    fn rtf_uses_os_plain_text_for_search() {
        let (_d, s) = store();
        let item = build_item(
            &s,
            &text_payload("plain repr", None, Some(r"{\rtf1 plain repr}")),
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Rtf));
        assert_eq!(item.content, r"{\rtf1 plain repr}");
        assert_eq!(item.search_text.as_deref(), Some("plain repr"));
        assert_eq!(item.size, Some(18));
    }

    #[test]
    fn text_size_uses_utf8_bytes() {
        let (_d, s) = store();
        let item = build_item(&s, &text_payload("你好", None, None))
            .unwrap()
            .unwrap();

        assert_eq!(item.size, Some(6));
    }

    #[test]
    fn text_limit_allows_equal_size_and_skips_larger_content() {
        let (_d, s) = store();
        let capture = Capture {
            max_text_mb: 1,
            ..Capture::default()
        };
        let exact = "a".repeat(1024 * 1024);
        let larger = format!("{exact}a");

        let exact_item = build_item_with_settings(
            &s,
            &text_payload(&exact, None, None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap();
        let larger_item = build_item_with_settings(
            &s,
            &text_payload(&larger, None, None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap();

        assert!(exact_item.is_some());
        assert!(larger_item.is_none());
    }

    #[test]
    fn text_limit_zero_is_unlimited() {
        let (_d, s) = store();
        let capture = Capture {
            max_text_mb: 0,
            ..Capture::default()
        };
        let text = "a".repeat(1024 * 1024 + 1);
        let item = build_item_with_settings(
            &s,
            &text_payload(&text, None, None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap();

        assert!(item.is_some());
    }

    #[test]
    fn rich_text_limit_uses_stored_source_bytes() {
        let (_d, s) = store();
        let capture = Capture {
            max_text_mb: 1,
            ..Capture::default()
        };
        let html = format!("<p>{}</p>", "a".repeat(1024 * 1024));
        let item = build_item_with_settings(
            &s,
            &text_payload("visible", Some(&html), None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap();

        assert!(item.is_none());
    }

    #[test]
    fn plain_only_limit_uses_plain_text_bytes() {
        let (_d, s) = store();
        let capture = Capture {
            max_text_mb: 1,
            ..Capture::default()
        };
        let html = format!("<p>{}</p>", "a".repeat(1024 * 1024));
        let item = build_item_with_settings(
            &s,
            &text_payload("visible", Some(&html), None),
            &capture,
            &Sensitive::default(),
            true,
        )
        .unwrap();

        assert!(item.is_some());
    }

    #[test]
    fn disabled_plain_text_yields_none() {
        let (_d, s) = store();
        let capture = Capture {
            text: false,
            ..Capture::default()
        };
        let item = build_item_with_settings(
            &s,
            &text_payload("hello", None, None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap();
        assert!(item.is_none());
    }

    #[test]
    fn disabled_html_falls_back_to_plain_text_payload() {
        let (_d, s) = store();
        let capture = Capture {
            html: false,
            ..Capture::default()
        };
        let item = build_item_with_settings(
            &s,
            &text_payload("Hello World", Some("<b>Hello</b> World"), None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, None);
        assert_eq!(item.content, "Hello World");
    }

    #[test]
    fn disabled_rtf_falls_back_to_plain_text_payload() {
        let (_d, s) = store();
        let capture = Capture {
            rtf: false,
            ..Capture::default()
        };
        let item = build_item_with_settings(
            &s,
            &text_payload("plain repr", None, Some(r"{\rtf1 plain repr}")),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, None);
        assert_eq!(item.content, "plain repr");
    }

    #[test]
    fn custom_capture_order_can_prefer_plain_text_over_html() {
        let (_d, s) = store();
        let capture = Capture {
            order: vec![
                CaptureKind::Text,
                CaptureKind::Html,
                CaptureKind::Rtf,
                CaptureKind::Image,
                CaptureKind::Files,
            ],
            ..Capture::default()
        };
        let item = build_item_with_settings(
            &s,
            &text_payload("Hello World", Some("<b>Hello</b> World"), None),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, None);
        assert_eq!(item.content, "Hello World");
    }

    #[test]
    fn disabled_html_still_allows_enabled_rtf_payload() {
        let (_d, s) = store();
        let capture = Capture {
            html: false,
            ..Capture::default()
        };
        let item = build_item_with_settings(
            &s,
            &text_payload(
                "plain repr",
                Some("<b>plain repr</b>"),
                Some(r"{\rtf1 plain repr}"),
            ),
            &capture,
            &Sensitive::default(),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(item.sub_kind, Some(ClipboardSubKind::Rtf));
        assert_eq!(item.content, r"{\rtf1 plain repr}");
        assert_eq!(item.search_text.as_deref(), Some("plain repr"));
    }

    #[test]
    fn collect_secrets_marks_token_text_sensitive() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890", None, None),
            &Capture::default(),
            &Sensitive {
                collect_secrets: true,
                redact_secrets: false,
            },
            false,
        )
        .unwrap()
        .unwrap();

        assert_eq!(item.kind, ClipboardKind::Text);
        assert_eq!(item.content, "sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890");
        assert!(item.is_sensitive);
    }

    #[test]
    fn collect_secrets_disabled_skips_token_text() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890", None, None),
            &Capture::default(),
            &Sensitive {
                collect_secrets: false,
                redact_secrets: true,
            },
            false,
        )
        .unwrap();

        assert!(item.is_none());
    }

    #[test]
    fn sensitive_primary_rich_text_follows_capture_and_privacy_settings() {
        let (_dir, store) = store();
        let secret = r#"api_key="synthetic_fixture_value_12345""#;
        let html = format!("<div {secret}>visible</div>");
        let rtf = format!(r"{{\rtf1{{\*\comment {secret}}} visible}}");
        let blocked = Sensitive {
            collect_secrets: false,
            ..Sensitive::default()
        };
        for payload in [
            text_payload("visible", Some(&html), None),
            text_payload("visible", None, Some(&rtf)),
        ] {
            assert!(build_item_with_settings(
                &store,
                &payload,
                &Capture::default(),
                &blocked,
                false
            )
            .unwrap()
            .is_none());
            let allowed = build_item_with_settings(
                &store,
                &payload,
                &Capture::default(),
                &Sensitive::default(),
                false,
            )
            .unwrap()
            .unwrap();
            assert!(allowed.is_sensitive);

            let plain =
                build_item_with_settings(&store, &payload, &Capture::default(), &blocked, true)
                    .unwrap()
                    .unwrap();
            assert_eq!(plain.content, "visible");
            assert!(!plain.is_sensitive);
        }
    }

    #[test]
    fn sensitive_rtf_companion_is_checked_only_when_its_raw_bytes_are_saved() {
        let (_dir, store) = store();
        let rtf = r#"{\rtf1{\*\comment api_key="synthetic_fixture_value_12345"} visible}"#;
        let payload = text_payload("visible", Some("<b>visible</b>"), Some(rtf));
        let capture = Capture::default();
        let blocked = Sensitive {
            collect_secrets: false,
            ..Sensitive::default()
        };
        let ClipboardPayload::Text(text) = &payload else {
            unreachable!("text fixture")
        };
        let item = build_item_with_settings(&store, &payload, &capture, &blocked, false)
            .unwrap()
            .unwrap();

        let discarded = collect_rich_formats(text, &capture, false, None);
        assert!(apply_companion_secret_policy(
            &mut item.clone(),
            &discarded,
            &blocked
        ));
        let saved = collect_rich_formats(text, &capture, false, Some(rtf.as_bytes().to_vec()));
        assert!(!apply_companion_secret_policy(
            &mut item.clone(),
            &saved,
            &blocked
        ));
        let mut accepted = item;
        assert!(apply_companion_secret_policy(
            &mut accepted,
            &saved,
            &Sensitive::default()
        ));
        assert!(accepted.is_sensitive);
    }

    #[test]
    fn redact_secrets_marks_token_text_sensitive() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890", None, None),
            &Capture::default(),
            &Sensitive {
                collect_secrets: true,
                redact_secrets: true,
            },
            false,
        )
        .unwrap()
        .unwrap();

        assert_eq!(item.kind, ClipboardKind::Text);
        assert_eq!(item.content, "sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890");
        assert!(item.is_sensitive);
    }

    #[test]
    fn default_sensitive_settings_collect_and_mark_token_text() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("sk-abcdefghijklmnopqrstuvwxyzABCDE1234567890", None, None),
            &Capture::default(),
            &Sensitive::default(),
            false,
        )
        .unwrap()
        .unwrap();

        assert!(item.is_sensitive);
    }

    #[test]
    fn sensitive_settings_keep_plain_text_unmarked() {
        let (_d, s) = store();
        let item = build_item_with_settings(
            &s,
            &text_payload("hello clipboard", None, None),
            &Capture::default(),
            &Sensitive {
                collect_secrets: true,
                redact_secrets: true,
            },
            false,
        )
        .unwrap()
        .unwrap();

        assert_eq!(item.content, "hello clipboard");
        assert!(!item.is_sensitive);
    }

    #[test]
    fn files_join_with_newline() {
        let (_d, s) = store();
        let payload =
            ClipboardPayload::Files(vec!["/a/b.txt".to_owned(), "/c/d".to_owned()].into());
        let item = build_item(&s, &payload).unwrap().unwrap();
        assert_eq!(item.kind, ClipboardKind::Files);
        assert_eq!(item.content, "/a/b.txt\n/c/d");
        assert_eq!(
            item.content_hash,
            content_hash(ClipboardKind::Files, "/a/b.txt\n/c/d")
        );
    }

    #[test]
    fn files_are_not_filtered_by_text_limit() {
        let (_d, s) = store();
        let capture = Capture {
            max_text_mb: 1,
            ..Capture::default()
        };
        let payload = ClipboardPayload::Files(vec!["/a/b.txt".to_owned()].into());
        let item =
            build_item_with_settings(&s, &payload, &capture, &Sensitive::default(), false).unwrap();

        assert!(item.is_some());
    }

    #[test]
    fn image_is_stored_and_recorded() {
        let (_d, s) = store();
        let payload = ClipboardPayload::Image(ImagePayload {
            bytes: sample_png(20, 10),
            width: 20,
            height: 10,
        });
        let item = build_item(&s, &payload).unwrap().unwrap();
        assert_eq!(item.kind, ClipboardKind::Image);
        assert!(item.content.ends_with(".png"));
        assert_eq!(item.width, Some(20));
        assert_eq!(item.height, Some(10));
        assert!(item.size.unwrap() > 0);
        assert_eq!(
            item.content_hash,
            content_hash(ClipboardKind::Image, &item.content)
        );
        // 原图确实落盘。
        assert!(s.origin_path(&item.content).exists());
    }

    #[test]
    fn disabled_image_yields_none() {
        let (_d, s) = store();
        let capture = Capture {
            image: false,
            ..Capture::default()
        };
        let payload = ClipboardPayload::Image(ImagePayload {
            bytes: sample_png(20, 10),
            width: 20,
            height: 10,
        });
        let item =
            build_item_with_settings(&s, &payload, &capture, &Sensitive::default(), false).unwrap();
        assert!(item.is_none());
    }

    #[test]
    fn image_limit_compares_encoded_bytes_in_whole_megabytes() {
        let capture = Capture {
            max_image_mb: 1,
            ..Capture::default()
        };
        let limit = capture.max_image_bytes();
        assert!(!exceeds_limit(1_048_575, limit));
        assert!(!exceeds_limit(1_048_576, limit));
        assert!(exceeds_limit(1_048_577, limit));
        assert!(!exceeds_limit(1_048_577, None));
    }

    #[test]
    fn image_limit_skips_before_writing_origin() {
        let (_d, s) = store();
        let capture = Capture {
            max_image_mb: 1,
            ..Capture::default()
        };
        let bytes = vec![1; 1024 * 1024 + 1];
        let payload = ClipboardPayload::Image(ImagePayload {
            bytes: bytes.clone(),
            width: 20,
            height: 10,
        });
        let item =
            build_item_with_settings(&s, &payload, &capture, &Sensitive::default(), false).unwrap();

        assert!(item.is_none());
        assert!(!s
            .origin_path(&format!("{}.png", blake3::hash(&bytes).to_hex()))
            .exists());
    }

    #[test]
    fn disabled_files_yields_none() {
        let (_d, s) = store();
        let capture = Capture {
            files: false,
            ..Capture::default()
        };
        let payload = ClipboardPayload::Files(vec!["/a/b.txt".to_owned()].into());
        let item =
            build_item_with_settings(&s, &payload, &capture, &Sensitive::default(), false).unwrap();
        assert!(item.is_none());
    }

    #[test]
    fn blank_text_yields_none() {
        let (_d, s) = store();
        assert!(build_item(&s, &text_payload("  \n\t", None, None))
            .unwrap()
            .is_none());
    }

    // ---- 测试辅助 ----

    fn sample_png(w: u32, h: u32) -> Vec<u8> {
        use std::io::Cursor;
        let buf = image::RgbaImage::from_pixel(w, h, image::Rgba([1, 2, 3, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("ecopaste-ingest-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
}
