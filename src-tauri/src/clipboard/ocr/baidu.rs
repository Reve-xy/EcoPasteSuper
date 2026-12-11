//! 百度智能云文字识别（OCR）客户端：access_token 缓存 + 通用文字识别（标准版）。
//!
//! 凭据（API Key / Secret Key）存 OS 凭据管理器，与 S3 备份凭据同一存储模式。
//! 识别走云端——图片会上传到百度服务器，该代价已在设置文案中向用户明示。
//! 免费额度：个人认证 1000 次/月（标准版）；未开通按量付费时并发约 2 QPS，
//! 识别调用由上层全局串行闸门约束，本模块内对 QPS 超限（code 18）做一次退避重试。

use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::{AppError, Result};

/// OS 凭据管理器里的服务名；一个条目存凭据 JSON。
const KEYRING_SERVICE: &str = "EcoPasteSuper.BaiduOcr";
const KEYRING_ACCOUNT: &str = "default";

const TOKEN_URL: &str = "https://aip.baidubce.com/oauth/2.0/token";
const GENERAL_BASIC_URL: &str = "https://aip.baidubce.com/rest/2.0/ocr/v1/general_basic";

/// token 提前刷新余量：距过期不足 10 分钟时直接重新获取。
const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(600);
/// QPS 超限（code 18）后的退避等待。
const QPS_RETRY_DELAY: Duration = Duration::from_millis(700);
/// 请求超时。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// 百度 OCR 凭据。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BaiduOcrCredentials {
    pub api_key: String,
    pub secret_key: String,
}

/// 缓存的 access_token（百度侧默认有效期 30 天）。
struct CachedToken {
    token: String,
    expires_at: Instant,
}

static TOKEN_CACHE: tokio::sync::Mutex<Option<CachedToken>> = tokio::sync::Mutex::const_new(None);

/// 读取凭据；凭据管理器不可用或未配置时返回默认值（空串）。
pub fn load_credentials() -> BaiduOcrCredentials {
    let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT) else {
        return BaiduOcrCredentials::default();
    };

    match entry.get_password() {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(_) => BaiduOcrCredentials::default(),
    }
}

/// 是否已配置可用凭据（两把 Key 都非空）。
pub fn is_configured() -> bool {
    let credentials = load_credentials();

    !credentials.api_key.trim().is_empty() && !credentials.secret_key.trim().is_empty()
}

/// 写入凭据；空串字段保留旧值（与 S3 配置的合并语义一致），两者仍空则报错。
pub fn save_credentials(api_key: &str, secret_key: &str) -> Result<()> {
    let mut current = load_credentials();

    if !api_key.trim().is_empty() {
        current.api_key = api_key.trim().to_owned();
    }
    if !secret_key.trim().is_empty() {
        current.secret_key = secret_key.trim().to_owned();
    }

    if current.api_key.is_empty() || current.secret_key.is_empty() {
        return Err(AppError::Clipboard(
            "API Key 与 Secret Key 不能为空".to_owned(),
        ));
    }

    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| AppError::Other(anyhow::anyhow!("credential entry: {err}")))?;
    let json =
        serde_json::to_string(&current).map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    entry
        .set_password(&json)
        .map_err(|err| AppError::Other(anyhow::anyhow!("save credentials: {err}")))?;

    // 凭据变更后旧 token 不再可信，立即失效。
    invalidate_token_cache();
    Ok(())
}

/// 清空凭据（断开百度 OCR）。
pub fn clear_credentials() -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| AppError::Other(anyhow::anyhow!("credential entry: {err}")))?;

    match entry.delete_credential() {
        Ok(()) => {}
        Err(keyring::Error::NoEntry) => {}
        Err(err) => {
            return Err(AppError::Other(anyhow::anyhow!("clear credentials: {err}")));
        }
    }

    invalidate_token_cache();
    Ok(())
}

fn invalidate_token_cache() {
    if let Ok(mut cache) = TOKEN_CACHE.try_lock() {
        *cache = None;
    }
}

