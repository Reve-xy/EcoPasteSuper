//! 系统托盘：Rust 侧实现。
//!
//! - icon 沿用 `assets/tray.ico`（Windows）/ `assets/tray-mac.ico`（macOS），作为 Tauri 资源打包。
//! - 菜单文案做 i18n，跟随 `Appearance.language` 即时切换（见 [`crate::i18n::tray`]）。
//! - 显隐跟随 `General.tray_icon`；语言或显隐变更后由 `commands/settings.rs` 调用 [`apply`] 同步。

use anyhow::Context;
use tauri::image::Image;
use tauri::menu::{Menu, MenuBuilder, MenuItem, PredefinedMenuItem};
use tauri::path::BaseDirectory;
use tauri::tray::TrayIconBuilder;
#[cfg(target_os = "windows")]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_opener::OpenerExt;

use crate::clipboard::WatcherPause;
use crate::core::Result;
use crate::i18n::tray as tray_i18n;
use crate::i18n::tray::Key;
use crate::settings::{Language, Settings};
#[cfg(target_os = "windows")]
use crate::window::CLIPBOARD_WINDOW_LABEL;
use chrono::TimeZone;

use crate::window::{self, PREFERENCE_WINDOW_LABEL};

const TRAY_ID: &str = "app-tray";

const MENU_PREFERENCE: &str = "tray::preference";
const MENU_DEMO_MASK: &str = "tray::demo_mask";
const MENU_TOGGLE_LISTEN: &str = "tray::toggle_listen";
const MENU_PAUSE_5MIN: &str = "tray::pause_5min";
const MENU_PAUSE_30MIN: &str = "tray::pause_30min";
const MENU_OPEN_SOURCE: &str = "tray::open_source";
const MENU_CHECK_FOR_UPDATES: &str = "tray::check_for_updates";
const MENU_RELAUNCH: &str = "tray::relaunch";
const MENU_EXIT: &str = "tray::exit";

pub fn init(app: &AppHandle, settings: &Settings) -> Result<()> {
    let lang = settings.appearance.language;
    let version = app.package_info().version.to_string();
    let paused = app
        .try_state::<WatcherPause>()
        .map(|s| s.is_paused())
        .unwrap_or(false);
    let demo_masked = app
        .try_state::<crate::commands::DemoMaskState>()
        .map(|s| s.enabled())
        .unwrap_or(false);

    let icon = load_icon(app)?;
    let menu = build_menu(app, lang, &version, paused, demo_masked)?;

    let tray = TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon)
        .icon_as_template(cfg!(target_os = "macos"))
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .tooltip(format!("EcoPasteSuper v{version}"))
        .menu(&menu)
        .on_menu_event(|app, event| handle_menu_event(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            // macOS 左键已经走 show_menu_on_left_click，不在这里处理；
            // Windows 左键单击显剪贴板窗口。
            #[cfg(target_os = "windows")]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle().clone();
                if let Err(err) = window::show_window(&app, CLIPBOARD_WINDOW_LABEL) {
                    log::error!("tray left-click show main failed: {err:?}");
                }
            }
            #[cfg(not(target_os = "windows"))]
            let _ = (tray, event);
        })
        .build(app)
        .context("build tray icon failed")?;

    if let Err(err) = tray.set_visible(settings.general.tray_icon) {
        log::warn!("tray set_visible on init failed: {err}");
    }

    Ok(())
}

/// 根据最新 settings 更新菜单和可见性。语言变了就重建菜单；显隐位变了就 set_visible。
pub fn apply(app: &AppHandle, settings: &Settings) -> Result<()> {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    let version = app.package_info().version.to_string();
    let paused = app
        .try_state::<WatcherPause>()
        .map(|s| s.is_paused())
        .unwrap_or(false);
    let demo_masked = current_demo_masked(app);
    let menu = build_menu(
        app,
        settings.appearance.language,
        &version,
        paused,
        demo_masked,
    )?;
    tray.set_menu(Some(menu)).context("tray set_menu failed")?;
    tray.set_visible(settings.general.tray_icon)
        .context("tray set_visible failed")?;
    Ok(())
}

/// 重建菜单但不动可见性，用于「停止/开启监听」翻转后只刷文案。
pub fn rebuild_menu(app: &AppHandle) -> Result<()> {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    let lang = app
        .try_state::<crate::settings::SettingsStore>()
        .map(|s| s.snapshot().appearance.language)
        .unwrap_or_default();
    let version = app.package_info().version.to_string();
    let paused = app
        .try_state::<WatcherPause>()
        .map(|s| s.is_paused())
        .unwrap_or(false);
    let demo_masked = current_demo_masked(app);
    let menu = build_menu(app, lang, &version, paused, demo_masked)?;
    tray.set_menu(Some(menu)).context("tray set_menu failed")?;
    Ok(())
}

