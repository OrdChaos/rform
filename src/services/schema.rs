use std::str::FromStr;

use base64::Engine as _;
use md5::Md5;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DerivedField {
    /// Name of the source field whose value is transformed.
    pub from: String,
    /// `none` (copy), `md5`, `sha256`.
    #[serde(default = "default_derive_digest")]
    pub digest: String,
    /// `none` (only with digest=none), `hex`, `base32`, `base64`.
    #[serde(default = "default_derive_encoding")]
    pub encoding: String,
    /// `none` or `email` (trim + lowercase, as Gravatar expects).
    #[serde(default)]
    pub normalize: String,
}

fn default_derive_digest() -> String {
    "none".to_string()
}

fn default_derive_encoding() -> String {
    "none".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Field {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_type", rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_max_length")]
    pub max_length: usize,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub admin_only: bool,
    /// Include this field in the anonymous public-results API.
    #[serde(default)]
    pub public: bool,
    /// Read-only value computed from another field (never accepted from clients).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived: Option<DerivedField>,
    /// Optional HTML sanitization profile name (fields of type `html` ALWAYS
    /// run sanitization before INSERT even when this is omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitize_profile: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub field: String,
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn default_type() -> String {
    "text".to_string()
}

fn default_max_length() -> usize {
    2000
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormSchema {
    #[serde(default)]
    pub fields: Vec<Field>,
}

impl Default for FormSchema {
    fn default() -> Self {
        Self {
            fields: vec![Field {
                name: "message".to_string(),
                label: "Message".to_string(),
                kind: "textarea".to_string(),
                required: true,
                max_length: 4000,
                options: Vec::new(),
                admin_only: false,
                public: false,
                derived: None,
                sanitize_profile: None,
            }],
        }
    }
}

pub fn default_schema_value() -> Value {
    json!({
        "fields": [
            {"name": "name", "label": "姓名", "type": "text", "required": true, "max_length": 100, "public": false},
            {"name": "email", "label": "邮箱", "type": "email", "required": true, "max_length": 320, "public": false},
            {"name": "message", "label": "内容", "type": "textarea", "required": true, "max_length": 4000, "public": false}
        ]
    })
}

pub fn valid_field_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if matches!(
        name,
        "cap_token" | "challenge_token" | "_csrf" | "field_count"
    ) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
}