/// 用已存凭据换取 access_token（带缓存）；未配置凭据时返回错误。
async fn get_access_token() -> Result<String> {
    let mut cache = TOKEN_CACHE.lock().await;

    if let Some(cached) = cache.as_ref() {
        if Instant::now() < cached.expires_at {
            return Ok(cached.token.clone());
        }
    }

    let credentials = load_credentials();
    if credentials.api_key.is_empty() || credentials.secret_key.is_empty() {
        return Err(AppError::Clipboard(
            "尚未配置百度 OCR 的 API Key / Secret Key".to_owned(),
        ));
    }

    let (token, ttl) = fetch_token(&credentials.api_key, &credentials.secret_key).await?;

    *cache = Some(CachedToken {
        expires_at: Instant::now() + ttl.saturating_sub(TOKEN_REFRESH_MARGIN),
        token: token.clone(),
    });

    Ok(token)
}

/// 拉取 access_token；成功返回 token 与有效期（秒）。
pub async fn fetch_token(api_key: &str, secret_key: &str) -> Result<(String, Duration)> {
    let client = build_client()?;
    let response = client
        .get(TOKEN_URL)
        .query(&[
            ("grant_type", "client_credentials"),
            ("client_id", api_key),
            ("client_secret", secret_key),
        ])
        .send()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("请求百度 token 接口失败: {err}")))?;

    let body = response
        .text()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("读取百度 token 响应失败: {err}")))?;
    let (token, expires_in) = parse_token_response(&body)?;

    Ok((token, Duration::from_secs(expires_in)))
}

/// 识别 PNG 字节中的文字，各行以 `\n` 连接；无文字返回空串。
/// token 失效自动刷新重试一次；QPS 超限退避重试一次。引擎切换后取消发送。
pub async fn recognize_png(bytes: &[u8], is_current: impl Fn() -> bool) -> Result<String> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);

    for attempt in 0..2 {
        if !is_current() {
            return Ok(String::new());
        }

        let token = get_access_token().await?;
        let client = build_client()?;
        if !is_current() {
            return Ok(String::new());
        }

        let response = client
            .post(GENERAL_BASIC_URL)
            .query(&[("access_token", token.as_str())])
            .form(&[("image", encoded.as_str())])
            .send()
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("请求百度识别接口失败: {err}")))?;

        let body = response
            .text()
            .await
            .map_err(|err| AppError::Other(anyhow::anyhow!("读取百度识别响应失败: {err}")))?;

        match parse_ocr_response(&body) {
            Ok(text) => return Ok(text),
            Err(OcrApiError::QpsExceeded) if attempt == 0 => {
                tokio::time::sleep(QPS_RETRY_DELAY).await;
            }
            Err(OcrApiError::TokenInvalid) if attempt == 0 => {
                invalidate_token_cache();
            }
            Err(other) => return Err(other.into()),
        }
    }

    Err(AppError::Clipboard(
        "百度识别请求未成功，请稍后重试".to_owned(),
    ))
}

/// 识别接口的错误分类：决定是否值得重试。
#[derive(Debug)]
enum OcrApiError {
    /// code 18：QPS 超限，退避后可重试。
    QpsExceeded,
    /// code 110/111：token 无效或过期，刷新后可重试。
    TokenInvalid,
    /// 其余错误（额度用尽、参数错误等），直接返回给用户。
    Fatal(AppError),
}

impl From<OcrApiError> for AppError {
    fn from(err: OcrApiError) -> Self {
        match err {
            OcrApiError::QpsExceeded => AppError::Clipboard("百度识别请求过于频繁".to_owned()),
            OcrApiError::TokenInvalid => AppError::Clipboard("百度访问令牌失效".to_owned()),
            OcrApiError::Fatal(err) => err,
        }
    }
}

fn build_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|err| AppError::Other(anyhow::anyhow!("创建 HTTP 客户端失败: {err}")))
}

