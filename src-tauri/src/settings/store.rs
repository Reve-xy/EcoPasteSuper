//! 设置持久化。
//!
//! - 落盘位置：`<app_data_dir>/config/settings.json`（dev/prod 由 `core::paths` 的环境子目录隔离）。
//! - 写入流程：先写到 `settings.json.tmp`，再原子替换主文件，避免中途断电留下半截 JSON。
//! - 缺字段兼容：`Settings` 各结构体都 `#[serde(default)]`，新版本新增字段不影响旧文件。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use anyhow::Context;
use tauri::AppHandle;
use tauri_plugin_global_shortcut::Shortcut;

use crate::core::{AppError, Result};

use super::model::{
    Language, Settings, WINDOW_OPEN_GROUP_PREFIX, WINDOW_OPEN_SELECTION_ALL,
    WINDOW_OPEN_SELECTION_PRESERVE,
};

const FILENAME: &str = "settings.json";

pub struct SettingsStore {
    path: RwLock<PathBuf>,
    current: RwLock<Settings>,
}

impl SettingsStore {
    pub fn new(app: &AppHandle) -> Result<Self> {
        Self::new_in(&crate::core::paths::config_dir(app)?)
    }

    pub(crate) fn new_in(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir).with_context(|| format!("failed to create dir at {dir:?}"))?;
        let path = dir.join(FILENAME);

        let current = match load_from_disk(&path) {
            Some(settings) => settings,
            None => {
                // 真·首次启动：用系统 locale 推导默认语言并落盘，之后所有读取都走常规分支。
                let settings = default_settings_with_system_locale();
                if let Err(err) = write_atomic(&path, &settings) {
                    log::warn!("persist first-run settings failed: {err}");
                }
                settings
            }
        };
        log::info!("settings store ready at {path:?}");

        Ok(Self {
            path: RwLock::new(path),
            current: RwLock::new(current),
        })
    }

    pub fn snapshot(&self) -> Settings {
        self.current.read().expect("settings poisoned").clone()
    }

    /// 确认剪贴板读取期间没有更改影响采集的设置。
    #[cfg(target_os = "linux")]
    pub(crate) fn capture_policy_matches(&self, previous: &super::model::Clipboard) -> bool {
        let current = self.current.read().expect("settings poisoned");
        let clipboard = &current.clipboard;
        clipboard.capture == previous.capture
            && clipboard.sensitive == previous.sensitive
            && clipboard.content.copy_plain == previous.content.copy_plain
    }

    /// 恢复默认设置并落盘，返回新的完整快照。
    pub fn reset(&self) -> Result<Settings> {
        let next = default_settings_with_system_locale();
        let mut current = self.current.write().expect("settings poisoned");
        write_atomic(&self.path(), &next)?;
        *current = next.clone();
        Ok(next)
    }

    /// 用 JSON patch 深度合并到当前设置，落盘后返回新快照。
    pub fn update(&self, patch: serde_json::Value) -> Result<Settings> {
        self.update_with_previous(patch).map(|(_, next)| next)
    }

    /// 合并备份先验证设置，再打开写历史的事务。
    pub(crate) fn validate_patch(&self, patch: serde_json::Value) -> Result<()> {
        patched_settings(&self.current.read().expect("settings poisoned"), patch).map(|_| ())
    }

    /// 持久化补丁，返回事务提交失败时所需的前一份设置。
    pub(crate) fn update_with_previous(
        &self,
        patch: serde_json::Value,
    ) -> Result<(Settings, Settings)> {
        let mut guard = self.current.write().expect("settings poisoned");
        let next = patched_settings(&guard, patch)?;

        write_atomic(&self.path(), &next)?;
        let previous = std::mem::replace(&mut *guard, next.clone());
        Ok((previous, next))
    }

    /// 回滚一次补丁，避免覆盖其它调用方在这之后保存的设置。
    pub(crate) fn rollback_update(&self, previous: Settings, applied: &Settings) -> Result<()> {
        let mut current = self.current.write().expect("settings poisoned");
        if *current != *applied {
            return Err(anyhow::anyhow!("settings changed before import rollback").into());
        }

        write_atomic(&self.path(), &previous)?;
        *current = previous;
        Ok(())
    }

    /// 读取备份设置并迁移已知旧字段。缺字段保持补丁语义，供合并导入使用。
    pub(crate) fn read_backup_patch(path: &Path) -> Result<serde_json::Value> {
        let content =
            fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
        let mut patch = serde_json::from_str(&content).context("invalid backup settings JSON")?;
        migrate_stored_capture(&mut patch);
        Ok(patch)
    }

    /// 在临时目录准备完整设置，覆盖导入验证通过后才能切换到这个文件。
    pub(crate) fn stage_backup_settings(source: &Path, staged: &Path) -> Result<Settings> {
        let patch = Self::read_backup_patch(source)?;
        let next = patched_settings(&Settings::default(), patch)?;
        write_atomic(staged, &next)?;
        Ok(next)
    }

    /// 阻止其它设置写入穿过文件替换，并在事务完成后发布已验证的快照。
    pub(crate) fn install_restored_settings(
        &self,
        next: Settings,
        install: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let mut current = self.current.write().expect("settings poisoned");
        install(&self.path())?;
        *current = next;
        Ok(())
    }

    /// 在发布新数据根之前加载设置，缺失时在目标目录初始化设置文件。
    pub(crate) fn prepare_rebase(dir: PathBuf) -> Result<(PathBuf, Settings)> {
        fs::create_dir_all(&dir).with_context(|| format!("failed to create dir at {dir:?}"))?;
        let path = dir.join(FILENAME);
        let current = match load_from_disk(&path) {
            Some(settings) => settings,
            None => {
                let settings = default_settings_with_system_locale();
                write_atomic(&path, &settings)?;
                settings
            }
        };

        Ok((path, current))
    }

    /// 把已加载的设置和对应文件路径一起应用到活动仓库。
    pub(crate) fn apply_rebase(&self, (path, settings): (PathBuf, Settings)) {
        let mut current = self.current.write().expect("settings poisoned");
        *self.path.write().expect("settings path poisoned") = path;
        *current = settings;
    }

    fn path(&self) -> PathBuf {
        self.path.read().expect("settings path poisoned").clone()
    }
}

