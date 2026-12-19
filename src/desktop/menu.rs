// macOS 顶部系统菜单栏：纯 Rust muda 实现，非 macOS 保持系统默认
use crate::events::{emit, toast, AppEvent};
use crate::i18n::{t, t_fmt, tr};
use std::sync::atomic::{AtomicBool, Ordering};

const APP_NAME: &str = "Kiro Manager Lite";

static MENU_HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static APP_MENU_INITIALIZED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
static IDE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
async fn run_cmd_mac(program: &str, args: &[&str]) -> (bool, String) {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    crate::util_child_env::apply_clean_env_tokio(&mut cmd);
    match cmd.output().await {
        Ok(out) => (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        ),
        Err(_) => (false, String::new()),
    }
}

#[cfg(target_os = "macos")]
async fn is_kiro_running_mac() -> bool {
    let (_, stdout) = run_cmd_mac("pgrep", &["-f", "Kiro.app/Contents/MacOS/"]).await;
    !stdout.trim().is_empty()
}

#[cfg(target_os = "macos")]
async fn handle_ide_action(open: bool) {
    if IDE_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IDE_IN_FLIGHT.store(false, Ordering::SeqCst);
        }
    }
    let _guard = Guard;

    if open {
        let was_running = is_kiro_running_mac().await;
        let (ok, _) = run_cmd_mac("open", &["-a", "Kiro"]).await;
        if ok {
            let msg = if was_running {
                tr("kiro.ideFocused", "Kiro IDE 已切换到前台")
            } else {
                tr("kiro.ideStarted", "Kiro IDE 已启动")
            };
            toast("success", msg);
        } else {
            toast("warning", tr("kiro.ideNotFound", "没找到 Kiro IDE 可执行文件，请手动打开"));
        }
    } else {
        if !is_kiro_running_mac().await {
            toast("info", t("kiro.ideNotRunning"));
            return;
        }
        let _ = run_cmd_mac("osascript", &["-e", "quit app \"Kiro\""]).await;
        for _ in 0..20 {
            if !is_kiro_running_mac().await {
                toast("success", tr("kiro.ideClosed", "Kiro IDE 已关闭"));
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        let _ = run_cmd_mac("pkill", &["-f", "Kiro.app/Contents/MacOS/"]).await;
        for _ in 0..10 {
            if !is_kiro_running_mac().await {
                toast("success", tr("kiro.ideClosed", "Kiro IDE 已关闭"));
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        toast("warning", t("kiro.ideCloseFailed"));
    }
}

fn dispatch_app_menu_id(id: &str) {
    if crate::desktop::tray::handle_tray_menu_event(id) {
        return;
    }
    match id {
        "menu-about" | "menu-nav-about" => {
            crate::desktop::window_mac::show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::Navigate("about".to_string()));
        }
        "menu-nav-settings" | "menu-nav-settings-2" => {
            crate::desktop::window_mac::show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::Navigate("settings".to_string()));
        }
        "menu-nav-home" => {
            crate::desktop::window_mac::show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::Navigate("home".to_string()));
        }
        "menu-nav-accounts" => {
            crate::desktop::window_mac::show_and_focus_main_window();
            emit(AppEvent::ShowMainWindow);
            emit(AppEvent::Navigate("accounts".to_string()));
        }
        #[cfg(target_os = "macos")]
        "menu-ide-open" => {
            crate::runtime::spawn(handle_ide_action(true));
        }
        #[cfg(target_os = "macos")]
        "menu-ide-close" => {
            crate::runtime::spawn(handle_ide_action(false));
        }
        _ => {}
    }
}

/// 注册全局 `muda::MenuEvent` 分发器（托盘与顶部菜单共用同一钩子，避免互相覆盖）
pub fn ensure_menu_event_handler() {
    if MENU_HANDLER_INSTALLED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        muda::MenuEvent::set_event_handler(Some(std::sync::Arc::new(|event| {
            let id = event.id().as_ref().to_string();
            dispatch_app_menu_id(&id);
        })));
    }
}

