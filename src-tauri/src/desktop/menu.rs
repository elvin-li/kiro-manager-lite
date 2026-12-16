// macOS 应用菜单（顶部菜单栏）：中文化系统默认菜单，并补上页面导航、Kiro IDE 开关与「关于」弹窗
#[cfg(target_os = "macos")]
use crate::desktop::tray::focus_main_window;
#[cfg(target_os = "macos")]
use crate::util_child_env::apply_clean_env_tokio;
#[cfg(target_os = "macos")]
use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{AppHandle, Runtime};
#[cfg(target_os = "macos")]
use tauri::{Emitter, Manager};
#[cfg(target_os = "macos")]
use tauri_plugin_clipboard_manager::ClipboardExt;
#[cfg(target_os = "macos")]
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind, MessageDialogResult};

#[cfg(target_os = "macos")]
const APP_NAME: &str = "Kiro Manager Lite";

#[cfg(target_os = "macos")]
fn about_detail<R: Runtime>(app: &AppHandle<R>) -> String {
    let version = app.package_info().version.to_string();
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    format!("版本: {version}\n内核: Tauri v2\nOS: {os} {arch}")
}

#[cfg(target_os = "macos")]
fn show_about<R: Runtime>(app: AppHandle<R>) {
    let detail = about_detail(&app);
    let copy_text = format!("{APP_NAME}\n{detail}");
    let app_copy = app.clone();
    let mut builder = app
        .dialog()
        .message(format!("{APP_NAME}\n\n{detail}"))
        .title(format!("关于 {APP_NAME}"))
        .kind(MessageDialogKind::Info)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "确定".to_string(),
            "复制".to_string(),
        ));
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.parent(&win);
    }
    builder.show_with_result(move |res| {
        if matches!(res, MessageDialogResult::Custom(ref s) if s == "复制") {
            let _ = app_copy.clipboard().write_text(copy_text);
        }
    });
}

#[cfg(target_os = "macos")]
fn show_alert<R: Runtime>(app: &AppHandle<R>, message: &str, ok: bool) {
    let mut builder = app
        .dialog()
        .message(message)
        .title(APP_NAME)
        .kind(if ok {
            MessageDialogKind::Info
        } else {
            MessageDialogKind::Warning
        })
        .buttons(MessageDialogButtons::OkCustom("确定".to_string()));
    if let Some(win) = app.get_webview_window("main") {
        builder = builder.parent(&win);
    }
    builder.show(|_| {});
}