const CAPTURE_SIZE_FIELDS: [&str; 3] = ["maxTextMb", "maxImageMb", "maxFileMb"];

fn patched_settings(current: &Settings, patch: serde_json::Value) -> Result<Settings> {
    if !patch.is_object() {
        return Err(anyhow::anyhow!("settings patch must be a JSON object").into());
    }

    if let Some(capture) = patch.pointer("/clipboard/capture") {
        let invalid = CAPTURE_SIZE_FIELDS
            .iter()
            .filter_map(|key| capture.get(*key))
            .any(|value| !value.as_u64().is_some_and(|n| u32::try_from(n).is_ok()));
        if invalid {
            let message = crate::i18n::commands::label(
                current.appearance.language,
                crate::i18n::commands::Key::CaptureSizeInvalid,
            );
            return Err(anyhow::anyhow!(message).into());
        }
    }

    let mut merged =
        serde_json::to_value(current).context("failed to serialize current settings for merge")?;
    deep_merge(&mut merged, patch);
    let next = serde_json::from_value(merged).context("invalid settings patch")?;
    validate_settings(&next)?;

    Ok(next)
}

/// 生成默认设置，并沿用首次启动的系统语言推导规则。
fn default_settings_with_system_locale() -> Settings {
    let mut settings = Settings::default();
    if let Some(tag) = tauri_plugin_os::locale() {
        settings.appearance.language = Language::from_system_locale(&tag);
        log::info!(
            "default settings language from locale {tag}: {:?}",
            settings.appearance.language
        );
    }
    settings
}

/// 返回 `None` 表示主文件不存在（首次启动），调用方据此走「初始化默认」分支；
/// 读取过程中遇到 IO/解析错误会打 warn，并返回 `Settings::default()` 包装在 `Some` 里——
/// 这条路径表示「文件存在但坏了」，不要当成首次启动覆盖系统 locale。
fn load_from_disk(path: &Path) -> Option<Settings> {
    if !path.exists() {
        return None;
    }

    let parsed = (|| -> std::io::Result<Settings> {
        let content = fs::read_to_string(path)?;
        let mut value =
            serde_json::from_str::<serde_json::Value>(&content).map_err(invalid_data)?;
        migrate_stored_capture(&mut value);
        serde_json::from_value::<Settings>(value).map_err(invalid_data)
    })();

    match parsed {
        Ok(settings) => Some(settings),
        Err(err) => {
            log::warn!("settings file {path:?} unreadable, using defaults: {err}");
            Some(Settings::default())
        }
    }
}

