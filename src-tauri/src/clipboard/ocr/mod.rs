//! 图片文字识别（OCR）：新图片入库后在后台识别文字，识别文本写入
//! `search_text`，使图片记录可被 FTS 检索并在列表卡片上展示文字摘要。
//!
//! 引擎按设置四选一（P05 / C10）：
//! - `system`：系统自带引擎（Windows.Media.Ocr / macOS Vision）——离线识别，
//!   图片不出本机，默认；
//! - `baidu`：百度智能云 OCR——图片上传云端换更高精度，需配置凭据；
//! - `zhipu`：智谱 GLM-4V-Flash——免费多模态模型，需 API Key，图片上传云端；
//! - `off`：不识别。
//!
//! 任务编排：待处理任务进有界通道（容量 20），队列里绑定引擎、记录 ID 与文件名
//! （不驻留图片字节）；单个消费者取得处理名额后才读图，任意时刻内存中至多
//! 一张待识别图片。队列满时丢弃新任务并记日志——原图保留在磁盘，后续手动
//! 识别可补。消费时二次确认设置与引擎可用性。

use std::sync::{Arc, OnceLock};

use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

use crate::db::items::update_item_search_text;
use crate::settings::OcrProvider;

#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(target_os = "windows")]
#[path = "windows.rs"]
mod system;

mod baidu;
pub use baidu::{
    clear_credentials, fetch_token, is_configured, load_credentials, save_credentials,
};

pub mod zhipu;

/// 入库 OCR 文本的最大字符数（按 Unicode 标量计），超长截断避免撑爆 FTS 索引。
const MAX_STORED_CHARS: usize = 4096;
/// 云端识别接口要求 base64 后不超过 4MB（base64 膨胀 4/3），原始字节按 3MB 收口。
const MAX_UPLOAD_BYTES: usize = 3 * 1024 * 1024;
/// 待处理队列容量（方案 §11.8）：只排 ID / 文件名，超出的任务丢弃并记日志。
const QUEUE_CAPACITY: usize = 20;

/// 当前设置下的 OCR 是否可入队。系统档依赖当前平台的离线引擎。
pub fn provider_ready(provider: OcrProvider) -> bool {
    match provider {
        OcrProvider::Off => false,
        OcrProvider::System => cfg!(any(target_os = "macos", target_os = "windows")),
        OcrProvider::Baidu => baidu::is_configured(),
        OcrProvider::Zhipu => zhipu::is_configured(),
    }
}

/// 读取当前 OCR 引擎设置；设置不可用时按 off 处理（不识别）。
pub fn current_provider(app: &AppHandle) -> OcrProvider {
    app.try_state::<crate::settings::SettingsStore>()
        .map(
            |store| match store.snapshot().clipboard.capture.ocr_provider {
                OcrProvider::Off => OcrProvider::Off,
                _ => OcrProvider::System,
            },
        )
        .unwrap_or(OcrProvider::Off)
}

/// 识别文本归一：trim 后为空返回 `None`，否则截断到入库上限。
fn normalize_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    Some(trimmed.chars().take(MAX_STORED_CHARS).collect())
}

/// 挤压 CJK 字符之间的空格：Windows OCR 的中文输出逐字带空格（`中 文 识 别`），
/// 直接入库会破坏 trigram 连续词命中（搜「识别」永远搜不到「识 别」）。
/// 中文书写本身无词间空格，删除安全；CJK 与 ASCII 之间的空格保留。
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
fn squeeze_cjk_spaces(raw: String) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());

    for (index, &ch) in chars.iter().enumerate() {
        if ch == ' ' {
            let prev = index.checked_sub(1).map(|i| chars[i]);
            let next = chars.get(index + 1).copied();
            let between_cjk = prev.is_some_and(is_cjk) && next.is_some_and(is_cjk);

            if between_cjk {
                continue;
            }
        }

        out.push(ch);
    }

    out
}

/// 是否为 CJK 统一表意文字（含扩展区），OCR 中文输出的判定范围。
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
fn is_cjk(ch: char) -> bool {
    let code = ch as u32;

    (0x3400..=0x4DBF).contains(&code)
        || (0x4E00..=0x9FFF).contains(&code)
        || (0xF900..=0xFAFF).contains(&code)
        || (0x20000..=0x2FA1F).contains(&code)
}