pub fn parse_schema(value: &Value) -> Result<FormSchema, String> {
    let schema: FormSchema =
        serde_json::from_value(value.clone()).map_err(|e| format!("表单 schema 无效: {e}"))?;
    if schema.fields.is_empty() {
        return Err("表单至少需要一个字段".to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for field in &schema.fields {
        let name = field.name.trim();
        if name.is_empty() {
            return Err("字段名不能为空".to_string());
        }
        if !valid_field_name(name) {
            return Err(format!(
                "字段名 {} 无效（仅支持字母、数字、下划线和连字符，且不能使用保留名）",
                field.name
            ));
        }
        if !seen.insert(name.to_string()) {
            return Err(format!("字段名重复: {name}"));
        }
        if field.max_length == 0 || field.max_length > 20_000 {
            return Err(format!("字段 {} 的 max_length 无效", field.name));
        }
        if !matches!(
            field.kind.as_str(),
            "text" | "textarea" | "html" | "email" | "select" | "url" | "checkbox"
        ) {
            return Err(format!("字段 {} 的类型不支持", field.name));
        }
        if let Some(profile) = field.sanitize_profile.as_deref() {
            let trimmed = profile.trim();
            if trimmed.len() > 64
                || (!trimmed.is_empty()
                    && !trimmed
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
            {
                return Err(format!("字段 {} 的 sanitize_profile 无效", field.name));
            }
        }
        if field.kind == "select" && field.options.is_empty() {
            return Err(format!("下拉字段 {} 至少需要一个选项", field.name));
        }
    }

    let names: std::collections::HashSet<&str> =
        schema.fields.iter().map(|f| f.name.as_str()).collect();
    let derived_names: std::collections::HashSet<&str> = schema
        .fields
        .iter()
        .filter(|f| f.derived.is_some())
        .map(|f| f.name.as_str())
        .collect();
    let admin_names: std::collections::HashSet<&str> = schema
        .fields
        .iter()
        .filter(|f| f.admin_only)
        .map(|f| f.name.as_str())
        .collect();
    for field in &schema.fields {
        let Some(derived) = &field.derived else {
            continue;
        };
        if field.admin_only {
            return Err(format!("派生字段 {} 不能是管理员字段", field.name));
        }
        if field.kind != "text" {
            return Err(format!("派生字段 {} 必须是 text 类型", field.name));
        }
        if field.required {
            return Err(format!("派生字段 {} 不能设为必填", field.name));
        }
        if !matches!(derived.digest.as_str(), "none" | "md5" | "sha256") {
            return Err(format!("派生字段 {} 的 digest 不支持", field.name));
        }
        if !matches!(
            derived.encoding.as_str(),
            "none" | "hex" | "base32" | "base64"
        ) {
            return Err(format!("派生字段 {} 的 encoding 不支持", field.name));
        }
        if !matches!(derived.normalize.as_str(), "" | "none" | "email") {
            return Err(format!("派生字段 {} 的 normalize 不支持", field.name));
        }
        if derived.digest == "none" && derived.encoding != "none" {
            return Err(format!(
                "派生字段 {} 在 digest=none 时 encoding 必须为 none",
                field.name
            ));
        }
        if derived.digest != "none" && derived.encoding == "none" {
            return Err(format!(
                "派生字段 {} 在 digest 非 none 时必须指定 encoding",
                field.name
            ));
        }
        if !names.contains(derived.from.as_str()) {
            return Err(format!(
                "派生字段 {} 的来源字段 {} 不存在",
                field.name, derived.from
            ));
        }
        if derived_names.contains(derived.from.as_str()) {
            return Err(format!("派生字段 {} 不能引用另一个派生字段", field.name));
        }
        if derived.digest == "none" && field.public {
            if let Some(source) = schema
                .fields
                .iter()
                .find(|candidate| candidate.name == derived.from)
            {
                if !source.public {
                    return Err(format!(
                        "公开派生字段 {} 在 digest=none 时不能引用非公开字段 {}",
                        field.name, derived.from
                    ));
                }
            }
        }
        if admin_names.contains(derived.from.as_str()) {
            return Err(format!(
                "派生字段 {} 不能引用管理员字段 {}",
                field.name, derived.from
            ));
        }
    }
    Ok(schema)
}

/// Computes a derived field value from the (already sanitized) payload.
/// Returns `None` when the source value is missing or not a string.
pub fn derived_value(field: &Field, payload: &Map<String, Value>) -> Option<Value> {
    let derived = field.derived.as_ref()?;
    let raw = payload.get(&derived.from)?.as_str()?;
    let value = if derived.normalize == "email" {
        raw.trim().to_lowercase()
    } else {
        raw.to_string()
    };
    let bytes = match derived.digest.as_str() {
        "md5" => Md5::digest(value.as_bytes()).to_vec(),
        "sha256" => Sha256::digest(value.as_bytes()).to_vec(),
        _ => return Some(Value::String(value)),
    };
    let encoded = match derived.encoding.as_str() {
        "base32" => base32_encode(&bytes),
        "base64" => base64::engine::general_purpose::STANDARD.encode(&bytes),
        // hex is the default and also the safe fallback.
        _ => hex::encode(&bytes),
    };
    Some(Value::String(encoded))
}

fn base32_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in data {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let index = ((buffer >> bits) & 0x1f) as usize;
            out.push(ALPHABET[index] as char);
        }
    }
    if bits > 0 {
        let index = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(ALPHABET[index] as char);
    }
    out
}

fn is_valid_email(value: &str) -> bool {
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Ok(addr) = lettre::Address::from_str(value) else {
        return false;
    };
    let domain = addr.domain();
    !domain.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

fn is_valid_http_url(value: &str) -> bool {
    if value.chars().any(|c| c.is_control()) {
        return false;
    }
    match url::Url::parse(value) {
        Ok(parsed) => matches!(parsed.scheme(), "http" | "https") && parsed.has_host(),
        Err(_) => false,
    }
}

/// Validates submitted payload against `schema` and returns a clean, whitelisted
/// map containing only fields defined in the schema with normalized types.
/// Prevents arbitrary extra-field injection and non-string type-confusion bypasses.
pub fn validate_and_sanitize_payload(
    schema: &FormSchema,
    payload: &Map<String, Value>,
) -> Result<Map<String, Value>, ValidationError> {
    validate_and_sanitize_payload_full(schema, payload, false, &std::collections::HashMap::new())
}

/// Admin-side validation includes `admin_only` fields. Public submissions use
/// the wrapper above and never accept or require admin-only values.
pub fn validate_and_sanitize_payload_for_admin(
    schema: &FormSchema,
    payload: &Map<String, Value>,
) -> Result<Map<String, Value>, ValidationError> {
    validate_and_sanitize_payload_full(schema, payload, true, &std::collections::HashMap::new())
}

/// Full validation + mandatory HTML sanitization for declared `html` fields (and
/// any field with `sanitize_profile`) before INSERT.
pub fn validate_and_sanitize_payload_full(
    schema: &FormSchema,
    payload: &Map<String, Value>,
    include_admin_only: bool,
    sanitize_profiles: &std::collections::HashMap<
        String,
        crate::services::sanitize::SanitizeProfileConfig,
    >,
) -> Result<Map<String, Value>, ValidationError> {
    validate_and_sanitize_payload_with_visibility(
        schema,
        payload,
        include_admin_only,
        sanitize_profiles,
    )
}

/// Preliminary check before `before_submission_create` pre-hooks run:
/// - Rejects non-string type confusion on submitted fields.
/// - Strips undeclared & derived fields.
/// - Enforces `admin_only` visibility (either strips or rejects per policy).
pub fn prepare_draft_payload(
    schema: &FormSchema,
    payload: &Map<String, Value>,
    allow_admin_fields: bool,
    reject_unauthorized_admin_fields: bool,
) -> Result<Map<String, Value>, ValidationError> {
    if !allow_admin_fields && reject_unauthorized_admin_fields {
        for field in &schema.fields {
            if field.admin_only {
                if let Some(val) = payload.get(&field.name) {
                    if !val.is_null() && val.as_str().map(|s| !s.trim().is_empty()).unwrap_or(true)
                    {
                        return Err(ValidationError {
                            field: field.name.clone(),
                            code: "admin_field_forbidden",
                            message: format!("字段 {} 仅限管理员提交", field.label_or_name()),
                        });
                    }
                }
            }
        }
    }

    let mut draft = Map::new();
    for field in &schema.fields {
        if field.admin_only && !allow_admin_fields {
            continue;
        }
        if field.derived.is_some() {
            continue;
        }
        let Some(raw) = payload.get(&field.name) else {
            continue;
        };
        if raw.is_null() {
            continue;
        }
        if field.kind == "checkbox" {
            let checked = match raw {
                Value::Bool(v) => *v,
                Value::String(v) => match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "on" | "true" | "yes" | "agree" => true,
                    "" | "0" | "off" | "false" | "no" => false,
                    _ => {
                        return Err(ValidationError {
                            field: field.name.clone(),
                            code: "invalid_type",
                            message: format!("{} 格式无效", field.label_or_name()),
                        });
                    }
                },
                _ => {
                    return Err(ValidationError {
                        field: field.name.clone(),
                        code: "invalid_type",
                        message: format!("{} 格式无效", field.label_or_name()),
                    });
                }
            };
            draft.insert(field.name.clone(), Value::Bool(checked));
        } else if let Some(s) = raw.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if trimmed.chars().count() > field.max_length {
                    return Err(ValidationError {
                        field: field.name.clone(),
                        code: "too_long",
                        message: format!("{} 过长", field.label_or_name()),
                    });
                }
                draft.insert(field.name.clone(), Value::String(trimmed.to_string()));
            }
        } else {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "invalid_type",
                message: format!("{} 必须为字符串", field.label_or_name()),
            });
        }
    }
    Ok(draft)
}