/// 解析错误 → `InvalidData` IO 错误（沿用「文件坏了走默认值」的路径语义）。
fn invalid_data(err: serde_json::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, err)
}

/// 读取旧文件和备份时迁移采集选项。试用版保存的小数上取整，避免小于 1 MB 被当成不限。
fn migrate_stored_capture(value: &mut serde_json::Value) {
    let Some(capture) = value
        .pointer_mut("/clipboard/capture")
        .and_then(|node| node.as_object_mut())
    else {
        return;
    };

    for key in CAPTURE_SIZE_FIELDS {
        if let Some(value) = capture.get_mut(key).filter(|v| v.is_f64()) {
            if let Some(mb) = value
                .as_f64()
                .filter(|mb| (0.0..=f64::from(u32::MAX)).contains(mb))
            {
                *value = serde_json::json!(mb.ceil() as u32);
            }
        }
    }

    if capture.contains_key("ocrProvider") {
        capture.remove("ocr");
        return;
    }

    let Some(legacy) = capture.remove("ocr") else {
        return;
    };

    let provider = if legacy.as_bool() == Some(true) {
        "baidu"
    } else {
        "off"
    };
    capture.insert("ocrProvider".to_owned(), serde_json::json!(provider));
    log::info!("settings: migrated legacy ocr switch to provider {provider}");
}

