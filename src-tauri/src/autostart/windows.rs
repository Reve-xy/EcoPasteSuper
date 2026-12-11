use auto_launch::{AutoLaunch, AutoLaunchBuilder, WindowsEnableMode};

use crate::core::{windows_args, AppError, Result};

use super::AUTO_LAUNCH_ARG;

const WINDOWS_RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
const WINDOWS_STARTUP_APPROVED_RUN_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const WIN32_ERROR_FILE_NOT_FOUND: u32 = 2;
const WIN32_ERROR_ACCESS_DENIED: u32 = 5;

pub(super) struct PlatformAutostart {
    inner: AutoLaunch,
    /// Run 键里应有的命令行，启动对齐时据此判断现有条目是否已经正确。
    run_command: String,
}

impl PlatformAutostart {
    pub(super) fn new(app_name: &str, exe_path: &str) -> Result<Self> {
        let quoted_exe_path = windows_args::quote_arg(exe_path);
        let mut builder = AutoLaunchBuilder::new();
        builder
            .set_app_name(app_name)
            .set_app_path(&quoted_exe_path)
            .set_args(&[AUTO_LAUNCH_ARG])
            .set_windows_enable_mode(WindowsEnableMode::CurrentUser);

        let inner = builder.build().map_err(|err| {
            log::error!("autostart init: build AutoLaunch failed: {err}");
            AppError::Other(anyhow::anyhow!("{err}"))
        })?;

        Ok(Self {
            inner,
            run_command: format!("{quoted_exe_path} {AUTO_LAUNCH_ARG}"),
        })
    }

    pub(super) fn is_enabled(&self) -> Result<bool> {
        self.inner.is_enabled().map_err(|err| {
            log::error!("autostart is_enabled failed: {err}");
            AppError::Other(anyhow::anyhow!("{err}"))
        })
    }

    pub(super) fn set_enabled(&self, enabled: bool) -> Result<()> {
        if enabled {
            if keep_existing_system_run_entry_if_needed(self.inner.get_app_name())? {
                return Ok(());
            }

            return self.inner.enable().map_err(|err| {
                log::error!("autostart enable failed: {err}");
                AppError::Other(anyhow::anyhow!("{err}"))
            });
        }

        cleanup_windows_run_entries(self.inner.get_app_name())
    }

    /// 启动时把系统里的自启项对齐到设置。
    ///
    /// 开启时只保证 Run 键里有正确的命令行，不经过 [`Self::set_enabled`]：
    /// `auto-launch` 的 `enable()` 会把 `StartupApproved\Run` 强写成「已启用」，
    /// 用户在任务管理器里手动禁用的开机启动会在每次启动时被重新打开。
    pub(super) fn align_enabled(&self, enabled: bool) -> Result<()> {
        if !enabled {
            return self.set_enabled(false);
        }

        let app_name = self.inner.get_app_name();
        // HKLM 条目无权删除时保持它作为唯一入口，与 set_enabled 的处理一致。
        if keep_existing_system_run_entry_if_needed(app_name)? {
            return Ok(());
        }

        if read_current_user_run_entry(app_name)?.as_deref() == Some(self.run_command.as_str()) {
            return Ok(());
        }

        write_current_user_run_entry(app_name, &self.run_command)
            .map_err(|err| registry_app_error("write current-user autostart entry", err))
    }
}

fn read_current_user_run_entry(app_name: &str) -> Result<Option<String>> {
    use windows_registry::CURRENT_USER;

    match CURRENT_USER
        .open(WINDOWS_RUN_KEY)
        .and_then(|key| key.get_string(app_name))
    {
        Ok(value) => Ok(Some(value)),
        Err(err) if registry_error_is_file_not_found(&err) => Ok(None),
        Err(err) => Err(registry_app_error("read current-user autostart entry", err)),
    }
}

fn write_current_user_run_entry(
    app_name: &str,
    command: &str,
) -> std::result::Result<(), windows_result::Error> {
    use windows_registry::CURRENT_USER;

    CURRENT_USER
        .create(WINDOWS_RUN_KEY)?
        .set_string(app_name, command)
}

