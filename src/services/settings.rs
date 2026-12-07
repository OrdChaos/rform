use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FormSettings {
    #[serde(default)]
    pub cap_enabled: bool,
    #[serde(default)]
    pub notify_emails: String,
    #[serde(default = "default_honeypot")]
    pub honeypot: String,
}

fn default_honeypot() -> String {
    "_gotcha".to_string()
}

impl FormSettings {
    pub fn from_value(value: &Value) -> Self {
        serde_json::from_value(value.clone()).unwrap_or_default()
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "cap_enabled": self.cap_enabled,
            "notify_emails": self.notify_emails,
            "honeypot": self.honeypot,
        })
    }
}
