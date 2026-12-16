// 界面格式化、隐私打码、徽章配色、剪贴板与文件对话框辅助
use crate::types::{Account, KeyEntry};
use crate::utils::now_ms;
use chrono::{Datelike, Local, TimeZone};
use egui::Color32;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

/// 隐私模式下的邮箱打码（按稳定摘要前缀 + `***`，域名统一 `***.com`）
pub fn mask_email(email: &str) -> String {
    if email.is_empty() {
        return String::new();
    }
    let mut hasher = Sha256::new();
    hasher.update(email.as_bytes());
    let hex_str = hex::encode(hasher.finalize());
    let p = &hex_str[..10];
    format!("{}******{}@***.com", &p[..2], &p[8..10])
}

pub fn mask_nickname(email: &str) -> String {
    mask_email(email)
        .split('@')
        .next()
        .unwrap_or("")
        .to_string()
}

pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 16 {
        let head: String = chars.iter().take(4).collect();
        let stars = "*".repeat(chars.len().saturating_sub(4).max(4));
        format!("{head}{stars}")
    } else {
        let head: String = chars.iter().take(8).collect();
        let tail: String = chars[chars.len() - 8..].iter().collect();
        let mid_stars = "*".repeat((chars.len() - 16).min(16));
        format!("{head}{mid_stars}{tail}")
    }
}

pub fn mask_user_id(value: &str) -> String {
    if let Some(dot) = value.find('.') {
        let dir = &value[..dot];
        let rest: Vec<char> = value[dot + 1..].chars().collect();
        if rest.len() <= 12 {
            return format!("{dir}.{}", rest.iter().collect::<String>());
        }
        let h: String = rest.iter().take(8).collect();
        let t: String = rest[rest.len() - 4..].iter().collect();
        format!("{dir}.{h}{}{t}", "•".repeat(12))
    } else {
        let chars: Vec<char> = value.chars().collect();
        if chars.len() <= 12 {
            return value.to_string();
        }
        let h: String = chars.iter().take(8).collect();
        let t: String = chars[chars.len() - 4..].iter().collect();
        format!("{h}{}{t}", "•".repeat(12))
    }
}

pub fn display_email(email: &str, privacy: bool) -> String {
    if privacy {
        mask_email(email)
    } else {
        email.to_string()
    }
}

pub fn display_key(key: &str, privacy: bool) -> String {
    if privacy {
        mask_key(key)
    } else {
        key.to_string()
    }
}

pub fn display_user_id(uid: &str, privacy: bool) -> String {
    if privacy {
        mask_user_id(uid)
    } else {
        uid.to_string()
    }
}

pub fn display_note(note: Option<&str>, privacy: bool) -> String {
    let trimmed = note.unwrap_or("").trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if privacy {
        "****".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn display_name(account: &Account, privacy: bool) -> String {
    if privacy {
        return mask_nickname(&account.email);
    }
    account
        .nickname
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| account.email.split('@').next().unwrap_or(&account.email).to_string())
}

pub fn endpoint_name(host_or_url: &str) -> String {
    let host = url::Url::parse(host_or_url)
        .ok()
        .and_then(|u| u.host_str().map(ToString::to_string))
        .unwrap_or_else(|| host_or_url.to_string());
    if host.starts_with("q.") || host.starts_with("q-fips.") {
        "Amazon Q".to_string()
    } else if host.starts_with("codewhisperer.") {
        "CodeWhisperer".to_string()
    } else if host.starts_with("runtime.") && host.ends_with(".kiro.dev") {
        "Kiro Runtime（API Key）".to_string()
    } else {
        host
    }
}

pub fn format_credits(value: Option<f64>, precision: bool) -> String {
    let Some(v) = value.filter(|v| v.is_finite()) else {
        return "-".to_string();
    };
    if precision {
        format!("{v:.2}")
    } else {
        format!("{}", v.round() as i64)
    }
}

pub fn format_credits_grouped(value: Option<f64>, precision: bool) -> String {
    let Some(v) = value.filter(|v| v.is_finite()) else {
        return "-".to_string();
    };
    let s = if precision {
        format!("{v:.2}")
    } else {
        format!("{}", v.round() as i64)
    };
    let (int_part, frac_part) = match s.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (s.as_str(), None),
    };
    let neg = int_part.starts_with('-');
    let digits = int_part.trim_start_matches('-');
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_out: String = grouped.chars().rev().collect();
    let prefix = if neg { "-" } else { "" };
    match frac_part {
        Some(f) => format!("{prefix}{int_out}.{f}"),
        None => format!("{prefix}{int_out}"),
    }
}