/// Validates updates to `admin_only` fields on an existing submission without
/// permitting edits to user-submitted public fields or breaking legacy records
/// whose public schema evolved after submission.
pub fn validate_admin_only_updates(
    schema: &FormSchema,
    existing: &Map<String, Value>,
    changes: &Map<String, Value>,
) -> Result<Map<String, Value>, ValidationError> {
    let admin_fields: std::collections::HashMap<&str, &Field> = schema
        .fields
        .iter()
        .filter(|f| f.admin_only)
        .map(|f| (f.name.as_str(), f))
        .collect();

    for key in changes.keys() {
        if !admin_fields.contains_key(key.as_str()) {
            return Err(ValidationError {
                code: "forbidden_field",
                field: key.clone(),
                message: format!("字段 {key} 不是管理员字段，禁止修改"),
            });
        }
    }

    let mut merged = existing.clone();
    for (key, value) in changes {
        if value.is_null() {
            merged.remove(key);
        } else {
            merged.insert(key.clone(), value.clone());
        }
    }

    let admin_schema = FormSchema {
        fields: schema
            .fields
            .iter()
            .filter(|f| f.admin_only)
            .cloned()
            .collect(),
    };
    let validated_admin = validate_and_sanitize_payload_with_visibility(
        &admin_schema,
        &merged,
        true,
        &std::collections::HashMap::new(),
    )?;
    for field in &admin_schema.fields {
        if let Some(val) = validated_admin.get(&field.name) {
            merged.insert(field.name.clone(), val.clone());
        } else {
            merged.remove(&field.name);
        }
    }
    Ok(merged)
}

