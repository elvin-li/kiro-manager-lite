//! 6 国语言 i18n 运行时（对齐上游 src/shared/i18n/core.ts）
//! 支持 zh-CN、zh-TW、en、ja、ko、vi 及 system 自动跟随系统语言。
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

pub const SOURCE_LANGUAGE: &str = "zh-CN";
pub const SYSTEM_FALLBACK_LANGUAGE: &str = "en";

#[derive(Debug, Clone, Copy)]
pub struct LanguageMeta {
    pub code: &'static str,
    pub label: &'static str,
}

pub const LANGUAGES: &[LanguageMeta] = &[
    LanguageMeta {
        code: "zh-CN",
        label: "简体中文",
    },
    LanguageMeta {
        code: "zh-TW",
        label: "繁體中文",
    },
    LanguageMeta {
        code: "en",
        label: "English",
    },
    LanguageMeta {
        code: "ja",
        label: "日本語",
    },
    LanguageMeta {
        code: "ko",
        label: "한국어",
    },
    LanguageMeta {
        code: "vi",
        label: "Tiếng Việt",
    },
];

fn raw_locale_json(code: &str) -> Option<&'static str> {
    match code {
        "zh-CN" => Some(include_str!("../assets/locales/zh-CN.json")),
        "zh-TW" => Some(include_str!("../assets/locales/zh-TW.json")),
        "en" => Some(include_str!("../assets/locales/en.json")),
        "ja" => Some(include_str!("../assets/locales/ja.json")),
        "ko" => Some(include_str!("../assets/locales/ko.json")),
        "vi" => Some(include_str!("../assets/locales/vi.json")),
        _ => None,
    }
}

fn load_dict(code: &str) -> HashMap<String, String> {
    let Some(raw) = raw_locale_json(code) else {
        return HashMap::new();
    };
    serde_json::from_str::<HashMap<String, String>>(raw).unwrap_or_default()
}

struct I18nState {
    setting: String,
    active: &'static str,
    cache: HashMap<&'static str, HashMap<String, String>>,
}

static STATE: OnceLock<RwLock<I18nState>> = OnceLock::new();

fn state() -> &'static RwLock<I18nState> {
    STATE.get_or_init(|| {
        let mut cache = HashMap::new();
        cache.insert("zh-CN", load_dict("zh-CN"));
        RwLock::new(I18nState {
            setting: SOURCE_LANGUAGE.to_string(),
            active: SOURCE_LANGUAGE,
            cache,
        })
    })
}

pub fn is_language_code(value: &str) -> bool {
    LANGUAGES.iter().any(|l| l.code == value)
}

pub fn is_language_setting(value: &str) -> bool {
    value == "system" || is_language_code(value)
}

pub fn canonical_code(code: &str) -> Option<&'static str> {
    LANGUAGES.iter().find(|l| l.code == code).map(|l| l.code)
}

pub fn language_meta(code: &str) -> LanguageMeta {
    LANGUAGES
        .iter()
        .copied()
        .find(|l| l.code == code)
        .unwrap_or(LANGUAGES[0])
}

/// 将 BCP 47 标签（zh-Hans-CN、zh-HK、en-US、ja-JP、ko-KR、vi-VN）映射到支持的语言代码。
pub fn match_language(tag: &str) -> Option<&'static str> {
    let lower = tag.trim().replace('_', "-").to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    let mut parts = lower.split('-');
    let primary = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    if primary == "zh" {
        let is_hant = rest
            .iter()
            .any(|p| *p == "hant" || matches!(*p, "tw" | "hk" | "mo"));
        return Some(if is_hant { "zh-TW" } else { "zh-CN" });
    }
    LANGUAGES
        .iter()
        .find(|l| {
            let l_primary = l.code.split('-').next().unwrap_or(l.code);
            l_primary.eq_ignore_ascii_case(primary)
        })
        .map(|l| l.code)
}

/// 读取操作系统首选语言列表。
pub fn detect_system_languages() -> Vec<String> {
    let mut tags = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    let trimmed = line
                        .trim()
                        .trim_end_matches(',')
                        .trim_matches('"')
                        .trim();
                    if !trimmed.is_empty() && trimmed != "(" && trimmed != ")" {
                        tags.push(trimmed.to_string());
                    }
                }
            }
        }
    }
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let clean = val.split('.').next().unwrap_or(&val).trim();
            if !clean.is_empty() && !clean.eq_ignore_ascii_case("c") && !clean.eq_ignore_ascii_case("posix") {
                tags.push(clean.to_string());
            }
        }
    }
    tags
}

pub fn resolve_language_setting(setting: &str, system_tags: &[String]) -> &'static str {
    if let Some(code) = canonical_code(setting) {
        return code;
    }
    if setting == "system" {
        for tag in system_tags {
            if let Some(matched) = match_language(tag) {
                return matched;
            }
        }
        return SYSTEM_FALLBACK_LANGUAGE;
    }
    SOURCE_LANGUAGE
}

pub fn fallback_chain(lang: &'static str) -> Vec<&'static str> {
    let mut chain = vec![lang];
    if lang == "zh-TW" {
        chain.push("zh-CN");
    }
    if !chain.contains(&"en") {
        chain.push("en");
    }
    if !chain.contains(&SOURCE_LANGUAGE) {
        chain.push(SOURCE_LANGUAGE);
    }
    chain
}

pub fn current_language() -> &'static str {
    state().read().unwrap().active
}

pub fn current_language_setting() -> String {
    state().read().unwrap().setting.clone()
}

/// 切换运行时语言并按需懒加载字典；返回实际激活的语言代码。
pub fn set_language(setting: &str) -> &'static str {
    let normalized = if is_language_setting(setting) {
        setting
    } else {
        SOURCE_LANGUAGE
    };
    let resolved = if normalized == "system" {
        let sys = detect_system_languages();
        resolve_language_setting(normalized, &sys)
    } else {
        resolve_language_setting(normalized, &[])
    };

    let mut g = state().write().unwrap();
    g.setting = normalized.to_string();
    g.active = resolved;
    for lang in fallback_chain(resolved) {
        g.cache.entry(lang).or_insert_with(|| load_dict(lang));
    }
    resolved
}

pub fn init_language(setting: &str) -> &'static str {
    set_language(setting)
}

pub fn t(key: &str) -> String {
    let g = state().read().unwrap();
    for lang in fallback_chain(g.active) {
        if let Some(val) = g.cache.get(lang).and_then(|d| d.get(key)) {
            return val.clone();
        }
    }
    key.to_string()
}

pub fn t_fmt(key: &str, params: &[(&str, &str)]) -> String {
    let template = t(key);
    format_template(&template, params)
}

/// 带回退文案的翻译查找：若字典命中则返回对应语言，否则返回 `fallback`。
pub fn tr(key: &str, fallback: &str) -> String {
    let g = state().read().unwrap();
    for lang in fallback_chain(g.active) {
        if let Some(val) = g.cache.get(lang).and_then(|d| d.get(key)) {
            return val.clone();
        }
    }
    fallback.to_string()
}

pub fn tr_fmt(key: &str, fallback: &str, params: &[(&str, &str)]) -> String {
    let template = tr(key, fallback);
    format_template(&template, params)
}

fn format_template(template: &str, params: &[(&str, &str)]) -> String {
    if params.is_empty() || !template.contains('{') {
        return template.to_string();
    }
    let mut out = template.to_string();
    for (k, v) in params {
        let needle = format!("{{{k}}}");
        if out.contains(&needle) {
            out = out.replace(&needle, v);
        }
    }
    out
}

pub fn lang_dict_len(code: &str) -> usize {
    load_dict(code).len()
}
