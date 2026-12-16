// 应用自有 URL Scheme（kiro-manager-lite:// 与 kml://）及社交登录临时接管的 kiro://
use crate::events::{emit, AppEvent};
use crate::logging::log;

/// 全部由本应用常驻接管的协议：完整名 + 便于手输的短别名
pub const APP_PROTOCOLS: &[&str] = &["kiro-manager-lite", "kml"];

/// 可通过协议直达的白名单路由
const ROUTABLE: &[&str] = &["home", "accounts", "settings", "about"];

const KIRO_SCHEME: &str = "kiro";

/// 注册应用自有协议
pub fn register_app_protocols() {
    for scheme in APP_PROTOCOLS {
        #[cfg(target_os = "windows")]
        {
            if let Ok(exe) = std::env::current_exe() {
                if let Ok(hkcu) =
                    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                        .create_subkey(format!("Software\\Classes\\{scheme}"))
                {
                    let (key, _) = hkcu;
                    let _ = key.set_value("", &format!("URL:{scheme} Protocol"));
                    let _ = key.set_value("URL Protocol", &"");
                    if let Ok((cmd, _)) = key.create_subkey("shell\\open\\command") {
                        let _ = cmd.set_value("", &format!("\"{}\" \"%1\"", exe.to_string_lossy()));
                    }
                }
            }
            log("info", &format!("[AppProtocol] {scheme}:// registered in HKCU"));
        }
        #[cfg(not(target_os = "windows"))]
        {
            log("info", &format!("[AppProtocol] {scheme}:// declared via bundle"));
        }
    }
}

pub fn is_app_protocol_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    APP_PROTOCOLS
        .iter()
        .any(|scheme| lower.starts_with(&format!("{scheme}://")))
}

pub fn is_kiro_protocol_url(url: &str) -> bool {
    url.trim().to_ascii_lowercase().starts_with("kiro://")
}

/// 从命令行参数里找出本应用协议 URL
pub fn find_app_protocol_url(args: &[String]) -> Option<String> {
    args.iter().find(|arg| is_app_protocol_url(arg)).cloned()
}

/// 从命令行参数里找出 kiro:// 回调 URL
pub fn find_kiro_protocol_url(args: &[String]) -> Option<String> {
    args.iter().find(|arg| is_kiro_protocol_url(arg)).cloned()
}

/// 处理应用协议唤起：发 ShowMainWindow 并将白名单路由发 Navigate
pub fn handle_app_protocol_url(url: &str) {
    if !is_app_protocol_url(url) {
        return;
    }
    emit(AppEvent::ShowMainWindow);

    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return;
    };

    let target = parsed
        .host_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| parsed.path().trim_start_matches('/').to_ascii_lowercase());

    if ROUTABLE.contains(&target.as_str()) {
        emit(AppEvent::Navigate(target));
    }
}

// ============ 动态接管 / 归还 kiro://（社交登录回调） ============

