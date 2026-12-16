pub mod accounts;
pub mod backup;
pub mod desktop;
pub mod export;
pub mod gateway;
pub mod ipc;
pub mod kiro;
pub mod logging;
pub mod net;
pub mod proxy;
pub mod store;
pub mod tools;
pub mod types;
pub mod updater;
pub mod util_child_env;
pub mod utils;

use std::sync::atomic::Ordering;
use tauri::{Emitter, LogicalSize, Manager, RunEvent, WindowEvent};
use tauri_plugin_deep_link::DeepLinkExt;

fn handle_incoming_url(app: &tauri::AppHandle, url: &str) {
    if desktop::protocol::is_app_protocol_url(url) {
        let app_clone = app.clone();
        desktop::protocol::handle_app_protocol_url(app, url, move || {
            desktop::tray::focus_main_window(&app_clone);
        });
    } else if desktop::protocol::is_kiro_protocol_url(url) {
        accounts::online_login::handle_protocol_url(url, app);
        desktop::tray::focus_main_window(app);
    }
}

fn size_main_window(win: &tauri::WebviewWindow) {
    if let Ok(Some(monitor)) = win.primary_monitor() {
        let scale = monitor.scale_factor();
        let wa = monitor.work_area().size.to_logical::<f64>(scale);
        let w = (wa.width - 80.0).clamp(940.0, 1600.0);
        let h = (wa.height - 80.0).clamp(620.0, 1200.0);
        let _ = win.set_size(LogicalSize::new(w, h));
        let _ = win.center();
    }
}

fn shutdown_cleanup() {
    accounts::online_login::cancel_login();
    accounts::online_login::shutdown_login_servers();
    desktop::protocol::unregister_kiro_protocol();
    accounts::proactive_renewal::clear_proactive_renewal(Some("app quitting"));
    backup::scheduler::stop_backup_scheduler();
    accounts::usage_history::flush_usage_history();
    accounts::refresh_log::flush_refresh_task_log();
    gateway::flush_gateway_history();
    gateway::shutdown_key_service_sync();
    proxy::shutdown_proxy_sync();
    store::flush_store();
    logging::shutdown_logger_sync();
}