fn validate_and_sanitize_payload_with_visibility(
    schema: &FormSchema,
    payload: &Map<String, Value>,
    include_admin_only: bool,
    sanitize_profiles: &std::collections::HashMap<
        String,
        crate::services::sanitize::SanitizeProfileConfig,
    >,
) -> Result<Map<String, Value>, ValidationError> {
    let mut sanitized = Map::new();

    for field in &schema.fields {
        if field.admin_only && !include_admin_only {
            continue;
        }
        // Derived fields are computed on read; clients never submit them.
        if field.derived.is_some() {
            continue;
        }
        let raw = payload.get(&field.name);

        if field.kind == "checkbox" {
            let checked = match raw {
                None | Some(Value::Null) => false,
                Some(Value::Bool(value)) => *value,
                Some(Value::String(value)) => match value.trim().to_ascii_lowercase().as_str() {
                    "1" | "on" | "true" | "yes" | "agree" => true,
                    "" | "0" | "off" | "false" | "no" => false,
                    _ => {
                        return Err(ValidationError {
                            field: field.name.clone(),
                            code: "invalid_type",
                            message: format!("{} 格式无效", field.label_or_name()),
                        });
                    }
                },
                _ => {
                    return Err(ValidationError {
                        field: field.name.clone(),
                        code: "invalid_type",
                        message: format!("{} 格式无效", field.label_or_name()),
                    });
                }
            };
            if field.required && !checked {
                return Err(ValidationError {
                    field: field.name.clone(),
                    code: "required",
                    message: format!("{} 必须勾选", field.label_or_name()),
                });
            }
            sanitized.insert(field.name.clone(), Value::Bool(checked));
            continue;
        }

        let text = match raw {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.trim(),
            Some(_) => {
                return Err(ValidationError {
                    field: field.name.clone(),
                    code: "invalid_type",
                    message: format!("{} 必须为字符串", field.label_or_name()),
                });
            }
        };

        if field.required && text.is_empty() {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "required",
                message: format!("{} 必填", field.label_or_name()),
            });
        }
        if text.is_empty() {
            continue;
        }
        if text.chars().count() > field.max_length {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "too_long",
                message: format!("{} 过长", field.label_or_name()),
            });
        }
        if field.kind == "email" && !is_valid_email(text) {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "invalid_email",
                message: format!("{} 不是有效邮箱", field.label_or_name()),
            });
        }
        if field.kind == "url" && !is_valid_http_url(text) {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "invalid_url",
                message: format!("{} 不是有效 URL", field.label_or_name()),
            });
        }
        if field.kind == "select" && !field.options.iter().any(|o| o == text) {
            return Err(ValidationError {
                field: field.name.clone(),
                code: "invalid_option",
                message: format!("{} 的选项无效", field.label_or_name()),
            });
        }

        // Mandatory safety default (§6.4): all HTML fields and fields declaring a
        // `sanitize_profile` are ALWAYS sanitized before INSERT, regardless of
        // whether a pre-hook remembered to run `sanitize`.
        let final_text = if field.kind == "html" || field.sanitize_profile.is_some() {
            let profile_name = field
                .sanitize_profile
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("html");
            let profile =
                crate::services::sanitize::resolve_profile(profile_name, sanitize_profiles, None);
            let cleaned =
                crate::services::sanitize::sanitize_with_profile(text, &profile, field.max_length);
            if field.required && cleaned.trim().is_empty() {
                return Err(ValidationError {
                    field: field.name.clone(),
                    code: "required",
                    message: format!("{} 必填", field.label_or_name()),
                });
            }
            cleaned
        } else {
            text.to_string()
        };

        sanitized.insert(field.name.clone(), Value::String(final_text));
    }

    Ok(sanitized)
}

