use tauri::{PhysicalPosition, PhysicalSize, WebviewWindow};

use crate::core::Result;
use crate::settings::WindowPosition;

struct MonitorInfo {
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    #[cfg(target_os = "windows")]
    scale_factor: f64,
}

fn monitor_from_cursor(
    window: &WebviewWindow,
) -> Result<Option<(MonitorInfo, PhysicalPosition<f64>)>> {
    let cursor = window.cursor_position().map_err(|e| anyhow::anyhow!(e))?;

    // Windows 的光标坐标与显示器范围都是物理像素，直接匹配。先除以缩放比例反而出错：
    // 主屏缩放大于 100% 时，副屏坐标会被换算回主屏范围，窗口落回主屏。
    #[cfg(not(target_os = "macos"))]
    let point = cursor;
    // macOS 的 monitor_from_point 按逻辑坐标匹配，需要换算。
    #[cfg(target_os = "macos")]
    let point = {
        let scale = window.scale_factor().map_err(|e| anyhow::anyhow!(e))?;
        cursor.to_logical::<f64>(scale)
    };

    let monitor = window
        .monitor_from_point(point.x, point.y)
        .map_err(|e| anyhow::anyhow!(e))?;

    let Some(monitor) = monitor else {
        return Ok(None);
    };

    Ok(Some((
        MonitorInfo {
            position: *monitor.position(),
            size: *monitor.size(),
            #[cfg(target_os = "windows")]
            scale_factor: monitor.scale_factor(),
        },
        cursor,
    )))
}

pub fn position_window(window: &WebviewWindow, position: WindowPosition) -> Result<()> {
    let Some((monitor, cursor)) = monitor_from_cursor(window)? else {
        return Ok(());
    };

    match position {
        WindowPosition::Remember => {}
        WindowPosition::FollowCursor => apply_follow(window, &monitor, &cursor)?,
        WindowPosition::Center => apply_center(window, &monitor)?,
    }

    Ok(())
}

fn apply_follow(
    window: &WebviewWindow,
    monitor: &MonitorInfo,
    cursor: &PhysicalPosition<f64>,
) -> Result<()> {
    let win_size = window_size_on_monitor(window, monitor)?;
    let position = follow_position(monitor, cursor, win_size);
    window
        .set_position(position)
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(())
}

/// 跟随光标时，将目标屏上的窗口范围限制在显示器边界内。
fn follow_position(
    monitor: &MonitorInfo,
    cursor: &PhysicalPosition<f64>,
    win_size: PhysicalSize<f64>,
) -> PhysicalPosition<i32> {
    let mon_x = monitor.position.x as f64;
    let mon_y = monitor.position.y as f64;
    let max_x = mon_x + (monitor.size.width as f64 - win_size.width).max(0.0);
    let max_y = mon_y + (monitor.size.height as f64 - win_size.height).max(0.0);

    PhysicalPosition::new(
        cursor.x.clamp(mon_x, max_x).round() as i32,
        cursor.y.clamp(mon_y, max_y).round() as i32,
    )
}

/// 将窗口居中到当前光标所在显示器。
/// 用于存档位置已失效（显示器被拔出）时的 fallback。
pub(super) fn center_on_cursor_monitor(window: &WebviewWindow) -> Result<()> {
    let Some((monitor, _)) = monitor_from_cursor(window)? else {
        return Ok(());
    };
    apply_center(window, &monitor)
}

fn apply_center(window: &WebviewWindow, monitor: &MonitorInfo) -> Result<()> {
    let win_size = window_size_on_monitor(window, monitor)?;
    let mon_x = monitor.position.x as f64;
    let mon_y = monitor.position.y as f64;
    let mon_w = monitor.size.width as f64;
    let mon_h = monitor.size.height as f64;

    let x = mon_x + (mon_w - win_size.width).max(0.0) / 2.0;
    let y = mon_y + (mon_h - win_size.height).max(0.0) / 2.0;

    window
        .set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
        .map_err(|e| anyhow::anyhow!(e))?;
    Ok(())
}

/// Windows 跨屏时系统保留窗口逻辑尺寸，定位前先换算目标屏的物理尺寸。
fn window_size_on_monitor(
    window: &WebviewWindow,
    _monitor: &MonitorInfo,
) -> Result<PhysicalSize<f64>> {
    let size = window.inner_size().map_err(|e| anyhow::anyhow!(e))?;

    #[cfg(target_os = "windows")]
    {
        let scale = window.scale_factor().map_err(|e| anyhow::anyhow!(e))?;
        Ok(scale_window_size(size, scale, _monitor.scale_factor))
    }

    #[cfg(not(target_os = "windows"))]
    Ok(PhysicalSize::new(
        f64::from(size.width),
        f64::from(size.height),
    ))
}

#[cfg(target_os = "windows")]
fn scale_window_size(
    size: PhysicalSize<u32>,
    current_scale: f64,
    target_scale: f64,
) -> PhysicalSize<f64> {
    size.to_logical::<f64>(current_scale)
        .to_physical(target_scale)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn cross_dpi_follow_uses_target_size_and_negative_monitor_origin() {
        let monitor = MonitorInfo {
            position: PhysicalPosition::new(-1920, -100),
            size: PhysicalSize::new(1920, 1200),
            scale_factor: 2.0,
        };
        let size = scale_window_size(PhysicalSize::new(360, 500), 1.0, monitor.scale_factor);
        assert_eq!(size, PhysicalSize::new(720.0, 1000.0));
        assert_eq!(
            follow_position(&monitor, &PhysicalPosition::new(-10.0, 1060.0), size),
            PhysicalPosition::new(-720, 100)
        );
        assert_eq!(
            scale_window_size(PhysicalSize::new(720, 1000), 2.0, 1.0),
            PhysicalSize::new(360.0, 500.0)
        );
    }
}