/// 读取演示遮挡当前状态；状态源缺失按关闭处理。
fn current_demo_masked(app: &AppHandle) -> bool {
    app.try_state::<crate::commands::DemoMaskState>()
        .map(|s| s.enabled())
        .unwrap_or(false)
}

fn load_icon(app: &AppHandle) -> Result<Image<'static>> {
    let relative = if cfg!(target_os = "macos") {
        "assets/tray-mac.ico"
    } else {
        "assets/tray.ico"
    };
    let path = app
        .path()
        .resolve(relative, BaseDirectory::Resource)
        .with_context(|| format!("resolve tray icon resource {relative}"))?;
    Ok(Image::from_path(&path).with_context(|| format!("load tray icon from {path:?}"))?)
}

fn build_menu(
    app: &AppHandle,
    lang: Language,
    version: &str,
    paused: bool,
    demo_masked: bool,
) -> Result<Menu<tauri::Wry>> {
    let preference = MenuItem::with_id(
        app,
        MENU_PREFERENCE,
        tray_i18n::label(lang, Key::Preference),
        true,
        None::<&str>,
    )
    .context("build preference menu item")?;
    let demo_mask = MenuItem::with_id(
        app,
        MENU_DEMO_MASK,
        tray_i18n::label(
            lang,
            if demo_masked {
                Key::DemoMaskOff
            } else {
                Key::DemoMaskOn
            },
        ),
        true,
        None::<&str>,
    )
    .context("build demo_mask menu item")?;
    let toggle_listen = MenuItem::with_id(
        app,
        MENU_TOGGLE_LISTEN,
        tray_i18n::label(
            lang,
            if paused {
                Key::StartListening
            } else {
                Key::StopListening
            },
        ),
        true,
        None::<&str>,
    )
    .context("build toggle_listen menu item")?;
    let pause_5min = MenuItem::with_id(
        app,
        MENU_PAUSE_5MIN,
        tray_i18n::label(lang, Key::Pause5Min),
        true,
        None::<&str>,
    )
    .context("build pause_5min menu item")?;
    let pause_30min = MenuItem::with_id(
        app,
        MENU_PAUSE_30MIN,
        tray_i18n::label(lang, Key::Pause30Min),
        true,
        None::<&str>,
    )
    .context("build pause_30min menu item")?;
    let open_source = MenuItem::with_id(
        app,
        MENU_OPEN_SOURCE,
        tray_i18n::label(lang, Key::OpenSourceAddress),
        true,
        None::<&str>,
    )
    .context("build open_source menu item")?;
    let check_for_updates = MenuItem::with_id(
        app,
        MENU_CHECK_FOR_UPDATES,
        tray_i18n::label(lang, Key::CheckForUpdates),
        true,
        None::<&str>,
    )
    .context("build check_for_updates menu item")?;
    let version_item = MenuItem::with_id(
        app,
        "tray::version",
        format!("{} {}", tray_i18n::label(lang, Key::Version), version),
        false,
        None::<&str>,
    )
    .context("build version menu item")?;
    let relaunch = MenuItem::with_id(
        app,
        MENU_RELAUNCH,
        tray_i18n::label(lang, Key::Relaunch),
        true,
        None::<&str>,
    )
    .context("build relaunch menu item")?;
    let exit = MenuItem::with_id(
        app,
        MENU_EXIT,
        tray_i18n::label(lang, Key::Exit),
        true,
        None::<&str>,
    )
    .context("build exit menu item")?;
    let cloud_backup_item = build_cloud_backup_item(app, lang)?;
    let cloud_sync_item = build_cloud_sync_item(app, lang)?;
    let sep1 = PredefinedMenuItem::separator(app).context("build separator")?;
    let sep2 = PredefinedMenuItem::separator(app).context("build separator")?;

    MenuBuilder::new(app)
        .items(&[
            &preference,
            &demo_mask,
            &pause_5min,
            &pause_30min,
            &toggle_listen,
            &sep1,
            &open_source,
            &check_for_updates,
            &cloud_backup_item,
            &cloud_sync_item,
            &sep2,
            &version_item,
            &relaunch,
            &exit,
        ])
        .build()
        .context("build tray menu")
        .map_err(Into::into)
}

