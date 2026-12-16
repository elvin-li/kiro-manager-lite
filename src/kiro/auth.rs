use crate::kiro::endpoints::{service_region, KIRO_OIDC_SCOPES, KIRO_START_URL};
use crate::logging::log;
use crate::types::{LocalKiroCredentials, DEFAULT_REGION};
use crate::utils::write_file_atomic;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::path::PathBuf;

const KIRO_AUTH_TOKEN_FILE: &str = "kiro-auth-token.json";

pub const KIRO_BUILDER_ID_PLACEHOLDER_ARN: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
pub const KIRO_SOCIAL_PROFILE_ARN: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";

const ENTERPRISE_FALLBACK_ACCOUNT_ID: &str = "610548660232";
const ENTERPRISE_FALLBACK_PROFILE_ID: &str = "VNECVYCYYAWN";

pub fn kiro_sso_cache_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".aws")
        .join("sso")
        .join("cache")
}

pub fn kiro_auth_token_path() -> PathBuf {
    kiro_sso_cache_dir().join(KIRO_AUTH_TOKEN_FILE)
}

pub fn sso_cache_file(target: &str) -> Option<PathBuf> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    let file = PathBuf::from(trimmed);
    let abs = if file.is_absolute() {
        file
    } else {
        std::env::current_dir().ok()?.join(file)
    };
    let clean = normalize_lexical_path(&abs);
    let cache_dir = normalize_lexical_path(&kiro_sso_cache_dir());
    if clean.parent() == Some(cache_dir.as_path())
        && clean
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("json"))
            .unwrap_or(false)
    {
        Some(clean)
    } else {
        None
    }
}