pub fn format_credits_pair(current: Option<f64>, limit: Option<f64>, precision: bool, compact: bool) -> String {
    let sep = if compact { "/" } else { " / " };
    format!(
        "{}{}{}",
        format_credits(current, precision),
        sep,
        format_credits(limit, precision)
    )
}

pub fn format_rate(rate: Option<f64>) -> String {
    let Some(r) = rate.filter(|r| r.is_finite()) else {
        return String::new();
    };
    if (r.fract()).abs() < 1e-6 {
        format!("{}x", r.round() as i64)
    } else {
        let s = format!("{r:.2}");
        format!("{}x", s.trim_end_matches('0').trim_end_matches('.'))
    }
}

pub fn format_checked_at(ts_ms: Option<i64>) -> String {
    let Some(ts) = ts_ms.filter(|&t| t > 0) else {
        return "从未".to_string();
    };
    let Some(dt) = Local.timestamp_millis_opt(ts).single() else {
        return "-".to_string();
    };
    let today = Local::now();
    if dt.year() == today.year() && dt.month() == today.month() && dt.day() == today.day() {
        dt.format("%H:%M:%S").to_string()
    } else {
        dt.format("%Y-%m-%d %H:%M:%S").to_string()
    }
}

pub fn format_full_datetime(ts_ms: Option<i64>) -> String {
    let Some(ts) = ts_ms.filter(|&t| t > 0) else {
        return "-".to_string();
    };
    let Some(dt) = Local.timestamp_millis_opt(ts).single() else {
        return "-".to_string();
    };
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn format_date(ts_ms: Option<i64>) -> String {
    let Some(ts) = ts_ms.filter(|&t| t > 0) else {
        return "-".to_string();
    };
    let Some(dt) = Local.timestamp_millis_opt(ts).single() else {
        return "-".to_string();
    };
    dt.format("%Y-%m-%d").to_string()
}

pub fn format_log_time(ts_ms: i64) -> String {
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return "-".to_string();
    };
    dt.format("%m-%d %H:%M:%S%.3f").to_string()
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: &[&str] = &["B", "KB", "MB", "GB"];
    let mut val = bytes as f64;
    let mut i = 0;
    while val >= 1024.0 && i < UNITS.len() - 1 {
        val /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{val:.1} {}", UNITS[i])
    }
}