/// 一个待识别任务：只携带轻量标识，图片字节在取得处理名额后才读取。
struct OcrJob {
    provider: OcrProvider,
    pool: sqlx::SqlitePool,
    item_id: String,
    image_file_name: String,
}

/// 有界待处理通道；消费者 worker 首次使用时启动，随进程存活。
static OCR_QUEUE: OnceLock<tokio::sync::mpsc::Sender<OcrJob>> = OnceLock::new();

/// 取（或惰性创建）全局队列。并发的首次调用可能各自建 channel，
/// `OnceLock::set` 只会留下一个胜者；败者的 worker 因无发送端自然退出。
fn ocr_queue(app: &AppHandle) -> tokio::sync::mpsc::Sender<OcrJob> {
    if let Some(sender) = OCR_QUEUE.get() {
        return sender.clone();
    }

    let (sender, mut receiver) = tokio::sync::mpsc::channel::<OcrJob>(QUEUE_CAPACITY);
    let worker_app = app.clone();
    tauri::async_runtime::spawn(async move {
        // 单消费者：天然串行（云端免费档 QPS 约 2），内存中至多一张图。
        while let Some(job) = receiver.recv().await {
            run_ocr_job(&worker_app, job).await;
        }
    });

    match OCR_QUEUE.set(sender.clone()) {
        Ok(()) => sender,
        Err(_) => OCR_QUEUE.get().expect("sender just set").clone(),
    }
}

/// 若设置选择了可用引擎，把刚入库的图片排进有界 OCR 队列；
/// 队列满时丢弃并记日志（原图保留，不阻塞入库主流程）。
pub fn maybe_spawn_ocr(
    app: &AppHandle,
    provider: OcrProvider,
    pool: sqlx::SqlitePool,
    item_id: String,
    image_file_name: String,
) {
    if !provider_matches_job(provider, current_provider(app)) || !provider_ready(provider) {
        return;
    }

    let queue = ocr_queue(app);
    if let Err(err) = queue.try_send(OcrJob {
        provider,
        pool,
        item_id,
        image_file_name,
    }) {
        log::info!("ocr: pending queue full (capacity {QUEUE_CAPACITY}), dropped: {err}");
    }
}

/// 当前引擎不同就跳过任务，避免按新的云端设置处理旧的本机任务。
fn provider_matches_job(admitted: OcrProvider, active: OcrProvider) -> bool {
    admitted != OcrProvider::Off && admitted == active
}