/// 写入策略：把新内容写到 tmp 后 rename 成主文件；rename 在同一文件系统下是原子的。
fn write_atomic(path: &Path, settings: &Settings) -> Result<()> {
    let json = serde_json::to_string_pretty(settings).context("failed to serialize settings")?;

    let tmp = path.with_extension("json.tmp");
    {
        let mut file = fs::File::create(&tmp)
            .with_context(|| format!("failed to create tmp settings at {tmp:?}"))?;
        file.write_all(json.as_bytes())
            .with_context(|| format!("failed to write tmp settings at {tmp:?}"))?;
        file.sync_all()
            .with_context(|| format!("failed to sync tmp settings at {tmp:?}"))?;
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to promote tmp settings to {path:?}"))?;
    Ok(())
}

/// 校验设置之间的跨字段约束，避免非法配置写入磁盘。
fn validate_settings(settings: &Settings) -> Result<()> {
    validate_window_open_group(&settings.clipboard.window.select_group_on_open)?;

    let bindings = [
        &settings.shortcuts.open_clipboard,
        &settings.shortcuts.open_preference,
        &settings.shortcuts.paste_plain,
    ]
    .map(|binding| normalize_shortcut_value(binding));
    for (index, binding) in bindings.iter().enumerate() {
        if !binding.is_empty() && bindings[..index].contains(binding) {
            return Err(AppError::Other(anyhow::anyhow!(
                "global shortcuts must be unique"
            )));
        }
    }

    let native_paste = normalize_shortcut_value(crate::shortcut::NATIVE_PASTE_BINDING);
    if !settings.shortcuts.paste_plain.trim().is_empty() && bindings.contains(&native_paste) {
        return Err(AppError::Other(anyhow::anyhow!(
            "the system paste shortcut must remain available for global plain paste"
        )));
    }

    Ok(())
}

/// 校验打开剪贴板窗口时选中分组的字符串编码，避免非法设置值落盘。
fn validate_window_open_group(value: &str) -> Result<()> {
    if value == WINDOW_OPEN_SELECTION_PRESERVE || value == WINDOW_OPEN_SELECTION_ALL {
        return Ok(());
    }

    let Some(group_id) = value.strip_prefix(WINDOW_OPEN_GROUP_PREFIX) else {
        return Err(AppError::Other(anyhow::anyhow!(
            "open group selection is invalid"
        )));
    };

    if group_id.trim().is_empty() {
        return Err(AppError::Other(anyhow::anyhow!(
            "open group selection is invalid"
        )));
    }

    Ok(())
}

/// 使用注册器的规范键序与修饰键名称比较快捷键。
fn normalize_shortcut_value(value: &str) -> String {
    let value = value.trim();
    value
        .parse::<Shortcut>()
        .map(|shortcut| shortcut.to_string())
        .unwrap_or_else(|_| value.to_ascii_lowercase())
}

fn deep_merge(base: &mut serde_json::Value, patch: serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(patch_map)) => {
            for (k, v) in patch_map {
                match base_map.get_mut(&k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        deep_merge(existing, v);
                    }
                    _ => {
                        base_map.insert(k, v);
                    }
                }
            }
        }
        (slot, patch) => {
            *slot = patch;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：OCR 引擎枚举必须以小写形态跨端往返——前端设置项的取值是
    /// `off` / `system` / `baidu`，变体名大小写曾在真机上导致保存被拒。
    #[test]
    fn ocr_provider_round_trips_lowercase_variants() {
        use crate::settings::OcrProvider;

        for (json, parsed) in [
            ("\"off\"", OcrProvider::Off),
            ("\"system\"", OcrProvider::System),
            ("\"baidu\"", OcrProvider::Baidu),
            ("\"zhipu\"", OcrProvider::Zhipu),
        ] {
            assert_eq!(serde_json::from_str::<OcrProvider>(json).unwrap(), parsed);
            assert_eq!(serde_json::to_string(&parsed).unwrap(), json);
        }
    }

    #[test]
    fn saved_fractional_limits_migrate_without_resetting_other_settings() {
        let mut saved = serde_json::json!({"clipboard":{"capture":{"maxTextMb":0.5,"maxFileMb":2.0,"maxImageMb":0,"html":false}}});
        migrate_stored_capture(&mut saved);
        let settings = patched_settings(&Settings::default(), saved).unwrap();
        assert_eq!(settings.clipboard.capture.max_text_mb, 1);
        assert_eq!(settings.clipboard.capture.max_file_mb, 2);
        assert_eq!(settings.clipboard.capture.max_image_mb, 0);
        assert!(!settings.clipboard.capture.html);
        for (language, hint) in [(Language::ZhCN, "整数"), (Language::EnUS, "whole")] {
            let mut current = settings.clone();
            current.appearance.language = language;
            for value in [
                serde_json::json!(0.5),
                serde_json::json!(-1),
                serde_json::json!(4294967296u64),
            ] {
                let patch = serde_json::json!({"clipboard":{"capture":{"maxFileMb":value}}});
                assert!(patched_settings(&current, patch)
                    .unwrap_err()
                    .to_string()
                    .contains(hint));
            }
        }
    }

    #[test]
    fn migrate_legacy_ocr_maps_bool_to_provider() {
        let mut off = serde_json::json!({"clipboard": {"capture": {"ocr": false}}});
        migrate_stored_capture(&mut off);
        assert_eq!(
            off.pointer("/clipboard/capture/ocrProvider"),
            Some(&serde_json::json!("off"))
        );
        assert!(off.pointer("/clipboard/capture/ocr").is_none());

        let mut on = serde_json::json!({"clipboard": {"capture": {"ocr": true}}});
        migrate_stored_capture(&mut on);
        assert_eq!(
            on.pointer("/clipboard/capture/ocrProvider"),
            Some(&serde_json::json!("baidu"))
        );

        // 新字段已存在：保留新值，仅清理旧字段。
        let mut modern = serde_json::json!(
            {"clipboard": {"capture": {"ocr": true, "ocrProvider": "system"}}}
        );
        migrate_stored_capture(&mut modern);
        assert_eq!(
            modern.pointer("/clipboard/capture/ocrProvider"),
            Some(&serde_json::json!("system"))
        );
        assert!(modern.pointer("/clipboard/capture/ocr").is_none());
    }

    #[test]
    fn deep_merge_overrides_leaves_and_recurses_objects() {
        let mut base = serde_json::json!({
            "general": {"autoStart": false, "trayIcon": true},
            "clipboard": {"history": {"maxCount": 0}},
        });
        let patch = serde_json::json!({
            "general": {"autoStart": true},
            "clipboard": {"history": {"maxCount": 500}},
        });
        deep_merge(&mut base, patch);
        assert_eq!(
            base,
            serde_json::json!({
                "general": {"autoStart": true, "trayIcon": true},
                "clipboard": {"history": {"maxCount": 500}},
            })
        );
    }

    #[test]
    fn deep_merge_replaces_arrays_wholesale() {
        let mut base = serde_json::json!({"itemActions": ["copy", "star", "delete"]});
        let patch = serde_json::json!({"itemActions": ["copy", "pastePlain"]});
        deep_merge(&mut base, patch);
        assert_eq!(
            base,
            serde_json::json!({"itemActions": ["copy", "pastePlain"]})
        );
    }

    #[test]
    fn group_bar_layout_round_trips_legacy_and_new_values() {
        use crate::settings::DisplayLayout;

        for (value, layout) in [
            ("classic", DisplayLayout::Classic),
            ("sideNav", DisplayLayout::SideNav),
            ("right", DisplayLayout::Right),
            ("bottom", DisplayLayout::Bottom),
        ] {
            let settings: Settings = serde_json::from_value(serde_json::json!({
                "clipboard": { "display": { "layout": value } }
            }))
            .unwrap();
            assert_eq!(settings.clipboard.display.layout, layout);
            assert_eq!(
                serde_json::to_value(settings).unwrap()["clipboard"]["display"]["layout"],
                value
            );
        }
    }

    #[test]
    fn validate_settings_rejects_duplicate_global_shortcuts() {
        let mut settings = Settings::default();
        settings.shortcuts.open_preference = settings.shortcuts.open_clipboard.clone();

        assert!(validate_settings(&settings).is_err());
    }

    #[test]
    fn validate_settings_allows_empty_global_shortcuts() {
        let mut settings = Settings::default();
        settings.shortcuts.open_preference = String::new();

        assert!(validate_settings(&settings).is_ok());
    }

    #[test]
    fn validate_settings_rejects_plain_paste_shortcut_conflicts() {
        let duplicate: Settings = serde_json::from_value(serde_json::json!({
            "shortcuts": {
                "openClipboard": "",
                "openPreference": "Control+Shift+K",
                "pastePlain": "Shift+Ctrl+K"
            }
        }))
        .unwrap();

        assert!(validate_settings(&duplicate).is_err());
    }

    #[test]
    fn validate_settings_preserves_the_native_paste_chord_for_plain_paste() {
        let native_paste = if cfg!(target_os = "macos") {
            "Command+V"
        } else {
            "Ctrl+V"
        };
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "shortcuts": { "pastePlain": native_paste }
        }))
        .unwrap();

        assert!(validate_settings(&settings).is_err());
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let partial = r#"{"general": {"autoStart": true}}"#;
        let parsed: Settings = serde_json::from_str(partial).unwrap();
        assert!(parsed.general.auto_start);
        assert!(!parsed.general.run_as_admin);
        assert!(parsed.general.tray_icon, "default kept");
        assert!(!parsed.appearance.reduce_motion);
        assert_eq!(
            parsed.clipboard.display.layout,
            crate::settings::DisplayLayout::Classic
        );
        assert_eq!(parsed.clipboard.capture.max_file_bytes(), None);
        assert!(parsed.clipboard.capture.excluded_file_extensions.is_empty());
        assert_eq!(parsed.shortcuts.open_clipboard, "Alt+C");
        assert!(parsed.shortcuts.paste_plain.is_empty());
        assert_eq!(
            parsed.update.frequency,
            crate::settings::UpdateFrequency::Daily
        );
        assert_eq!(
            parsed.clipboard.content.sort,
            crate::db::models::ClipboardItemSort::UpdatedAt
        );
        assert!(!parsed.clipboard.content.copy_then_hide_window);
        assert!(
            parsed
                .clipboard
                .content
                .delete_favorite_items_only_in_favorite_group
        );
        assert!(!parsed.clipboard.content.delete_favorite_items);
        assert!(parsed.clipboard.content.delete_favorite_confirm);
        assert!(!parsed.clipboard.content.delete_pinned_items);
        assert!(parsed.clipboard.content.delete_pinned_confirm);
        assert!(!parsed.clipboard.content.update_on_reuse);
        assert_eq!(parsed.clipboard.history.cleanup_interval_hours, 0);
        assert!(parsed.clipboard.window.scroll_to_top_on_open);
        assert_eq!(
            parsed.clipboard.window.select_range_on_open,
            crate::settings::WindowOpenRangeSelection::Preserve
        );
        assert_eq!(
            parsed.clipboard.window.select_category_on_open,
            crate::settings::WindowOpenCategorySelection::Preserve
        );
        assert_eq!(
            parsed.clipboard.window.select_group_on_open,
            crate::settings::WINDOW_OPEN_SELECTION_PRESERVE
        );
    }

    #[test]
    fn validate_settings_rejects_invalid_open_group_selection() {
        let mut settings = Settings::default();
        settings.clipboard.window.select_group_on_open = "invalid".to_owned();

        assert!(validate_settings(&settings).is_err());
    }
}