/// 按当前语言重建顶部系统菜单（仅在已初始化后生效；非 macOS 为空操作）
pub fn rebuild_app_menu_main_thread() {
    #[cfg(target_os = "macos")]
    {
        if !APP_MENU_INITIALIZED.load(Ordering::SeqCst) {
            return;
        }
        use muda::accelerator::{Accelerator, Code, Modifiers};
        use muda::{Menu, MenuItem, PredefinedMenuItem, Submenu};

        let menu = Menu::new();

        let app_sub = Submenu::new(APP_NAME, true);
        let about_item = MenuItem::with_id(
            "menu-about",
            t_fmt("app.menuAbout", &[("name", APP_NAME)]),
            true,
            None,
        );
        let settings_item = MenuItem::with_id(
            "menu-nav-settings",
            t("app.menuSettingsEllipsis"),
            true,
            Some(Accelerator::new(Modifiers::META, Code::Comma)),
        );
        let services_lbl = t("app.menuServices");
        let hide_lbl = t_fmt("app.menuHide", &[("name", APP_NAME)]);
        let hide_others_lbl = t("app.menuHideOthers");
        let show_all_lbl = t("app.menuShowAll");
        let quit_lbl = t_fmt("app.menuQuit", &[("name", APP_NAME)]);
        let _ = app_sub.append_items(&[
            &about_item,
            &PredefinedMenuItem::separator(),
            &settings_item,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::services(Some(&services_lbl)),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(Some(&hide_lbl)),
            &PredefinedMenuItem::hide_others(Some(&hide_others_lbl)),
            &PredefinedMenuItem::show_all(Some(&show_all_lbl)),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::quit(Some(&quit_lbl)),
        ]);

        let ops_sub = Submenu::new(t("app.menuActions"), true);
        let ide_open = MenuItem::with_id("menu-ide-open", t("app.menuOpenIde"), true, None);
        let ide_close = MenuItem::with_id("menu-ide-close", t("app.menuCloseIde"), true, None);
        let nav_home = MenuItem::with_id(
            "menu-nav-home",
            t("app.menuHome"),
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit1)),
        );
        let nav_accounts = MenuItem::with_id(
            "menu-nav-accounts",
            t("app.menuAccounts"),
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit2)),
        );
        let nav_settings2 = MenuItem::with_id(
            "menu-nav-settings-2",
            t("app.menuSettings"),
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit3)),
        );
        let nav_about = MenuItem::with_id(
            "menu-nav-about",
            t("app.menuAboutPage"),
            true,
            Some(Accelerator::new(Modifiers::META, Code::Digit4)),
        );
        let _ = ops_sub.append_items(&[
            &nav_home,
            &nav_accounts,
            &nav_settings2,
            &nav_about,
            &PredefinedMenuItem::separator(),
            &ide_open,
            &ide_close,
        ]);

        let edit_sub = Submenu::new(t("app.menuEdit"), true);
        let undo_lbl = t("app.menuUndo");
        let redo_lbl = t("app.menuRedo");
        let cut_lbl = t("app.menuCut");
        let copy_lbl = t("app.menuCopy");
        let paste_lbl = t("app.menuPaste");
        let select_all_lbl = t("app.menuSelectAll");
        let _ = edit_sub.append_items(&[
            &PredefinedMenuItem::undo(Some(&undo_lbl)),
            &PredefinedMenuItem::redo(Some(&redo_lbl)),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(Some(&cut_lbl)),
            &PredefinedMenuItem::copy(Some(&copy_lbl)),
            &PredefinedMenuItem::paste(Some(&paste_lbl)),
            &PredefinedMenuItem::select_all(Some(&select_all_lbl)),
        ]);

        let win_sub = Submenu::new(t("app.menuWindow"), true);
        let min_lbl = t("app.menuMinimize");
        let zoom_lbl = t("app.menuZoom");
        let front_lbl = t("app.menuBringAllToFront");
        let _ = win_sub.append_items(&[
            &PredefinedMenuItem::minimize(Some(&min_lbl)),
            &PredefinedMenuItem::maximize(Some(&zoom_lbl)),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::bring_all_to_front(Some(&front_lbl)),
        ]);

        let _ = menu.append_items(&[&app_sub, &ops_sub, &edit_sub, &win_sub]);
        menu.init_for_nsapp();
    }
}

/// 在主线程安装应用菜单；非 macOS 不做改动
pub fn setup_app_menu_main_thread() {
    ensure_menu_event_handler();
    #[cfg(target_os = "macos")]
    {
        if APP_MENU_INITIALIZED
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        rebuild_app_menu_main_thread();
    }
}