#[cfg(target_os = "macos")]
async fn run_cmd_mac(program: &str, args: &[&str]) -> (bool, String) {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    apply_clean_env_tokio(&mut cmd);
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
async fn handle_ide_action<R: Runtime>(app: AppHandle<R>, open: bool) {
    if open {
        let was_running = is_kiro_running_mac().await;
        let (ok, _) = run_cmd_mac("open", &["-a", "Kiro"]).await;
        if ok {
            let msg = if was_running {
                "Kiro IDE 已切换到前台"
            } else {
                "Kiro IDE 已启动"
            };
            show_alert(&app, msg, true);
        } else {
            show_alert(&app, "没找到 Kiro IDE 可执行文件，请手动打开", false);
        }
    } else {
        if !is_kiro_running_mac().await {
            show_alert(&app, "Kiro IDE 当前没有在运行", true);
            return;
        }
        let _ = run_cmd_mac("osascript", &["-e", "quit app \"Kiro\""]).await;
        for _ in 0..20 {
            if !is_kiro_running_mac().await {
                show_alert(&app, "Kiro IDE 已关闭", true);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        let _ = run_cmd_mac("pkill", &["-f", "Kiro.app/Contents/MacOS/"]).await;
        for _ in 0..10 {
            if !is_kiro_running_mac().await {
                show_alert(&app, "Kiro IDE 已关闭", true);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
        show_alert(&app, "未能关闭 Kiro IDE，请手动退出", false);
    }
}

/// 安装应用菜单；非 macOS 保持系统默认，不做改动
pub fn setup_app_menu<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "macos")]
    {
        let Ok(app_sub) = build_app_submenu(app) else {
            return;
        };
        let Ok(ops_sub) = build_ops_submenu(app) else {
            return;
        };
        let Ok(edit_sub) = build_edit_submenu(app) else {
            return;
        };
        let Ok(view_sub) = build_view_submenu(app) else {
            return;
        };
        let Ok(win_sub) = build_window_submenu(app) else {
            return;
        };

        let Ok(menu) = MenuBuilder::new(app)
            .items(&[&app_sub, &ops_sub, &edit_sub, &view_sub, &win_sub])
            .build()
        else {
            return;
        };

        let _ = app.set_menu(menu);

        app.on_menu_event(|app_handle, event| {
            let id = event.id().as_ref();
            match id {
                "menu-about" => show_about(app_handle.clone()),
                "menu-nav-settings" | "menu-nav-settings-2" => {
                    focus_main_window(app_handle);
                    let _ = app_handle.emit("app:navigate", "settings");
                }
                "menu-nav-home" => {
                    focus_main_window(app_handle);
                    let _ = app_handle.emit("app:navigate", "home");
                }
                "menu-nav-accounts" => {
                    focus_main_window(app_handle);
                    let _ = app_handle.emit("app:navigate", "accounts");
                }
                "menu-nav-about" => {
                    focus_main_window(app_handle);
                    let _ = app_handle.emit("app:navigate", "about");
                }
                "menu-ide-open" => {
                    let app_clone = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        handle_ide_action(app_clone, true).await;
                    });
                }
                "menu-ide-close" => {
                    let app_clone = app_handle.clone();
                    tauri::async_runtime::spawn(async move {
                        handle_ide_action(app_clone, false).await;
                    });
                }
                "menu-view-reload" | "menu-view-force-reload" => {
                    if let Some(win) = app_handle.get_webview_window("main") {
                        let _ = win.eval("location.reload()");
                    }
                }
                "menu-view-devtools" => {
                    if let Some(win) = app_handle.get_webview_window("main") {
                        if win.is_devtools_open() {
                            win.close_devtools();
                        } else {
                            win.open_devtools();
                        }
                    }
                }
                "menu-view-zoom-reset" => {
                    if let Some(win) = app_handle.get_webview_window("main") {
                        let _ = win.set_zoom(1.0);
                    }
                }
                "menu-view-zoom-in" => {
                    if let Some(win) = app_handle.get_webview_window("main") {
                        let _ = win.eval(
                            "document.documentElement.style.zoom = String((parseFloat(document.documentElement.style.zoom || '1') + 0.1).toFixed(2))",
                        );
                    }
                }
                "menu-view-zoom-out" => {
                    if let Some(win) = app_handle.get_webview_window("main") {
                        let _ = win.eval(
                            "document.documentElement.style.zoom = String(Math.max(0.5, parseFloat(document.documentElement.style.zoom || '1') - 0.1).toFixed(2))",
                        );
                    }
                }
                _ => {}
            }
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
    }
}

#[cfg(target_os = "macos")]
fn build_app_submenu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Submenu<R>> {
    let about_item = MenuItemBuilder::with_id("menu-about", format!("关于 {APP_NAME}")).build(app)?;
    let settings_item = MenuItemBuilder::with_id("menu-nav-settings", "设置…")
        .accelerator("CmdOrCtrl+,")
        .build(app)?;
    SubmenuBuilder::new(app, APP_NAME)
        .item(&about_item)
        .separator()
        .item(&settings_item)
        .separator()
        .services_with_text("服务")
        .separator()
        .hide_with_text(format!("隐藏 {APP_NAME}"))
        .hide_others_with_text("隐藏其他")
        .show_all_with_text("全部显示")
        .separator()
        .quit_with_text(format!("退出 {APP_NAME}"))
        .build()
}

#[cfg(target_os = "macos")]
fn build_ops_submenu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Submenu<R>> {
    let home = MenuItemBuilder::with_id("menu-nav-home", "主页")
        .accelerator("CmdOrCtrl+1")
        .build(app)?;
    let accounts = MenuItemBuilder::with_id("menu-nav-accounts", "账户管理")
        .accelerator("CmdOrCtrl+2")
        .build(app)?;
    let settings = MenuItemBuilder::with_id("menu-nav-settings-2", "设置")
        .accelerator("CmdOrCtrl+3")
        .build(app)?;
    let about = MenuItemBuilder::with_id("menu-nav-about", "关于")
        .accelerator("CmdOrCtrl+4")
        .build(app)?;
    let open_ide = MenuItemBuilder::with_id("menu-ide-open", "打开主程序").build(app)?;
    let close_ide = MenuItemBuilder::with_id("menu-ide-close", "关闭主程序").build(app)?;
    SubmenuBuilder::new(app, "操作")
        .items(&[&home, &accounts, &settings, &about])
        .separator()
        .items(&[&open_ide, &close_ide])
        .build()
}

#[cfg(target_os = "macos")]
fn build_edit_submenu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Submenu<R>> {
    SubmenuBuilder::new(app, "编辑")
        .undo_with_text("撤销")
        .redo_with_text("重做")
        .separator()
        .cut_with_text("剪切")
        .copy_with_text("复制")
        .paste_with_text("粘贴")
        .select_all_with_text("全选")
        .build()
}

#[cfg(target_os = "macos")]
fn build_view_submenu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Submenu<R>> {
    let reload = MenuItemBuilder::with_id("menu-view-reload", "重新加载")
        .accelerator("CmdOrCtrl+R")
        .build(app)?;
    let force_reload = MenuItemBuilder::with_id("menu-view-force-reload", "强制重新加载")
        .accelerator("CmdOrCtrl+Shift+R")
        .build(app)?;
    let devtools = MenuItemBuilder::with_id("menu-view-devtools", "开发者工具")
        .accelerator("Alt+CmdOrCtrl+I")
        .build(app)?;
    let zoom_reset = MenuItemBuilder::with_id("menu-view-zoom-reset", "实际大小")
        .accelerator("CmdOrCtrl+0")
        .build(app)?;
    let zoom_in = MenuItemBuilder::with_id("menu-view-zoom-in", "放大")
        .accelerator("CmdOrCtrl+=")
        .build(app)?;
    let zoom_out = MenuItemBuilder::with_id("menu-view-zoom-out", "缩小")
        .accelerator("CmdOrCtrl+-")
        .build(app)?;
    let fullscreen = PredefinedMenuItem::fullscreen(app, Some("全屏"))?;
    SubmenuBuilder::new(app, "视图")
        .items(&[&reload, &force_reload, &devtools])
        .separator()
        .items(&[&zoom_reset, &zoom_in, &zoom_out])
        .separator()
        .item(&fullscreen)
        .build()
}

#[cfg(target_os = "macos")]
fn build_window_submenu<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<tauri::menu::Submenu<R>> {
    SubmenuBuilder::new(app, "窗口")
        .minimize_with_text("最小化")
        .maximize_with_text("缩放")
        .close_window_with_text("关闭窗口")
        .separator()
        .bring_all_to_front_with_text("前置全部窗口")
        .build()
}
