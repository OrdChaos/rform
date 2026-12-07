use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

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
            }],
        }
    }
}

pub fn default_schema_value() -> Value {
    json!({
        "fields": [
            {"name": "name", "label": "姓名", "type": "text", "required": true, "max_length": 100},
            {"name": "email", "label": "邮箱", "type": "email", "required": true, "max_length": 320},
            {"name": "message", "label": "内容", "type": "textarea", "required": true, "max_length": 4000}
        ]
    })
}

pub fn parse_schema(value: &Value) -> Result<FormSchema, String> {
    let schema: FormSchema =
        serde_json::from_value(value.clone()).map_err(|e| format!("表单 schema 无效: {e}"))?;
    if schema.fields.is_empty() {
        return Err("表单至少需要一个字段".to_string());
    }
    for field in &schema.fields {
        if field.name.trim().is_empty() {
            return Err("字段名不能为空".to_string());
        }
        if field.max_length == 0 || field.max_length > 20_000 {
            return Err(format!("字段 {} 的 max_length 无效", field.name));
        }
        if !matches!(
            field.kind.as_str(),
            "text" | "textarea" | "email" | "select" | "url" | "checkbox"
        ) {
            return Err(format!("字段 {} 的类型不支持", field.name));
        }
    }
    Ok(schema)
}

pub fn validate_payload(schema: &FormSchema, payload: &Map<String, Value>) -> Result<(), String> {
    for field in &schema.fields {
        let raw = payload.get(&field.name);

        if field.kind == "checkbox" {
            let checked = match raw {
                Some(Value::Bool(value)) => *value,
                Some(Value::String(value)) => matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "on" | "true" | "yes" | "agree"
                ),
                _ => false,
            };
            if field.required && !checked {
                return Err(format!("{} 必须勾选", field.label_or_name()));
            }
            continue;
        }

        let text = raw.and_then(Value::as_str).unwrap_or("").trim();

        if field.required && text.is_empty() {
            return Err(format!("{} 必填", field.label_or_name()));
        }
        if text.is_empty() {
            continue;
        }
        if text.chars().count() > field.max_length {
            return Err(format!("{} 过长", field.label_or_name()));
        }
        if field.kind == "email" {
            if !text.contains('@') || text.starts_with('@') || text.ends_with('@') {
                return Err(format!("{} 不是有效邮箱", field.label_or_name()));
            }
        }
        if field.kind == "url" && !(text.starts_with("https://") || text.starts_with("http://")) {
            return Err(format!("{} 不是有效 URL", field.label_or_name()));
        }
        if field.kind == "select"
            && !field.options.is_empty()
            && !field.options.iter().any(|o| o == text)
        {
            return Err(format!("{} 的选项无效", field.label_or_name()));
        }
    }
    Ok(())
}

impl Field {
    fn label_or_name(&self) -> &str {
        if self.label.trim().is_empty() {
            &self.name
        } else {
            &self.label
        }
    }
}
