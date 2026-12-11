use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use serde::Serialize;
use tauri::AppHandle;
use zbus::{blocking::Proxy, zvariant::OwnedValue};

use super::{bridge, is_gnome_wayland, is_wayland};
use crate::{
    core::{AppError, Result},
    i18n::{self, commands::Key},
};

const UUID: &str = "ecopaste-super@reve-xy.github.io";
const EXTENSIONS: &str = "org.gnome.Shell.Extensions";
const LEGACY: &str = include_str!("../../gnome-wayland/legacy.js");
const MODERN: &str = include_str!("../../gnome-wayland/modern.js");
const BODY: &str = include_str!("../../gnome-wayland/bridge.js");
static SETUP: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum State {
    NotApplicable,
    Unsupported,
    Missing,
    NeedsRelogin,
    Disabled,
    Starting,
    Ready,
    Error,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GnomeWaylandStatus {
    state: State,
    shell_version: Option<String>,
}

impl GnomeWaylandStatus {
    fn new(state: State, shell_version: Option<String>) -> Self {
        Self {
            state,
            shell_version,
        }
    }
}

#[tauri::command]
pub(crate) async fn get_gnome_wayland_status() -> Result<GnomeWaylandStatus> {
    tauri::async_runtime::spawn_blocking(|| query(false))
        .await
        .map_err(|error| anyhow::anyhow!(error))?
        .or_else(|error| {
            log::debug!("GNOME Wayland diagnostics: {error}");
            Ok(GnomeWaylandStatus::new(State::Error, None))
        })
}

#[tauri::command]
pub(crate) async fn setup_gnome_wayland(app: AppHandle) -> Result<GnomeWaylandStatus> {
    let status = tauri::async_runtime::spawn_blocking(|| query(true))
        .await
        .map_err(|error| anyhow::anyhow!(error))?;
    status.map_err(|error| {
        log::warn!("GNOME Wayland setup: {error:#}");
        AppError::Clipboard(
            i18n::commands::label(i18n::current_language(&app), Key::GnomeWaylandSetupFailed)
                .into(),
        )
    })
}

/// Inspect Shell state and handle an explicit per-user installation or enable request.
fn query(setup: bool) -> anyhow::Result<GnomeWaylandStatus> {
    if !is_wayland() {
        return Ok(GnomeWaylandStatus::new(State::NotApplicable, None));
    }
    if !is_gnome_wayland() {
        return Ok(GnomeWaylandStatus::new(State::Unsupported, None));
    }
    let _setup = SETUP.lock().unwrap_or_else(|error| error.into_inner());

    let connection = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .build()?;
    let proxy = Proxy::new(
        &connection,
        bridge::SHELL_BUS,
        bridge::SHELL_PATH,
        EXTENSIONS,
    )?;
    let version: String = proxy.get_property("ShellVersion")?;
    let assets = match Assets::for_version(&version) {
        Some(assets) => assets,
        None => return Ok(GnomeWaylandStatus::new(State::Unsupported, Some(version))),
    };

    let path = extension_path()?;
    let mut shell_info: HashMap<String, OwnedValue> = proxy.call("GetExtensionInfo", &(UUID,))?;
    if let Some(loaded_path) = shell_info
        .get("path")
        .and_then(|value| <&str>::try_from(value).ok())
    {
        let expected = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if Path::new(loaded_path) != path && Path::new(loaded_path) != expected {
            return Ok(GnomeWaylandStatus::new(State::Error, Some(version)));
        }
    }

    if !assets.installed_at(&path) {
        if !setup {
            return Ok(GnomeWaylandStatus::new(State::Missing, Some(version)));
        }
        assets.install(&path)?;
        if !shell_info.is_empty() {
            return Ok(GnomeWaylandStatus::new(State::NeedsRelogin, Some(version)));
        }
        shell_info = proxy.call("GetExtensionInfo", &(UUID,))?;
    }
    if shell_info.is_empty() {
        return Ok(GnomeWaylandStatus::new(State::NeedsRelogin, Some(version)));
    }
    if bridge::connected() {
        return Ok(GnomeWaylandStatus::new(State::Ready, Some(version)));
    }

    let state = shell_state(&shell_info);
    if setup && matches!(state, State::Disabled | State::Error) {
        let enabled: bool = proxy.call("EnableExtension", &(UUID,))?;
        let state = if enabled && bridge::connected() {
            State::Ready
        } else if enabled {
            State::Starting
        } else {
            State::Error
        };
        return Ok(GnomeWaylandStatus::new(state, Some(version)));
    }
    Ok(GnomeWaylandStatus::new(state, Some(version)))
}

fn shell_state(info: &HashMap<String, OwnedValue>) -> State {
    let state = info
        .get("state")
        .and_then(|value| {
            f64::try_from(value)
                .ok()
                .or_else(|| u32::try_from(value).ok().map(f64::from))
        })
        .map(|value| value as u32);
    match state {
        Some(1) => State::Starting,
        Some(2 | 6) => State::Disabled,
        _ => State::Error,
    }
}

fn extension_path() -> anyhow::Result<PathBuf> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            let home = PathBuf::from(std::env::var_os("HOME")?);
            home.is_absolute().then(|| home.join(".local/share"))
        })
        .ok_or_else(|| anyhow::anyhow!("no absolute per-user data directory"))?;
    Ok(data.join("gnome-shell/extensions").join(UUID))
}

struct Assets {
    metadata: Vec<u8>,
    script: String,
}

impl Assets {
    fn for_version(version: &str) -> Option<Self> {
        let major = version.split('.').next()?;
        let wrapper = match major {
            "42" => LEGACY,
            "46" | "50" => MODERN,
            _ => return None,
        };
        let metadata = serde_json::json!({
            "uuid": UUID,
            "name": "EcoPasteSuper",
            "description": "Native clipboard and keyboard integration for EcoPasteSuper",
            "shell-version": [major],
        });
        Some(Self {
            metadata: metadata.to_string().into_bytes(),
            script: format!("{wrapper}\n{BODY}\n"),
        })
    }

    fn installed_at(&self, path: &Path) -> bool {
        same_file(&path.join("metadata.json"), &self.metadata)
            && same_file(&path.join("extension.js"), self.script.as_bytes())
    }

    fn install(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)?;
        if fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(io::Error::other("unexpected extension directory link"));
        }
        write_atomic(&path.join("extension.js"), self.script.as_bytes())?;
        write_atomic(&path.join("metadata.json"), &self.metadata)?;
        Ok(())
    }
}

fn same_file(path: &Path, expected: &[u8]) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.len() == expected.len() as u64)
        && fs::read(path).is_ok_and(|actual| actual == expected)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path.parent().expect("extension file in user directory");
    let mut next = tempfile::NamedTempFile::new_in(directory)?;
    next.write_all(bytes)?;
    next.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Assets, UUID};
    use serde_json::{json, Value};

    #[test]
    fn builds_installable_assets_for_each_target_shell() {
        for (version, major) in [("42.9", "42"), ("46.0", "46"), ("50", "50")] {
            let assets = Assets::for_version(version).unwrap();
            let metadata: Value = serde_json::from_slice(&assets.metadata).unwrap();
            assert_eq!(metadata["uuid"], UUID);
            assert_eq!(metadata["shell-version"], json!([major]));
            let directory = tempfile::tempdir().unwrap();
            assert!(!assets.installed_at(directory.path()));
            assets.install(directory.path()).unwrap();
            assert!(assets.installed_at(directory.path()));
        }
        assert!(Assets::for_version("3.38").is_none());
    }
}