/// 消费一个任务：二次确认引擎与设置 → 校验活动连接池未切换 → 读图 →
/// 按引擎识别（云端有体积上限）→ 写 `search_text`（仅当该列仍为 NULL）→
/// 通知前端。全程失败只记日志。
async fn run_ocr_job(app: &AppHandle, job: OcrJob) {
    let OcrJob {
        provider,
        pool,
        item_id,
        image_file_name,
    } = job;

    // 消费时二次确认：入队后用户可能切换了引擎或清空了凭据。
    let is_current = || provider_matches_job(provider, current_provider(app));
    if !is_current() || !provider_ready(provider) {
        return;
    }

    // 数据目录切换 / 覆盖恢复后，入队时携带的旧池不再是活动池：旧任务不回写。
    // 连接串对比可拦截目录切换；覆盖恢复不改连接串，但旧池已被 close_and_replace
    // 关闭，写入只会报错记日志，不会污染新库。
    if let Some(state) = app.try_state::<crate::db::DatabaseState>() {
        let active = state.pool().await;
        if !Arc::ptr_eq(&active.connect_options(), &pool.connect_options()) {
            log::info!("ocr: drop stale job {item_id}, database pool replaced");
            return;
        }
    }

    let Some(store) = app.try_state::<super::storage::ImageStore>() else {
        return;
    };
    let image_path = store.origin_path(&image_file_name);

    // 取得处理名额后才读图：内存中至多一张待识别图片。
    let bytes = match std::fs::read(&image_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            log::warn!("ocr: read image {image_path:?} failed: {err}");
            return;
        }
    };

    // 超过云端体积上限的图直接跳过：上传必被拒绝，不值得消耗额度与流量。
    // 系统引擎离线识别，不受该限制。
    if provider != OcrProvider::System && bytes.len() > MAX_UPLOAD_BYTES {
        log::info!(
            "ocr: skip item {item_id}, image {} bytes exceeds upload limit",
            bytes.len()
        );
        return;
    }

    if !is_current() {
        return;
    }

    let recognized = match provider {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        OcrProvider::System => {
            // WinRT / Vision 调用同步阻塞，挪出 async 线程。
            tokio::task::spawn_blocking(move || system::recognize_bytes(&bytes))
                .await
                .map_err(|err| anyhow::anyhow!("ocr worker join failed: {err}"))
                .and_then(|result| result.map(squeeze_cjk_spaces))
        }
        #[cfg(target_os = "linux")]
        OcrProvider::System => return,
        OcrProvider::Baidu => baidu::recognize_png(&bytes, is_current)
            .await
            .map_err(anyhow::Error::from),
        OcrProvider::Zhipu => zhipu::recognize_png(&bytes, is_current)
            .await
            .map_err(anyhow::Error::from),
        OcrProvider::Off => return,
    };

    let text = match recognized {
        Ok(raw) => normalize_text(&raw),
        Err(err) => {
            log::info!("ocr: recognize failed for item {item_id}: {err}");
            None
        }
    };

    let Some(text) = text else {
        return;
    };

    // 敏感内容安全边界：截图里的密钥 / token 经 OCR 变成可搜索明文前，
    // 与文本采集走同一套规则——不允许收集敏感内容时整条不写；
    // 允许收集时写入并标记 is_sensitive，列表展示据此脱敏。
    let sensitive_allowed = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|store| store.snapshot().clipboard.sensitive.collect_secrets)
        .unwrap_or(false);
    let hit_secret = super::secrets::contains_secret(&text);
    if hit_secret && !sensitive_allowed {
        log::info!("ocr: skip persisting sensitive text for item {item_id} (collect_secrets off)");
        return;
    }

    if let Err(err) = update_item_search_text(&pool, &item_id, &text, hit_secret).await {
        log::warn!("ocr: persist search_text failed for item {item_id}: {err}");
        return;
    }

    log::debug!(
        "ocr: item {item_id} recognized {} chars",
        text.chars().count()
    );

    if let Err(err) = app.emit(
        super::watcher::CLIPBOARD_UPDATED_EVENT,
        json!({ "id": item_id, "kind": "image", "deduplicated": false }),
    ) {
        log::warn!("ocr: emit clipboard updated failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_text_trims_and_caps_length() {
        assert_eq!(normalize_text("  \n "), None);
        assert_eq!(normalize_text(" hello "), Some("hello".to_owned()));

        let long = "字".repeat(MAX_STORED_CHARS + 10);
        let normalized = normalize_text(&long).unwrap();

        assert_eq!(normalized.chars().count(), MAX_STORED_CHARS);
    }

    #[test]
    fn squeeze_cjk_spaces_joins_chinese_keeps_ascii_gap() {
        assert_eq!(squeeze_cjk_spaces("中 文 识 别".to_owned()), "中文识别");
        assert_eq!(
            squeeze_cjk_spaces("中 文 Alpha-9 六 十 四".to_owned()),
            "中文 Alpha-9 六十四"
        );
        assert_eq!(squeeze_cjk_spaces("a b c".to_owned()), "a b c");
        assert_eq!(squeeze_cjk_spaces("行一\n行 二".to_owned()), "行一\n行二");
    }

    #[test]
    fn queue_capacity_matches_plan_default() {
        assert_eq!(QUEUE_CAPACITY, 20);
    }

    #[test]
    fn queued_ocr_only_runs_with_its_admitted_provider() {
        let providers = [
            OcrProvider::Off,
            OcrProvider::System,
            OcrProvider::Baidu,
            OcrProvider::Zhipu,
        ];

        for admitted in providers {
            for active in providers {
                assert_eq!(
                    provider_matches_job(admitted, active),
                    admitted != OcrProvider::Off && admitted == active,
                    "admitted={admitted:?}, active={active:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn stale_cloud_job_returns_before_using_credentials_or_uploading() {
        assert!(baidu::recognize_png(b"image", || false)
            .await
            .unwrap()
            .is_empty());
        assert!(zhipu::recognize_png(b"image", || false)
            .await
            .unwrap()
            .is_empty());
    }
}
