//! 智谱云端 OCR：GLM-4V-Flash（开放平台免费多模态模型）。
//!
//! 与百度同属「云端档」：图片以 base64 上传智谱服务器换识别精度；
//! API Key 存 OS 凭据管理器，回显只报已配置状态。GLM-4V-Flash 完全免费
//!（有限速档），对个人剪贴板量级足够；计费或限速策略以开放平台为准。

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::core::{AppError, Result};

const KEYRING_SERVICE: &str = "EcoPasteSuper.ZhipuOcr";
const KEYRING_ACCOUNT: &str = "default";

/// 智谱开放平台 OpenAI 兼容端点。
const API_URL: &str = "https://open.bigmodel.cn/api/paas/v4/chat/completions";
/// 免费档视觉模型。
const MODEL: &str = "glm-4v-flash";

/// 识别提示词：只要文字本身，按行输出。
const OCR_PROMPT: &str = "识别图片中的所有文字，按原始行序逐行输出，只输出文字本身，不要解释。";

/// 智谱 OCR 凭据：单 API Key。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZhipuOcrCredentials {
    pub api_key: String,
}

/// 读取已存凭据；未配置时返回空串。
pub fn load_credentials() -> ZhipuOcrCredentials {
    let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT) else {
        return ZhipuOcrCredentials {
            api_key: String::new(),
        };
    };

    match entry.get_password() {
        Ok(json) => serde_json::from_str(&json).unwrap_or_default(),
        Err(_) => ZhipuOcrCredentials {
            api_key: String::new(),
        },
    }
}

/// 凭据是否已配置（云端档可用的前提）。
pub fn is_configured() -> bool {
    !load_credentials().api_key.trim().is_empty()
}

/// 保存凭据（整份覆盖）；空串视为清空。
pub fn save_credentials(api_key: &str) -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| AppError::Other(anyhow::anyhow!("credential entry: {err}")))?;

    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return clear_credentials();
    }

    let json = serde_json::to_string(&ZhipuOcrCredentials {
        api_key: trimmed.to_owned(),
    })
    .map_err(|err| AppError::Other(anyhow::anyhow!("{err}")))?;

    entry
        .set_password(&json)
        .map_err(|err| AppError::Other(anyhow::anyhow!("save credentials: {err}")))?;
    Ok(())
}

/// 清空凭据（断开智谱识别）。
pub fn clear_credentials() -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|err| AppError::Other(anyhow::anyhow!("credential entry: {err}")))?;

    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(AppError::Other(anyhow::anyhow!("clear credentials: {err}"))),
    }
}

/// 识别 PNG 字节中的文字，各行以 `\n` 连接；无文字返回空串。
/// 发送前再次检查引擎是否仍启用，限速或网络错误直接返回。
pub async fn recognize_png(bytes: &[u8], is_current: impl Fn() -> bool) -> Result<String> {
    if !is_current() {
        return Ok(String::new());
    }

    let credentials = load_credentials();
    if credentials.api_key.is_empty() {
        return Err(AppError::Clipboard("智谱 API Key 未配置".to_owned()));
    }

    let data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    );
    if !is_current() {
        return Ok(String::new());
    }

    let content = chat(&credentials.api_key, &data_url).await?;

    Ok(content.trim().to_owned())
}

/// 连接测试：用纯文本消息打一次同模型，验证 Key 可用（不打图，响应更小）。
pub async fn test_connection(api_key: &str) -> Result<()> {
    let key = if api_key.trim().is_empty() {
        return Err(AppError::Clipboard("请先填写 API Key".to_owned()));
    } else {
        api_key.trim().to_owned()
    };

    let client = reqwest::Client::new();
    let response = client
        .post(API_URL)
        .bearer_auth(&key)
        .json(&json!({
            "model": MODEL,
            "messages": [{
                "role": "user",
                "content": [{ "type": "text", "text": "ping" }],
            }],
        }))
        .send()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("网络请求失败：{err}")))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();

        return Err(AppError::Clipboard(format!(
            "智谱连接失败（HTTP {status}）：{}",
            body.chars().take(160).collect::<String>()
        )));
    }

    Ok(())
}

/// 调 chat completions 并提取首个回复文本。
async fn chat(api_key: &str, image_data_url: &str) -> Result<String> {
    let client = reqwest::Client::new();
    let response = client
        .post(API_URL)
        .bearer_auth(api_key)
        .json(&json!({
            "model": MODEL,
            "messages": [{
                "role": "user",
                "content": [
                    { "type": "image_url", "image_url": { "url": image_data_url } },
                    { "type": "text", "text": OCR_PROMPT },
                ],
            }],
        }))
        .send()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("网络请求失败：{err}")))?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|err| AppError::Other(anyhow::anyhow!("读取响应失败：{err}")))?;

    if !status.is_success() {
        return Err(AppError::Clipboard(format!(
            "智谱识别失败（HTTP {status}）：{}",
            body.chars().take(160).collect::<String>()
        )));
    }

    let payload: serde_json::Value = serde_json::from_str(&body)
        .map_err(|err| AppError::Other(anyhow::anyhow!("响应解析失败：{err}")))?;
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_owned();

    Ok(content)
}