fn keep_existing_system_run_entry_if_needed(app_name: &str) -> Result<bool> {
    if !system_run_entry_exists(app_name)? {
        return Ok(false);
    }

    match cleanup_system_run_entry(app_name) {
        Ok(()) => Ok(false),
        Err(err) if registry_error_is_access_denied(&err) => {
            cleanup_current_user_run_entry(app_name)?;
            log::warn!(
                "autostart: HKLM Run entry exists but cannot be removed; keeping it as the only startup entry"
            );
            Ok(true)
        }
        Err(err) => Err(registry_app_error("remove system autostart entry", err)),
    }
}

fn system_run_entry_exists(app_name: &str) -> Result<bool> {
    use windows_registry::LOCAL_MACHINE;

    match LOCAL_MACHINE
        .open(WINDOWS_RUN_KEY)
        .and_then(|key| key.get_string(app_name))
    {
        Ok(_) => Ok(true),
        Err(err) if registry_error_is_file_not_found(&err) => Ok(false),
        Err(err) => Err(registry_app_error("read system autostart entry", err)),
    }
}

fn cleanup_system_run_entry(app_name: &str) -> std::result::Result<(), windows_result::Error> {
    use windows_registry::LOCAL_MACHINE;

    cleanup_run_entry(LOCAL_MACHINE, app_name)?;
    cleanup_startup_approved_entry(LOCAL_MACHINE, app_name);
    Ok(())
}

fn cleanup_current_user_run_entry(app_name: &str) -> Result<()> {
    use windows_registry::CURRENT_USER;

    cleanup_run_entry(CURRENT_USER, app_name)
        .map_err(|err| registry_app_error("remove current-user autostart entry", err))?;
    cleanup_startup_approved_entry(CURRENT_USER, app_name);
    Ok(())
}

fn cleanup_windows_run_entries(app_name: &str) -> Result<()> {
    cleanup_current_user_run_entry(app_name)?;
    // 非管理员进程以写权限打开 HKLM Run 必然 ACCESS_DENIED；先只读探测条目是否真的
    // 存在，绝大多数机器上不存在，直接视为清理完成，避免每次启动都刷错误日志。
    if !system_run_entry_exists(app_name)? {
        return Ok(());
    }
    match cleanup_system_run_entry(app_name) {
        Ok(()) => Ok(()),
        Err(err) if registry_error_is_access_denied(&err) => {
            // 与 enable 路径同理：管理员安装遗留的 HKLM 条目无权删除时容忍，
            // 当前用户条目已清理干净，开机自启状态与设置一致。
            log::debug!("autostart: HKLM Run entry exists but cannot be removed: {err}");
            Ok(())
        }
        Err(err) => Err(registry_app_error("remove system autostart entry", err)),
    }
}

fn cleanup_run_entry(
    root_key: &windows_registry::Key,
    app_name: &str,
) -> std::result::Result<(), windows_result::Error> {
    match root_key
        .options()
        .write()
        .open(WINDOWS_RUN_KEY)
        .and_then(|key| key.remove_value(app_name))
    {
        Ok(()) => Ok(()),
        Err(err) if registry_error_is_file_not_found(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

fn cleanup_startup_approved_entry(root_key: &windows_registry::Key, app_name: &str) {
    match root_key
        .options()
        .write()
        .open(WINDOWS_STARTUP_APPROVED_RUN_KEY)
        .and_then(|key| key.remove_value(app_name))
    {
        Ok(()) => {}
        Err(err) if registry_error_is_file_not_found(&err) => {}
        Err(err) => {
            log::debug!("autostart: cleanup StartupApproved value failed: {err}");
        }
    }
}

fn registry_error_is_access_denied(err: &windows_result::Error) -> bool {
    err.code() == windows_result::WIN32_ERROR(WIN32_ERROR_ACCESS_DENIED).into()
}

fn registry_error_is_file_not_found(err: &windows_result::Error) -> bool {
    err.code() == windows_result::WIN32_ERROR(WIN32_ERROR_FILE_NOT_FOUND).into()
}

fn registry_app_error(action: &str, err: windows_result::Error) -> AppError {
    log::error!("autostart: {action} failed: {err}");
    AppError::Other(anyhow::anyhow!("{err}"))
}