/// 解析 token 接口响应：成功取 `access_token` / `expires_in`，失败取百度错误描述。
fn parse_token_response(body: &str) -> Result<(String, u64)> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| AppError::Other(anyhow::anyhow!("解析百度响应失败: {err}")))?;

    if let Some(error) = value.get("error").and_then(Value::as_str) {
        let description = value
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or_default();

        return Err(AppError::Clipboard(format!(
            "百度鉴权失败（{error}）：{description}"
        )));
    }

    let token = value
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::Clipboard("百度响应缺少 access_token".to_owned()))?;
    let expires_in = value
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(2592000);

    Ok((token.to_owned(), expires_in))
}

/// 解析识别接口响应：成功把 `words_result[].words` 按行连接；
/// 失败按 error_code 分类（18 = QPS，110/111 = token，其余直出 error_msg）。
fn parse_ocr_response(body: &str) -> std::result::Result<String, OcrApiError> {
    let value: Value = serde_json::from_str(body).map_err(|err| {
        OcrApiError::Fatal(AppError::Other(anyhow::anyhow!("解析百度响应失败: {err}")))
    })?;

    if let Some(code) = value.get("error_code").and_then(Value::as_i64) {
        let message = value
            .get("error_msg")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");

        return Err(match code {
            18 => OcrApiError::QpsExceeded,
            110 | 111 => OcrApiError::TokenInvalid,
            17 => OcrApiError::Fatal(AppError::Clipboard(format!(
                "百度 OCR 今日免费额度已用完（{message}）"
            ))),
            other => OcrApiError::Fatal(AppError::Clipboard(format!(
                "百度 OCR 失败（{other}）：{message}"
            ))),
        });
    }

    let Some(words) = value.get("words_result").and_then(Value::as_array) else {
        return Err(OcrApiError::Fatal(AppError::Clipboard(
            "百度响应缺少识别结果".to_owned(),
        )));
    };

    let lines: Vec<String> = words
        .iter()
        .filter_map(|item| item.get("words").and_then(Value::as_str).map(str::to_owned))
        .collect();

    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_token_success_response() {
        let body = r#"{"access_token":"abc","expires_in":2592000}"#;
        let (token, ttl) = parse_token_response(body).unwrap();

        assert_eq!(token, "abc");
        assert_eq!(ttl, 2_592_000);
    }

    #[test]
    fn parses_token_error_response() {
        let body = r#"{"error":"invalid_client","error_description":"unknown client id"}"#;
        let err = parse_token_response(body).unwrap_err();

        assert!(err.to_string().contains("invalid_client"));
    }

    #[test]
    fn parses_ocr_words_lines() {
        let body = r#"{"log_id":1,"words_result_num":2,"words_result":[{"words":"HELLO"},{"words":"WORLD 42"}]}"#;

        assert_eq!(parse_ocr_response(body).unwrap(), "HELLO\nWORLD 42");
    }

    #[test]
    fn parses_ocr_error_codes() {
        let qps = parse_ocr_response(
            r#"{"error_code":18,"error_msg":"Open api qps request limit reached"}"#,
        )
        .unwrap_err();
        assert!(matches!(qps, OcrApiError::QpsExceeded));

        let token = parse_ocr_response(r#"{"error_code":111,"error_msg":"Access token invalid"}"#)
            .unwrap_err();
        assert!(matches!(token, OcrApiError::TokenInvalid));

        let OcrApiError::Fatal(quota) = parse_ocr_response(
            r#"{"error_code":17,"error_msg":"Open api daily request limit reached"}"#,
        )
        .unwrap_err() else {
            panic!("expected fatal quota error");
        };
        assert!(quota.to_string().contains("免费额度"));
    }

    #[test]
    fn empty_words_result_yields_empty_text() {
        let body = r#"{"log_id":1,"words_result_num":0,"words_result":[]}"#;

        assert_eq!(parse_ocr_response(body).unwrap(), "");
    }
}
