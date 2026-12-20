pub mod accounts;
pub mod backup;
pub mod desktop;
pub mod events;
pub mod export;
pub mod gateway;
pub mod i18n;
pub mod kiro;
pub mod logging;
pub mod memory;
pub mod net;
pub mod proxy;
pub mod relay;
pub mod runtime;
pub mod store;
pub mod tools;
pub mod types;
pub mod ui;
pub mod updater;
pub mod util_child_env;
pub mod utils;

use crate::events::{emit, AppEvent};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

pub static IS_QUITTING: AtomicBool = AtomicBool::new(false);
pub static HIDE_TO_TRAY_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn handle_incoming_url(url: &str) {
    if desktop::protocol::is_app_protocol_url(url) {
        desktop::protocol::handle_app_protocol_url(url);
    } else if desktop::protocol::is_kiro_protocol_url(url) {
        accounts::online_login::handle_protocol_url(url);
        desktop::window_mac::show_and_focus_main_window();
        emit(AppEvent::ShowMainWindow);
    }
}

pub fn apply_runtime_settings(settings: &types::AppSettings) {
    let lang = i18n::set_language(&settings.language);
    emit(AppEvent::LanguageChanged(lang.to_string()));
    net::set_proxy_config(settings.proxy_enabled, &settings.proxy_url);
    net::set_cloud_config(
        settings.cloud_enabled,
        &settings.cloud_url,
        &settings.cloud_custom_modes,
    );
    desktop::portal::set_in_app_locale(Some(&settings.portal_locale));
    gateway::set_key_usage_api_type(&settings.key_usage_api_type);
    gateway::set_gateway_retry_policy(
        settings.gateway_auto_retry_throttle,
        &settings.gateway_retry_statuses,
        settings.gateway_retry_max_attempts,
        settings.gateway_retry_delay_ms,
    );
    accounts::proactive_renewal::schedule_for_active_account();
    backup::scheduler::on_backup_settings_changed();
    accounts::scheduler::sync_schedule_from_settings();
    gateway::scheduler::sync_schedule_from_settings();
    desktop::tray::set_tray_enabled_main_thread(settings.tray_enabled);
}

pub fn shutdown_cleanup() {
    desktop::portal::close_portal_windows();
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
    relay::server::shutdown_relay_sync();
    if let Err(e) = store::flush_store_result() {
        logging::log("error", &format!("[Store] 退出刷盘失败，重试一次: {e}"));
        if let Err(e2) = store::flush_store_result() {
            logging::log("error", &format!("[Store] 退出重试刷盘仍失败: {e2}"));
        }
    }
    desktop::instance::release_single_instance_lock();
    logging::shutdown_logger_sync();
}

fn handoff_prepare_cleanup() {
    desktop::portal::close_portal_windows();
    accounts::online_login::cancel_login();
    accounts::online_login::shutdown_login_servers();
    accounts::proactive_renewal::clear_proactive_renewal(Some("tray handoff"));
    backup::scheduler::stop_backup_scheduler();
    accounts::usage_history::flush_usage_history();
    accounts::refresh_log::flush_refresh_task_log();
    gateway::flush_gateway_history();
    gateway::stop_gateway();
    proxy::shutdown_proxy_sync();
    relay::server::shutdown_relay_sync();
    if let Err(e) = store::flush_store_result() {
        logging::log("error", &format!("[Store] 退出刷盘失败，重试一次: {e}"));
        if let Err(e2) = store::flush_store_result() {
            logging::log("error", &format!("[Store] 退出重试刷盘仍失败: {e2}"));
        }
    }
    desktop::instance::release_single_instance_lock();
}

fn parse_cli_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
        .filter(|v| !v.trim().is_empty())
}

fn spawn_self_with_args(extra_args: &[String]) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("无法获取当前可执行文件路径：{e}"))?;
    let mut cmd = Command::new(exe);
    cmd.args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| format!("拉起子进程失败：{e}"))?;
    Ok(child.id())
}

