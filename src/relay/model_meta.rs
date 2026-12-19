use crate::logging::log;
use crate::net::client;
use crate::relay::providers::{
    is_gpt_model_id, normalize_model_id, GPT_CONTEXT_WINDOW_CAP, RELAY_USER_AGENT,
};
use crate::store::{get_data_dir, get_proxy_models};
use crate::types::{KiroModelInfo, RelayModelMeta, RelayModelMetaResult, RELAY_EFFORT_LEVELS};
use crate::utils::{now_ms, write_file_atomic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Mutex;
use url::Url;

const MODELS_DEV_URL: &str = "https://models.dev/api.json";
const FETCH_TIMEOUT_MS: u64 = 60_000;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const FRESH_MS: i64 = 12 * 60 * 60 * 1000;
const RETRY_AFTER_FAIL_MS: i64 = 5 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DevModel {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    c: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ctx: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    out: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    e: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    r#in: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DevProvider {
    #[serde(skip_serializing_if = "Option::is_none")]
    api: Option<String>,
    models: HashMap<String, DevModel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DevData {
    fetched_at: i64,
    providers: HashMap<String, DevProvider>,
}

struct DevIndex {
    providers: Vec<(Option<String>, HashMap<String, DevModel>)>,
    by_id: HashMap<String, HashMap<String, DevModel>>,
    by_normalized_id: HashMap<String, Vec<(String, String, DevModel)>>,
    vendors: HashSet<String>,
}

struct CacheState {
    data: Option<DevData>,
    index: Option<Arc<DevIndex>>,
    last_error: String,
    last_fail_at: i64,
}

static CACHE: OnceLock<Mutex<CacheState>> = OnceLock::new();

fn cache() -> &'static Mutex<CacheState> {
    CACHE.get_or_init(|| {
        Mutex::new(CacheState {
            data: None,
            index: None,
            last_error: String::new(),
            last_fail_at: 0,
        })
    })
}

fn cache_file() -> PathBuf {
    get_data_dir().join("models-dev-cache.json")
}

fn is_pseudo_id(norm: &str) -> bool {
    norm == "auto"
}

fn positive_integer(v: Option<&Value>) -> Option<u64> {
    let val = v?;
    if let Some(n) = val.as_u64() {
        return (n > 0).then_some(n);
    }
    if let Some(f) = val.as_f64() {
        if f.is_finite() && f > 0.0 {
            return Some(f.trunc() as u64);
        }
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            if f.is_finite() && f > 0.0 {
                return Some(f.trunc() as u64);
            }
        }
    }
    None
}

