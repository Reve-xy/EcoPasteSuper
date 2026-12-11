use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, RwLock};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize};

use crate::core::Result;

const STATE_FILENAME: &str = "window-state.json";
/// 主窗口与持久化设置窗口的最小可恢复边长。短生命周期的预览和菜单允许更小尺寸。
const MIN_PERSISTED_WINDOW_SIDE: u32 = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowState {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WindowState {
    /// 存档中的近零尺寸来自原生窗口过渡状态；主窗口和常驻窗口需要完整几何。
    fn is_restorable(&self, label: &str) -> bool {
        let minimum = match label {
            super::CLIPBOARD_WINDOW_LABEL
            | super::PREFERENCE_WINDOW_LABEL
            | super::UPDATE_WINDOW_LABEL
            | super::ONBOARDING_WINDOW_LABEL => MIN_PERSISTED_WINDOW_SIDE,
            _ => 1,
        };
        self.width >= minimum && self.height >= minimum
    }
}

pub struct WindowStateStore {
    path: RwLock<PathBuf>,
    states: Mutex<HashMap<String, WindowState>>,
}

impl WindowStateStore {
    pub fn new(app: &AppHandle) -> Result<Self> {
        let dir = crate::core::paths::state_dir(app)?;

        fs::create_dir_all(&dir).with_context(|| format!("failed to create dir at {dir:?}"))?;

        let path = dir.join(STATE_FILENAME);

        let states = if path.exists() {
            match fs::read_to_string(&path) {
                Ok(content) => serde_json::from_str(&content).unwrap_or_else(|e| {
                    log::warn!("failed to parse window state at {path:?}, using defaults: {e}");
                    HashMap::new()
                }),
                Err(e) => {
                    log::warn!("failed to read window state at {path:?}, using defaults: {e}");
                    HashMap::new()
                }
            }
        } else {
            HashMap::new()
        };

        log::info!("window state store ready at {path:?}");
        Ok(Self {
            path: RwLock::new(path),
            states: Mutex::new(states),
        })
    }

    pub fn save(&self, label: &str, state: WindowState) -> Result<()> {
        if !state.is_restorable(label) {
            return Ok(());
        }

        let mut states = self.states.lock().unwrap_or_else(|poisoned| {
            log::error!("window state mutex poisoned on save, recovering");
            poisoned.into_inner()
        });
        states.insert(label.to_owned(), state);
        let json =
            serde_json::to_string_pretty(&*states).context("failed to serialize window states")?;
        let path = self.path();
        fs::write(&path, json)
            .with_context(|| format!("failed to write window state to {:?}", path))?;
        Ok(())
    }

    pub fn get(&self, label: &str) -> Option<WindowState> {
        let states = self.states.lock().unwrap_or_else(|poisoned| {
            log::error!("window state mutex poisoned on get, recovering");
            poisoned.into_inner()
        });
        states
            .get(label)
            .filter(|state| state.is_restorable(label))
            .cloned()
    }

    /// 在发布新数据根之前加载目标目录的窗口状态。
    pub(crate) fn prepare_rebase(dir: PathBuf) -> Result<(PathBuf, HashMap<String, WindowState>)> {
        fs::create_dir_all(&dir).with_context(|| format!("failed to create dir at {dir:?}"))?;
        let path = dir.join(STATE_FILENAME);
        let states = load_states(&path);

        Ok((path, states))
    }

    /// 把已加载的窗口状态和对应文件路径一起应用到活动仓库。
    pub(crate) fn apply_rebase(
        &self,
        (path, next_states): (PathBuf, HashMap<String, WindowState>),
    ) {
        let mut states = self.states.lock().unwrap_or_else(|poisoned| {
            log::error!("window state mutex poisoned on rebase, recovering");
            poisoned.into_inner()
        });
        *self.path.write().expect("window state path poisoned") = path;
        *states = next_states;
    }

    fn path(&self) -> PathBuf {
        self.path
            .read()
            .expect("window state path poisoned")
            .clone()
    }
}

fn load_states(path: &PathBuf) -> HashMap<String, WindowState> {
    if !path.exists() {
        return HashMap::new();
    }

    match fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_else(|e| {
            log::warn!("failed to parse window state at {path:?}, using defaults: {e}");
            HashMap::new()
        }),
        Err(e) => {
            log::warn!("failed to read window state at {path:?}, using defaults: {e}");
            HashMap::new()
        }
    }
}