/// 初始化全部后端子系统（存储、日志、网络、协议、反代、网关、自动任务）
pub fn init_backend() {
    store::init_store();
    let log_dir = store::get_data_dir().join("logs");
    logging::init_logger(log_dir);
    kiro::endpoints::warm_kiro_machine_id();
    desktop::protocol::register_app_protocols();

    let settings = store::get_settings();
    i18n::init_language(&settings.language);
    net::set_proxy_config(settings.proxy_enabled, &settings.proxy_url);
    net::set_cloud_config(
        settings.cloud_enabled,
        &settings.cloud_url,
        &settings.cloud_custom_modes,
    );
    desktop::portal::set_in_app_locale(Some(&settings.portal_locale));
    gateway::set_key_usage_api_type(&settings.key_usage_api_type);
    gateway::set_gateway_retry_policy(
        settings.gateway_auto_retry_throttle,
        &settings.gateway_retry_statuses,
        settings.gateway_retry_max_attempts,
        settings.gateway_retry_delay_ms,
    );

    updater::installer::init_update_installer();
    runtime::spawn(async {
        gateway::initialize_key_service().await;
    });
    let version = env!("CARGO_PKG_VERSION").to_string();
    proxy::init_proxy_server(&version);
    relay::server::init_relay_server();

    accounts::proactive_renewal::init_proactive_renewal();
    accounts::proactive_renewal::schedule_for_active_account();
    backup::scheduler::init_backup_scheduler();
    accounts::scheduler::start_scheduler();
    gateway::scheduler::start_scheduler();

    let args: Vec<String> = std::env::args().collect();
    if let Some(url) = desktop::protocol::find_app_protocol_url(&args) {
        handle_incoming_url(&url);
    } else if let Some(url) = desktop::protocol::find_kiro_protocol_url(&args) {
        handle_incoming_url(&url);
    }

    #[cfg(unix)]
    runtime::spawn(async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
            IS_QUITTING.store(true, Ordering::SeqCst);
            shutdown_cleanup();
            std::process::exit(0);
        }
    });

    #[cfg(unix)]
    runtime::spawn(async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
        {
            while sig.recv().await.is_some() {
                emit(AppEvent::HideToTray);
            }
        }
    });

    #[cfg(unix)]
    runtime::spawn(async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined2())
        {
            while sig.recv().await.is_some() {
                emit(AppEvent::ShowMainWindow);
            }
        }
    });
}

/// 零 GPU 托盘常驻模式（不加载 OpenGL/Metal/eframe/字体映射）
pub fn run_tray_only() {
    store::init_store();
    match desktop::instance::acquire_single_instance(Some(store::get_data_dir())) {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => eprintln!("[SingleInstance] warning: {e}"),
    }

    init_backend();

    let args: Vec<String> = std::env::args().collect();
    let saved_route = parse_cli_flag_value(&args, "--route");

    desktop::window_mac::init_tray_only_nsapp();
    desktop::window_mac::register_apple_event_url_handler();
    desktop::tray::set_tray_enabled_main_thread(true);
    memory::trim_idle_memory();
    runtime::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        memory::trim_idle_memory();
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            memory::trim_idle_memory();
        }
    });
    logging::log("info", "[TrayOnly] 零 GPU 托盘常驻模式已就绪");

    let wake = desktop::tray::wait_in_tray_until_show_or_quit(false);
    if IS_QUITTING.load(Ordering::SeqCst) {
        desktop::tray::destroy_tray_main_thread();
        shutdown_cleanup();
        return;
    }

    let mut next_args = Vec::new();
    if let Some(route) = wake.navigate.or(saved_route) {
        next_args.push("--route".to_string());
        next_args.push(route);
    }
    if let Some(action) = wake.tray_action {
        next_args.push("--tray-action".to_string());
        next_args.push(action);
    }
    if wake.confirm_quit {
        next_args.push("--confirm-quit".to_string());
    }

    desktop::tray::destroy_tray_main_thread();
    handoff_prepare_cleanup();

    match spawn_self_with_args(&next_args) {
        Ok(pid) => {
            logging::log("info", &format!("[TrayOnly] 已唤醒 GUI 进程 (pid={pid})"));
            logging::shutdown_logger_sync();
            std::process::exit(0);
        }
        Err(e) => {
            logging::log("error", &format!("[TrayOnly] 唤醒 GUI 失败：{e}"));
            logging::shutdown_logger_sync();
        }
    }
}