fn string_list(v: Option<&Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        if let Some(s) = item.as_str() {
            let clean = s.trim().to_ascii_lowercase();
            if !clean.is_empty() && seen.insert(clean.clone()) {
                out.push(clean);
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

fn compact_models_dev(raw: &Value, fetched_at: i64) -> DevData {
    let mut providers = HashMap::new();
    let Some(root) = raw.as_object() else {
        return DevData {
            fetched_at,
            providers,
        };
    };
    for (provider_id, provider_val) in root {
        let Some(provider_obj) = provider_val.as_object() else {
            continue;
        };
        let mut models = HashMap::new();
        if let Some(models_obj) = provider_obj.get("models").and_then(|v| v.as_object()) {
            for (key, model_val) in models_obj {
                let Some(model_obj) = model_val.as_object() else {
                    continue;
                };
                let limit = model_obj.get("limit").and_then(|v| v.as_object());
                let efforts = model_obj
                    .get("reasoning_options")
                    .and_then(|v| v.as_array())
                    .map(|opts| {
                        let mut vals = Vec::new();
                        let mut seen = HashSet::new();
                        for o in opts {
                            if o.get("type").and_then(|t| t.as_str()) == Some("effort") {
                                if let Some(arr) = o.get("values").and_then(|v| v.as_array()) {
                                    for item in arr {
                                        if let Some(s) = item.as_str() {
                                            let clean = s.trim().to_ascii_lowercase();
                                            if !clean.is_empty() && seen.insert(clean.clone()) {
                                                vals.push(clean);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        vals
                    })
                    .filter(|v| !v.is_empty());
                let id = model_obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|s| *s != key.as_str())
                    .map(str::to_string);
                let c = model_obj
                    .get("canonical_model_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let ctx = limit.and_then(|l| positive_integer(l.get("context")));
                let out = limit.and_then(|l| positive_integer(l.get("output")));
                let r = model_obj.get("reasoning").and_then(|v| v.as_bool());
                let r#in = model_obj
                    .get("modalities")
                    .and_then(|m| m.get("input"))
                    .and_then(|v| string_list(Some(v)));
                models.insert(
                    key.clone(),
                    DevModel {
                        id,
                        c,
                        ctx,
                        out,
                        r,
                        e: efforts,
                        r#in,
                    },
                );
            }
        }
        let api = provider_obj
            .get("api")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        providers.insert(provider_id.clone(), DevProvider { api, models });
    }
    DevData {
        fetched_at,
        providers,
    }
}

fn is_version_segment(seg: &str) -> bool {
    let Some(rest) = seg.strip_prefix('v') else {
        return false;
    };
    let digits_end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_end == 0 {
        return false;
    }
    let tail = &rest[digits_end..];
    if tail.is_empty() {
        return true;
    }
    for prefix in ["alpha", "beta"] {
        if let Some(after) = tail.strip_prefix(prefix) {
            return after.bytes().all(|b| b.is_ascii_digit());
        }
    }
    false
}

fn endpoint_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let mut segs: Vec<String> = parsed
        .path()
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    loop {
        let len = segs.len();
        if len >= 2 && segs[len - 1] == "completions" && segs[len - 2] == "chat" {
            segs.truncate(len - 2);
        } else if let Some(last) = segs.last() {
            if last == "responses" || last == "messages" || is_version_segment(last) {
                segs.pop();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let mut parts = Vec::with_capacity(segs.len() + 1);
    parts.push(host);
    parts.extend(segs);
    Some(parts.join("/"))
}

fn build_index(data: &DevData) -> Arc<DevIndex> {
    let mut providers = Vec::with_capacity(data.providers.len());
    let mut by_id = HashMap::with_capacity(data.providers.len());
    let mut by_normalized_id: HashMap<String, Vec<(String, String, DevModel)>> = HashMap::new();
    let mut vendors = HashSet::new();
    for (provider_id, provider) in &data.providers {
        for (key, model) in &provider.models {
            let norm = normalize_model_id(key);
            if !norm.is_empty() {
                by_normalized_id.entry(norm).or_default().push((
                    provider_id.clone(),
                    key.clone(),
                    model.clone(),
                ));
            }
            if let Some(ref c) = model.c {
                if let Some(idx) = c.find('/') {
                    vendors.insert(c[..idx].to_string());
                }
            }
        }
        let ep = provider.api.as_deref().and_then(endpoint_key);
        providers.push((ep, provider.models.clone()));
        by_id.insert(provider_id.clone(), provider.models.clone());
    }
    Arc::new(DevIndex {
        providers,
        by_id,
        by_normalized_id,
        vendors,
    })
}

fn find_model_in_map<'a>(models: &'a HashMap<String, DevModel>, model_id: &str) -> Option<&'a DevModel> {
    if let Some(exact) = models.get(model_id) {
        return Some(exact);
    }
    let lower = model_id.to_ascii_lowercase();
    let norm = normalize_model_id(model_id);
    let mut norm_match = None;
    for (k, m) in models {
        if k.to_ascii_lowercase() == lower {
            return Some(m);
        }
        if norm_match.is_none() && normalize_model_id(k) == norm {
            norm_match = Some(m);
        }
    }
    norm_match
}

fn strip_trailing_date(s: &str) -> String {
    let bytes = s.as_bytes();
    if bytes.len() > 9 && bytes[bytes.len() - 9] == b'-' && bytes[bytes.len() - 8..].iter().all(|b| b.is_ascii_digit()) {
        return s[..s.len() - 9].to_string();
    }
    if bytes.len() > 11
        && bytes[bytes.len() - 11] == b'-'
        && bytes[bytes.len() - 10..bytes.len() - 6].iter().all(|b| b.is_ascii_digit())
        && bytes[bytes.len() - 6] == b'-'
        && bytes[bytes.len() - 5..bytes.len() - 3].iter().all(|b| b.is_ascii_digit())
        && bytes[bytes.len() - 3] == b'-'
        && bytes[bytes.len() - 2..].iter().all(|b| b.is_ascii_digit())
    {
        return s[..s.len() - 11].to_string();
    }
    s.to_string()
}

fn replace_digit_dot_digit(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    for i in 0..b.len() {
        if b[i] == b'.' && i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            out.push(b'-');
        } else {
            out.push(b[i]);
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn replace_dash_ver_to_dot(s: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"-(\d+)-(\d{1,2})(?:$|([^\d]))").unwrap());
    re.replace_all(s, "-$1.$2$3").into_owned()
}

fn id_variants(model_id: &str) -> Vec<String> {
    let base = normalize_model_id(model_id);
    let undated = strip_trailing_date(&base);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push_unique = |out: &mut Vec<String>, s: String| {
        if !s.is_empty() && seen.insert(s.clone()) {
            out.push(s);
        }
    };
    push_unique(&mut out, base.clone());
    for id in [&base, &undated] {
        push_unique(&mut out, id.clone());
        push_unique(&mut out, replace_digit_dot_digit(id));
        push_unique(&mut out, replace_dash_ver_to_dot(id));
    }
    let snapshot = out.clone();
    static RE_RM_V: OnceLock<regex::Regex> = OnceLock::new();
    static RE_ADD_V: OnceLock<regex::Regex> = OnceLock::new();
    let re_rm = RE_RM_V.get_or_init(|| regex::Regex::new(r"^([a-z][a-z0-9]*)-v(\d)").unwrap());
    let re_add = RE_ADD_V.get_or_init(|| regex::Regex::new(r"^([a-z][a-z0-9]*)-(\d)").unwrap());
    for id in snapshot {
        push_unique(&mut out, re_rm.replace(&id, "$1-$2").into_owned());
        push_unique(&mut out, re_add.replace(&id, "$1-v$2").into_owned());
    }
    out
}

fn canonical_key(canonical: &str) -> String {
    let lower = canonical.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..].iter().all(|b| b.is_ascii_digit())
    {
        lower[..lower.len() - 9].to_string()
    } else {
        lower
    }
}

fn known_efforts(values: Option<&[String]>) -> Option<Vec<String>> {
    let vals = values?;
    let list: Vec<String> = RELAY_EFFORT_LEVELS
        .iter()
        .filter(|level| vals.iter().any(|v| v == **level))
        .map(|s| (*s).to_string())
        .collect();
    (!list.is_empty()).then_some(list)
}

#[derive(Debug, Clone, Default)]
struct MetaFields {
    context_window: Option<u64>,
    max_output_tokens: Option<u64>,
    reasoning: Option<bool>,
    efforts: Option<Vec<String>>,
    images: Option<bool>,
}

impl MetaFields {
    fn from_dev(model: &DevModel) -> Self {
        Self {
            context_window: model.ctx,
            max_output_tokens: model.out,
            reasoning: model.r,
            efforts: known_efforts(model.e.as_deref()),
            images: model.r#in.as_ref().map(|v| v.iter().any(|x| x == "image")),
        }
    }

    fn count(&self) -> usize {
        self.context_window.is_some() as usize
            + self.max_output_tokens.is_some() as usize
            + self.reasoning.is_some() as usize
            + self.efforts.is_some() as usize
            + self.images.is_some() as usize
    }

    fn merge_missing(&mut self, from: MetaFields) {
        if self.context_window.is_none() {
            self.context_window = from.context_window;
        }
        if self.max_output_tokens.is_none() {
            self.max_output_tokens = from.max_output_tokens;
        }
        if self.reasoning.is_none() {
            self.reasoning = from.reasoning;
        }
        if self.efforts.is_none() {
            self.efforts = from.efforts;
        }
        if self.images.is_none() {
            self.images = from.images;
        }
    }
}

fn find_by_provider<'a>(index: &'a DevIndex, base_url: &str, model_id: &str) -> Option<&'a DevModel> {
    let target = endpoint_key(base_url)?;
    let variants = id_variants(model_id);
    for (ep, models) in &index.providers {
        if ep.as_deref() != Some(target.as_str()) {
            continue;
        }
        if let Some(m) = find_model_in_map(models, model_id) {
            return Some(m);
        }
        for v in variants.iter().skip(1) {
            if let Some(m) = find_model_in_map(models, v) {
                return Some(m);
            }
        }
    }
    None
}

fn find_in_vendor<'a>(index: &'a DevIndex, canonical: &str) -> Option<&'a DevModel> {
    let (vendor, rest) = canonical.split_once('/')?;
    let models = index.by_id.get(vendor)?;
    if let Some(direct) = find_model_in_map(models, rest) {
        return Some(direct);
    }
    let wanted: HashSet<String> = id_variants(rest).into_iter().collect();
    for (k, m) in models {
        if wanted.contains(&normalize_model_id(k)) {
            return Some(m);
        }
    }
    None
}

fn find_by_vendor_strict<'a>(index: &'a DevIndex, model_id: &str) -> Option<&'a DevModel> {
    let norm = normalize_model_id(model_id);
    let list = index.by_normalized_id.get(&norm)?;
    let mut pointed: HashMap<String, &'a DevModel> = HashMap::new();
    let mut owned: HashMap<String, &'a DevModel> = HashMap::new();
    for (provider_id, key, model) in list {
        if let Some(ref canonical) = model.c {
            if let Some((vendor_id, rest)) = canonical.split_once('/') {
                if let Some(vm) = index.by_id.get(vendor_id).and_then(|m| m.get(rest)) {
                    pointed.insert(canonical.clone(), vm);
                    continue;
                }
                if vendor_id != provider_id {
                    continue;
                }
            }
        }
        if index.vendors.contains(provider_id) {
            let own_id = model.id.as_deref().unwrap_or(key.as_str());
            owned.insert(format!("{provider_id}/{own_id}"), model);
        }
    }
    let found = if !pointed.is_empty() { pointed } else { owned };
    if found.len() == 1 {
        found.into_values().next()
    } else {
        None
    }
}

fn most_common_u64(vals: impl Iterator<Item = u64>) -> Option<u64> {
    let mut counts: HashMap<u64, usize> = HashMap::new();
    for v in vals {
        *counts.entry(v).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(v, _)| v)
}

fn most_common_str(vals: impl Iterator<Item = String>) -> Option<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for v in vals {
        *counts.entry(v).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| {
            a.1.cmp(&b.1).then_with(|| {
                if a.0.is_empty() {
                    std::cmp::Ordering::Greater
                } else if b.0.is_empty() {
                    std::cmp::Ordering::Less
                } else {
                    b.0.len().cmp(&a.0.len())
                }
            })
        })
        .map(|(v, _)| v)
}

fn majority_bool(vals: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut yes = 0usize;
    let mut no = 0usize;
    for v in vals {
        match v {
            Some(true) => yes += 1,
            Some(false) => no += 1,
            None => {}
        }
    }
    if yes > no {
        Some(true)
    } else if no > yes {
        Some(false)
    } else {
        None
    }
}

fn consensus(models: &[&DevModel]) -> MetaFields {
    let effort_key = most_common_str(
        models
            .iter()
            .map(|m| known_efforts(m.e.as_deref()).unwrap_or_default().join(",")),
    );
    let efforts = effort_key
        .filter(|s| !s.is_empty())
        .map(|s| s.split(',').map(str::to_string).collect());
    MetaFields {
        context_window: most_common_u64(models.iter().filter_map(|m| m.ctx)),
        max_output_tokens: most_common_u64(models.iter().filter_map(|m| m.out)),
        reasoning: majority_bool(models.iter().map(|m| m.r)),
        efforts,
        images: majority_bool(
            models
                .iter()
                .map(|m| m.r#in.as_ref().map(|v| v.iter().any(|x| x == "image"))),
        ),
    }
}

fn resolve_vendor(index: &DevIndex, model_id: &str) -> Option<(MetaFields, Option<usize>)> {
    if let Some(strict) = find_by_vendor_strict(index, model_id) {
        return Some((MetaFields::from_dev(strict), None));
    }
    let mut seen_keys = HashSet::new();
    let mut candidates: Vec<&(String, String, DevModel)> = Vec::new();
    for id in id_variants(model_id) {
        if let Some(list) = index.by_normalized_id.get(&id) {
            for entry in list {
                let dedup_key = format!("{}::{}", entry.0, entry.1);
                if seen_keys.insert(dedup_key) {
                    candidates.push(entry);
                }
            }
        }
    }

    let mut groups: HashMap<String, (String, Vec<&(String, String, DevModel)>)> = HashMap::new();
    for entry in candidates {
        let canonical = if let Some(ref c) = entry.2.c {
            if c.contains('/') {
                c.clone()
            } else {
                String::new()
            }
        } else if index.vendors.contains(&entry.0) {
            let own_id = entry.2.id.as_deref().unwrap_or(entry.1.as_str());
            format!("{}/{own_id}", entry.0)
        } else {
            String::new()
        };
        if canonical.is_empty() {
            continue;
        }
        let ck = canonical_key(&canonical);
        groups
            .entry(ck)
            .or_insert_with(|| (canonical, Vec::new()))
            .1
            .push(entry);
    }

    let total: usize = groups.values().map(|g| g.1.len()).sum();
    let (_, (winner_canonical, winner_entries)) =
        groups.into_iter().max_by_key(|(_, g)| g.1.len())?;
    if winner_entries.len() * 2 <= total {
        return None;
    }

    let vendor_id = winner_canonical
        .split_once('/')
        .map(|(v, _)| v)
        .unwrap_or("");
    let vendor_model = find_in_vendor(index, &winner_canonical)
        .or_else(|| {
            winner_entries
                .iter()
                .find_map(|e| e.2.c.as_deref().and_then(|c| find_in_vendor(index, c)))
        })
        .or_else(|| {
            winner_entries
                .iter()
                .find(|e| e.0 == vendor_id)
                .map(|e| &e.2)
        });
    if let Some(vm) = vendor_model {
        return Some((MetaFields::from_dev(vm), None));
    }
    let models: Vec<&DevModel> = winner_entries.iter().map(|e| &e.2).collect();
    Some((consensus(&models), Some(winner_entries.len())))
}

fn kiro_candidates(model_id: &str) -> Vec<String> {
    let base = normalize_model_id(model_id);
    let base = base.strip_suffix("-thinking").unwrap_or(&base).to_string();
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^(claude-[a-z]+)-(\d+)-(\d{1,2})(?:$|([^\d]))").unwrap()
    });
    let dotted = re.replace(&base, "$1-$2.$3$4").into_owned();
    let undated = {
        let b = dotted.as_bytes();
        if b.len() > 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(|c| c.is_ascii_digit()) {
            dotted[..dotted.len() - 9].to_string()
        } else {
            dotted.clone()
        }
    };
    let mut out = Vec::new();
    for s in [base, dotted, undated] {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn from_kiro(models: &[KiroModelInfo], model_id: &str) -> Option<MetaFields> {
    let cands = kiro_candidates(model_id);
    let hit = cands.iter().find_map(|id| {
        models
            .iter()
            .find(|m| m.model_id.to_ascii_lowercase() == *id)
    })?;
    let efforts = hit
        .effort
        .as_ref()
        .and_then(|e| known_efforts(Some(e.options.as_slice())));
    Some(MetaFields {
        context_window: hit.max_input_tokens.filter(|&n| n > 0),
        max_output_tokens: hit.max_output_tokens.filter(|&n| n > 0),
        reasoning: efforts.as_ref().map(|_| true),
        efforts,
        images: hit
            .input_types
            .as_ref()
            .map(|t| t.iter().any(|x| x == "IMAGE")),
    })
}

fn resolve_one(
    model_id: &str,
    base_url: &str,
    dev: Option<&DevIndex>,
    kiro: &[KiroModelInfo],
) -> Option<RelayModelMeta> {
    let id = model_id.trim();
    if id.is_empty() {
        return None;
    }
    let mut meta = MetaFields::default();
    let mut consensus_of = None;
    let mut sources = Vec::new();
    let mut add = |source: &str, fields: MetaFields| -> bool {
        let before = meta.count();
        meta.merge_missing(fields);
        if meta.count() > before {
            if !sources.iter().any(|s| s == source) {
                sources.push(source.to_string());
            }
            true
        } else {
            false
        }
    };
    if let Some(index) = dev {
        let norm = normalize_model_id(id);
        if !is_pseudo_id(&norm) {
            if let Some(pm) = find_by_provider(index, base_url, id) {
                add("models.dev", MetaFields::from_dev(pm));
            }
            if let Some((mut fields, cons)) = resolve_vendor(index, id) {
                if let Some(ctx) = fields.context_window {
                    if is_gpt_model_id(id) {
                        fields.context_window = Some(ctx.min(GPT_CONTEXT_WINDOW_CAP));
                    }
                }
                if add("models.dev", fields) {
                    if cons.is_some() {
                        consensus_of = cons;
                    }
                }
            }
        }
    }
    if let Some(km) = from_kiro(kiro, id) {
        add("kiro", km);
    }
    if sources.is_empty() {
        return None;
    }
    Some(RelayModelMeta {
        context_window: meta.context_window,
        max_output_tokens: meta.max_output_tokens,
        reasoning: meta.reasoning,
        efforts: meta.efforts,
        images: meta.images,
        consensus_of,
        sources,
    })
}

async fn read_disk_cache() -> Option<DevData> {
    let raw = tokio::fs::read(cache_file()).await.ok()?;
    let data: DevData = serde_json::from_slice(&raw).ok()?;
    (data.fetched_at > 0 && !data.providers.is_empty()).then_some(data)
}

async fn download_models_dev() -> Result<DevData, String> {
    let res = client()
        .get(MODELS_DEV_URL)
        .header("Accept", "application/json")
        .header("User-Agent", RELAY_USER_AGENT)
        .timeout(Duration::from_millis(FETCH_TIMEOUT_MS))
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("请求超时（{}秒）", FETCH_TIMEOUT_MS / 1000)
            } else {
                e.to_string()
            }
        })?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status().as_u16()));
    }
    let bytes = res.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err(format!("> {MAX_BYTES} bytes"));
    }
    let raw: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let data = compact_models_dev(&raw, now_ms());
    if let Ok(encoded) = serde_json::to_vec(&data) {
        if let Err(e) = write_file_atomic(&cache_file(), &encoded, None).await {
            log("warn", &format!("[Relay] models.dev 资料写入缓存失败：{e}"));
        }
    }
    log(
        "info",
        &format!(
            "[Relay] 已更新 models.dev 模型资料（{} 家供应商）",
            data.providers.len()
        ),
    );
    Ok(data)
}

