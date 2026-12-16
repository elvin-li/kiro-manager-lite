// 导入 / 导出格式解析与构建（100% 兼容上游 JSON / 精简 JSON / 卡密 / CSV / TXT / ZIP 分割导出）
use crate::types::{
    group_ids_of_account, Account, AccountGroup, ExportBundle, ExportBundleFile, KeyEntry,
    DEFAULT_REGION,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportFieldKey {
    Email,
    Password,
    RefreshToken,
    Provider,
    AccessToken,
    Nickname,
    Region,
    Subscription,
    UsedCredits,
    TotalCredits,
    Status,
}

impl ExportFieldKey {
    pub const ALL: &'static [ExportFieldKey] = &[
        Self::Email,
        Self::Password,
        Self::RefreshToken,
        Self::Provider,
        Self::AccessToken,
        Self::Nickname,
        Self::Region,
        Self::Subscription,
        Self::UsedCredits,
        Self::TotalCredits,
        Self::Status,
    ];

    pub const DEFAULTS: &'static [ExportFieldKey] = &[
        Self::Email,
        Self::Password,
        Self::RefreshToken,
        Self::Provider,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Email => "邮箱",
            Self::Password => "密码",
            Self::RefreshToken => "RefreshToken",
            Self::Provider => "登录方式",
            Self::AccessToken => "AccessToken",
            Self::Nickname => "昵称",
            Self::Region => "区域",
            Self::Subscription => "订阅",
            Self::UsedCredits => "已用积分",
            Self::TotalCredits => "总积分",
            Self::Status => "状态",
        }
    }

    pub fn importable(self) -> bool {
        matches!(
            self,
            Self::Email
                | Self::Password
                | Self::RefreshToken
                | Self::Provider
                | Self::Nickname
                | Self::Region
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Password => "password",
            Self::RefreshToken => "refreshToken",
            Self::Provider => "provider",
            Self::AccessToken => "accessToken",
            Self::Nickname => "nickname",
            Self::Region => "region",
            Self::Subscription => "subscription",
            Self::UsedCredits => "usedCredits",
            Self::TotalCredits => "totalCredits",
            Self::Status => "status",
        }
    }

    pub fn from_str_key(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportFieldSelection {
    pub key: ExportFieldKey,
    pub on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Oidc,
    Kami,
    Csv,
    Txt,
    Clipboard,
}

impl ExportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Oidc => "oidc",
            Self::Kami => "kami",
            Self::Csv => "csv",
            Self::Txt => "txt",
            Self::Clipboard => "clipboard",
        }
    }

    pub fn from_str_format(s: &str) -> Self {
        match s {
            "oidc" => Self::Oidc,
            "kami" => Self::Kami,
            "csv" => Self::Csv,
            "txt" => Self::Txt,
            "clipboard" => Self::Clipboard,
            _ => Self::Json,
        }
    }

    pub fn is_field_format(self) -> bool {
        matches!(self, Self::Kami | Self::Txt | Self::Csv | Self::Clipboard)
    }

    pub fn separator(self) -> &'static str {
        match self {
            Self::Kami => "----",
            _ => ",",
        }
    }

    pub fn ext(self) -> &'static str {
        match self {
            Self::Json | Self::Oidc => "json",
            Self::Csv => "csv",
            Self::Kami | Self::Txt | Self::Clipboard => "txt",
        }
    }
}

pub fn default_export_fields() -> Vec<ExportFieldSelection> {
    let mut out = Vec::with_capacity(ExportFieldKey::ALL.len());
    for &k in ExportFieldKey::DEFAULTS {
        out.push(ExportFieldSelection { key: k, on: true });
    }
    for &k in ExportFieldKey::ALL {
        if !ExportFieldKey::DEFAULTS.contains(&k) {
            out.push(ExportFieldSelection { key: k, on: false });
        }
    }
    out
}

