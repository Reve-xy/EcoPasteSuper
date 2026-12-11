use std::{sync::Mutex, time::Duration};

use anyhow::Context;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update as TauriUpdate, UpdaterExt};
use url::Url;

use crate::core::{AppError, Result};
use crate::settings::{SettingsStore, Update as UpdateSettings, UpdateFrequency};

mod github;

const UPDATE_PROGRESS_EVENT: &str = "update://progress";
const STABLE_ENDPOINT_ENV: &str = "ECOPASTE_UPDATE_ENDPOINT";
const BETA_ENDPOINT_ENV: &str = "ECOPASTE_UPDATE_BETA_ENDPOINT";
const NIGHTLY_ENDPOINT_ENV: &str = "ECOPASTE_UPDATE_NIGHTLY_ENDPOINT";
const UPDATE_MANIFEST_ASSET: &str = "latest.json";
const AUTO_CHECK_INITIAL_DELAY_SECONDS: u64 = 8;
const AUTO_CHECK_SETTINGS_REFRESH_SECONDS: u64 = 60 * 60;
const AUTO_CHECK_FAILURE_RETRY_SECONDS: u64 = 60 * 60;

pub struct UpdateState {
    current: Mutex<Option<PendingUpdate>>,
}

struct PendingUpdate {
    update: TauriUpdate,
    metadata: UpdateMetadata,
    bytes: Option<Vec<u8>>,
    private_github: bool,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateStatus {
    pub current_version: String,
    pub update: Option<UpdateMetadata>,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMetadata {
    pub current_version: String,
    pub version: String,
    pub date: Option<String>,
    pub body: Option<String>,
    pub target: String,
    pub download_url: String,
    pub downloaded: bool,
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadProgress {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub progress: Option<f64>,
}

#[derive(Clone, Copy)]
pub enum CheckMode {
    Manual,
    Auto,
}

impl UpdateState {
    pub fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    fn snapshot(&self, current_version: String) -> AppUpdateStatus {
        let update = self.with_current(|current| {
            current.as_ref().map(|pending| {
                let mut metadata = pending.metadata.clone();
                metadata.downloaded = pending.bytes.is_some();
                metadata
            })
        });

        AppUpdateStatus {
            current_version,
            update,
        }
    }

    fn set_update(&self, update: Option<PendingUpdate>) {
        self.with_current(|current| {
            *current = update;
        });
    }

    fn mark_downloaded(&self, version: &str, bytes: Vec<u8>) -> Result<UpdateMetadata> {
        self.with_current(|current| {
            let pending = current
                .as_mut()
                .ok_or_else(|| AppError::Other(anyhow::anyhow!("no update is ready")))?;

            if pending.metadata.version != version {
                return Err(AppError::Other(anyhow::anyhow!(
                    "the selected update is no longer current"
                )));
            }

            pending.bytes = Some(bytes);
            pending.metadata.downloaded = true;

            Ok(pending.metadata.clone())
        })
    }

    fn install_downloaded(&self, version: &str) -> Result<()> {
        self.with_current(|current| {
            let pending = current
                .as_mut()
                .ok_or_else(|| AppError::Other(anyhow::anyhow!("no update is ready")))?;

            if pending.metadata.version != version {
                return Err(AppError::Other(anyhow::anyhow!(
                    "the selected update is no longer current"
                )));
            }

            let bytes = pending
                .bytes
                .as_ref()
                .ok_or_else(|| AppError::Other(anyhow::anyhow!("update is not downloaded")))?;

            pending
                .update
                .install(bytes)
                .context("failed to install update")?;

            Ok(())
        })
    }

    fn with_current<R>(&self, f: impl FnOnce(&mut Option<PendingUpdate>) -> R) -> R {
        let mut guard = self.current.lock().unwrap_or_else(|poisoned| {
            log::error!("update state mutex poisoned, recovering");
            poisoned.into_inner()
        });
        f(&mut guard)
    }
}

pub fn init(app: &AppHandle) {
    app.manage(UpdateState::new());
    warn_if_public_key_missing(app);
}

/// 开发时允许临时覆盖验签公钥，安装版始终信任构建配置中的发布公钥。
pub fn public_key_override() -> Option<String> {
    if !cfg!(dev) {
        return None;
    }

    let pubkey = std::env::var("TAURI_UPDATER_PUBLIC_KEY")
        .or_else(|_| std::env::var("TAURI_SIGNING_PUBLIC_KEY"))
        .ok()?;

    (!pubkey.trim().is_empty()).then_some(pubkey)
}

/// 检查安装包是否内置发布公钥，缺失时记录验签失败的原因。
fn warn_if_public_key_missing(app: &AppHandle) {
    if public_key_override().is_some() {
        return;
    }

    let configured = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|updater| updater.get("pubkey"))
        .and_then(serde_json::Value::as_str)
        .is_some_and(|pubkey| !pubkey.trim().is_empty());

    if !configured {
        log::warn!(
            "updater public key is not configured: set plugins.updater.pubkey in tauri.conf.json, otherwise downloaded updates fail signature verification"
        );
    }
}

pub async fn status(app: &AppHandle) -> AppUpdateStatus {
    app.state::<UpdateState>()
        .snapshot(app.package_info().version.to_string())
}

pub async fn check(app: &AppHandle, mode: CheckMode) -> Result<AppUpdateStatus> {
    if matches!(mode, CheckMode::Auto) && !should_auto_check(app) {
        return Ok(status(app).await);
    }

    let settings = app.state::<SettingsStore>().snapshot();
    let found = find_update(
        app,
        settings.update.include_beta,
        settings.update.include_nightly,
    )
    .await?;
    let state = app.state::<UpdateState>();

    if let Some((update, private_github)) = found {
        let metadata = metadata_from_update(&update);
        let skipped = settings
            .update
            .skipped_version
            .as_deref()
            .is_some_and(|version| version == metadata.version);

        if skipped {
            state.set_update(None);
        } else {
            state.set_update(Some(PendingUpdate {
                update,
                metadata,
                bytes: None,
                private_github,
            }));
        }
    } else {
        state.set_update(None);
    }

    persist_last_checked_at(app);

    Ok(status(app).await)
}

pub async fn download(app: &AppHandle, version: String) -> Result<UpdateMetadata> {
    let (mut update, private_github) = {
        let state = app.state::<UpdateState>();
        state.with_current(|current| {
            let pending = current
                .as_ref()
                .ok_or_else(|| AppError::Other(anyhow::anyhow!("no update is ready")))?;

            if pending.metadata.version != version {
                return Err(AppError::Other(anyhow::anyhow!(
                    "the selected update is no longer current"
                )));
            }

            Ok((pending.update.clone(), pending.private_github))
        })?
    };

    if private_github {
        let authorization = github::authorization(app)
            .await?
            .ok_or(AppError::GitHubUpdateAccess)?;
        update.headers.insert(AUTHORIZATION, authorization);
    }

    let mut downloaded = 0_u64;
    let app_handle = app.clone();
    let bytes = update
        .download(
            move |chunk_len, total| {
                downloaded = downloaded.saturating_add(chunk_len as u64);
                emit_progress(&app_handle, downloaded, total);
            },
            || {},
        )
        .await
        .context("failed to download update")?;

    app.state::<UpdateState>().mark_downloaded(&version, bytes)
}

pub fn install(app: &AppHandle, version: String) -> Result<()> {
    log::info!("installing downloaded update {version}");
    app.state::<UpdateState>().install_downloaded(&version)?;
    log::info!("update {version} installed, requesting app restart");
    app.request_restart();

    Ok(())
}

pub fn skip(app: &AppHandle, version: String) -> Result<AppUpdateStatus> {
    let patch = serde_json::json!({
        "update": {
            "skippedVersion": version,
        },
    });
    let next = app.state::<SettingsStore>().update(patch)?;
    crate::commands::emit_settings_updated(app, &next);
    app.state::<UpdateState>().set_update(None);

    Ok(app
        .state::<UpdateState>()
        .snapshot(app.package_info().version.to_string()))
}

pub fn schedule_auto_check(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(AUTO_CHECK_INITIAL_DELAY_SECONDS)).await;

        loop {
            let delay = next_auto_check_delay(&handle);
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                continue;
            }

            run_auto_check(&handle).await;
            tokio::time::sleep(Duration::from_secs(AUTO_CHECK_FAILURE_RETRY_SECONDS)).await;
        }
    });
}

