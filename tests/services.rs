use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Map, Value};

use rform::services::auth::{constant_time_eq, hash_password, verify_password};
use rform::services::ratelimit;
use rform::services::schema::{
    derived_value, parse_schema, validate_and_sanitize_payload, validate_payload,
};
use rform::services::settings::validate_redirect_url;

fn payload(values: &[(&str, &str)]) -> Map<String, Value> {
    values
        .iter()
        .map(|(key, value)| ((*key).to_string(), Value::String((*value).to_string())))
        .collect()
}

#[test]
fn schema_accepts_valid_payload_and_strips_extra_fields() {
    let value = json!({
        "fields": [
            {"name": "name", "label": "Name", "type": "text", "required": true, "max_length": 20},
            {"name": "email", "label": "Email", "type": "email", "required": true, "max_length": 100},
            {"name": "reason", "label": "Reason", "type": "select", "required": false, "options": ["spam", "other"]}
        ]
    });
    let schema = parse_schema(&value).expect("schema");
    let mut input = payload(&[
        ("name", "  Alice  "),
        ("email", "a@example.com"),
        ("reason", "spam"),
        ("injected", "should-be-dropped"),
    ]);
    input.insert("nested_extra".to_string(), json!({"evil": 1}));

    let sanitized = validate_and_sanitize_payload(&schema, &input).expect("valid");
    assert_eq!(
        sanitized.get("name"),
        Some(&Value::String("Alice".to_string()))
    );
    assert_eq!(
        sanitized.get("email"),
        Some(&Value::String("a@example.com".to_string()))
    );
    assert!(sanitized.get("injected").is_none());
    assert!(sanitized.get("nested_extra").is_none());
}

#[test]
fn schema_rejects_type_confusion_on_optional_fields() {
    let value = json!({
        "fields": [
            {"name": "email", "label": "Email", "type": "email", "required": false},
            {"name": "website", "label": "Website", "type": "url", "required": false}
        ]
    });
    let schema = parse_schema(&value).expect("schema");

    let mut input = Map::new();
    input.insert("email".to_string(), json!({"nested": "bypass"}));
    let err = validate_and_sanitize_payload(&schema, &input).unwrap_err();
    assert_eq!(err.code, "invalid_type");
    assert_eq!(err.field, "email");

    let mut input2 = Map::new();
    input2.insert("website".to_string(), json!(["not", "a", "string"]));
    let err2 = validate_and_sanitize_payload(&schema, &input2).unwrap_err();
    assert_eq!(err2.code, "invalid_type");
    assert_eq!(err2.field, "website");
}

#[test]
fn schema_rejects_missing_required_field() {
    let value = json!({
        "fields": [
            {"name": "name", "label": "Name", "type": "text", "required": true}
        ]
    });
    let schema = parse_schema(&value).expect("schema");
    let error = validate_payload(&schema, &payload(&[])).unwrap_err();
    assert!(error.contains("必填"));
}

#[test]
fn schema_rejects_invalid_select_email_and_url() {
    let value = json!({
        "fields": [
            {"name": "email", "label": "Email", "type": "email", "required": true},
            {"name": "website", "label": "Website", "type": "url", "required": false},
            {"name": "reason", "label": "Reason", "type": "select", "required": true, "options": ["spam", "other"]}
        ]
    });
    let schema = parse_schema(&value).expect("schema");

    for bad_email in [
        "not-an-email",
        "a@b",
        "a@example.com\r\nBcc:x@y.com",
        "a @example.com",
    ] {
        let email_error = validate_payload(
            &schema,
            &payload(&[("email", bad_email), ("reason", "spam")]),
        )
        .unwrap_err();
        assert!(
            email_error.contains("邮箱"),
            "expected error for {bad_email}"
        );
    }

    for bad_url in ["javascript:alert(1)", "https://", "http://example.com\nfoo"] {
        let url_error = validate_payload(
            &schema,
            &payload(&[
                ("email", "a@example.com"),
                ("website", bad_url),
                ("reason", "spam"),
            ]),
        )
        .unwrap_err();
        assert!(url_error.contains("URL"), "expected error for {bad_url}");
    }

    let select_error = validate_payload(
        &schema,
        &payload(&[("email", "a@example.com"), ("reason", "unknown")]),
    )
    .unwrap_err();
    assert!(select_error.contains("选项"));
}

