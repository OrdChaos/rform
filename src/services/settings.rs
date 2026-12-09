use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Host;

pub const MAX_HOOKS_PER_FORM: usize = 5;
pub const HOOK_SECRET_ENV_PREFIX: &str = "RFORM_HOOK_";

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
pub struct StatusDefinition {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub public: bool,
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
    #[serde(default = "crate::services::statuses::default_definitions")]
    pub statuses: Vec<StatusDefinition>,
    #[serde(default)]
    pub public_results: bool,
    #[serde(default)]
    pub hook_on_approve_status: String,
    #[serde(default)]
    pub hook_on_reject_status: String,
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
            statuses: crate::services::statuses::default_definitions(),
            public_results: false,
            hook_on_approve_status: String::new(),
            hook_on_reject_status: String::new(),
        }
    }
}

fn default_honeypot() -> String {
    "_gotcha".to_string()
}

impl FormSettings {
    pub fn from_value(value: &Value) -> Self {
        match serde_json::from_value(value.clone()) {
            Ok(settings) => settings,
            Err(e) => {
                // Failing silently would quietly disable hooks/notifications and
                // reset the honeypot; make the fallback visible in the logs.
                tracing::error!(error = %e, "invalid form settings; falling back to defaults");
                Self::default()
            }
        }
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

/// Only environment variables explicitly namespaced with `RFORM_HOOK_` may be
/// referenced by hooks. This prevents exfiltrating unrelated process secrets
/// such as `DATABASE_URL`, `POSTGRES_PASSWORD`, `SMTP_PASSWORD`, or `CAP_SECRET`.
pub fn valid_hook_secret_env_name(name: &str) -> bool {
    name.starts_with(HOOK_SECRET_ENV_PREFIX)
        && name.len() > HOOK_SECRET_ENV_PREFIX.len()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

pub fn is_non_global_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        // 0.0.0.0/8 ("this network")
        || octets[0] == 0
        // 100.64.0.0/10 (Carrier-Grade NAT / cloud internal)
        || (octets[0] == 100 && (octets[1] & 0b1100_0000) == 64)
        // 192.0.0.0/24 (IETF protocol assignments)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        // 198.18.0.0/15 (benchmarking)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        // 240.0.0.0/4 (reserved)
        || octets[0] >= 240
}

pub fn is_non_global_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_non_global_v4(v4);
    }
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        // ::/96 (deprecated IPv4-compatible addresses such as ::127.0.0.1)
        || (segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
        // 100::/64 (RFC 6666 discard-only)
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
        // 2001::/32 (Teredo tunneling)
        || (segs[0] == 0x2001 && segs[1] == 0)
        // 2001:db8::/32 (documentation)
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        // 2002::/16 (6to4, can embed private IPv4)
        || segs[0] == 0x2002
        // fec0::/10 (deprecated site-local)
        || (segs[0] & 0xffc0) == 0xfec0
        // ::ffff:0:0:0/96 (IPv4-translated)
        || (segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0xffff)
        // 64:ff9b::/96 (NAT64 well-known prefix, can reach private v4)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
        // 64:ff9b:1::/48 (RFC 8215 local-use NAT64)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001)
}

pub fn is_non_global_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_global_v4(v4),
        IpAddr::V6(v6) => is_non_global_v6(v6),
    }
}

fn is_local_or_internal_domain(raw_host: &str) -> bool {
    let host = raw_host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.ends_with(".home.arpa")
        || host.ends_with(".localdomain")
    {
        return true;
    }
    // Single-label hostnames (e.g. Docker Compose service names like `db` or `redis`)
    // are never publicly routable.
    !host.contains('.')
}