pub fn run() {
    store::init_store();
    match desktop::instance::acquire_single_instance(Some(store::get_data_dir())) {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => eprintln!("[SingleInstance] warning: {e}"),
    }

    let args: Vec<String> = std::env::args().collect();
    if let Some(route) = parse_cli_flag_value(&args, "--route") {
        ui::app::set_initial_route_by_name(&route);
    }

    init_backend();

    if let Some(action) = parse_cli_flag_value(&args, "--tray-action") {
        emit(AppEvent::TrayAction(action));
    }
    if args.iter().any(|a| a == "--confirm-quit") {
        emit(AppEvent::ConfirmQuit);
    }

    let snapshot_mode = std::env::var_os("KIRO_LITE_SNAPSHOT_DIR")
        .is_some_and(|v| !v.is_empty());
    let initial_size = if snapshot_mode {
        [1280.0, 840.0]
    } else {
        [1080.0, 720.0]
    };

    let app_icon = eframe::icon_data::from_png_bytes(include_bytes!("../icons/64x64.png"))
        .ok()
        .map(std::sync::Arc::new);

    let mut is_reopen = false;
    loop {
        let mut viewport = egui::ViewportBuilder::default()
            .with_title(format!("Kiro Manager Lite v{}", env!("CARGO_PKG_VERSION")))
            .with_inner_size(initial_size)
            .with_min_inner_size([880.0, 560.0]);
        if let Some(ref ic) = app_icon {
            viewport = viewport.with_icon(std::sync::Arc::clone(ic));
        }
        let options = eframe::NativeOptions {
            viewport,
            depth_buffer: 0,
            stencil_buffer: 0,
            multisampling: 0,
            system_font_fallback: false,
            run_and_return: true,
            ..Default::default()
        };

        let reopen_flag = is_reopen;
        if let Err(e) = eframe::run_native(
            "Kiro Manager Lite",
            options,
            Box::new(move |cc| Ok(Box::new(ui::KiroApp::new(cc, reopen_flag)))),
        ) {
            eprintln!("eframe launch error: {e}");
        }

        desktop::window_mac::release_opengl_context_after_window_close();
        events::clear_repaint();

        if IS_QUITTING.load(Ordering::SeqCst) {
            break;
        }

        if HIDE_TO_TRAY_REQUESTED.swap(false, Ordering::SeqCst) {
            let handoff_disabled = std::env::var("KIRO_LITE_DISABLE_TRAY_HANDOFF")
                .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
                .unwrap_or(false);
            let can_handoff = cfg!(not(target_os = "windows"))
                && !handoff_disabled
                && desktop::tray::has_tray_main_thread()
                && !proxy::proxy_status().running
                && !relay::server::relay_server_status().running
                && !gateway::gateway_running()
                && !store::get_key_data_arc().enabled;

            if can_handoff {
                let route_name = ui::app::current_last_route_name().to_string();
                desktop::tray::destroy_tray_main_thread();
                handoff_prepare_cleanup();
                let extra = vec!["--tray".to_string(), "--route".to_string(), route_name];
                if let Ok(pid) = spawn_self_with_args(&extra) {
                    logging::log(
                        "info",
                        &format!("[Window] 已切换至零 GPU 托盘常驻进程 (pid={pid})"),
                    );
                    logging::shutdown_logger_sync();
                    std::process::exit(0);
                }
            }

            logging::log("info", "[Window] 窗口与 OpenGL 上下文已释放，进程内托盘常驻");
            if desktop::tray::has_tray_main_thread() {
                desktop::window_mac::set_dock_visible(false);
            }
            memory::trim_idle_memory();
            let _ = desktop::tray::wait_in_tray_until_show_or_quit(true);
            if IS_QUITTING.load(Ordering::SeqCst) {
                break;
            }
            desktop::window_mac::set_dock_visible(true);
            is_reopen = true;
            continue;
        }

        break;
    }

    if !IS_QUITTING.swap(true, Ordering::SeqCst) {
        desktop::tray::destroy_tray_main_thread();
        shutdown_cleanup();
    }
}