/// 读取窗口当前的实时几何（`outer_position` + `inner_size`）并落盘。
/// 在隐藏 / 关闭 / 退出等可靠生命周期点调用即可捕获用户的移动与缩放。
pub fn save_window_state(app: &AppHandle, label: &str) -> Result<()> {
    let window = app
        .get_webview_window(label)
        .ok_or_else(|| anyhow::anyhow!("window not found: {label}"))?;

    if window.is_minimized().map_err(|err| anyhow::anyhow!(err))? {
        return Ok(());
    }

    let pos = window.outer_position().map_err(|e| anyhow::anyhow!(e))?;
    let size = window.inner_size().map_err(|e| anyhow::anyhow!(e))?;

    let store = app.state::<WindowStateStore>();
    store.save(
        label,
        WindowState {
            x: pos.x,
            y: pos.y,
            width: size.width,
            height: size.height,
        },
    )
}

/// 恢复窗口位置；剪贴板窗口使用创建时的固定尺寸，其它窗口恢复存档尺寸。无存档返回 `Ok(false)`。
///
/// 其它窗口恢复合法存档尺寸；位置在恢复前校验是否仍位于可用显示器范围内：
/// 若上次所在显示器已被拔出，则 fallback 到当前光标所在屏幕的中心，
/// 避免窗口出现在不可见的虚拟坐标区域。
pub fn restore_window_state(app: &AppHandle, label: &str) -> Result<bool> {
    let store = app.state::<WindowStateStore>();
    let Some(state) = store.get(label) else {
        return Ok(false);
    };

    let window = app
        .get_webview_window(label)
        .ok_or_else(|| anyhow::anyhow!("window not found: {label}"))?;

    if label != super::CLIPBOARD_WINDOW_LABEL {
        window
            .set_size(PhysicalSize::new(state.width, state.height))
            .map_err(|e| anyhow::anyhow!(e))?;
    }

    let monitors = window
        .available_monitors()
        .map_err(|e| anyhow::anyhow!(e))?;
    let on_screen = monitors.iter().any(|m| {
        let mx = m.position().x;
        let my = m.position().y;
        let mw = m.size().width as i32;
        let mh = m.size().height as i32;
        state.x >= mx && state.x < mx + mw && state.y >= my && state.y < my + mh
    });

    if on_screen {
        window
            .set_position(PhysicalPosition::new(state.x, state.y))
            .map_err(|e| anyhow::anyhow!(e))?;
    } else {
        super::position::center_on_cursor_monitor(&window)?;
    }

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degraded_geometry_does_not_replace_the_last_valid_window_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(STATE_FILENAME);
        let store = WindowStateStore {
            path: RwLock::new(path.clone()),
            states: Mutex::new(HashMap::new()),
        };
        let label = super::super::PREFERENCE_WINDOW_LABEL;
        let valid = WindowState {
            x: 30,
            y: 40,
            width: 960,
            height: 600,
        };
        store.save(label, valid.clone()).unwrap();
        let on_disk = fs::read(&path).unwrap();
        store
            .save(label, WindowState { height: 0, ..valid })
            .unwrap();

        assert_eq!(store.get(label).unwrap().height, 600);
        assert_eq!(fs::read(path).unwrap(), on_disk);
    }

    #[test]
    fn restore_rejects_old_degraded_geometry_and_keeps_small_overlay_states() {
        let directory = tempfile::tempdir().unwrap();
        let label = super::super::PREFERENCE_WINDOW_LABEL;
        let preview = super::super::CLIPBOARD_PREVIEW_WINDOW_LABEL;
        let small = WindowState {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let store = WindowStateStore {
            path: RwLock::new(directory.path().join(STATE_FILENAME)),
            states: Mutex::new(HashMap::from([
                (label.to_owned(), small.clone()),
                (preview.to_owned(), small),
            ])),
        };

        assert!(store.get(label).is_none());
        assert_eq!(store.get(preview).unwrap().width, 1);
    }
}
