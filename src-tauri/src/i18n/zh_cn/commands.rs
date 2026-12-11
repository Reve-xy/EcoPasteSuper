use crate::i18n::keys::CommandKey as Key;

/// 返回简体中文 Tauri 命令错误根因文案。
pub fn label(key: Key) -> &'static str {
    match key {
        Key::CaptureSizeInvalid => "大小需填写 0 到 4294967295 之间的整数（MB），0 表示不限。",
        Key::DragSourceFilesMissing => "拖拽源文件已不存在",
        Key::DragImageMissing => "图片文件已不存在",
        Key::DragTextEmpty => "文本内容为空",
        #[cfg(target_os = "linux")]
        Key::DragTextUnavailable => "Linux 暂不支持拖出文本，可复制后粘贴",
        #[cfg(target_os = "linux")]
        Key::ClipboardFilePathUnavailable => "文件路径在此 Linux 设备上不可用",
        Key::ExternalUrlUnsupported => "只能打开 http 或 https 开头的链接",
        #[cfg(target_os = "windows")]
        Key::ClipboardBusy => "系统剪贴板正被其他程序占用",
        #[cfg(target_os = "windows")]
        Key::ClipboardImageUnreadable => "存盘的图片已损坏，无法解码",
        #[cfg(target_os = "windows")]
        Key::ClipboardImageWriteFailed => "图片写不进系统剪贴板",
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandIntegrationUnavailable => {
            "GNOME Wayland 集成当前不可用，请在诊断恢复中检查"
        }
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandClipboardWriteFailed => {
            "GNOME 未接受剪贴板写入，请在 EcoPasteSuper 窗口中重试"
        }
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandManualPasteRequired => "请确认剪贴板内容，再切换到目标窗口手动粘贴",
        #[cfg(target_os = "linux")]
        Key::GnomeWaylandSetupFailed => "无法准备 GNOME Wayland 集成",
        Key::EditSensitiveTextHidden => "该条敏感文本已隐藏",
        Key::EditTextUnavailable => "该条文本记录已不可用",
        Key::PasteQueueItemMissing => "记录已不存在，已从粘贴队列移除",
        Key::PasteTargetUnavailable => "内容已复制到剪贴板，请切换到目标窗口后手动粘贴",
        #[cfg(target_os = "macos")]
        Key::PastePermissionMissing => {
            "内容已复制到剪贴板，可手动粘贴，或授予 EcoPasteSuper 辅助功能权限后使用自动粘贴"
        }
        Key::CloudEndpointRequired => "请填写服务端点（以 http:// 或 https:// 开头）",
        Key::CloudBucketRequired => "请填写存储桶",
        Key::CloudCredentialsRequired => "请填写访问密钥 ID 与访问密钥",
        Key::CloudWebdavEndpointRequired => {
            "请填写 WebDAV 服务器地址（以 http:// 或 https:// 开头）"
        }
        Key::CloudWebdavCredentialsRequired => "请填写 WebDAV 账号与应用密码",
        Key::CloudBackupPasswordTooShort => "备份密码至少需要 8 个字符",
        Key::CloudConnectionFailed => "无法连接云端存储",
        Key::CloudSyncBusy => "云同步或数据目录正在使用，请等本轮操作完成",
        Key::CloudSyncScopeInvalid => "请选择至少一个类别并检查自动同步间隔",
        Key::CloudScheduleInvalid => "请输入有效的间隔、每日时间或 Cron 表达式",
        Key::CloudSnapshotInvalid => "请选择至少一种备份类别，并检查要备份的内容",
        Key::CloudBackupBusy => "正在创建云备份，请稍后再试",
        Key::CloudTargetChanged => "当前同步目标已切换，请重新打开设置",
        Key::CloudPreferencesInvalid => "云端偏好文件无效，请重新上传",
        Key::CloudPreferencesMissing => "当前目标还没有上传偏好设置",
        Key::CloudPreferencesChanged => "云端偏好已更新，请重新查看后再应用",
        Key::CloudSyncDataTooLarge => "同步数据超出大小限制",
        Key::SyncConfigFileInvalid => "同步配置文件无效或版本不受支持",
        Key::SyncConfigFileTooLarge => "同步配置文件超过 64 KB",
        Key::SyncConfigKindMismatch => "请选择与当前连接类型一致的配置文件",
        Key::SyncConfigPasswordTooShort => "配置文件密码至少需要 12 个字符",
        Key::SyncConfigReadFailed => "无法读取配置文件，请检查文件路径和权限",
        Key::SyncConfigStoredUnavailable => "无法读取本机凭据，请检查系统凭据管理器",
        Key::SyncConfigUnlockFailed => "配置文件密码不正确或文件已损坏",
        Key::SyncConfigWriteFailed => "无法生成配置文件，请检查目标目录和写入权限",
        Key::CloudSyncFileUpload => "无法上传文件原件",
        Key::CloudSyncFileDownload => "无法还原云端文件原件",
        Key::CloudSyncFileLimit => "云端文件包超过 64 MiB",
        Key::CloudSyncFileFolder => "接收设备的下载目录不可用",
        Key::BackupPasswordRequired => "请输入备份密码",
        Key::BackupPasswordTooShort => "备份密码至少需要 8 个字符",
        Key::BackupPlainWithPassword => "明文备份不应包含密码",
        Key::BackupTargetRequired => "请选择备份保存位置",
        Key::BackupExtensionMismatch => "备份文件后缀不正确，应为",
        Key::BackupFileRequired => "请选择 .ecopastebak 备份文件",
        Key::BackupFileInvalid => "不是有效的 EcoPaste 备份文件",
        Key::BackupHeaderInvalid => "备份文件头无效",
        Key::EncryptedHeaderInvalid => "加密备份文件头无效",
        Key::BackupEncryptionUnsupported => "暂不支持该备份加密格式",
        Key::BackupFormatVersionUnsupported => "暂不支持该备份格式版本",
        Key::BackupPasswordWrong => "备份密码不正确或文件已损坏",
        Key::BackupManifestMissing => "备份文件缺少 manifest.json",
        Key::BackupDatabaseMissing => "备份文件缺少历史数据库",
        Key::BackupDatabaseInvalid => "备份里的历史数据库损坏或版本不兼容",
        Key::BackupSettingsMissing => "备份文件缺少设置文件",
        Key::BackupSettingsInvalid => "备份里的偏好设置无效或无法写入",
        Key::HistoryCleanupChanged => "保留设置或待清理记录已变化，请重新输入并确认",
        Key::SyncObjectInvalid => "同步对象格式无效",
        Key::SyncHeaderInvalid => "同步对象头无效",
        Key::SyncListFailed => "列出同步增量失败",
        Key::TransferInvalidSettings => "请检查设备名称、监听端口和推送范围，最多保存五台设备",
        Key::TransferInvalidAddress => "请输入设备显示的局域网 IPv4 接收地址及端口",
        Key::TransferInvalidToken => "访问令牌无效，请从接收设备重新复制",
        Key::TransferInvalidPairing => "请粘贴接收设备复制的完整配对信息",
        Key::TransferMissingDevice => "请先添加并选择一台发送设备",
        Key::TransferMissingContent => "原始内容或文件已不存在",
        Key::TransferDisabled => "直传接收服务或数据目录当前不可用",
        Key::TransferUnreachable => "无法连接接收设备，请确认两台设备在同一局域网且接收服务已开启",
        Key::TransferPortUnavailable => "监听端口不可用，请换一个端口",
        Key::TransferRejected => "接收设备未接受内容，请检查对端采集类型和大小限制",
        Key::TransferUnreadable => "直传数据格式无效或文件名无法跨设备使用",
        Key::TransferTooLarge => "超过单次直传的 64 MiB 上限或接收设备的采集限制",
        Key::TransferBusy => "设备直传正在处理其他内容，请稍后重试",
        Key::TransferInternal => "直传数据或凭据无法读取或保存",
        Key::SyncImageStoreUnavailable => "同步图片存储不可用",
        Key::SyncImageDownloadFailed => "下载同步图片失败",
        Key::SyncImageReadFailed => "读取同步图片失败",
        Key::CloudListFailed => "列出云端备份失败",
        Key::CloudUploadFailed => "云端备份上传失败",
        Key::CloudDownloadFailed => "下载云端备份失败",
        Key::CloudReadFailed => "读取云端备份失败",
        Key::CloudDeleteFailed => "删除云端备份失败",
    }
}
