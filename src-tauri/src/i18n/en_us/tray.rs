use crate::i18n::keys::TrayKey as Key;

/// 返回美式英文系统托盘菜单文案。
pub fn label(key: Key) -> &'static str {
    match key {
        Key::Preference => "Preference",
        Key::DemoMaskOn => "Enable Demo Mask",
        Key::DemoMaskOff => "Disable Demo Mask",
        Key::StartListening => "Start Listening",
        Key::Pause5Min => "Pause for 5 minutes",
        Key::Pause30Min => "Pause for 30 minutes",
        Key::StopListening => "Stop Listening",
        Key::OpenSourceAddress => "Open Source Address",
        Key::CheckForUpdates => "Check for Updates",
        Key::Version => "Version",
        Key::Relaunch => "Relaunch",
        Key::Exit => "Exit",

        Key::CloudBackupOk => "Cloud backup {time}",

        Key::CloudBackupFail => "Cloud backup failed {time}",

        Key::CloudBackupNone => "Cloud backup not configured",
        Key::CloudSyncOk => "Sync {time}",
        Key::CloudSyncFail => "Sync failed {time}",
        Key::CloudSyncNone => "Sync not configured",
    }
}
