use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
pub struct FormSettings {
    #[serde(default)]
    pub cap_enabled: bool,
    #[serde(default)]
    pub notify_emails: String,
    #[serde(default = "default_honeypot")]
    pub honeypot: String,
    #[serde(default)]
    pub success_redirect_url: String,
}

impl Default for FormSettings {
    fn default() -> Self {
        Self {
            cap_enabled: false,
            notify_emails: String::new(),
            honeypot: default_honeypot(),
            success_redirect_url: String::new(),
        }
    }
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
            "success_redirect_url": self.success_redirect_url,
        })
    }
}

/// Validates an optional post-submission redirect URL.
/// Allows either an absolute `http(s)://` URL with a valid host or a relative
/// path starting with a single `/` (disallowing protocol-relative `//` URLs).
pub fn validate_redirect_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 2000 {
        return Err("跳转 URL 过长".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("跳转 URL 不能包含控制字符".to_string());
    }
    if trimmed.starts_with('/') {
        if trimmed.starts_with("//") || trimmed.starts_with("/\\") {
            return Err("跳转 URL 不能使用协议相对路径".to_string());
        }
        return Ok(trimmed.to_string());
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() => {
            Ok(trimmed.to_string())
        }
        _ => Err("跳转 URL 必须为有效的 http(s) 地址或以 / 开头的相对路径".to_string()),
    }
}
