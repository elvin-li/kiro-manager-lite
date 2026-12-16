use tauri::{AppHandle, Runtime, Theme};

/// 同步主题模式给 Tauri 运行时（auto / light / dark）
pub fn apply_theme_mode<R: Runtime>(app: &AppHandle<R>, mode: &str) {
    let theme = match mode.trim().to_ascii_lowercase().as_str() {
        "light" => Some(Theme::Light),
        "dark" => Some(Theme::Dark),
        _ => None,
    };
    app.set_theme(theme);
}

/// 根据主题模式返回与渲染层一致的窗口背景十六进制颜色
pub fn window_background_hex(mode: &str) -> &'static str {
    let dark = match mode.trim().to_ascii_lowercase().as_str() {
        "dark" => true,
        "light" => false,
        _ => is_system_dark(),
    };
    if dark {
        "#111318"
    } else {
        "#f5f6fa"
    }
}

/// 根据主题模式返回 Tauri 窗口背景颜色
pub fn window_background_color(mode: &str) -> tauri::window::Color {
    if window_background_hex(mode) == "#111318" {
        tauri::window::Color(0x11, 0x13, 0x18, 0xff)
    } else {
        tauri::window::Color(0xf5, 0xf6, 0xfa, 0xff)
    }
}

fn is_system_dark() -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("defaults");
        cmd.args(["read", "-g", "AppleInterfaceStyle"]);
        crate::util_child_env::apply_clean_env(&mut cmd);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                return s.trim().eq_ignore_ascii_case("dark");
            }
        }
        false
    }
    #[cfg(target_os = "windows")]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        if let Ok(key) =
            hkcu.open_subkey("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        {
            if let Ok(val) = key.get_value::<u32, _>("AppsUseLightTheme") {
                return val == 0;
            }
        }
        false
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Ok(theme) = std::env::var("GTK_THEME") {
            if theme.to_ascii_lowercase().contains("dark") {
                return true;
            }
        }
        let mut cmd = std::process::Command::new("gsettings");
        cmd.args(["get", "org.gnome.desktop.interface", "color-scheme"]);
        crate::util_child_env::apply_clean_env(&mut cmd);
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                return s.to_ascii_lowercase().contains("prefer-dark");
            }
        }
        false
    }
}