pub fn validate_payload(schema: &FormSchema, payload: &Map<String, Value>) -> Result<(), String> {
    validate_and_sanitize_payload(schema, payload)
        .map(|_| ())
        .map_err(|e| e.message)
}

impl Field {
    pub fn label_or_name(&self) -> &str {
        if self.label.trim().is_empty() {
            &self.name
        } else {
            &self.label
        }
    }
}

#[cfg(test)]
mod admin_only_tests {
    use super::*;

    fn admin_schema() -> FormSchema {
        FormSchema {
            fields: vec![
                Field {
                    name: "message".to_string(),
                    label: "Message".to_string(),
                    kind: "text".to_string(),
                    required: true,
                    max_length: 100,
                    options: Vec::new(),
                    admin_only: false,
                    public: true,
                    derived: None,
                    sanitize_profile: None,
                },
                Field {
                    name: "admin_note".to_string(),
                    label: "Admin note".to_string(),
                    kind: "text".to_string(),
                    required: true,
                    max_length: 100,
                    options: Vec::new(),
                    admin_only: true,
                    public: false,
                    derived: None,
                    sanitize_profile: None,
                },
            ],
        }
    }

    #[test]
    fn public_validation_ignores_admin_only_fields() {
        let mut input = Map::new();
        input.insert("message".to_string(), Value::String("hello".to_string()));
        let sanitized = validate_and_sanitize_payload(&admin_schema(), &input).unwrap();
        assert_eq!(sanitized.get("message").unwrap(), "hello");
        assert!(!sanitized.contains_key("admin_note"));
    }

    #[test]
    fn admin_validation_requires_admin_only_fields() {
        let mut input = Map::new();
        input.insert("message".to_string(), Value::String("hello".to_string()));
        assert!(validate_and_sanitize_payload_for_admin(&admin_schema(), &input).is_err());
        input.insert(
            "admin_note".to_string(),
            Value::String("internal".to_string()),
        );
        assert!(validate_and_sanitize_payload_for_admin(&admin_schema(), &input).is_ok());
    }

    #[test]
    fn admin_only_updates_reject_public_fields_and_preserve_legacy_records() {
        let mut existing = Map::new();
        // Simulate a legacy submission missing a newly added required public field ("message").
        existing.insert("old_field".to_string(), Value::String("kept".to_string()));

        // Tampering with public field must be rejected.
        let mut tamper = Map::new();
        tamper.insert("message".to_string(), Value::String("forged".to_string()));
        let err = validate_admin_only_updates(&admin_schema(), &existing, &tamper).unwrap_err();
        assert_eq!(err.code, "forbidden_field");

        // Updating only admin_only field succeeds and preserves existing payload.
        let mut ok_change = Map::new();
        ok_change.insert(
            "admin_note".to_string(),
            Value::String("approved note".to_string()),
        );
        let updated = validate_admin_only_updates(&admin_schema(), &existing, &ok_change).unwrap();
        assert_eq!(updated.get("old_field").unwrap(), "kept");
        assert_eq!(updated.get("admin_note").unwrap(), "approved note");
    }
}
