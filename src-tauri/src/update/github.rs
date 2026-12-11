use anyhow::Context;
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::{redirect, StatusCode};
use tauri::AppHandle;
use url::Url;
use zeroize::Zeroizing;

use crate::core::{AppError, Result};

pub(super) const ASSET_ACCEPT: HeaderValue = HeaderValue::from_static("application/octet-stream");
const ACCOUNT: &str = "release-read-token";

pub(super) fn repository() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .expect("package repository must be a GitHub repository")
}

pub(super) fn asset_url(id: u64) -> Url {
    Url::parse(&format!(
        "https://api.github.com/repos/{}/releases/assets/{id}",
        repository()
    ))
    .expect("GitHub asset URL must be valid")
}

/// A GitHub asset redirect goes to the CDN, where reqwest drops Authorization.
pub(super) fn asset_redirects() -> redirect::Policy {
    redirect::Policy::custom(|attempt| {
        let url = attempt.url();
        if attempt.previous().len() < 5
            && url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && matches!(
                url.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            )
        {
            attempt.follow()
        } else {
            attempt.error("unexpected GitHub release asset redirect")
        }
    })
}

pub(super) async fn releases(
    authorization: Option<&HeaderValue>,
    limit: u32,
) -> Result<reqwest::Response> {
    let mut request = reqwest::Client::builder()
        .user_agent(concat!("EcoPasteSuper/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(15))
        .redirect(redirect::Policy::none())
        .build()
        .context("failed to configure GitHub release client")?
        .get(format!(
            "https://api.github.com/repos/{}/releases?per_page={limit}",
            repository()
        ))
        .header(ACCEPT, "application/vnd.github+json");
    if let Some(authorization) = authorization {
        request = request.header(AUTHORIZATION, authorization.clone());
    }

    let response = request
        .send()
        .await
        .context("failed to request GitHub releases")?;
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
            Err(AppError::GitHubUpdateAccess)
        }
        status if status.is_success() => Ok(response),
        status => Err(anyhow::anyhow!("GitHub release request returned HTTP {status}").into()),
    }
}

fn entry(identifier: &str) -> Result<keyring::Entry> {
    let environment = if cfg!(dev) { "dev" } else { "prod" };
    let service = format!("{identifier}.update.github.{environment}.{}", repository());
    Ok(
        keyring::Entry::new(&service, ACCOUNT)
            .context("could not open GitHub update credential")?,
    )
}

/// Keeps the token out of serialized application settings and request logs.
pub(super) async fn authorization(app: &AppHandle) -> Result<Option<HeaderValue>> {
    let identifier = app.config().identifier.clone();
    tauri::async_runtime::spawn_blocking(move || match entry(&identifier)?.get_password() {
        Ok(token) => authorization_header(&Zeroizing::new(token)).map(Some),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(anyhow::Error::new(error)
            .context("could not read GitHub update credential")
            .into()),
    })
    .await
    .context("GitHub update credential read failed")?
}

fn authorization_header(token: &str) -> Result<HeaderValue> {
    let token = token.trim();
    if token.is_empty() || token.bytes().any(|byte| !byte.is_ascii_graphic()) {
        return Err(AppError::GitHubUpdateAccess);
    }
    let bearer = Zeroizing::new(format!("Bearer {token}"));
    let mut header = HeaderValue::from_str(&bearer).map_err(|_| AppError::GitHubUpdateAccess)?;
    header.set_sensitive(true);
    Ok(header)
}

/// Validate access before replacing a saved credential. A missing token removes it.
pub(super) async fn save_token(app: &AppHandle, token: Option<String>) -> Result<()> {
    let token = token.map(Zeroizing::new);
    if let Some(token) = &token {
        let header = authorization_header(token)?;
        releases(Some(&header), 1).await?;
    }

    let identifier = app.config().identifier.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let entry = entry(&identifier)?;
        if let Some(token) = token {
            entry
                .set_password(token.trim())
                .context("could not save GitHub update credential")?;
        } else {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => {}
                Err(error) => {
                    return Err(anyhow::Error::new(error)
                        .context("could not remove GitHub update credential")
                        .into());
                }
            }
        }
        Ok(())
    })
    .await
    .context("GitHub update credential write failed")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorization_is_sensitive_and_rejects_invalid_values() {
        assert!(authorization_header("example-read-token")
            .unwrap()
            .is_sensitive());
        assert!(authorization_header("").is_err());
        assert!(authorization_header("first\nsecond").is_err());
    }
}
