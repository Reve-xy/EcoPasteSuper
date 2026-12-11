mod admin;
mod autostart;
mod backup;
mod clipboard;
mod commands;
mod core;
mod db;
mod device_transfer;
mod drag_out;
#[cfg(target_os = "linux")]
mod gnome_wayland;
mod i18n;
#[cfg(target_os = "windows")]
mod keyboard;
mod keystroke;
mod menu;
#[cfg(target_os = "windows")]
mod mouse;
mod settings;
mod shortcut;
mod tray;
mod update;
mod window;

use tauri::{Manager, WindowEvent};

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    admin::handle_startup_auto_elevation();

    // Webview target 把日志回灌到前端 devtools console，只在 dev 启用；
    // 生产环境只落 LogDir 文件；Stdout 仅在 debug 启用，避免 Windows Release stdout 缓冲区阻塞，也避免向用户的 webview console 喷日志。
    let mut log_targets = vec![tauri_plugin_log::Target::new(
        tauri_plugin_log::TargetKind::LogDir { file_name: None },
    )];
    if cfg!(debug_assertions) {
        log_targets.push(tauri_plugin_log::Target::new(
            tauri_plugin_log::TargetKind::Stdout,
        ));
        log_targets.push(tauri_plugin_log::Target::new(
            tauri_plugin_log::TargetKind::Webview,
        ));
    }

    let log_plugin = tauri_plugin_log::Builder::new()
        .level(if cfg!(debug_assertions) {
            log::LevelFilter::Debug
        } else {
            log::LevelFilter::Warn
        })
        .targets(log_targets)
        .build();

    let builder = tauri::Builder::default();
    #[cfg(target_os = "windows")]
    // WebView2 聚焦时取消 Tao 的 Raw Input 注册，让低层 Win+V 钩子继续接收事件。
    let builder = builder.device_event_filter(tauri::DeviceEventFilter::Always);
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(
            |app_handle, argv, _cwd| {
                if let Some(path) = backup::backup_path_from_args(&argv) {
                    if let Err(err) = backup::emit_received_backup(
                        app_handle,
                        path,
                        backup::BackupReceiveSource::OpenFile,
                    ) {
                        log::error!("receive backup from second instance failed: {err:?}");
                    }
                    return;
                }

                // 登录时历史遗留的多个启动项可能并发拉起实例。第二实例只负责退出，
                // 不应按用户手动重复打开处理，否则会意外显示偏好设置窗口。
                if autostart::is_autostart_launch(&argv) {
                    return;
                }

                if let Err(err) = show_default_foreground_window(app_handle) {
                    log::error!("show foreground window on second instance failed: {err:?}");
                }
            },
        ))
        .plugin(log_plugin)
        .plugin(tauri_plugin_os::init());
    #[cfg(not(target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());
    #[cfg(target_os = "linux")]
    let builder = if gnome_wayland::is_wayland() {
        builder
    } else {
        builder.plugin(tauri_plugin_global_shortcut::Builder::new().build())
    };

    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_plugin_macos_permissions::init());

    let updater_plugin = match update::public_key_override() {
        Some(pubkey) => tauri_plugin_updater::Builder::new().pubkey(pubkey).build(),
        None => tauri_plugin_updater::Builder::new().build(),
    };

    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(updater_plugin)
        .plugin(core::prevent_default::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_run_as_admin_status,
            commands::set_run_as_admin,
            commands::restart_as_admin,
            commands::read_clipboard,
            commands::list_clipboard_items,
            commands::open_external_url,
            commands::list_clipboard_groups,
            commands::create_clipboard_group,
            commands::update_clipboard_group,
            commands::update_clipboard_groups_layout,
            commands::delete_clipboard_group,
            commands::import_clipboard_group_svg,
            commands::get_clipboard_item,
            commands::get_baidu_ocr_config,
            commands::set_baidu_ocr_config,
            commands::test_baidu_ocr_connection,
            commands::clear_baidu_ocr_config,
            commands::get_zhipu_ocr_config,
            commands::set_zhipu_ocr_config,
            commands::test_zhipu_ocr_connection,
            commands::clear_zhipu_ocr_config,
            commands::list_clipboard_apps,
            commands::list_all_apps,
            commands::add_clipboard_app_from_path,
            commands::delete_unreferenced_clipboard_apps,
            commands::get_clipboard_preview_payload,
            commands::play_copy_sound,
            commands::get_clipboard_image_path,
            commands::get_clipboard_app_icon_path,
            commands::save_clipboard_image_to_file,
            commands::get_file_icon_path,
            commands::write_to_clipboard,
            commands::write_text_to_clipboard,
            commands::write_color_to_clipboard,
            #[cfg(target_os = "windows")]
            commands::run_clipboard_command,
            commands::paste_text,
            commands::paste_clipboard_item,
            commands::start_drag_clipboard_item,
            commands::toggle_clipboard_item_favorite,
            commands::toggle_clipboard_item_pinned,
            commands::delete_clipboard_item,
            commands::delete_clipboard_items,
            commands::set_clipboard_items_favorite,
            commands::set_clipboard_items_group,
            commands::clear_clipboard_items,
            commands::get_storage_type_stats,
            commands::get_clipboard_statistics,
            commands::get_clipboard_sync_status,
            commands::get_device_transfer,
            commands::save_device_transfer_preferences,
            commands::save_device_transfer_peer,
            commands::remove_device_transfer_peer,
            commands::copy_device_transfer_details,
            commands::parse_device_transfer_pairing,
            commands::check_device_transfer_item,
            commands::retry_device_transfer,
            commands::open_device_transfer_files,
            commands::send_device_transfer,
            commands::export_sync_config,
            commands::import_sync_config,
            commands::clear_clipboard_statistics,
            commands::get_storage_breakdown,
            commands::vacuum_database,
            commands::preview_clipboard_cleanup_by_types,
            commands::delete_clipboard_items_by_types,
            commands::prepare_clipboard_selection,
            commands::merge_clipboard_items_to_text,
            commands::get_paste_queue,
            commands::clean_link_params,
            commands::get_demo_mask_state,
            commands::set_demo_mask_state,
            commands::extend_paste_queue,
            commands::remove_paste_queue_entries,
            commands::reorder_paste_queue,
            commands::paste_next_from_queue,
            commands::undo_clipboard_delete,
            commands::list_recycle_items,
            commands::restore_recycle_item,
            commands::purge_recycle_items,
            commands::set_clipboard_item_expiry,
            commands::process_expired_clipboard_items,
            commands::recognize_clipboard_image,
            commands::update_clipboard_item_note,
            commands::update_clipboard_item_content,
            commands::get_clipboard_editable_text,
            commands::update_clipboard_favorite_order,
            commands::update_clipboard_item_group,
            commands::open_clipboard_item_link,
            commands::clean_clipboard_item_link,
            commands::reveal_clipboard_item,
            commands::show_window,
            commands::hide_window,
            commands::show_context_submenu,
            commands::hide_context_submenu,
            commands::hide_context_menus,
            commands::context_menu_rendered,
            commands::get_context_menu_payload,
            commands::get_context_submenu_payload,
            commands::toggle_window,
            commands::notify_window_ready,
            commands::set_window_dirty,
            commands::acquire_window_keepalive,
            commands::release_window_keepalive,
            commands::get_window_lifecycle_snapshot,
            commands::open_preference_with_highlight,
            commands::take_pending_preference_highlight,
            commands::open_update_window,
            commands::open_onboarding,
            commands::set_onboarding_step,
            commands::finish_onboarding,
            commands::detect_legacy_data,
            commands::import_legacy_data,
            commands::show_taskbar_icon,
            commands::position_window,
            commands::set_clipboard_window_pinned,
            commands::set_clipboard_window_auto_hide_suspended,
            commands::set_clipboard_window_editing,
            commands::set_clipboard_window_batch_mode,
            #[cfg(target_os = "windows")]
            commands::set_clipboard_window_text_selection,
            commands::show_clipboard_preview,
            commands::clipboard_preview_rendered,
            commands::close_clipboard_preview,
            commands::get_clipboard_preview_state,
            commands::get_settings,
            #[cfg(target_os = "linux")]
            gnome_wayland::installation::get_gnome_wayland_status,
            #[cfg(target_os = "linux")]
            gnome_wayland::installation::setup_gnome_wayland,
            commands::suspend_global_shortcuts,
            commands::get_global_shortcut_conflicts,
            commands::resume_global_shortcuts,
            commands::update_settings,
            commands::reset_settings,
            commands::preview_history_cleanup,
            commands::apply_history_limit,
            commands::export_history_backup,
            commands::inspect_history_backup,
            commands::take_pending_backup,
            commands::import_history_backup,
            commands::get_s3_backup_config,
            commands::set_s3_backup_config,
            commands::update_cloud_sync,
            commands::test_cloud_sync_connection,
            commands::clear_s3_backup_config,
            commands::test_s3_connection,
            commands::s3_backup_now,
            commands::sync_clipboard_now,
            commands::list_s3_backups,
            commands::upload_cloud_preferences,
            commands::preview_cloud_preferences,
            commands::apply_cloud_preferences,
            commands::restore_s3_backup,
            commands::delete_s3_backup,
            commands::get_storage_usage,
            commands::get_storage_location,
            commands::change_storage_location,
            commands::reset_storage_location,
            commands::clean_resource_cache,
            commands::open_preference_directory,
            commands::get_autostart,
            commands::set_autostart,
            commands::get_update_status,
            commands::check_for_updates,
            commands::has_update_github_token,
            commands::save_update_github_token,
            commands::download_update,
            commands::install_update,
            commands::skip_update_version,
            menu::clipboard_item::popup_clipboard_item_menu,
        ])
        .on_menu_event(|app, event| {
            menu::clipboard_item::handle_menu_event(app, event.id().as_ref());
        })
        .setup(move |app| {
            if let Err(err) = core::credentials::init() {
                log::warn!("credential store initialization failed: {err}");
            }

            let handle = app.handle().clone();

            core::paths::init(&handle)?;
            backup::recover_pending_overwrite(&core::paths::app_data_dir(&handle)?)?;

            // macOS：plugin 必须在 to_panel 前注册。
            #[cfg(target_os = "macos")]
            window::macos::register_plugin(&handle);

            let window_state_store = window::WindowStateStore::new(&handle).map_err(|err| {
                log::error!("window state store initialization failed: {err:?}");
                err
            })?;
            handle.manage(window_state_store);

            handle.manage(window::lifecycle::WindowLifecycleManager::new());
            handle.manage(crate::commands::DemoMaskState::default());
            handle.manage(crate::db::metrics::CategoryGapRegistry::default());
            update::init(&handle);

            let settings = settings::init(&handle).map_err(|err| {
                log::error!("settings initialization failed: {err:?}");
                err
            })?;

            let handle_db = handle.clone();
            tauri::async_runtime::block_on(async move {
                let pool = db::init(&handle_db).await.map_err(|err| {
                    log::error!("database initialization failed: {err:?}");
                    err
                })?;
                handle_db.manage(db::DatabaseState::new(pool));
                device_transfer::init(&handle_db);
                clipboard::init(&handle_db)?;
                Ok::<_, anyhow::Error>(())
            })?;

            shortcut::init(&handle, &settings.shortcuts).map_err(|err| {
                log::error!("global shortcut initialization failed: {err:?}");
                err
            })?;
            #[cfg(target_os = "linux")]
            gnome_wayland::init(&handle);

            autostart::init(&handle).map_err(|err| {
                log::error!("autostart initialization failed: {err:?}");
                err
            })?;
            // 回落状态下的设置来自默认目录，不代表用户意图：不能拿它去改开机启动项。
            if core::paths::is_storage_fallback_active(&handle) {
                log::info!("autostart sync skipped: storage fallback active");
            } else if let Err(err) = autostart::sync_enabled(&handle, settings.general.auto_start) {
                log::warn!("autostart setting sync failed: {err}");
            }

            // S3 云端备份调度：低频轮询配置间隔，到点静默备份。
            backup::s3::spawn_scheduler(handle.clone());

            // 拼音检索列回填：老数据升级后补「全拼+首字母」索引（一次性，后台执行）。
            {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    let pool = handle.state::<crate::db::DatabaseState>().pool().await;
                    match crate::db::items::backfill_pinyin(&pool).await {
                        Ok(count) if count > 0 => {
                            log::info!("pinyin index backfilled for {count} items");
                        }
                        Ok(_) => {}
                        Err(err) => log::warn!("pinyin index backfill failed: {err}"),
                    }
                    // 使用统计日桶修剪（S01）：保留 365 天，失败不阻断启动。
                    crate::commands::stats::prune_metrics_on_startup(&pool).await;
                    // 回收站与到期条目由历史清理调度器处理。
                });
            }

            if let Err(err) = tray::init(&handle, &settings) {
                log::error!("tray initialization failed: {err:?}");
            }

            // 平台剪贴板窗口初始化：macOS 转 NSPanel
            #[cfg(target_os = "macos")]
            if let Err(err) = window::macos::setup_clipboard_panel(&handle) {
                log::error!("setup clipboard NSPanel failed: {err:?}");
            }

            menu::clipboard_item::init(&handle);

            // 回落状态下默认目录的设置必然是「未完成引导」，不能当成首次启动。
            if !settings.onboarding.completed && !core::paths::is_storage_fallback_active(&handle) {
                if let Err(err) = window::open_onboarding(&handle) {
                    log::error!("open onboarding window failed: {err:?}");
                }
            }

            update::schedule_auto_check(&handle);

            // Windows / Linux 冷启动文件关联：从启动参数里取 `.ecopastebak` 路径。
            // 已运行时双击由 `single_instance` 回调处理；此处覆盖应用未启动时双击的冷启动场景，
            // 否则路径会被丢弃——程序被唤起但偏好窗口不弹。macOS 走 `RunEvent::Opened`，不经此路。
            #[cfg(any(target_os = "windows", target_os = "linux"))]
            if let Some(path) = backup::backup_path_from_args(&std::env::args().collect::<Vec<_>>())
            {
                if let Err(err) = backup::emit_received_backup(
                    &handle,
                    path,
                    backup::BackupReceiveSource::OpenFile,
                ) {
                    log::error!("receive backup from launch args failed: {err:?}");
                }
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window::intercept_close_request(window) {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while running tauri application")
        .run(|app_handle, event| {
            // macOS 冷启动文件关联：`RunEvent::Ready` 早于系统投递的 `Opened`（多数情况），
            // 但二者顺序不保证。两端都经 backup 模块的就绪闸协调，谁先到都不会在未就绪时建窗。
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Ready = &event {
                backup::mark_app_ready(app_handle);
            }

            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows,
                ..
            } = event
            {
                window::handle_reopen(app_handle, has_visible_windows);
            }

            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &event {
                // 处理体整体包 catch_unwind：本回调由 tao 从 ObjC `application:openURLs:`
                // 经 `extern "C"` 边界同步调用，任何 panic 都无法 unwind（`panic_cannot_unwind`）
                // 而直接 abort。即便就绪闸已规避主要 panic 源，这里仍兜底杜绝进程崩溃。
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    for url in urls {
                        if url.scheme() != "file" {
                            continue;
                        }
                        let Ok(path) = url.to_file_path() else {
                            continue;
                        };
                        if !backup::is_backup_path(&path) {
                            continue;
                        }
                        backup::handle_open_file(
                            app_handle,
                            path,
                            backup::BackupReceiveSource::OpenFile,
                        );
                        break;
                    }
                }));

                if result.is_err() {
                    log::error!("panic while handling Opened event (caught at C boundary)");
                }
            }

            // 退出前保存所有窗口几何，兜住「调整大小后不关窗直接退出」的场景。
            if let tauri::RunEvent::ExitRequested { .. } = event {
                window::save_all_window_states(app_handle);
            }
        });
}

fn show_default_foreground_window(app_handle: &tauri::AppHandle) -> core::Result<()> {
    if let Some(settings_store) = app_handle.try_state::<settings::SettingsStore>() {
        if !settings_store.snapshot().onboarding.completed
            && !core::paths::is_storage_fallback_active(app_handle)
        {
            return window::open_onboarding(app_handle);
        }
    }

    window::show_window(app_handle, window::PREFERENCE_WINDOW_LABEL)
}
