use crate::relay::providers::relay_display_name;
use crate::types::{KiroModelInfo, RelayProvider};
use serde_json::{json, Value};

pub const IDE_PROTOCOLS: &[&str] = &["anthropic", "responses", "openai"];

fn label(prefix: &str, name: &str) -> String {
    let text = name.trim();
    let lower = text.to_ascii_lowercase();
    let p_lower = prefix.to_ascii_lowercase();
    if lower.starts_with(&p_lower) {
        let next = text.chars().nth(prefix.chars().count());
        if next.is_none() || next.is_some_and(char::is_whitespace) {
            return text.to_string();
        }
    }
    format!("{prefix} {text}")
}

fn rename_model_obj(model: &Value) -> Value {
    let mut obj = match model.as_object() {
        Some(m) => m.clone(),
        None => return model.clone(),
    };
    let model_id = obj
        .get("modelId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let raw_name = obj
        .get("modelName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let fallback = if model_id == "auto" {
        "Auto"
    } else {
        model_id.as_str()
    };
    obj.insert(
        "modelName".to_string(),
        Value::String(label("Kiro", raw_name.unwrap_or(fallback))),
    );
    Value::Object(obj)
}

/// Preserve pagination, prices, native effort schemas, and any new fields added by Kiro.
pub fn local_catalog(catalog: Value) -> Result<Value, String> {
    let mut obj = catalog
        .as_object()
        .cloned()
        .ok_or_else(|| "Invalid ListAvailableModels response".to_string())?;
    let models = obj
        .get("models")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Invalid ListAvailableModels response".to_string())?
        .iter()
        .map(rename_model_obj)
        .collect::<Vec<_>>();
    obj.insert("models".to_string(), Value::Array(models));
    if let Some(default_model) = obj.get("defaultModel").cloned() {
        if default_model
            .get("modelName")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
        {
            obj.insert("defaultModel".to_string(), rename_model_obj(&default_model));
        }
    }
    Ok(Value::Object(obj))
}

fn effort_schema(group: Option<&str>, levels: Option<&[String]>, preferred: Option<&str>) -> Option<Value> {
    let group = group?;
    let levels = levels.filter(|l| !l.is_empty())?;
    let fallback = levels
        .iter()
        .find(|l| l.as_str() == "medium")
        .map(String::as_str)
        .unwrap_or(levels[0].as_str());
    let default_val = preferred.unwrap_or(fallback);
    let effort = json!({
        "type": "string",
        "enum": levels,
        "default": default_val,
    });
    let field = if group == "effort" {
        effort
    } else {
        json!({
            "type": "object",
            "properties": { "effort": effort }
        })
    };
    Some(json!({
        "type": "object",
        "properties": { group: field }
    }))
}

pub fn cached_catalog(models: &[KiroModelInfo], preferred: &str) -> Option<Value> {
    let first = models.first()?;
    let default_id = if models.iter().any(|m| m.model_id == preferred) {
        preferred.to_string()
    } else {
        first.model_id.clone()
    };
    let items: Vec<Value> = models
        .iter()
        .map(|m| {
            let mut obj = serde_json::Map::new();
            obj.insert("modelId".to_string(), json!(m.model_id));
            if let Some(ref n) = m.model_name {
                obj.insert("modelName".to_string(), json!(n));
            }
            if let Some(ref d) = m.description {
                obj.insert("description".to_string(), json!(d));
            }
            if let Some(r) = m.rate {
                obj.insert("rateMultiplier".to_string(), json!(r));
            }
            if let Some(ref u) = m.rate_unit {
                obj.insert("rateUnit".to_string(), json!(u));
            }
            if let Some(ref it) = m.input_types {
                obj.insert("supportedInputTypes".to_string(), json!(it));
            }
            obj.insert(
                "tokenLimits".to_string(),
                json!({
                    "maxInputTokens": m.max_input_tokens,
                    "maxOutputTokens": m.max_output_tokens,
                }),
            );
            if let Some(ref eff) = m.effort {
                let group = eff.path.first().map(String::as_str);
                if let Some(schema) = effort_schema(group, Some(&eff.options), eff.default.as_deref()) {
                    obj.insert("additionalModelRequestFieldsSchema".to_string(), schema);
                }
            }
            Value::Object(obj)
        })
        .collect();
    local_catalog(json!({
        "defaultModel": { "modelId": default_id },
        "models": items,
    }))
    .ok()
}

pub fn relay_catalog(provider: &RelayProvider) -> Option<Value> {
    let protocol = IDE_PROTOCOLS
        .iter()
        .find(|p| provider.protocols.iter().any(|x| x == **p))?;
    let first = provider.models.first()?;
    let mut items = Vec::with_capacity(provider.models.len());
    for m in &provider.models {
        let mut obj = serde_json::Map::new();
        obj.insert("modelId".to_string(), json!(m.id));
        obj.insert(
            "modelName".to_string(),
            json!(relay_display_name(&m.id, m.name.as_deref())),
        );
        obj.insert(
            "description".to_string(),
            json!(format!("{} · {}", provider.name, m.id)),
        );
        let input_types = if m.images == Some(false) {
            json!(["TEXT"])
        } else {
            json!(["TEXT", "IMAGE"])
        };
        obj.insert("supportedInputTypes".to_string(), input_types);
        obj.insert(
            "tokenLimits".to_string(),
            json!({
                "maxInputTokens": m.context_window.filter(|&v| v > 0).unwrap_or(200_000),
                "maxOutputTokens": m.max_output_tokens.filter(|&v| v > 0).unwrap_or(64_000),
            }),
        );
        let group = if *protocol == "anthropic" {
            "output_config"
        } else {
            "reasoning"
        };
        if let Some(schema) = effort_schema(Some(group), m.efforts.as_deref(), None) {
            obj.insert("additionalModelRequestFieldsSchema".to_string(), schema);
        }
        items.push(Value::Object(obj));
    }
    let default_id = provider
        .default_model
        .as_deref()
        .filter(|dm| provider.models.iter().any(|m| m.id == *dm))
        .unwrap_or(&first.id);
    Some(json!({
        "models": items,
        "defaultModel": { "modelId": default_id },
    }))
}