pub fn run() {
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init());

    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
        if let Some(app_url) = desktop::protocol::find_app_protocol_url(&argv) {
            handle_incoming_url(app, &app_url);
            return;
        }
        if let Some(kiro_url) = desktop::protocol::find_kiro_protocol_url(&argv) {
            handle_incoming_url(app, &kiro_url);
            return;
        }
        desktop::tray::focus_main_window(app);
    }));

    let app = builder
        .setup(|app| {
            let handle = app.handle().clone();
            let tauri_data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| store::default_electron_user_data_dir());
            store::init_store(tauri_data_dir);

            let log_dir = store::get_data_dir().join("logs");
            logging::init_logger(handle.clone(), log_dir);
            kiro::endpoints::warm_kiro_machine_id();

            desktop::protocol::register_app_protocols(&handle);

            let settings = store::get_settings();
            ipc::system::apply_runtime_settings(&handle, &settings);

            accounts::online_login::register_login_app(handle.clone());
            accounts::proactive_renewal::init_proactive_renewal(handle.clone());
            updater::installer::init_update_installer(handle.clone());

            let version = handle.package_info().version.to_string();
            let handle_gw = handle.clone();
            tauri::async_runtime::spawn(async move {
                gateway::initialize_key_service(handle_gw).await;
            });
            proxy::init_proxy_server(handle.clone(), &version);

            desktop::menu::setup_app_menu(&handle);

            if let Some(win) = app.get_webview_window("main") {
                size_main_window(&win);
                let bg = desktop::appearance::window_background_color(&settings.theme_mode);
                let _ = win.set_background_color(Some(bg));
                let _ = win.show();

                let app_close = handle.clone();
                let win_close = win.clone();
                win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        if ipc::system::IS_QUITTING.load(Ordering::SeqCst) {
                            return;
                        }
                        let close_action = store::get_settings().close_action;
                        match close_action.as_str() {
                            "quit" => {
                                ipc::system::IS_QUITTING.store(true, Ordering::SeqCst);
                                desktop::portal::close_portal_windows(&app_close);
                                desktop::tray::destroy_tray(&app_close);
                            }
                            "ask" => {
                                api.prevent_close();
                                let _ = app_close.emit("app:confirm-close", ());
                            }
                            _ => {
                                api.prevent_close();
                                let _ = win_close.hide();
                                #[cfg(target_os = "macos")]
                                {
                                    let _ = app_close.set_dock_visibility(false);
                                }
                            }
                        }
                    }
                });
            }

            let args: Vec<String> = std::env::args().collect();
            if let Some(launch_url) = desktop::protocol::find_app_protocol_url(&args) {
                handle_incoming_url(&handle, &launch_url);
            }

            let app_dl = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    handle_incoming_url(&app_dl, url.as_str());
                }
            });

            accounts::proactive_renewal::schedule_for_active_account();
            backup::scheduler::init_backup_scheduler(handle.clone());
            desktop::tray::init_tray(&handle, settings.tray_enabled);

            #[cfg(unix)]
            {
                let app_sig = handle.clone();
                tauri::async_runtime::spawn(async move {
                    if let Ok(mut sig) =
                        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    {
                        sig.recv().await;
                        ipc::system::graceful_quit(&app_sig);
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // accounts & usage & refresh_log
            ipc::accounts::accounts_load,
            ipc::accounts::accounts_save,
            ipc::accounts::accounts_delete,
            ipc::accounts::accounts_create_api_key,
            ipc::accounts::accounts_list_api_keys,
            ipc::accounts::accounts_delete_api_key,
            ipc::accounts::accounts_open_portal,
            ipc::accounts::accounts_subscription_entry,
            ipc::accounts::accounts_subscription_checkout,
            ipc::accounts::accounts_subscription_plans,
            ipc::accounts::app_open_in_app_browser,
            ipc::accounts::accounts_verify,
            ipc::accounts::accounts_refresh_token,
            ipc::accounts::accounts_check_status,
            ipc::accounts::usage_history,
            ipc::accounts::usage_recent,
            ipc::accounts::usage_record,
            ipc::accounts::usage_clear_history,
            ipc::accounts::refresh_log_list,
            ipc::accounts::refresh_log_abort_stale,
            ipc::accounts::refresh_log_upsert,
            ipc::accounts::refresh_log_clear,
            ipc::accounts::kiro_read_local_credentials,
            ipc::accounts::kiro_get_active_token,
            ipc::accounts::kiro_switch,
            ipc::accounts::kiro_restart_ide,
            ipc::accounts::kiro_logout,
            ipc::accounts::kiro_cli_active,
            ipc::accounts::kiro_tools_install,
            ipc::accounts::kiro_cli_reveal,
            ipc::accounts::kiro_cli_login,
            ipc::accounts::kiro_cli_logout,
            ipc::accounts::kiro_list_models,
            ipc::accounts::kiro_chat_test,
            ipc::accounts::kiro_chat_cancel,
            ipc::accounts::login_start_builder_id,
            ipc::accounts::login_poll_builder_id,
            ipc::accounts::login_start_social,
            ipc::accounts::login_complete_social,
            ipc::accounts::login_start_enterprise,
            ipc::accounts::login_poll_enterprise,
            ipc::accounts::login_cancel,
            ipc::accounts::accounts_reveal_sso_file,
            // keys & gateway
            ipc::keys::keys_load,
            ipc::keys::keys_add,
            ipc::keys::keys_import,
            ipc::keys::keys_update,
            ipc::keys::keys_set_note,
            ipc::keys::keys_set_groups,
            ipc::keys::keys_set_group,
            ipc::keys::keys_set_trashed,
            ipc::keys::keys_set_region,
            ipc::keys::keys_delete,
            ipc::keys::keys_select,
            ipc::keys::keys_models,
            ipc::keys::keys_model_details,
            ipc::keys::keys_sync,
            ipc::keys::keys_sync_entry,
            ipc::keys::key_gateway_status,
            ipc::keys::key_gateway_capability,
            ipc::keys::key_gateway_stats,
            ipc::keys::key_gateway_stats_reset,
            ipc::keys::key_gateway_history,
            ipc::keys::key_gateway_inspect_conflict,
            ipc::keys::key_gateway_enable,
            ipc::keys::key_gateway_disable,
            ipc::keys::key_gateway_configure,
            ipc::keys::keys_chat_test,
            ipc::keys::keys_chat_cancel,
            // proxy & clients & kiroCli env
            ipc::proxy::proxy_state,
            ipc::proxy::proxy_save_config,
            ipc::proxy::proxy_start,
            ipc::proxy::proxy_stop,
            ipc::proxy::proxy_clear_logs,
            ipc::proxy::proxy_reset_stats,
            ipc::proxy::proxy_try_endpoint,
            ipc::proxy::proxy_keys,
            ipc::proxy::proxy_key_create,
            ipc::proxy::proxy_key_update,
            ipc::proxy::proxy_key_delete,
            ipc::proxy::proxy_key_set_default,
            ipc::proxy::proxy_key_usage,
            ipc::proxy::proxy_key_reset_usage,
            ipc::proxy::proxy_regenerate_default_key,
            ipc::proxy::proxy_refresh_models,
            ipc::proxy::proxy_client_states,
            ipc::proxy::proxy_client_apply,
            ipc::proxy::proxy_client_restore,
            ipc::proxy::proxy_client_open,
            ipc::proxy::proxy_client_pick_path,
            ipc::proxy::proxy_client_clear_path,
            ipc::proxy::proxy_client_reveal,
            ipc::proxy::kiro_cli_env_status,
            ipc::proxy::kiro_cli_env_write,
            ipc::proxy::kiro_cli_env_remove,
            // tools
            ipc::tools::tools_shell_approve_status,
            ipc::tools::tools_shell_approve_enable,
            ipc::tools::tools_shell_approve_disable,
            ipc::tools::tools_shell_approve_reveal,
            ipc::tools::tools_machine_id_status,
            ipc::tools::tools_machine_id_reset,
            ipc::tools::tools_machine_id_restore,
            ipc::tools::tools_machine_id_reveal,
            ipc::tools::tools_ip_info,
            ipc::tools::tools_site_test,
            ipc::tools::tools_outbound_domains,
            ipc::tools::tools_outbound_events,
            ipc::tools::tools_outbound_clear,
            // system, files, settings, backup, logs, tray, portal
            ipc::system::file_export,
            ipc::system::file_export_xlsx,
            ipc::system::file_export_zip,
            ipc::system::clipboard_write,
            ipc::system::clipboard_read,
            ipc::system::settings_get,
            ipc::system::settings_save,
            ipc::system::app_info,
            ipc::system::app_check_update,
            ipc::system::app_update_progress,
            ipc::system::app_update_download,
            ipc::system::app_update_cancel,
            ipc::system::app_update_install,
            ipc::system::app_open_external,
            ipc::system::app_show_path,
            ipc::system::backup_status,
            ipc::system::backup_run,
            ipc::system::data_export,
            ipc::system::data_import_pick,
            ipc::system::data_import_apply,
            ipc::system::data_reset,
            ipc::system::log_query,
            ipc::system::log_clear,
            ipc::system::log_export,
            ipc::system::tray_sync,
            ipc::system::app_quit,
            ipc::system::app_close_choice,
            ipc::system::portal_bar_action,
            ipc::system::portal_bar_ready,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            desktop::portal::close_portal_windows(app_handle);
            desktop::tray::destroy_tray(app_handle);
            shutdown_cleanup();
        }
    });
}