#[cfg(target_os = "macos")]
mod platform {
    use super::KIRO_SCHEME;
    use crate::logging::log;
    use core_foundation::base::TCFType;
    use core_foundation::bundle::{CFBundle, CFBundleGetIdentifier};
    use core_foundation::string::{CFString, CFStringRef};
    use std::sync::Mutex;

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSSetDefaultHandlerForURLScheme(
            inURLScheme: CFStringRef,
            inHandlerBundleID: CFStringRef,
        ) -> i32;
        fn LSCopyDefaultHandlerForURLScheme(inURLScheme: CFStringRef) -> CFStringRef;
    }

    static PREVIOUS_HANDLER: Mutex<Option<String>> = Mutex::new(None);
    static REGISTERED: Mutex<bool> = Mutex::new(false);

    fn bundle_identifier() -> String {
        let bundle = CFBundle::main_bundle();
        unsafe {
            let id_ref = CFBundleGetIdentifier(bundle.as_concrete_TypeRef());
            if !id_ref.is_null() {
                let s = CFString::wrap_under_get_rule(id_ref).to_string();
                if !s.is_empty() {
                    return s;
                }
            }
        }
        "dev.kiro.account.lite".to_string()
    }

    fn current_handler(scheme: &CFString) -> Option<String> {
        unsafe {
            let ptr = LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef());
            if ptr.is_null() {
                None
            } else {
                Some(CFString::wrap_under_create_rule(ptr).to_string())
            }
        }
    }

    pub fn register_kiro_protocol() -> bool {
        let my_id = bundle_identifier();
        let scheme = CFString::new(KIRO_SCHEME);
        let prev = current_handler(&scheme);

        if let Some(ref p) = prev {
            if !p.eq_ignore_ascii_case(&my_id) {
                *PREVIOUS_HANDLER.lock().unwrap() = Some(p.clone());
            }
        }

        let target_cf = CFString::new(&my_id);
        let status = unsafe {
            LSSetDefaultHandlerForURLScheme(
                scheme.as_concrete_TypeRef(),
                target_cf.as_concrete_TypeRef(),
            )
        };
        *REGISTERED.lock().unwrap() = true;
        let owned = status == 0
            && current_handler(&scheme)
                .map(|h| h.eq_ignore_ascii_case(&my_id))
                .unwrap_or(false);
        log(
            "info",
            &format!("[Login] kiro:// protocol reclaimed (macOS, status={status}), owned={owned}"),
        );
        owned
    }

    pub fn unregister_kiro_protocol() {
        let mut reg = REGISTERED.lock().unwrap();
        if !*reg {
            return;
        }
        *reg = false;
        drop(reg);

        let scheme = CFString::new(KIRO_SCHEME);
        let prev = PREVIOUS_HANDLER.lock().unwrap().take();
        if let Some(prev_id) = prev {
            let prev_cf = CFString::new(&prev_id);
            let status = unsafe {
                LSSetDefaultHandlerForURLScheme(
                    scheme.as_concrete_TypeRef(),
                    prev_cf.as_concrete_TypeRef(),
                )
            };
            log(
                "info",
                &format!("[Login] kiro:// protocol restored to {prev_id} (status={status})"),
            );
        } else {
            // Try restoring Kiro IDE if present on system, otherwise clear via empty string
            let kiro_cf = CFString::new("dev.kiro.desktop");
            let status = unsafe {
                LSSetDefaultHandlerForURLScheme(
                    scheme.as_concrete_TypeRef(),
                    kiro_cf.as_concrete_TypeRef(),
                )
            };
            log(
                "info",
                &format!("[Login] kiro:// protocol unregistered (status={status})"),
            );
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::KIRO_SCHEME;
    use crate::logging::log;
    use std::sync::Mutex;
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    static REGISTERED: Mutex<bool> = Mutex::new(false);

    fn clean_exe_path() -> Result<String, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let raw = exe.to_string_lossy().into_owned();
        Ok(raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string())
    }

    pub fn register_kiro_protocol() -> bool {
        let Ok(exe) = clean_exe_path() else {
            return false;
        };
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let base_path = format!("Software\\Classes\\{KIRO_SCHEME}");
        let Ok((base_key, _)) = hkcu.create_subkey(&base_path) else {
            return false;
        };
        let _ = base_key.set_value("", &"URL:dev.kiro.account.lite protocol");
        let _ = base_key.set_value("URL Protocol", &"");

        if let Ok((icon_key, _)) = hkcu.create_subkey(format!("{base_path}\\DefaultIcon")) {
            let _ = icon_key.set_value("", &format!("{exe},0"));
        }
        if let Ok((cmd_key, _)) = hkcu.create_subkey(format!("{base_path}\\shell\\open\\command")) {
            let expected = format!("\"{exe}\" \"%1\"");
            let _ = cmd_key.set_value("", &expected);
        }

        *REGISTERED.lock().unwrap() = true;
        let owned = hkcu
            .open_subkey(format!("{base_path}\\shell\\open\\command"))
            .and_then(|k| k.get_value::<String, _>(""))
            .map(|v| v == format!("\"{exe}\" \"%1\""))
            .unwrap_or(false);
        log(
            "info",
            &format!("[Login] kiro:// protocol reclaimed (Windows), owned={owned}"),
        );
        owned
    }

    pub fn unregister_kiro_protocol() {
        let mut reg = REGISTERED.lock().unwrap();
        if !*reg {
            return;
        }
        *reg = false;
        drop(reg);

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let _ = hkcu.delete_subkey_all(format!("Software\\Classes\\{KIRO_SCHEME}"));
        log("info", "[Login] kiro:// protocol unregistered (Windows)");
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use super::KIRO_SCHEME;
    use crate::logging::log;
    use crate::util_child_env::apply_clean_env;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::Mutex;

    static REGISTERED: Mutex<bool> = Mutex::new(false);
    static PREVIOUS_HANDLER: Mutex<Option<String>> = Mutex::new(None);
    const DESKTOP_NAME: &str = "kiro-manager-lite-kiro-handler.desktop";

    fn apps_dir() -> Option<PathBuf> {
        dirs::data_dir().map(|d| d.join("applications"))
    }

    fn xdg_query_default() -> Option<String> {
        let mut cmd = Command::new("xdg-mime");
        cmd.args(["query", "default", &format!("x-scheme-handler/{KIRO_SCHEME}")]);
        apply_clean_env(&mut cmd);
        let out = cmd.output().ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    pub fn register_kiro_protocol() -> bool {
        let Some(dir) = apps_dir() else {
            return false;
        };
        if std::fs::create_dir_all(&dir).is_err() {
            return false;
        }
        let exec = std::env::var("APPIMAGE")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            });
        let Some(exec_path) = exec else {
            return false;
        };

        if let Some(prev) = xdg_query_default() {
            if prev != DESKTOP_NAME {
                *PREVIOUS_HANDLER.lock().unwrap() = Some(prev);
            }
        }

        let desktop_path = dir.join(DESKTOP_NAME);
        let content = format!(
            "[Desktop Entry]\nType=Application\nName=Kiro Manager Lite\nExec=\"{exec_path}\" %u\nNoDisplay=true\nTerminal=false\nMimeType=x-scheme-handler/{KIRO_SCHEME};\n"
        );
        if std::fs::write(&desktop_path, content).is_err() {
            return false;
        }

        let mut update_db = Command::new("update-desktop-database");
        update_db.arg(&dir);
        apply_clean_env(&mut update_db);
        let _ = update_db.status();

        let mut xdg = Command::new("xdg-mime");
        xdg.args([
            "default",
            DESKTOP_NAME,
            &format!("x-scheme-handler/{KIRO_SCHEME}"),
        ]);
        apply_clean_env(&mut xdg);
        let ok = xdg.status().map(|s| s.success()).unwrap_or(false);

        *REGISTERED.lock().unwrap() = true;
        let owned = ok && xdg_query_default().as_deref() == Some(DESKTOP_NAME);
        log(
            "info",
            &format!("[Login] kiro:// protocol reclaimed (Linux), owned={owned}"),
        );
        owned
    }

    pub fn unregister_kiro_protocol() {
        let mut reg = REGISTERED.lock().unwrap();
        if !*reg {
            return;
        }
        *reg = false;
        drop(reg);

        if let Some(prev) = PREVIOUS_HANDLER.lock().unwrap().take() {
            let mut xdg = Command::new("xdg-mime");
            xdg.args(["default", &prev, &format!("x-scheme-handler/{KIRO_SCHEME}")]);
            apply_clean_env(&mut xdg);
            let _ = xdg.status();
        }
        if let Some(dir) = apps_dir() {
            let _ = std::fs::remove_file(dir.join(DESKTOP_NAME));
            let mut update_db = Command::new("update-desktop-database");
            update_db.arg(&dir);
            apply_clean_env(&mut update_db);
            let _ = update_db.status();
        }
        log("info", "[Login] kiro:// protocol unregistered (Linux)");
    }
}

/// 强制抢占 kiro:// 默认处理者（社交登录发起时调用）
pub fn register_kiro_protocol() -> bool {
    platform::register_kiro_protocol()
}

/// 社交登录结束或应用退出时释放 kiro:// 协议
pub fn unregister_kiro_protocol() {
    platform::unregister_kiro_protocol();
}