async fn ensure_models_dev() -> (Option<Arc<DevIndex>>, Option<i64>, Option<String>) {
    let mut g = cache().lock().await;
    if g.data.is_none() {
        if let Some(disk) = read_disk_cache().await {
            g.index = Some(build_index(&disk));
            g.data = Some(disk);
        }
    }
    let fetched_at = g.data.as_ref().map(|d| d.fetched_at).unwrap_or(0);
    let now = now_ms();
    let fresh = now - fetched_at < FRESH_MS;
    let in_backoff = !g.last_error.is_empty() && now - g.last_fail_at < RETRY_AFTER_FAIL_MS;
    if !fresh && !in_backoff {
        match download_models_dev().await {
            Ok(data) => {
                let idx = build_index(&data);
                g.index = Some(idx);
                g.data = Some(data);
                g.last_error.clear();
            }
            Err(e) => {
                g.last_error = e.clone();
                g.last_fail_at = now_ms();
                log("warn", &format!("[Relay] 获取 models.dev 模型资料失败：{e}"));
            }
        }
    }
    let err = (!g.last_error.is_empty()).then(|| g.last_error.clone());
    (
        g.index.clone(),
        g.data.as_ref().map(|d| d.fetched_at),
        err,
    )
}

pub async fn fetch_relay_model_meta(base_url: &str, ids: &[String]) -> RelayModelMetaResult {
    let (index, models_dev_at, models_dev_error) = ensure_models_dev().await;
    let kiro_models = get_proxy_models().map(|c| c.models).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut metadata = HashMap::new();
    for raw_id in ids {
        if !seen.insert(raw_id.clone()) {
            continue;
        }
        if let Some(meta) = resolve_one(raw_id, base_url, index.as_deref(), &kiro_models) {
            metadata.insert(raw_id.clone(), meta);
        }
    }
    RelayModelMetaResult {
        metadata,
        models_dev_at,
        models_dev_error,
    }
}
