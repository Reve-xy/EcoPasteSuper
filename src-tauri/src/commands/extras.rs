//! E06 链接清理（纯处理逻辑，不访问网络）+ E08 演示遮挡模式（后端状态源）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::core::{AppError, Result};

/// 明确维护的跟踪参数名单（保守：未知参数一律保留）。
const TRACKING_PARAMS: [&str; 18] = [
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
    "utm_id",
    "gclid",
    "gbraid",
    "wbraid",
    "fbclid",
    "mc_cid",
    "mc_eid",
    "igshid",
    "twclid",
    "msclkid",
    "ttclid",
    "li_fat_id",
    "_hsenc",
];

/// 可能影响有效性的参数特征：出现即默认不处理（E06）。
const SIGNATURE_HINTS: [&str; 4] = ["sig", "signature", "token", "hmac"];

/// 演示遮挡状态变更事件（托盘开关与命令共用；前端 `constants/events.ts` 同步）。
pub const DEMO_MASK_EVENT: &str = "demo://mask";

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CleanLinkInput {
    pub url: String,
    /// 域名例外清单（完全匹配 host）；空 = 无例外。
    pub domain_exceptions: Vec<String>,
    /// 强制处理（忽略签名提示）。
    pub force: bool,
}

/// E06 清理结果：处理后链接 + 删除的参数 + 是否因签名参数被跳过。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CleanLinkResult {
    pub cleaned_url: String,
    pub removed_params: Vec<String>,
    pub skipped_by_signature: bool,
}

/// 清理链接跟踪参数（E06）：只移除名单内参数；存在签名 / 登录参数时默认
/// 不处理并说明。纯字符串处理，不访问目标网站。
#[tauri::command]
pub fn clean_link_params(input: CleanLinkInput) -> Result<CleanLinkResult> {
    let raw = input.url.trim();
    if raw.is_empty() {
        return Err(AppError::Clipboard("链接不能为空".to_owned()));
    }

    let (base, query, fragment) = split_url(raw);
    let Some(query) = query else {
        return Ok(CleanLinkResult {
            cleaned_url: raw.to_owned(),
            removed_params: Vec::new(),
            skipped_by_signature: false,
        });
    };

    let lower_host = base.to_lowercase();
    let host = lower_host
        .split("://")
        .nth(1)
        .unwrap_or(lower_host.as_str())
        .split('/')
        .next()
        .unwrap_or("");
    if input
        .domain_exceptions
        .iter()
        .any(|domain| host.eq_ignore_ascii_case(domain.trim()))
    {
        return Ok(CleanLinkResult {
            cleaned_url: raw.to_owned(),
            removed_params: Vec::new(),
            skipped_by_signature: false,
        });
    }

    if !input.force {
        let has_signature = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .any(|pair| {
                let key = pair.split('=').next().unwrap_or("").to_lowercase();
                SIGNATURE_HINTS.iter().any(|hint| key.contains(hint))
            });
        if has_signature {
            return Ok(CleanLinkResult {
                cleaned_url: raw.to_owned(),
                removed_params: Vec::new(),
                skipped_by_signature: true,
            });
        }
    }

    let mut kept: Vec<&str> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let key = pair.split('=').next().unwrap_or("").to_lowercase();
        if TRACKING_PARAMS.contains(&key.as_str()) {
            removed.push(key);
        } else {
            kept.push(pair);
        }
    }

    let mut cleaned = base;
    if !kept.is_empty() {
        cleaned.push('?');
        cleaned.push_str(&kept.join("&"));
    }
    if let Some(fragment) = fragment {
        cleaned.push('#');
        cleaned.push_str(&fragment);
    }

    Ok(CleanLinkResult {
        cleaned_url: cleaned,
        removed_params: removed,
        skipped_by_signature: false,
    })
}

fn split_url(raw: &str) -> (String, Option<String>, Option<String>) {
    let (before_fragment, fragment) = match raw.split_once('#') {
        Some((head, tail)) => (head, Some(tail.to_owned())),
        None => (raw, None),
    };

    match before_fragment.split_once('?') {
        Some((base, query)) => (base.to_owned(), Some(query.to_owned()), fragment),
        None => (before_fragment.to_owned(), None, fragment),
    }
}

// ---------------------------------------------------------------------------
// E08 演示遮挡模式
// ---------------------------------------------------------------------------

/// 演示遮挡状态（E08）：窗口重建时前端读取，避免新窗口先显示原文再收到事件。
#[derive(Debug, Default)]
pub struct DemoMaskState(Arc<AtomicBool>);

impl DemoMaskState {
    pub fn enabled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn set(&self, enabled: bool) {
        self.0.store(enabled, Ordering::Relaxed);
    }
}

/// 读取演示遮挡模式状态。
#[tauri::command]
pub fn get_demo_mask_state(state: State<'_, DemoMaskState>) -> Result<bool> {
    Ok(state.enabled())
}

/// 进入 / 退出演示遮挡模式（E08）。前端窗口各自监听 `demo://mask` 事件同步。
#[tauri::command]
pub fn set_demo_mask_state(
    app: tauri::AppHandle,
    state: State<'_, DemoMaskState>,
    enabled: bool,
) -> Result<()> {
    apply_demo_mask(&app, &state, enabled)
}

/// 切换演示遮挡状态（托盘菜单入口）：返回切换后的状态并广播事件。
pub fn toggle_demo_mask(app: &tauri::AppHandle, state: &DemoMaskState) -> bool {
    let next = !state.enabled();
    if let Err(err) = apply_demo_mask(app, state, next) {
        log::warn!("toggle demo mask failed: {err}");
    }
    next
}

/// 写入状态并广播事件（命令与托盘开关共用路径）。
fn apply_demo_mask(app: &tauri::AppHandle, state: &DemoMaskState, enabled: bool) -> Result<()> {
    state.set(enabled);

    use tauri::Emitter;
    if let Err(err) = app.emit(DEMO_MASK_EVENT, enabled) {
        log::warn!("emit demo mask state failed: {err}");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_known_tracking_params_and_keeps_rest() {
        let result = clean_link_params(CleanLinkInput {
            url: "https://example.com/page?utm_source=x&id=42&keep=1#frag".to_owned(),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(
            result.cleaned_url,
            "https://example.com/page?id=42&keep=1#frag"
        );
        assert_eq!(result.removed_params, ["utm_source"]);
        assert!(!result.skipped_by_signature);
    }

    #[test]
    fn signature_params_block_processing_by_default() {
        let result = clean_link_params(CleanLinkInput {
            url: "https://cdn.example.com/file?sig=abc&gclid=x".to_owned(),
            ..Default::default()
        })
        .unwrap();

        assert!(result.skipped_by_signature);
        assert_eq!(result.removed_params.len(), 0);
        assert_eq!(
            result.cleaned_url,
            "https://cdn.example.com/file?sig=abc&gclid=x"
        );
    }

    #[test]
    fn domain_exception_skips_cleaning() {
        let result = clean_link_params(CleanLinkInput {
            url: "https://trusted.com/p?utm_source=x".to_owned(),
            domain_exceptions: vec!["trusted.com".to_owned()],
            ..Default::default()
        })
        .unwrap();

        assert_eq!(result.removed_params.len(), 0);
    }

    #[test]
    fn url_without_query_returns_unchanged() {
        let result = clean_link_params(CleanLinkInput {
            url: "https://example.com/page".to_owned(),
            ..Default::default()
        })
        .unwrap();

        assert_eq!(result.cleaned_url, "https://example.com/page");
    }
}