/// 构建云端备份状态项：读取 S3 配置的 last_backup_at + 失败标记，禁用态纯展示。
/// 每次备份完成 / 菜单重建时刷新。
fn build_cloud_backup_item(app: &AppHandle, lang: Language) -> Result<MenuItem<tauri::Wry>> {
    use crate::i18n::keys::TrayKey as Key;

    let config = crate::backup::s3::load_config(app);
    let label = if crate::backup::s3::validate_config(&config).is_err() {
        tray_i18n::label(lang, Key::CloudBackupNone).to_owned()
    } else if config.last_backup_failed {
        let time = format_relative_time(config.last_backup_at.as_deref(), lang);
        tray_i18n::label(lang, Key::CloudBackupFail).replace("{time}", &time)
    } else if let Some(at) = config.last_backup_at.as_deref() {
        let time = format_relative_time(Some(at), lang);
        tray_i18n::label(lang, Key::CloudBackupOk).replace("{time}", &time)
    } else {
        tray_i18n::label(lang, Key::CloudBackupNone).to_owned()
    };

    MenuItem::with_id(app, "tray::cloudBackup", label, false, None::<&str>)
        .context("build cloud backup menu item")
        .map_err(Into::into)
}

/// 构建增量同步状态项：读取 S3 配置的 last_sync_at + 失败标记，禁用态纯展示。
/// 与云端备份状态行同款三态（未配置 / 时间 / 失败）。
fn build_cloud_sync_item(app: &AppHandle, lang: Language) -> Result<MenuItem<tauri::Wry>> {
    use crate::i18n::keys::TrayKey as Key;

    let config = crate::backup::s3::load_config(app);
    let label = if crate::backup::s3::validate_config(&config).is_err() {
        tray_i18n::label(lang, Key::CloudSyncNone).to_owned()
    } else if config.last_sync_failed {
        let time = format_relative_time(config.last_sync_at.as_deref(), lang);
        tray_i18n::label(lang, Key::CloudSyncFail).replace("{time}", &time)
    } else {
        let time = format_relative_time(config.last_sync_at.as_deref(), lang);
        tray_i18n::label(lang, Key::CloudSyncOk).replace("{time}", &time)
    };

    Ok(
        MenuItem::with_id(app, "tray::cloudSync", label, false, None::<&str>)
            .context("build cloud sync menu item")?,
    )
}

/// 把 RFC3339 时间格式化为本地简短相对时间（今天 HH:MM / MM-DD HH:MM）。
fn format_relative_time(rfc3339: Option<&str>, lang: Language) -> String {
    let Some(raw) = rfc3339 else {
        return "--".to_owned();
    };
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(raw) else {
        return "--".to_owned();
    };
    let local = chrono::Local.from_utc_datetime(&parsed.naive_utc());

    let label = local.format("%m-%d %H:%M").to_string();
    let _ = lang;
    label
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    match id {
        MENU_PREFERENCE => {
            if let Err(err) = window::show_window(app, PREFERENCE_WINDOW_LABEL) {
                log::error!("tray open preference failed: {err:?}");
            }
        }
        MENU_DEMO_MASK => {
            if let Some(state) = app.try_state::<crate::commands::DemoMaskState>() {
                crate::commands::toggle_demo_mask(app, &state);
            }
            if let Err(err) = rebuild_menu(app) {
                log::warn!("rebuild tray menu after demo mask failed: {err}");
            }
        }
        MENU_PAUSE_5MIN | MENU_PAUSE_30MIN => {
            let minutes: u64 = if id == MENU_PAUSE_5MIN { 5 } else { 30 };
            crate::clipboard::pause_watcher_for(app, minutes);
            if let Err(err) = rebuild_menu(app) {
                log::warn!("rebuild tray menu after timed pause failed: {err}");
            }
        }
        MENU_TOGGLE_LISTEN => {
            if let Some(pause) = app.try_state::<WatcherPause>() {
                let next = !pause.is_paused();
                pause.set_paused(next);
                crate::clipboard::clear_timed_pause();
                log::info!("clipboard watcher paused = {next}");
                if let Err(err) = rebuild_menu(app) {
                    log::warn!("rebuild tray menu after toggle failed: {err}");
                }
            }
        }
        MENU_OPEN_SOURCE => {
            if let Err(err) = app
                .opener()
                .open_url(env!("CARGO_PKG_REPOSITORY"), None::<&str>)
            {
                log::error!("tray open url failed: {err:?}");
            }
        }
        MENU_CHECK_FOR_UPDATES => {
            if let Err(err) = window::show_window(app, window::UPDATE_WINDOW_LABEL) {
                log::error!("tray open update window failed: {err:?}");
            }
        }
        MENU_RELAUNCH => app.restart(),
        MENU_EXIT => app.exit(0),
        _ => {}
    }
}
