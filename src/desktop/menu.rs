// macOS 顶部系统菜单栏：纯 Rust muda 实现，非 macOS 保持系统默认
use crate::events::{emit, toast, AppEvent};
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
                "Kiro IDE 已切换到前台"
            } else {
                "Kiro IDE 已启动"
            };
            toast("success", msg);
        } else {
            toast("warning", "没找到 Kiro IDE 可执行文件，请手动打开");
        }
    } else {
        if !is_kiro_running_mac().await {
            toast("info", "Kiro IDE 当前没有在运行");
            return;
        }
        let _ = run_cmd_mac("osascript", &["-e", "quit app \"Kiro\""]).await;
        for _ in 0..20 {
            if !is_kiro_running_mac().await {
                toast("success", "Kiro IDE 已关闭");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        let _ = run_cmd_mac("pkill", &["-f", "Kiro.app/Contents/MacOS/"]).await;
        for _ in 0..10 {
            if !is_kiro_running_mac().await {
                toast("success", "Kiro IDE 已关闭");
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        toast("warning", "未能关闭 Kiro IDE，请手动退出");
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
        use muda::accelerator::{Accelerator, Code, Modifiers};
        use muda::{Menu, MenuItem, PredefinedMenuItem, Submenu};

        let menu = Menu::new();

        let app_sub = Submenu::new(APP_NAME, true);
        let about_item = MenuItem::with_id("menu-about", format!("关于 {APP_NAME}"), true, None);
        let settings_item = MenuItem::with_id(
            "menu-nav-settings",
            "设置…",
            true,
            Some(Accelerator::new(Modifiers::META, Code::Comma)),
        );
        let _ = app_sub.append_items(&[
            &about_item,
            &PredefinedMenuItem::separator(),
            &settings_item,
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::services(Some("服务")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::hide(Some(&format!("隐藏 {APP_NAME}"))),
            &PredefinedMenuItem::hide_others(Some("隐藏其他")),
            &PredefinedMenuItem::show_all(Some("全部显示")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::quit(Some(&format!("退出 {APP_NAME}"))),
        ]);

        let ops_sub = Submenu::new("操作", true);
        let ide_open = MenuItem::with_id("menu-ide-open", "打开 Kiro IDE", true, None);
        let ide_close = MenuItem::with_id("menu-ide-close", "关闭 Kiro IDE", true, None);
        let nav_home = MenuItem::with_id("menu-nav-home", "仪表盘", true, None);
        let nav_accounts = MenuItem::with_id("menu-nav-accounts", "账号管理", true, None);
        let nav_settings2 = MenuItem::with_id("menu-nav-settings-2", "设置", true, None);
        let nav_about = MenuItem::with_id("menu-nav-about", "关于", true, None);
        let _ = ops_sub.append_items(&[
            &ide_open,
            &ide_close,
            &PredefinedMenuItem::separator(),
            &nav_home,
            &nav_accounts,
            &nav_settings2,
            &nav_about,
        ]);

        let edit_sub = Submenu::new("编辑", true);
        let _ = edit_sub.append_items(&[
            &PredefinedMenuItem::undo(Some("撤销")),
            &PredefinedMenuItem::redo(Some("重做")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(Some("剪切")),
            &PredefinedMenuItem::copy(Some("复制")),
            &PredefinedMenuItem::paste(Some("粘贴")),
            &PredefinedMenuItem::select_all(Some("全选")),
        ]);

        let win_sub = Submenu::new("窗口", true);
        let _ = win_sub.append_items(&[
            &PredefinedMenuItem::minimize(Some("最小化")),
            &PredefinedMenuItem::maximize(Some("缩放")),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::bring_all_to_front(Some("前置全部窗口")),
        ]);

        let _ = menu.append_items(&[&app_sub, &ops_sub, &edit_sub, &win_sub]);
        menu.init_for_nsapp();
    }
}