pub fn normalize_export_fields(raw: Option<&Value>) -> Vec<ExportFieldSelection> {
    let Some(arr) = raw.and_then(|v| v.as_array()) else {
        return default_export_fields();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in arr {
        let Some(key_str) = item.get("key").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(key) = ExportFieldKey::from_str_key(key_str) else {
            continue;
        };
        if !seen.insert(key) {
            continue;
        }
        let on = item.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
        out.push(ExportFieldSelection { key, on });
    }
    for &k in ExportFieldKey::ALL {
        if !seen.contains(&k) {
            out.push(ExportFieldSelection { key: k, on: false });
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountImportItem {
    pub email: Option<String>,
    pub password: Option<String>,
    pub refresh_token: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub region: Option<String>,
    pub provider: Option<String>,
    pub nickname: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedImport {
    pub items: Vec<AccountImportItem>,
    pub full_accounts: Option<Vec<Account>>,
    pub full_groups: Vec<AccountGroup>,
}

pub fn normalize_idp(value: Option<&str>) -> String {
    let Some(raw) = value else {
        return "BuilderId".to_string();
    };
    let lower = raw.trim().to_lowercase();
    match lower.as_str() {
        "builderid" => "BuilderId".to_string(),
        "github" | "gh" => "Github".to_string(),
        "google" | "gmail" => "Google".to_string(),
        "enterprise" => "Enterprise".to_string(),
        _ => "BuilderId".to_string(),
    }
}

pub fn is_social_idp(idp: &str) -> bool {
    idp == "Github" || idp == "Google"
}

fn is_idp_name(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "builderid" | "github" | "google" | "enterprise" | "gh" | "gmail"
    )
}

fn split_credential_line(line: &str) -> Vec<&str> {
    static WS2_RE: OnceLock<Regex> = OnceLock::new();
    let ws2 = WS2_RE.get_or_init(|| Regex::new(r"\s{2,}").unwrap());
    if line.contains("----") {
        line.split("----").collect()
    } else if line.contains('\t') {
        line.split('\t').collect()
    } else if ws2.is_match(line) {
        ws2.split(line).collect()
    } else {
        line.split(',').collect()
    }
}

fn parse_kami_line(line: &str) -> AccountImportItem {
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    static AOA_RE: OnceLock<Regex> = OnceLock::new();
    static AOR_RE: OnceLock<Regex> = OnceLock::new();
    static JWT_RE: OnceLock<Regex> = OnceLock::new();
    let email_re = EMAIL_RE.get_or_init(|| Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@]+$").unwrap());
    let aoa_re = AOA_RE.get_or_init(|| Regex::new(r"^aoa[A-Za-z0-9_-]{20,}$").unwrap());
    let aor_re = AOR_RE.get_or_init(|| Regex::new(r"^aor[A-Za-z0-9_-]{20,}$").unwrap());
    let jwt_re = JWT_RE.get_or_init(|| Regex::new(r"^eyJ[\w-]+\.[\w-]+\.[\w-]+$").unwrap());

    let parts: Vec<&str> = split_credential_line(line).into_iter().map(str::trim).collect();
    let mut email: Option<String> = None;
    let mut password: Option<String> = None;
    let mut refresh_token: Option<String> = None;
    let mut client_id: Option<String> = None;
    let mut client_secret: Option<String> = None;
    let mut provider: Option<String> = None;

    // 0: None, 1: Email, 2: Password, 3: RefreshToken, 4: ClientId, 5: ClientSecret, 6: Provider, 7: AccessToken
    let mut kinds: Vec<u8> = vec![0; parts.len()];
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if email.is_none() && email_re.is_match(part) {
            email = Some((*part).to_string());
            kinds[idx] = 1;
        } else if provider.is_none() && is_idp_name(part) {
            provider = Some(normalize_idp(Some(part)));
            kinds[idx] = 6;
        } else if aoa_re.is_match(part) {
            kinds[idx] = 7;
        } else if refresh_token.is_none() && aor_re.is_match(part) {
            refresh_token = Some((*part).to_string());
            kinds[idx] = 3;
        } else if client_secret.is_none() && jwt_re.is_match(part) {
            client_secret = Some((*part).to_string());
            kinds[idx] = 5;
        }
    }

    if let Some(sec_idx) = kinds.iter().position(|&k| k == 5) {
        if sec_idx > 0 && kinds[sec_idx - 1] == 0 && !parts[sec_idx - 1].is_empty() {
            client_id = Some(parts[sec_idx - 1].to_string());
            kinds[sec_idx - 1] = 4;
        }
    }

    let mut rest: std::collections::VecDeque<&str> = parts
        .iter()
        .enumerate()
        .filter(|(i, _)| kinds[*i] == 0)
        .map(|(_, s)| *s)
        .collect();

    for slot in 0..6 {
        let already = match slot {
            0 => email.is_some(),
            1 => password.is_some(),
            2 => refresh_token.is_some(),
            3 => client_id.is_some(),
            4 => client_secret.is_some(),
            _ => provider.is_some(),
        };
        if already {
            continue;
        }
        let Some(val) = rest.pop_front() else {
            break;
        };
        if val.is_empty() {
            continue;
        }
        match slot {
            0 => email = Some(val.to_string()),
            1 => password = Some(val.to_string()),
            2 => refresh_token = Some(val.to_string()),
            3 => client_id = Some(val.to_string()),
            4 => client_secret = Some(val.to_string()),
            _ => provider = Some(normalize_idp(Some(val))),
        }
    }

    let password = password.filter(|p| p != "no_password");
    let final_provider = provider.unwrap_or_else(|| {
        if client_id.is_none() && client_secret.is_none() {
            "Google".to_string()
        } else {
            "BuilderId".to_string()
        }
    });

    AccountImportItem {
        email,
        password,
        refresh_token: refresh_token.unwrap_or_default(),
        client_id,
        client_secret,
        region: None,
        provider: Some(final_provider),
        nickname: None,
    }
}

fn parse_kami_lines(text: &str) -> Vec<AccountImportItem> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(parse_kami_line)
        .filter(|it| !it.refresh_token.is_empty())
        .collect()
}

fn parse_csv_row(row: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let chars: Vec<char> = row.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if quoted {
            if ch == '"' {
                if i + 1 < chars.len() && chars[i + 1] == '"' {
                    cur.push('"');
                    i += 1;
                } else {
                    quoted = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            quoted = true;
        } else if ch == ',' {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
        i += 1;
    }
    out.push(cur.trim().to_string());
    out
}

fn header_alias(h: &str) -> Option<&'static str> {
    match h.trim().to_lowercase().as_str() {
        "邮箱" | "email" => Some("email"),
        "昵称" | "nickname" => Some("nickname"),
        "登录方式" | "idp" | "provider" => Some("provider"),
        "密码" | "password" => Some("password"),
        "refreshtoken" | "refresh token" | "token" => Some("refreshToken"),
        "clientid" => Some("clientId"),
        "clientsecret" => Some("clientSecret"),
        "region" | "区域" => Some("region"),
        _ => None,
    }
}

fn parse_csv(text: &str) -> Vec<AccountImportItem> {
    let lines: Vec<&str> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let first = parse_csv_row(lines[0]);
    let mapped: Vec<Option<&'static str>> = first.iter().map(|h| header_alias(h)).collect();
    if mapped.iter().filter(|x| x.is_some()).count() < 2 {
        return parse_kami_lines(text);
    }
    lines
        .iter()
        .skip(1)
        .map(|line| {
            let cells = parse_csv_row(line);
            let mut item = AccountImportItem::default();
            for (idx, field) in mapped.iter().enumerate() {
                let Some(f) = field else { continue };
                let Some(val) = cells.get(idx).filter(|s| !s.is_empty()) else {
                    continue;
                };
                match *f {
                    "email" => item.email = Some(val.clone()),
                    "nickname" => item.nickname = Some(val.clone()),
                    "provider" => item.provider = Some(val.clone()),
                    "password" => item.password = Some(val.clone()),
                    "refreshToken" => item.refresh_token = val.clone(),
                    "clientId" => item.client_id = Some(val.clone()),
                    "clientSecret" => item.client_secret = Some(val.clone()),
                    "region" => item.region = Some(val.clone()),
                    _ => {}
                }
            }
            item
        })
        .filter(|it| !it.refresh_token.is_empty())
        .collect()
}

fn pick_str(obj: &Map<String, Value>, names: &[&str]) -> Option<String> {
    for &name in names {
        if let Some(v) = obj.get(name) {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            } else if v.is_number() {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn parse_json_entry(raw: &Map<String, Value>) -> AccountImportItem {
    let mut merged = raw
        .get("kiro_auth_token_raw")
        .or_else(|| raw.get("kiroAuthTokenRaw"))
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    for (k, v) in raw {
        merged.insert(k.clone(), v.clone());
    }

    let provider = pick_str(
        &merged,
        &[
            "provider",
            "idp",
            "login_provider",
            "loginProvider",
            "login_option",
            "loginOption",
        ],
    );
    let auth_method = pick_str(&merged, &["authMethod", "auth_method"]);
    let fallback_provider = provider.or_else(|| {
        if auth_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("social"))
        {
            Some("Google".to_string())
        } else {
            None
        }
    });

    AccountImportItem {
        email: pick_str(&merged, &["email", "login_hint", "loginHint"]),
        password: pick_str(&merged, &["password"]),
        refresh_token: pick_str(&merged, &["refreshToken", "refresh_token"]).unwrap_or_default(),
        client_id: pick_str(&merged, &["clientId", "client_id"]),
        client_secret: pick_str(&merged, &["clientSecret", "client_secret"]),
        region: pick_str(&merged, &["region", "authRegion", "auth_region"]),
        provider: fallback_provider,
        nickname: pick_str(&merged, &["nickname"]),
    }
}

pub fn parse_import_content(raw: &str) -> ParsedImport {
    let text = raw.trim();
    if text.is_empty() {
        return ParsedImport::default();
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(text) {
        if let Some(obj) = parsed.as_object() {
            if let Some(acc_val) = obj.get("accounts").filter(|v| v.is_array()) {
                let accounts: Vec<Account> =
                    serde_json::from_value(acc_val.clone()).unwrap_or_default();
                let groups: Vec<AccountGroup> = obj
                    .get("groups")
                    .and_then(|v| serde_json::from_value(v.clone()).ok())
                    .unwrap_or_default();
                return ParsedImport {
                    items: Vec::new(),
                    full_accounts: Some(accounts),
                    full_groups: groups,
                };
            }
        }
        let arr: Vec<Value> = match parsed {
            Value::Array(a) => a,
            other => vec![other],
        };
        let items = arr
            .iter()
            .filter_map(|v| v.as_object())
            .map(parse_json_entry)
            .filter(|it| !it.refresh_token.is_empty())
            .collect();
        return ParsedImport {
            items,
            ..Default::default()
        };
    }

    let items = if text.contains(',') && !text.contains("----") {
        parse_csv(text)
    } else {
        parse_kami_lines(text)
    };
    ParsedImport {
        items,
        ..Default::default()
    }
}

pub fn export_stamp() -> String {
    chrono::Local::now().format("%Y%m%d-%H%M%S").to_string()
}

pub fn safe_name_part(value: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[^a-zA-Z0-9._-]+").unwrap());
    let cleaned = re.replace_all(value.trim(), "-");
    let trimmed = cleaned.trim_matches('-');
    trimmed.chars().take(40).collect()
}

pub fn failed_items_filename(count: usize) -> String {
    format!("kiro-failed-{}-{count}个.json", export_stamp())
}

pub fn build_import_items_json(items: &[AccountImportItem]) -> String {
    let arr: Vec<Value> = items
        .iter()
        .map(|it| {
            let mut m = Map::new();
            m.insert(
                "email".into(),
                Value::String(it.email.clone().unwrap_or_default()),
            );
            m.insert("accessToken".into(), Value::String(String::new()));
            m.insert("refreshToken".into(), Value::String(it.refresh_token.clone()));
            m.insert(
                "provider".into(),
                Value::String(it.provider.clone().unwrap_or_else(|| "BuilderId".to_string())),
            );
            if let Some(ref cid) = it.client_id {
                m.insert("clientId".into(), Value::String(cid.clone()));
            }
            if let Some(ref sec) = it.client_secret {
                m.insert("clientSecret".into(), Value::String(sec.clone()));
            }
            if let Some(ref reg) = it.region {
                m.insert("region".into(), Value::String(reg.clone()));
            }
            Value::Object(m)
        })
        .collect();
    serde_json::to_string_pretty(&arr).unwrap_or_else(|_| "[]".to_string())
}

fn export_field_value(account: &Account, key: ExportFieldKey) -> String {
    match key {
        ExportFieldKey::Email => account.email.clone(),
        ExportFieldKey::Password => account
            .password
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "no_password".to_string()),
        ExportFieldKey::AccessToken => account.credentials.access_token.clone(),
        ExportFieldKey::RefreshToken => account.credentials.refresh_token.clone(),
        ExportFieldKey::Provider => {
            if account.idp.is_empty() {
                "BuilderId".to_string()
            } else {
                account.idp.clone()
            }
        }
        ExportFieldKey::Nickname => account.nickname.clone().unwrap_or_default(),
        ExportFieldKey::Region => account
            .credentials
            .region
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_REGION.to_string()),
        ExportFieldKey::Subscription => account
            .subscription
            .title
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| account.subscription.sub_type.clone()),
        ExportFieldKey::UsedCredits => format!("{}", account.usage.current),
        ExportFieldKey::TotalCredits => format!("{}", account.usage.limit),
        ExportFieldKey::Status => account.status.clone(),
    }
}

fn export_field_cells(account: &Account, key: ExportFieldKey, fixed: bool) -> Vec<String> {
    let val = export_field_value(account, key);
    if key != ExportFieldKey::RefreshToken {
        return vec![val];
    }
    let cid = account.credentials.client_id.as_deref().unwrap_or("");
    let sec = account.credentials.client_secret.as_deref().unwrap_or("");
    if fixed || !cid.is_empty() || !sec.is_empty() {
        vec![val, cid.to_string(), sec.to_string()]
    } else {
        vec![val]
    }
}

fn build_field_lines(
    format: ExportFormat,
    accounts: &[Account],
    fields: &[ExportFieldSelection],
) -> String {
    let keys: Vec<ExportFieldKey> = fields.iter().filter(|f| f.on).map(|f| f.key).collect();
    let sep = format.separator();
    if format == ExportFormat::Csv {
        let quote = |cell: &str| format!("\"{}\"", cell.replace('"', "\"\""));
        let mut headers = Vec::new();
        for &k in &keys {
            headers.push(quote(k.label()));
            if k == ExportFieldKey::RefreshToken {
                headers.push(quote("clientId"));
                headers.push(quote("clientSecret"));
            }
        }
        let mut lines = vec![headers.join(sep)];
        for acc in accounts {
            let cells: Vec<String> = keys
                .iter()
                .flat_map(|&k| export_field_cells(acc, k, true))
                .map(|c| quote(&c))
                .collect();
            lines.push(cells.join(sep));
        }
        format!("\u{feff}{}", lines.join("\n"))
    } else {
        accounts
            .iter()
            .map(|acc| {
                keys.iter()
                    .flat_map(|&k| export_field_cells(acc, k, false))
                    .collect::<Vec<_>>()
                    .join(sep)
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub fn build_export_content(
    format: ExportFormat,
    accounts: &[Account],
    include_credentials: bool,
    app_version: &str,
    groups: &[AccountGroup],
    fields: &[ExportFieldSelection],
) -> String {
    if format.is_field_format() {
        return build_field_lines(format, accounts, fields);
    }
    match format {
        ExportFormat::Json => {
            let mut referenced = HashSet::new();
            for acc in accounts {
                for gid in group_ids_of_account(acc) {
                    referenced.insert(gid);
                }
            }
            let used_groups: Vec<AccountGroup> = groups
                .iter()
                .filter(|g| referenced.contains(&g.id))
                .cloned()
                .collect();
            let clean_accounts: Vec<Value> = accounts
                .iter()
                .map(|acc| {
                    let mut c = acc.clone();
                    c.is_active = false;
                    if !include_credentials {
                        c.password = None;
                        c.credentials.access_token.clear();
                        c.credentials.refresh_token.clear();
                    }
                    let mut val = serde_json::to_value(c).unwrap_or(Value::Null);
                    if let Some(obj) = val.as_object_mut() {
                        obj.remove("isActive");
                    }
                    val
                })
                .collect();

            let mut root = Map::new();
            root.insert("app".into(), Value::String("kiro-account-lite".to_string()));
            root.insert("version".into(), Value::String(app_version.to_string()));
            root.insert(
                "exportedAt".into(),
                Value::Number(serde_json::Number::from(crate::utils::now_ms())),
            );
            root.insert("accounts".into(), Value::Array(clean_accounts));
            if !used_groups.is_empty() {
                root.insert(
                    "groups".into(),
                    serde_json::to_value(used_groups).unwrap_or(Value::Array(Vec::new())),
                );
            }
            serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_else(|_| "{}".to_string())
        }
        ExportFormat::Oidc => {
            let list: Vec<Value> = accounts
                .iter()
                .map(|a| {
                    let mut item = Map::new();
                    item.insert("email".into(), Value::String(a.email.clone()));
                    item.insert(
                        "accessToken".into(),
                        Value::String(a.credentials.access_token.clone()),
                    );
                    item.insert(
                        "refreshToken".into(),
                        Value::String(a.credentials.refresh_token.clone()),
                    );
                    item.insert(
                        "provider".into(),
                        Value::String(if a.idp.is_empty() {
                            "BuilderId".to_string()
                        } else {
                            a.idp.clone()
                        }),
                    );
                    if let Some(ref cid) = a.credentials.client_id {
                        if !cid.is_empty() {
                            item.insert("clientId".into(), Value::String(cid.clone()));
                        }
                    }
                    if let Some(ref sec) = a.credentials.client_secret {
                        if !sec.is_empty() {
                            item.insert("clientSecret".into(), Value::String(sec.clone()));
                        }
                    }
                    Value::Object(item)
                })
                .collect();
            serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_string())
        }
        _ => String::new(),
    }
}

pub fn export_filename(format: ExportFormat, accounts: &[Account]) -> String {
    let ext = format.ext();
    if accounts.len() == 1 {
        let a = &accounts[0];
        let raw = a
            .nickname
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| a.email.split('@').next().unwrap_or(""));
        let name = safe_name_part(raw);
        if !name.is_empty() {
            return format!("kiro-account-{name}-{}.{ext}", export_stamp());
        }
    }
    format!("kiro-accounts-{}.{ext}", export_stamp())
}

pub fn bundle_filename(accounts: &[Account]) -> String {
    if accounts.len() == 1 {
        let a = &accounts[0];
        let raw = a
            .nickname
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| a.email.split('@').next().unwrap_or(""));
        let name = safe_name_part(raw);
        if !name.is_empty() {
            return format!("kiro-account-{name}-{}.zip", export_stamp());
        }
    }
    format!("kiro-accounts-{}.zip", export_stamp())
}

pub fn build_split_bundle(
    format: ExportFormat,
    accounts: &[Account],
    include_credentials: bool,
    app_version: &str,
    groups: &[AccountGroup],
    fields: &[ExportFieldSelection],
) -> ExportBundle {
    let mut used = HashSet::new();
    let mut unique_name = |name: String| -> String {
        if used.insert(name.clone()) {
            return name;
        }
        let (base, ext) = match name.rsplit_once('.') {
            Some((b, e)) => (b.to_string(), format!(".{e}")),
            None => (name, String::new()),
        };
        let mut idx = 2usize;
        loop {
            let cand = format!("{base}-{idx}{ext}");
            if used.insert(cand.clone()) {
                return cand;
            }
            idx += 1;
        }
    };

    let mut files = Vec::with_capacity(accounts.len() + 1);
    for acc in accounts {
        let one = [acc.clone()];
        let fname = unique_name(export_filename(format, &one));
        let content = build_export_content(
            format,
            &one,
            include_credentials,
            app_version,
            groups,
            fields,
        );
        files.push(ExportBundleFile {
            name: fname,
            content,
        });
    }
    let all_name = unique_name(format!("all.{}", format.ext()));
    let all_content = build_export_content(
        format,
        accounts,
        include_credentials,
        app_version,
        groups,
        fields,
    );
    files.push(ExportBundleFile {
        name: all_name,
        content: all_content,
    });
    ExportBundle { files }
}

pub fn build_api_key_export_content(with_region: bool, keys: &[KeyEntry]) -> String {
    let mut out = String::new();
    for entry in keys {
        if with_region {
            let reg = if entry.region.is_empty() {
                DEFAULT_REGION
            } else {
                &entry.region
            };
            out.push_str(&format!("{}----{reg}\n", entry.key));
        } else {
            out.push_str(&format!("{}\n", entry.key));
        }
    }
    out
}

pub fn api_key_export_filename() -> String {
    format!("kiro-api-keys-{}.txt", export_stamp())
}

#[allow(dead_code)]
fn _keep_hashmap_unused_clean(_: &HashMap<String, String>) {}
