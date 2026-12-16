#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args().any(|arg| arg == "--portal") {
        if let Err(err) = kiro_account_lite_lib::desktop::portal::run_portal_process() {
            eprintln!("[KiroPortal] {err}");
            std::process::exit(1);
        }
        return;
    }

    let start_tray = std::env::args().any(|arg| arg == "--tray" || arg == "--hidden")
        || std::env::var("KIRO_LITE_START_HIDDEN")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
            .unwrap_or(false);
    if start_tray {
        kiro_account_lite_lib::run_tray_only();
        return;
    }

    kiro_account_lite_lib::run();
}