pub fn configured_hook_allowed_hosts() -> Vec<String> {
    std::env::var("HOOK_ALLOWED_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn is_host_explicitly_allowed(host: &str, port: Option<u16>) -> bool {
    let normalized = host.trim().trim_end_matches('.');
    let allowed = configured_hook_allowed_hosts();
    allowed.iter().any(|entry| {
        let entry = entry.trim().trim_end_matches('.');
        if entry.eq_ignore_ascii_case(normalized) {
            return true;
        }
        if let Some(p) = port {
            let with_port = format!("{normalized}:{p}");
            if entry.eq_ignore_ascii_case(&with_port) {
                return true;
            }
        }
        false
    })
}

/// Checks whether a hostname (without port, as seen by a DNS resolver) matches
/// any entry in `HOOK_ALLOWED_HOSTS` (either `host` or `host:port`). Callers
/// must still validate the exact `host:port` via `validate_hook_url`.
pub fn is_host_name_explicitly_allowed(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    configured_hook_allowed_hosts().iter().any(|entry| {
        let entry = entry.trim().trim_end_matches('.');
        let entry_host = if let Some(rest) = entry.strip_prefix('[') {
            rest.split(']').next().unwrap_or(rest)
        } else if entry.matches(':').count() == 1 {
            entry.split(':').next().unwrap_or(entry)
        } else {
            entry
        };
        entry_host
            .trim_end_matches('.')
            .eq_ignore_ascii_case(normalized)
    })
}

/// Validates a hook URL. HTTP is only available when `HOOK_ALLOW_INSECURE=true`
/// for local development. `HOOK_ALLOWED_HOSTS`, when set, restricts destinations
/// to an explicit host (or `host:port`) allowlist.
pub fn validate_hook_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| "Hook URL 无效".to_string())?;
    let allow_insecure = env_flag("HOOK_ALLOW_INSECURE");
    if parsed.scheme() != "https" && !(allow_insecure && parsed.scheme() == "http") {
        return Err("Hook URL 必须使用 https://".to_string());
    }
    if !parsed.has_host() || parsed.username() != "" || parsed.password().is_some() {
        return Err("Hook URL 不能包含凭据且必须有有效主机".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("Hook URL 不能包含 fragment".to_string());
    }

    let host_str = parsed.host_str().unwrap_or("");
    let port = parsed.port();
    let allowed = configured_hook_allowed_hosts();

    if !allowed.is_empty() {
        if !is_host_explicitly_allowed(host_str, port) {
            return Err(format!("Hook 主机不在 HOOK_ALLOWED_HOSTS 中: {host_str}"));
        }
        return Ok(parsed);
    }

    if !allow_insecure {
        if let Some(p) = port {
            if p != 443 {
                return Err(format!(
                    "Hook 端口 {p} 不被默认允许；如需非 443 端口请配置 HOOK_ALLOWED_HOSTS"
                ));
            }
        }
    }

    match parsed.host() {
        Some(Host::Ipv4(v4)) if is_non_global_v4(v4) => {
            return Err("Hook 不能指向本机或私网 IPv4 地址".to_string());
        }
        Some(Host::Ipv6(v6)) if is_non_global_v6(v6) => {
            return Err("Hook 不能指向本机或私网 IPv6 地址".to_string());
        }
        Some(Host::Domain(domain)) if is_local_or_internal_domain(domain) => {
            return Err("Hook 不能指向本机或内网域名".to_string());
        }
        None => return Err("Hook URL 缺少主机名".to_string()),
        _ => {}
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

/// Validates all hooks for a form. Disabled hooks are kept as drafts
/// but still need an id and a known type, and total hook count is capped.
pub fn validate_hooks(hooks: &mut [HookSettings]) -> Result<(), String> {
    if hooks.len() > MAX_HOOKS_PER_FORM {
        return Err(format!("每个表单最多配置 {MAX_HOOKS_PER_FORM} 个 Hook"));
    }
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

        if let Some(send_fields) = config.get("send_fields") {
            let Some(arr) = send_fields.as_array() else {
                return Err(format!("Hook {} 的 send_fields 必须是字符串数组", hook.id));
            };
            if arr.len() > 50 || arr.iter().any(|v| v.as_str().is_none()) {
                return Err(format!(
                    "Hook {} 的 send_fields 必须是最多 50 个字符串的数组",
                    hook.id
                ));
            }
        }

        match hook.kind.as_str() {
            "http_json" => {
                let url = config_str(config, "url");
                validate_hook_url(url)?;
                let secret_ref = config_str(config, "secret_ref").trim();
                if !secret_ref.is_empty() && !valid_hook_secret_env_name(secret_ref) {
                    return Err(format!(
                        "Hook {} 的 secret_ref 必须以 {} 开头且仅包含大写字母、数字和下划线",
                        hook.id, HOOK_SECRET_ENV_PREFIX
                    ));
                }
            }
            "openai_compatible" => {
                let endpoint = config_str(config, "endpoint");
                validate_hook_url(endpoint)?;
                let model = config_str(config, "model").trim();
                if model.is_empty() || model.len() > 128 {
                    return Err(format!("Hook {} 的 model 无效或缺失", hook.id));
                }
                let api_key_ref = config_str(config, "api_key_ref").trim();
                if !api_key_ref.is_empty() && !valid_hook_secret_env_name(api_key_ref) {
                    return Err(format!(
                        "Hook {} 的 api_key_ref 必须以 {} 开头且仅包含大写字母、数字和下划线",
                        hook.id, HOOK_SECRET_ENV_PREFIX
                    ));
                }
                if let Some(prompt) = config.get("system_prompt").and_then(Value::as_str) {
                    if prompt.chars().count() > 20_000 {
                        return Err(format!("Hook {} 的 system_prompt 过长", hook.id));
                    }
                }
                if let Some(max_tokens) = config.get("max_tokens") {
                    let Some(val) = max_tokens.as_u64() else {
                        return Err(format!("Hook {} 的 max_tokens 必须为整数", hook.id));
                    };
                    if !(64..=1024).contains(&val) {
                        return Err(format!(
                            "Hook {} 的 max_tokens 必须在 64 到 1024 之间",
                            hook.id
                        ));
                    }
                }
                if let Some(auto_approve) = config.get("auto_approve") {
                    if !auto_approve.is_boolean() {
                        return Err(format!("Hook {} 的 auto_approve 必须为布尔值", hook.id));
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

    #[test]
    fn enforces_hook_secret_env_prefix() {
        assert!(valid_hook_secret_env_name("RFORM_HOOK_LLM_KEY"));
        assert!(!valid_hook_secret_env_name("RFORM_HOOK_"));
        assert!(!valid_hook_secret_env_name("DATABASE_URL"));
        assert!(!valid_hook_secret_env_name("POSTGRES_PASSWORD"));
        assert!(!valid_hook_secret_env_name("SMTP_PASSWORD"));
        assert!(!valid_hook_secret_env_name("CAP_SECRET"));
        assert!(!valid_hook_secret_env_name("RFORM_LLM_API_KEY"));
    }

    #[test]
    fn blocks_ipv6_brackets_mapped_v4_cgnat_and_local_domains() {
        for bad in [
            "https://[::1]/hook",
            "https://[::ffff:127.0.0.1]/hook",
            "https://[::127.0.0.1]/hook",
            "https://[fe80::1]/hook",
            "https://[fc00::1]/hook",
            "https://[fec0::1]/hook",
            "https://[100::1]/hook",
            "https://[2001:0:4136:e378:8000:63bf:3fff:fdd2]/hook",
            "https://[2002:7f00:1::]/hook",
            "https://[64:ff9b:1::127.0.0.1]/hook",
            "https://127.0.0.1/hook",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/hook",
            "https://0.1.2.3/hook",
            "https://localhost/hook",
            "https://localhost./hook",
            "https://foo.localhost/hook",
            "https://metadata.google.internal/hook",
            "https://db/hook",
            "https://api.example.com:8443/hook",
        ] {
            assert!(
                validate_hook_url(bad).is_err(),
                "expected SSRF guard to block {bad}"
            );
        }
        assert!(validate_hook_url("https://api.example.com/v1/chat/completions").is_ok());
    }

    #[test]
    fn caps_hook_count_per_form() {
        let mut hooks: Vec<HookSettings> = (0..6)
            .map(|i| {
                let mut h = hook(
                    "http_json",
                    serde_json::json!({"url": "https://api.example.com/hook"}),
                );
                h.id = format!("h{i}");
                h
            })
            .collect();
        assert!(validate_hooks(&mut hooks).is_err());
    }
}