#[test]
fn schema_rejects_unsupported_type_empty_select_and_reserved_names() {
    let bad_type = json!({ "fields": [{"name": "avatar", "type": "file"}] });
    assert!(parse_schema(&bad_type).unwrap_err().contains("类型"));

    let empty_select = json!({ "fields": [{"name": "reason", "type": "select", "options": []}] });
    assert!(parse_schema(&empty_select).unwrap_err().contains("选项"));

    let reserved = json!({ "fields": [{"name": "cap_token", "type": "text"}] });
    assert!(parse_schema(&reserved).is_err());

    let reserved_challenge = json!({ "fields": [{"name": "challenge_token", "type": "text"}] });
    assert!(parse_schema(&reserved_challenge).is_err());

    let bad_chars = json!({ "fields": [{"name": "bad field!", "type": "text"}] });
    assert!(parse_schema(&bad_chars).is_err());
}

#[test]
fn redirect_url_validation_blocks_open_redirect_tricks() {
    assert_eq!(validate_redirect_url("").unwrap(), "");
    assert_eq!(validate_redirect_url("/thanks").unwrap(), "/thanks");
    assert_eq!(
        validate_redirect_url("https://example.com/thanks").unwrap(),
        "https://example.com/thanks"
    );
    assert!(validate_redirect_url("//evil.com").is_err());
    assert!(validate_redirect_url("/\\evil.com").is_err());
    assert!(validate_redirect_url("javascript:alert(1)").is_err());
    assert!(validate_redirect_url("https://example.com\r\nSet-Cookie:a=b").is_err());
}

#[test]
fn password_hash_and_constant_time_eq() {
    let hash = hash_password("correct horse battery staple").expect("hash");
    assert!(verify_password("correct horse battery staple", &hash));
    assert!(!verify_password("wrong", &hash));
    assert!(constant_time_eq("abc123", "abc123"));
    assert!(!constant_time_eq("abc123", "abc124"));
    assert!(!constant_time_eq("abc", "abcd"));
}

#[test]
fn rate_limiter_enforces_window() {
    let key = format!("test:{}", rform::services::auth::random_hex(8));
    assert!(ratelimit::allow(&key, 2, Duration::from_secs(60)));
    assert!(ratelimit::allow(&key, 2, Duration::from_secs(60)));
    assert!(!ratelimit::allow(&key, 2, Duration::from_secs(60)));
}

#[test]
fn urlencoded_map_is_plain_strings() {
    let values: HashMap<String, String> = serde_urlencoded::from_str("a=1&b=two").unwrap();
    assert_eq!(values.get("a").map(String::as_str), Some("1"));
    assert_eq!(values.get("b").map(String::as_str), Some("two"));
}

#[test]
fn checkbox_requires_explicit_consent() {
    let value = json!({
        "fields": [
            {"name": "consent", "label": "同意声明", "type": "checkbox", "required": true}
        ]
    });
    let schema = parse_schema(&value).expect("schema");

    let missing = validate_payload(&schema, &Map::new()).unwrap_err();
    assert!(missing.contains("必须勾选"));

    let mut checked = Map::new();
    checked.insert("consent".to_string(), Value::Bool(true));
    let sanitized = validate_and_sanitize_payload(&schema, &checked).expect("checked");
    assert_eq!(sanitized.get("consent"), Some(&Value::Bool(true)));

    let mut checked_form = Map::new();
    checked_form.insert("consent".to_string(), Value::String("on".to_string()));
    let sanitized2 = validate_and_sanitize_payload(&schema, &checked_form).expect("html checkbox");
    assert_eq!(sanitized2.get("consent"), Some(&Value::Bool(true)));
}

