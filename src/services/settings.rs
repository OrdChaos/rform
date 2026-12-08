use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HookSettings {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default = "default_hook_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub config: Value,
    #[serde(default = "default_hook_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_hook_max_attempts")]
    pub max_attempts: i32,
    #[serde(default = "default_hook_required")]
    pub required: bool,
}

fn default_hook_enabled() -> bool {
    true
}

fn default_hook_required() -> bool {
    true
}

fn default_hook_timeout_ms() -> u64 {
    5000
}

fn default_hook_max_attempts() -> i32 {
    5
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormSettings {
    #[serde(default)]
    pub cap_enabled: bool,
    #[serde(default)]
    pub challenge_provider: String,
    #[serde(default)]
    pub notify_emails: String,
    #[serde(default = "default_honeypot")]
    pub honeypot: String,
    #[serde(default)]
    pub success_redirect_url: String,
    #[serde(default)]
    pub hooks: Vec<HookSettings>,
}

impl Default for FormSettings {
    fn default() -> Self {
        Self {
            cap_enabled: false,
            challenge_provider: String::new(),
            notify_emails: String::new(),
            honeypot: default_honeypot(),
            success_redirect_url: String::new(),
            hooks: Vec::new(),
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
        serde_json::to_value(self).unwrap_or_else(|_| serde_json::json!({}))
    }

    pub fn challenge_provider_id(&self) -> &str {
        let configured = self.challenge_provider.trim();
        if !configured.is_empty() {
            configured
        } else if self.cap_enabled {
            "cap"
        } else {
            ""
        }
    }

    pub fn enabled_hooks(&self) -> impl Iterator<Item = &HookSettings> {
        self.hooks.iter().filter(|hook| hook.enabled)
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn private_hook_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
        }
        Err(_) => false,
    }
}

/// Validates a hook URL. HTTP is only available when HOOK_ALLOW_INSECURE is
/// explicitly enabled for local development. HOOK_ALLOWED_HOSTS, when set,
/// restricts destinations to an explicit host allowlist.
pub fn validate_hook_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| "Hook URL 无效".to_string())?;
    if parsed.scheme() != "https" && !(env_flag("HOOK_ALLOW_INSECURE") && parsed.scheme() == "http")
    {
        return Err("Hook URL 必须使用 https://".to_string());
    }
    if !parsed.has_host() || parsed.username() != "" || parsed.password().is_some() {
        return Err("Hook URL 不能包含凭据且必须有有效主机".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("Hook URL 不能包含 fragment".to_string());
    }
    let host = parsed.host_str().unwrap_or("");
    let allowed_hosts = std::env::var("HOOK_ALLOWED_HOSTS").unwrap_or_default();
    let allowed: Vec<&str> = allowed_hosts
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    if !allowed.is_empty() {
        if !allowed.iter().any(|v| v.eq_ignore_ascii_case(host)) {
            return Err(format!("Hook 主机不在 HOOK_ALLOWED_HOSTS 中: {host}"));
        }
    } else if private_hook_host(host) {
        return Err("Hook 不能指向本机或私网地址".to_string());
    }
    Ok(parsed)
}

fn config_object(hook: &HookSettings) -> Result<&serde_json::Map<String, Value>, String> {
    hook.config
        .as_object()
        .ok_or_else(|| format!("Hook {} 的 config 必须是 JSON 对象", hook.id))
}

fn config_str<'a>(config: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    config.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Validates all enabled hooks for a form. Disabled hooks are kept as drafts
/// but still need an id and a known type.
pub fn validate_hooks(hooks: &mut [HookSettings]) -> Result<(), String> {
    let mut ids = std::collections::HashSet::new();
    for hook in hooks.iter_mut() {
        hook.id = hook.id.trim().to_string();
        if hook.id.is_empty() || hook.id.len() > 64 {
            return Err("Hook id 必填且不能超过 64 字符".to_string());
        }
        if !hook
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!("Hook id 无效: {}", hook.id));
        }
        if !ids.insert(hook.id.clone()) {
            return Err(format!("Hook id 重复: {}", hook.id));
        }
        hook.kind = hook.kind.trim().to_string();
        if !matches!(hook.kind.as_str(), "http_json" | "openai_compatible") {
            return Err(format!("不支持的 Hook 类型: {}", hook.kind));
        }
        if !hook.enabled {
            continue;
        }
        hook.timeout_ms = hook.timeout_ms.clamp(500, 30_000);
        hook.max_attempts = hook.max_attempts.clamp(1, 10);
        let config = config_object(hook)?;

        match hook.kind.as_str() {
            "http_json" => {
                let url = config_str(config, "url");
                validate_hook_url(url)?;
                let secret_ref = config_str(config, "secret_ref").trim();
                if !secret_ref.is_empty() && !valid_env_name(secret_ref) {
                    return Err(format!(
                        "Hook {} 的 secret_ref 只能包含大写字母、数字和下划线",
                        hook.id
                    ));
                }
            }
            "openai_compatible" => {
                let endpoint = config_str(config, "endpoint");
                validate_hook_url(endpoint)?;
                if config_str(config, "model").trim().is_empty() {
                    return Err(format!("Hook {} 缺少 model", hook.id));
                }
                let api_key_ref = config_str(config, "api_key_ref").trim();
                if !api_key_ref.is_empty() && !valid_env_name(api_key_ref) {
                    return Err(format!(
                        "Hook {} 的 api_key_ref 只能包含大写字母、数字和下划线",
                        hook.id
                    ));
                }
                if let Some(prompt) = config.get("system_prompt").and_then(Value::as_str) {
                    if prompt.chars().count() > 20_000 {
                        return Err(format!("Hook {} 的 system_prompt 过长", hook.id));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(kind: &str, config: Value) -> HookSettings {
        HookSettings {
            id: "test".to_string(),
            kind: kind.to_string(),
            enabled: true,
            config,
            timeout_ms: 3000,
            max_attempts: 3,
            required: true,
        }
    }

    #[test]
    fn rejects_unknown_hook_type() {
        let mut hooks = vec![hook("unknown", serde_json::json!({}))];
        assert!(validate_hooks(&mut hooks).is_err());
    }

    #[test]
    fn rejects_non_object_config() {
        let mut hooks = vec![hook("http_json", Value::Null)];
        assert!(validate_hooks(&mut hooks).is_err());
    }

    #[test]
    fn disabled_hooks_can_be_drafts() {
        let mut h = hook("http_json", Value::Null);
        h.enabled = false;
        let mut hooks = vec![h];
        assert!(validate_hooks(&mut hooks).is_ok());
    }
}