fn normalize_lexical_path(path: &std::path::Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

fn enterprise_fallback_arn(region: Option<&str>) -> String {
    format!(
        "arn:aws:codewhisperer:{}:{}:profile/{}",
        service_region(region),
        ENTERPRISE_FALLBACK_ACCOUNT_ID,
        ENTERPRISE_FALLBACK_PROFILE_ID
    )
}

pub fn is_social_login(auth_method: Option<&str>, provider: Option<&str>) -> bool {
    auth_method == Some("social")
        || provider == Some("Github")
        || provider == Some("Google")
}

fn is_placeholder_arn(arn: Option<&str>) -> bool {
    arn == Some(KIRO_BUILDER_ID_PLACEHOLDER_ARN)
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

pub fn profile_arn_candidates(
    profile_arn: Option<&str>,
    auth_method: Option<&str>,
    provider: Option<&str>,
    region: Option<&str>,
) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = Vec::new();
    if let Some(arn) = profile_arn.filter(|s| !s.is_empty()) {
        if !is_placeholder_arn(Some(arn)) {
            push_unique(&mut out, Some(arn.to_string()));
        }
    }

    if is_social_login(auth_method, provider) {
        push_unique(&mut out, Some(KIRO_SOCIAL_PROFILE_ARN.to_string()));
        return out;
    }

    let fallback = if provider == Some("Enterprise") {
        enterprise_fallback_arn(region)
    } else {
        KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string()
    };
    push_unique(&mut out, Some(fallback));
    push_unique(&mut out, None);
    out
}

pub fn resolve_profile_arn(
    profile_arn: Option<&str>,
    auth_method: Option<&str>,
    provider: Option<&str>,
    region: Option<&str>,
) -> String {
    profile_arn_candidates(profile_arn, auth_method, provider, region)
        .into_iter()
        .flatten()
        .next()
        .unwrap_or_else(|| KIRO_BUILDER_ID_PLACEHOLDER_ARN.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroAuthTokenFile {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
}

fn compute_client_id_hash(start_url: Option<&str>) -> String {
    let url = start_url.filter(|s| !s.is_empty()).unwrap_or(KIRO_START_URL);
    let payload = serde_json::json!({ "startUrl": url }).to_string();
    let mut hasher = Sha1::new();
    hasher.update(payload.as_bytes());
    hex::encode(hasher.finalize())
}

async fn list_cache_files() -> Vec<String> {
    let dir = kiro_sso_cache_dir();
    let Ok(mut rd) = tokio::fs::read_dir(&dir).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        if let Ok(name) = entry.file_name().into_string() {
            out.push(name);
        }
    }
    out
}

async fn delete_cache_files<F>(should_delete: F, log_errors: bool) -> usize
where
    F: Fn(&str) -> bool,
{
    let dir = kiro_sso_cache_dir();
    let mut deleted = 0usize;
    for file in list_cache_files().await {
        if !should_delete(&file) {
            continue;
        }
        match tokio::fs::remove_file(dir.join(&file)).await {
            Ok(()) => deleted += 1,
            Err(e) => {
                if log_errors {
                    log("warn", &format!("[KiroAuth] failed to delete {file}: {e}"));
                }
            }
        }
    }
    deleted
}

pub struct WriteTokenInput {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_iso: String,
    pub auth_method: String,
    pub provider: String,
    pub region: Option<String>,
    pub start_url: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub profile_arn: Option<String>,
    pub prune_stale_registrations: bool,
}

#[derive(Debug, Clone)]
pub struct WriteTokenResult {
    pub token_path: String,
    pub client_reg_path: Option<String>,
    pub pruned_registrations: usize,
}

async fn write_private_json(file: &PathBuf, data: &serde_json::Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(data).map_err(|e| e.to_string())?;
    write_file_atomic(file, text.as_bytes(), Some(0o600))
        .await
        .map_err(|e| e.to_string())
}

pub async fn write_kiro_auth_token(input: WriteTokenInput) -> Result<WriteTokenResult, String> {
    let cache_dir = kiro_sso_cache_dir();
    tokio::fs::create_dir_all(&cache_dir)
        .await
        .map_err(|e| e.to_string())?;

    let client_id_hash = compute_client_id_hash(input.start_url.as_deref());
    let mut token_map = serde_json::Map::new();
    token_map.insert("accessToken".into(), serde_json::Value::String(input.access_token));
    token_map.insert("refreshToken".into(), serde_json::Value::String(input.refresh_token));
    if let Some(arn) = input.profile_arn.as_deref().filter(|s| !s.is_empty()) {
        token_map.insert("profileArn".into(), serde_json::Value::String(arn.to_string()));
    }
    token_map.insert("expiresAt".into(), serde_json::Value::String(input.expires_at_iso));
    if input.auth_method != "social" {
        token_map.insert("clientIdHash".into(), serde_json::Value::String(client_id_hash.clone()));
        token_map.insert(
            "region".into(),
            serde_json::Value::String(
                input
                    .region
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(DEFAULT_REGION)
                    .to_string(),
            ),
        );
    }
    token_map.insert("authMethod".into(), serde_json::Value::String(input.auth_method.clone()));
    token_map.insert("provider".into(), serde_json::Value::String(input.provider));

    let token_path = kiro_auth_token_path();
    write_private_json(&token_path, &serde_json::Value::Object(token_map)).await?;

    let mut client_reg_path: Option<String> = None;
    let mut reg_file_name: Option<String> = None;
    if input.auth_method != "social" {
        if let (Some(cid), Some(csec)) = (
            input.client_id.as_deref().filter(|s| !s.is_empty()),
            input.client_secret.as_deref().filter(|s| !s.is_empty()),
        ) {
            let name = format!("{client_id_hash}.json");
            let reg_path = cache_dir.join(&name);
            let expires_at = (chrono::Utc::now() + chrono::Duration::days(90))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                .trim_end_matches('Z')
                .to_string();
            let reg_data = serde_json::json!({
                "clientId": cid,
                "clientSecret": csec,
                "expiresAt": expires_at,
                "scopes": KIRO_OIDC_SCOPES,
            });
            write_private_json(&reg_path, &reg_data).await?;
            client_reg_path = Some(reg_path.to_string_lossy().into_owned());
            reg_file_name = Some(name);
        }
    }

    let pruned_registrations = if input.prune_stale_registrations {
        let keep = reg_file_name.clone();
        delete_cache_files(
            |file| {
                file.ends_with(".json")
                    && file != KIRO_AUTH_TOKEN_FILE
                    && keep.as_deref() != Some(file)
            },
            false,
        )
        .await
    } else {
        0
    };

    Ok(WriteTokenResult {
        token_path: token_path.to_string_lossy().into_owned(),
        client_reg_path,
        pruned_registrations,
    })
}

pub async fn read_kiro_auth_token() -> Option<KiroAuthTokenFile> {
    let raw = tokio::fs::read_to_string(kiro_auth_token_path())
        .await
        .ok()?;
    let parsed: KiroAuthTokenFile = serde_json::from_str(&raw).ok()?;
    if parsed.access_token.is_empty() || parsed.refresh_token.is_empty() {
        return None;
    }
    Some(parsed)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientRegistration {
    client_id: Option<String>,
    client_secret: Option<String>,
}

async fn read_cache_json(file_name: &str) -> Option<ClientRegistration> {
    let raw = tokio::fs::read_to_string(kiro_sso_cache_dir().join(file_name))
        .await
        .ok()?;
    serde_json::from_str(&raw).ok()
}

async fn find_client_registration(client_id_hash: Option<&str>) -> Option<ClientRegistration> {
    let primary_name = format!(
        "{}.json",
        client_id_hash
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| compute_client_id_hash(None))
    );
    if let Some(reg) = read_cache_json(&primary_name).await {
        if reg.client_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
            && reg.client_secret.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
        {
            return Some(reg);
        }
    }

    for file in list_cache_files().await {
        if !file.ends_with(".json") || file == KIRO_AUTH_TOKEN_FILE {
            continue;
        }
        if let Some(data) = read_cache_json(&file).await {
            if data.client_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
                && data.client_secret.as_deref().map(|s| !s.is_empty()).unwrap_or(false)
            {
                return Some(data);
            }
        }
    }
    None
}

pub async fn read_local_kiro_credentials() -> Result<LocalKiroCredentials, String> {
    let token = read_kiro_auth_token().await.ok_or_else(|| {
        "找不到 kiro-auth-token.json 或缺少 refreshToken，请先在 Kiro IDE 中登录".to_string()
    })?;

    let is_social = token.auth_method.as_deref() == Some("social");
    let mut client_id = String::new();
    let mut client_secret = String::new();

    if !is_social {
        let reg = find_client_registration(token.client_id_hash.as_deref())
            .await
            .ok_or_else(|| "找不到客户端注册文件，请确认已在 Kiro IDE 中完成登录".to_string())?;
        client_id = reg.client_id.unwrap_or_default();
        client_secret = reg.client_secret.unwrap_or_default();
    }

    Ok(LocalKiroCredentials {
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        client_id,
        client_secret,
        region: token.region.unwrap_or_else(|| DEFAULT_REGION.to_string()),
        auth_method: if is_social {
            "social".to_string()
        } else {
            "IdC".to_string()
        },
        provider: token.provider.unwrap_or_else(|| "BuilderId".to_string()),
    })
}

pub async fn clear_kiro_sso_cache() -> usize {
    delete_cache_files(|_| true, true).await
}
