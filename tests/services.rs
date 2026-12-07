use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Map, Value};

use rform::services::auth::{hash_password, verify_password};
use rform::services::ratelimit;
use rform::services::schema::{parse_schema, validate_payload};

fn payload(values: &[(&str, &str)]) -> Map<String, Value> {
    values
        .iter()
        .map(|(key, value)| ((*key).to_string(), Value::String((*value).to_string())))
        .collect()
}

#[test]
fn schema_accepts_valid_payload() {
    let value = json!({
        "fields": [
            {"name": "name", "label": "Name", "type": "text", "required": true, "max_length": 20},
            {"name": "email", "label": "Email", "type": "email", "required": true, "max_length": 100},
            {"name": "reason", "label": "Reason", "type": "select", "required": false, "options": ["spam", "other"]}
        ]
    });
    let schema = parse_schema(&value).expect("schema");
    validate_payload(
        &schema,
        &payload(&[
            ("name", "Alice"),
            ("email", "a@example.com"),
            ("reason", "spam"),
        ]),
    )
    .expect("valid");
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
fn schema_rejects_invalid_select_and_email() {
    let value = json!({
        "fields": [
            {"name": "email", "label": "Email", "type": "email", "required": true},
            {"name": "reason", "label": "Reason", "type": "select", "required": true, "options": ["spam", "other"]}
        ]
    });
    let schema = parse_schema(&value).expect("schema");

    let email_error = validate_payload(
        &schema,
        &payload(&[("email", "not-an-email"), ("reason", "spam")]),
    )
    .unwrap_err();
    assert!(email_error.contains("邮箱"));

    let select_error = validate_payload(
        &schema,
        &payload(&[("email", "a@example.com"), ("reason", "unknown")]),
    )
    .unwrap_err();
    assert!(select_error.contains("选项"));
}

#[test]
fn schema_rejects_unsupported_field_type() {
    let value = json!({
        "fields": [
            {"name": "avatar", "type": "file"}
        ]
    });
    let error = parse_schema(&value).unwrap_err();
    assert!(error.contains("类型"));
}

#[test]
fn password_hash_roundtrip() {
    let hash = hash_password("correct horse battery staple").expect("hash");
    assert!(verify_password("correct horse battery staple", &hash));
    assert!(!verify_password("wrong", &hash));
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
    validate_payload(&schema, &checked).expect("checked");

    let mut checked_form = Map::new();
    checked_form.insert("consent".to_string(), Value::String("on".to_string()));
    validate_payload(&schema, &checked_form).expect("html checkbox");
}