#[test]
fn fields_are_not_public_results_visible_by_default() {
    let value = json!({
        "fields": [
            {"name": "email", "label": "Email", "type": "email", "required": false},
            {"name": "message", "label": "Message", "type": "text", "required": false, "public": true}
        ]
    });
    let schema = parse_schema(&value).expect("schema");
    assert!(!schema.fields[0].public, "public must default to false");
    assert!(schema.fields[1].public);

    let mut input = Map::new();
    input.insert(
        "email".to_string(),
        Value::String("a@example.com".to_string()),
    );
    input.insert("message".to_string(), Value::String("hello".to_string()));
    let sanitized = validate_and_sanitize_payload(&schema, &input).expect("valid");
    // The visibility flag is schema metadata; submission storage keeps the value.
    assert_eq!(sanitized.get("email").unwrap(), "a@example.com");
}

#[test]
fn form_settings_parse_failure_falls_back_to_safe_defaults() {
    // Invalid status entries make the whole settings object unparsable; the
    // fallback must at least keep public_results disabled.
    let settings = rform::services::settings::FormSettings::from_value(&json!({
        "statuses": "not-an-array",
        "public_results": true
    }));
    assert!(!settings.public_results);
    assert_eq!(settings.statuses.len(), 2);
}

#[test]
fn derived_avatar_matches_gravatar_md5_and_is_not_client_supplied() {
    let schema = parse_schema(&json!({
        "fields": [
            {"name": "email", "type": "email", "public": false},
            {"name": "avatar_hash", "type": "text", "public": true,
             "derived": {"from": "email", "digest": "md5", "encoding": "hex", "normalize": "email"}}
        ]
    }))
    .expect("schema");

    let mut input = Map::new();
    input.insert(
        "email".to_string(),
        Value::String(" Alice@Example.COM ".to_string()),
    );
    // A client-supplied value for the derived field must be ignored.
    input.insert(
        "avatar_hash".to_string(),
        Value::String("forged".to_string()),
    );
    let sanitized = validate_and_sanitize_payload(&schema, &input).expect("valid");
    assert!(!sanitized.contains_key("avatar_hash"));
    let hash = derived_value(&schema.fields[1], &sanitized).expect("derived");
    assert_eq!(hash.as_str(), Some("c160f8cc69a4f0bf2b0362752353d060"));
}

#[test]
fn derived_field_requires_valid_source_and_encoding() {
    let missing = json!({"fields": [
        {"name": "avatar", "type": "text", "public": true,
         "derived": {"from": "nope", "digest": "md5", "encoding": "hex"}}
    ]});
    assert!(parse_schema(&missing).is_err());

    let bad_encoding = json!({"fields": [
        {"name": "email", "type": "email"},
        {"name": "avatar", "type": "text", "public": true,
         "derived": {"from": "email", "digest": "md5", "encoding": "none"}}
    ]});
    assert!(parse_schema(&bad_encoding).is_err());
}

#[test]
fn raw_public_derived_field_cannot_copy_a_non_public_source() {
    let leak = json!({
        "fields": [
            {"name": "phone", "type": "text", "public": false},
            {"name": "phone_copy", "type": "text", "public": true,
             "derived": {"from": "phone", "digest": "none", "encoding": "none"}}
        ]
    });
    assert!(parse_schema(&leak).is_err());

    let hashed = json!({
        "fields": [
            {"name": "phone", "type": "text", "public": false},
            {"name": "phone_hash", "type": "text", "public": true,
             "derived": {"from": "phone", "digest": "sha256", "encoding": "hex"}}
        ]
    });
    assert!(parse_schema(&hashed).is_ok());
}