pub fn format_countdown(target_ms: Option<i64>) -> String {
    let Some(target) = target_ms else {
        return "-".to_string();
    };
    let rem_ms = (target - now_ms()).max(0);
    let secs = rem_ms / 1000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

pub fn token_life_label(expires_at: i64) -> (String, Color32) {
    if expires_at <= 0 {
        return ("未知".to_string(), Color32::GRAY);
    }
    let rem = expires_at - now_ms();
    if rem <= 0 {
        return ("已过期".to_string(), Color32::from_rgb(0xff, 0x4d, 0x4f));
    }
    let mins = rem / 60_000;
    if mins < 60 {
        (
            format!("剩 {mins} 分钟"),
            if mins <= 15 {
                Color32::from_rgb(0xfa, 0xad, 0x14)
            } else {
                Color32::from_rgb(0x52, 0xc4, 0x1a)
            },
        )
    } else {
        (
            format!("剩 {} 小时", mins / 60),
            Color32::from_rgb(0x52, 0xc4, 0x1a),
        )
    }
}

pub fn status_badge(status: &str) -> (&'static str, Color32) {
    match status {
        "active" => ("正常", Color32::from_rgb(0x52, 0xc4, 0x1a)),
        "expired" => ("已过期", Color32::from_rgb(0xfa, 0x8c, 0x16)),
        "error" => ("异常", Color32::from_rgb(0xff, 0x4d, 0x4f)),
        "banned" => ("已封禁", Color32::from_rgb(0xf5, 0x22, 0x2d)),
        "exhausted" => ("额度耗尽", Color32::from_rgb(0xfa, 0xad, 0x14)),
        _ => ("未检查", Color32::from_rgb(0x8c, 0x8c, 0x8c)),
    }
}

pub fn subscription_badge(sub_type: &str, title: Option<&str>) -> (String, Color32) {
    let label = title
        .filter(|s| !s.is_empty())
        .unwrap_or(match sub_type {
            "Pro" => "Pro",
            "Pro_Plus" => "Pro+",
            "Pro_Max" => "Pro Max",
            "Power" => "Power",
            "Teams" => "Teams",
            "Student" => "Student",
            _ => "Free",
        })
        .to_string();
    let color = match sub_type {
        "Pro" => Color32::from_rgb(0x16, 0x77, 0xff),
        "Pro_Plus" => Color32::from_rgb(0x72, 0x2e, 0xd1),
        "Pro_Max" => Color32::from_rgb(0xeb, 0x2f, 0x96),
        "Power" => Color32::from_rgb(0xfa, 0xad, 0x14),
        "Teams" => Color32::from_rgb(0x13, 0xc2, 0xc2),
        "Student" => Color32::from_rgb(0x52, 0xc4, 0x1a),
        _ => Color32::from_rgb(0x8c, 0x8c, 0x8c),
    };
    (label, color)
}

pub fn idp_badge(idp: &str) -> (&'static str, Color32) {
    match idp {
        "BuilderId" => ("Builder ID", Color32::from_rgb(0x2f, 0x54, 0xeb)),
        "Github" => ("GitHub", Color32::from_rgb(0x6e, 0x76, 0x81)),
        "Google" => ("Google", Color32::from_rgb(0xf5, 0x22, 0x2d)),
        "Enterprise" => ("Enterprise", Color32::from_rgb(0xfa, 0xad, 0x14)),
        _ => ("Kiro", Color32::from_rgb(0x8c, 0x8c, 0x8c)),
    }
}

pub fn key_status_of(entry: &KeyEntry) -> &'static str {
    if entry.last_error.as_deref().is_some_and(|s| !s.is_empty()) {
        "error"
    } else if entry.last_checked_at.is_some() {
        "normal"
    } else {
        "unchecked"
    }
}

pub fn key_status_badge(entry: &KeyEntry) -> (&'static str, Color32) {
    match key_status_of(entry) {
        "normal" => ("正常", Color32::from_rgb(0x52, 0xc4, 0x1a)),
        "error" => ("异常", Color32::from_rgb(0xff, 0x4d, 0x4f)),
        _ => ("未检查", Color32::from_rgb(0x8c, 0x8c, 0x8c)),
    }
}

pub fn usage_color(percent_0_to_1: f64) -> Color32 {
    if percent_0_to_1 >= 0.9 {
        Color32::from_rgb(0xff, 0x4d, 0x4f)
    } else if percent_0_to_1 >= 0.7 {
        Color32::from_rgb(0xfa, 0xad, 0x14)
    } else {
        Color32::from_rgb(0x52, 0xc4, 0x1a)
    }
}

pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| format!("访问剪贴板失败：{e}"))?;
    cb.set_text(text.to_string())
        .map_err(|e| format!("写入剪贴板失败：{e}"))?;
    Ok(())
}

pub fn pick_open_file(extensions: &[&str]) -> Option<PathBuf> {
    let mut dlg = rfd::FileDialog::new();
    if !extensions.is_empty() {
        dlg = dlg.add_filter("Supported Files", extensions);
    }
    dlg.pick_file()
}

pub fn pick_save_file(default_name: &str, ext: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_file_name(default_name)
        .add_filter(ext, &[ext])
        .save_file()
}