async fn run_auto_check(app: &AppHandle) {
    match check(app, CheckMode::Auto).await {
        Ok(status) if status.update.is_some() => {
            if let Err(err) = crate::window::show_window(app, crate::window::UPDATE_WINDOW_LABEL) {
                log::warn!("show update window after automatic check failed: {err}");
            }
        }
        Ok(_) => {}
        Err(err) => {
            log::warn!("automatic update check failed: {err}");
        }
    }
}

fn metadata_from_update(update: &TauriUpdate) -> UpdateMetadata {
    UpdateMetadata {
        body: update.body.clone(),
        current_version: update.current_version.clone(),
        date: update.date.map(|date| {
            date.format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| date.to_string())
        }),
        download_url: update.download_url.to_string(),
        downloaded: false,
        target: update.target.clone(),
        version: update.version.clone(),
    }
}

/// Reports whether GitHub authentication is configured without exposing its token.
pub async fn has_github_token(app: &AppHandle) -> Result<bool> {
    Ok(github::authorization(app).await?.is_some())
}

/// Changes the credential and clears release metadata from the previous session.
pub async fn save_github_token(app: &AppHandle, token: Option<String>) -> Result<()> {
    github::save_token(app, token).await?;
    app.state::<UpdateState>().set_update(None);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UpdateEndpoint {
    Anonymous(Url),
    Authenticated(GitHubManifest),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitHubManifest {
    url: Url,
    assets: Vec<GitHubReleaseAsset>,
}

impl GitHubManifest {
    /// Restricts authenticated downloads to assets listed for this GitHub release.
    fn installer_url(&self, proposed: &Url) -> Option<Url> {
        self.assets.iter().find_map(|asset| {
            let url = github::asset_url(asset.id?);
            (proposed == &url || proposed.as_str() == asset.browser_download_url).then_some(url)
        })
    }
}

async fn find_update(
    app: &AppHandle,
    include_beta: bool,
    include_nightly: bool,
) -> Result<Option<(TauriUpdate, bool)>> {
    let stable_override = read_endpoint_override(STABLE_ENDPOINT_ENV);
    let beta_override = read_endpoint_override(BETA_ENDPOINT_ENV);
    let nightly_override = read_endpoint_override(NIGHTLY_ENDPOINT_ENV);

    let needs_stable = stable_override.is_none();
    let needs_beta = include_beta && beta_override.is_none();
    let needs_nightly = include_nightly && nightly_override.is_none();
    let needs_github = needs_stable || needs_beta || needs_nightly;
    let authorization = if needs_github {
        github::authorization(app).await?
    } else {
        None
    };
    let manifests = if needs_github {
        fetch_github_update_manifests(
            needs_stable,
            needs_beta,
            needs_nightly,
            authorization.as_ref(),
        )
        .await?
    } else {
        UpdateManifests::default()
    };

    let endpoints = resolve_update_endpoints([
        (include_nightly, nightly_override, manifests.nightly),
        (include_beta, beta_override, manifests.beta),
        (true, stable_override, manifests.stable),
    ])?;
    let mut last_error = None;
    for source in endpoints {
        match check_endpoint(app, source, authorization.as_ref()).await {
            Ok(update) => return Ok(update),
            Err(error) => last_error = Some(error),
        }
    }
    last_error.map_or(Ok(None), Err)
}

/// Keeps authenticated GitHub requests separate from custom and public endpoints.
async fn check_endpoint(
    app: &AppHandle,
    source: UpdateEndpoint,
    authorization: Option<&HeaderValue>,
) -> Result<Option<(TauriUpdate, bool)>> {
    let mut builder = app.updater_builder();
    let (endpoint, github_manifest) = match source {
        UpdateEndpoint::Anonymous(endpoint) => (endpoint, None),
        UpdateEndpoint::Authenticated(manifest) => {
            let authorization = authorization.ok_or(AppError::GitHubUpdateAccess)?;
            builder = builder
                .header(AUTHORIZATION, authorization.clone())
                .context("invalid GitHub updater authorization header")?
                .header(ACCEPT, github::ASSET_ACCEPT)
                .context("invalid GitHub updater download header")?
                .configure_client(|client| client.redirect(github::asset_redirects()));
            (manifest.url.clone(), Some(manifest))
        }
    };
    let updater = builder
        .endpoints(vec![endpoint])
        .context("failed to configure update endpoint")?
        .build()
        .context("failed to build updater")?;

    let Some(mut update) = updater
        .check()
        .await
        .context("failed to check for updates")?
    else {
        return Ok(None);
    };
    let authenticated = github_manifest.is_some();
    if let Some(manifest) = github_manifest {
        update.download_url = manifest
            .installer_url(&update.download_url)
            .context("update package is not an asset of the selected GitHub release")?;
        update.headers.remove(AUTHORIZATION);
    }

    Ok(Some((update, authenticated)))
}

/// Preserves channel priority while allowing an explicit endpoint to override a release asset.
fn resolve_update_endpoints(
    channels: [(bool, Option<String>, Option<UpdateEndpoint>); 3],
) -> Result<Vec<UpdateEndpoint>> {
    let mut endpoints = Vec::new();
    for (enabled, override_url, manifest) in channels {
        if !enabled {
            continue;
        }
        if let Some(url) = override_url {
            endpoints.push(UpdateEndpoint::Anonymous(parse_endpoint(&url)?));
        } else if let Some(url) = manifest {
            endpoints.push(url);
        }
    }

    Ok(endpoints)
}

fn read_endpoint_override(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[derive(Default)]
struct UpdateManifests {
    stable: Option<UpdateEndpoint>,
    beta: Option<UpdateEndpoint>,
    nightly: Option<UpdateEndpoint>,
}

#[derive(serde::Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
struct GitHubReleaseAsset {
    id: Option<u64>,
    name: String,
    browser_download_url: String,
}

/// Queries published GitHub releases for the channels without an endpoint override.
async fn fetch_github_update_manifests(
    include_stable: bool,
    include_beta: bool,
    include_nightly: bool,
    authorization: Option<&HeaderValue>,
) -> Result<UpdateManifests> {
    let releases = github::releases(authorization, 50)
        .await?
        .json::<Vec<GitHubRelease>>()
        .await
        .context("failed to read GitHub releases")?;

    select_update_manifests(
        releases,
        include_stable,
        include_beta,
        include_nightly,
        authorization.is_some(),
    )
}

/// Selects the newest release with an updater asset for each requested channel.
fn select_update_manifests(
    mut releases: Vec<GitHubRelease>,
    include_stable: bool,
    include_beta: bool,
    include_nightly: bool,
    authenticated: bool,
) -> Result<UpdateManifests> {
    releases.sort_by(|left, right| release_timestamp(right).cmp(release_timestamp(left)));

    let mut manifests = UpdateManifests::default();
    for release in releases.iter().filter(|release| !release.draft) {
        let destination = match release_channel(release) {
            ReleaseChannel::Stable if include_stable && manifests.stable.is_none() => {
                Some(&mut manifests.stable)
            }
            ReleaseChannel::Beta if include_beta && manifests.beta.is_none() => {
                Some(&mut manifests.beta)
            }
            ReleaseChannel::Nightly if include_nightly && manifests.nightly.is_none() => {
                Some(&mut manifests.nightly)
            }
            _ => None,
        };
        let Some(destination) = destination else {
            continue;
        };

        if let Some(manifest) = release
            .assets
            .iter()
            .find(|asset| asset.name == UPDATE_MANIFEST_ASSET)
        {
            *destination = Some(if authenticated {
                let id = manifest.id.context("GitHub manifest has no asset ID")?;
                UpdateEndpoint::Authenticated(GitHubManifest {
                    url: github::asset_url(id),
                    assets: release.assets.clone(),
                })
            } else {
                UpdateEndpoint::Anonymous(parse_endpoint(&manifest.browser_download_url)?)
            });
        }
    }

    Ok(manifests)
}

enum ReleaseChannel {
    Stable,
    Beta,
    Nightly,
}

fn release_channel(release: &GitHubRelease) -> ReleaseChannel {
    let tag = release.tag_name.to_ascii_lowercase();
    if tag.contains("-nightly") {
        return ReleaseChannel::Nightly;
    }
    if release.prerelease {
        return ReleaseChannel::Beta;
    }

    ReleaseChannel::Stable
}

fn release_timestamp(release: &GitHubRelease) -> &str {
    release
        .published_at
        .as_deref()
        .or(release.created_at.as_deref())
        .unwrap_or("")
}

fn parse_endpoint(endpoint: &str) -> Result<Url> {
    endpoint
        .parse::<Url>()
        .map_err(|err| AppError::Other(anyhow::anyhow!("update endpoint is invalid: {err}")))
}

fn should_auto_check(app: &AppHandle) -> bool {
    next_auto_check_delay(app).is_zero()
}

fn next_auto_check_delay(app: &AppHandle) -> Duration {
    let settings = app.state::<SettingsStore>().snapshot();

    next_auto_check_delay_for_settings(&settings.update, Utc::now())
}

fn next_auto_check_delay_for_settings(settings: &UpdateSettings, now: DateTime<Utc>) -> Duration {
    let settings_refresh = Duration::from_secs(AUTO_CHECK_SETTINGS_REFRESH_SECONDS);

    if !settings.auto_check {
        return settings_refresh;
    }

    let Some(last_checked_at) = settings.last_checked_at.as_deref() else {
        return Duration::ZERO;
    };
    let Ok(last_checked_at) = chrono::DateTime::parse_from_rfc3339(last_checked_at) else {
        return Duration::ZERO;
    };

    let elapsed = now
        .signed_duration_since(last_checked_at.with_timezone(&Utc))
        .num_seconds();
    let remaining = frequency_seconds(settings.frequency).saturating_sub(elapsed);
    if remaining <= 0 {
        return Duration::ZERO;
    }

    Duration::from_secs(remaining as u64).min(settings_refresh)
}

fn frequency_seconds(frequency: UpdateFrequency) -> i64 {
    match frequency {
        UpdateFrequency::Daily => 24 * 60 * 60,
        UpdateFrequency::Weekly => 7 * 24 * 60 * 60,
        UpdateFrequency::Monthly => 30 * 24 * 60 * 60,
    }
}

fn persist_last_checked_at(app: &AppHandle) {
    let patch = serde_json::json!({
        "update": {
            "lastCheckedAt": Utc::now().to_rfc3339(),
        },
    });

    match app.state::<SettingsStore>().update(patch) {
        Ok(next) => crate::commands::emit_settings_updated(app, &next),
        Err(err) => log::warn!("persist update check timestamp failed: {err}"),
    }
}

fn emit_progress(app: &AppHandle, downloaded: u64, total: Option<u64>) {
    let progress = total.filter(|value| *value > 0).map(|value| {
        let ratio = downloaded as f64 / value as f64;
        ratio.clamp(0.0, 1.0)
    });

    if let Err(err) = app.emit(
        UPDATE_PROGRESS_EVENT,
        UpdateDownloadProgress {
            downloaded,
            total,
            progress,
        },
    ) {
        log::warn!("emit update progress failed: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_settings(
        auto_check: bool,
        frequency: UpdateFrequency,
        last_checked_at: Option<String>,
    ) -> UpdateSettings {
        UpdateSettings {
            auto_check,
            frequency,
            include_beta: false,
            include_nightly: false,
            last_checked_at,
            skipped_version: None,
        }
    }

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-06-30T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn auto_check_delay_uses_settings_refresh_when_disabled() {
        let settings = update_settings(false, UpdateFrequency::Daily, None);

        assert_eq!(
            next_auto_check_delay_for_settings(&settings, fixed_now()),
            Duration::from_secs(AUTO_CHECK_SETTINGS_REFRESH_SECONDS)
        );
    }

    #[test]
    fn auto_check_delay_is_due_without_previous_check() {
        let settings = update_settings(true, UpdateFrequency::Daily, None);

        assert_eq!(
            next_auto_check_delay_for_settings(&settings, fixed_now()),
            Duration::ZERO
        );
    }

    #[test]
    fn auto_check_delay_uses_configured_frequency() {
        let now = fixed_now();
        let last_checked_at = (now - chrono::Duration::hours(24)).to_rfc3339();
        let daily = update_settings(true, UpdateFrequency::Daily, Some(last_checked_at.clone()));
        let weekly = update_settings(true, UpdateFrequency::Weekly, Some(last_checked_at));

        assert_eq!(
            next_auto_check_delay_for_settings(&daily, now),
            Duration::ZERO
        );
        assert_eq!(
            next_auto_check_delay_for_settings(&weekly, now),
            Duration::from_secs(AUTO_CHECK_SETTINGS_REFRESH_SECONDS)
        );
    }

    #[test]
    fn auto_check_delay_sleeps_until_due_when_within_refresh_window() {
        let now = fixed_now();
        let last_checked_at = (now - chrono::Duration::minutes(23 * 60 + 30)).to_rfc3339();
        let settings = update_settings(true, UpdateFrequency::Daily, Some(last_checked_at));

        assert_eq!(
            next_auto_check_delay_for_settings(&settings, now),
            Duration::from_secs(30 * 60)
        );
    }

    fn public_endpoint(url: &str) -> UpdateEndpoint {
        UpdateEndpoint::Anonymous(parse_endpoint(url).unwrap())
    }

    #[test]
    fn private_release_uses_asset_ids_for_manifest_and_installer() {
        let release = serde_json::from_value(serde_json::json!([{
            "tag_name": "v1.3.0",
            "assets": [
                { "id": 15, "name": "latest.json", "browser_download_url": "https://github.com/example/repo/releases/download/v1.3.0/latest.json" },
                { "id": 21, "name": "installer.exe", "browser_download_url": "https://github.com/example/repo/releases/download/v1.3.0/installer.exe" }
            ]
        }]))
        .unwrap();
        let choices = select_update_manifests(release, true, false, false, true).unwrap();
        let Some(UpdateEndpoint::Authenticated(manifest)) = choices.stable else {
            panic!("expected authenticated asset");
        };
        assert_eq!(manifest.url, github::asset_url(15));
        assert_eq!(
            manifest.installer_url(&github::asset_url(21)),
            Some(github::asset_url(21))
        );
        let browser_url = parse_endpoint(
            "https://github.com/example/repo/releases/download/v1.3.0/installer.exe",
        )
        .unwrap();
        assert_eq!(
            manifest.installer_url(&browser_url),
            Some(github::asset_url(21))
        );
        assert_eq!(manifest.installer_url(&github::asset_url(99)), None);
        let third_party = parse_endpoint("https://example.com/installer.exe").unwrap();
        assert_eq!(manifest.installer_url(&third_party), None);
    }

    #[test]
    fn update_endpoints_include_enabled_channels_before_stable() {
        let endpoints = resolve_update_endpoints([
            (
                true,
                Some("https://example.com/update?channel=nightly".into()),
                None,
            ),
            (
                true,
                Some("https://example.com/update?channel=beta".into()),
                Some(public_endpoint("https://example.com/unused-beta-manifest")),
            ),
            (
                true,
                None,
                Some(public_endpoint("https://example.com/update?channel=stable")),
            ),
        ])
        .unwrap();

        assert_eq!(
            endpoints,
            [
                public_endpoint("https://example.com/update?channel=nightly"),
                public_endpoint("https://example.com/update?channel=beta"),
                public_endpoint("https://example.com/update?channel=stable"),
            ]
        );
    }

    #[test]
    fn github_manifests_use_published_release_assets_in_the_requested_channels() {
        let releases = serde_json::from_value(serde_json::json!([
            {
                "tag_name": "v1.5.0",
                "published_at": "2026-11-26T00:00:00Z",
                "assets": [{"name": "EcoPasteSuper.msi", "browser_download_url": "https://example.com/installer"}]
            },
            {
                "tag_name": "v1.2.0",
                "published_at": "2026-11-20T00:00:00Z",
                "assets": [{"name": "latest.json", "browser_download_url": "https://example.com/old-stable"}]
            },
            {
                "tag_name": "v1.3.0",
                "published_at": "2026-11-21T00:00:00Z",
                "assets": [{"name": "latest.json", "browser_download_url": "https://example.com/stable"}]
            },
            {
                "tag_name": "v1.6.0",
                "draft": true,
                "created_at": "2026-11-26T12:00:00Z",
                "assets": [{"name": "latest.json", "browser_download_url": "https://example.com/draft"}]
            },
            {
                "tag_name": "v1.5.0-beta.1",
                "prerelease": true,
                "published_at": "2026-11-25T00:00:00Z",
                "assets": [{"name": "latest.json", "browser_download_url": "https://example.com/beta"}]
            },
            {
                "tag_name": "v1.5.0-nightly.1",
                "prerelease": true,
                "published_at": "2026-11-25T12:00:00Z",
                "assets": [{"name": "latest.json", "browser_download_url": "https://example.com/nightly"}]
            }
        ]))
        .unwrap();

        let manifests = select_update_manifests(releases, true, true, true, false).unwrap();
        assert_eq!(
            manifests.stable,
            Some(public_endpoint("https://example.com/stable"))
        );
        assert_eq!(
            manifests.beta,
            Some(public_endpoint("https://example.com/beta"))
        );
        assert_eq!(
            manifests.nightly,
            Some(public_endpoint("https://example.com/nightly"))
        );
    }

    #[test]
    fn empty_github_release_list_has_no_update() {
        let manifests = select_update_manifests(Vec::new(), true, true, true, false).unwrap();
        let endpoints = resolve_update_endpoints([
            (true, None, manifests.nightly),
            (true, None, manifests.beta),
            (true, None, manifests.stable),
        ])
        .unwrap();

        assert!(endpoints.is_empty());
    }
}
