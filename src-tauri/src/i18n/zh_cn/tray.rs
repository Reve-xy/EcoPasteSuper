use crate::i18n::keys::TrayKey as Key;

/// 返回简体中文系统托盘菜单文案。
pub fn label(key: Key) -> &'static str {
    match key {
        Key::Preference => "偏好设置",
        Key::DemoMaskOn => "进入演示遮挡",
        Key::DemoMaskOff => "退出演示遮挡",
        Key::StartListening => "开启监听",
        Key::Pause5Min => "暂停监听 5 分钟",
        Key::Pause30Min => "暂停监听 30 分钟",
        Key::StopListening => "停止监听",
        Key::OpenSourceAddress => "开源地址",
        Key::CheckForUpdates => "检查更新",
        Key::Version => "版本",
        Key::Relaunch => "重启应用",
        Key::Exit => "退出应用",

        Key::CloudBackupOk => "云端备份 {time}",

        Key::CloudBackupFail => "云端备份失败 {time}",

        Key::CloudBackupNone => "云端备份未配置",
        Key::CloudSyncOk => "增量同步 {time}",
        Key::CloudSyncFail => "增量同步失败 {time}",
        Key::CloudSyncNone => "增量同步未配置",
    }
}
