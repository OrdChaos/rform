use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Host;

use crate::services::sanitize::SanitizeProfileConfig;

pub const WEBHOOK_SECRET_ENV_PREFIX: &str = "RFORM_WEBHOOK_";
pub const LEGACY_HOOK_SECRET_ENV_PREFIX: &str = "RFORM_HOOK_";

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct StatusDefinition {
    pub key: String,
    pub label: String,
    #[serde(default, alias = "public")]
    pub public_read: bool,
    #[serde(default = "default_true")]
    pub author_read: bool,
    #[serde(default = "default_true")]
    pub admin_read: bool,
    #[serde(default = "default_true")]
    pub webhook_read: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormSettings {
    #[serde(default)]
    pub cap_enabled: bool,
    #[serde(default)]
    pub challenge_provider: String,
    #[serde(default = "default_honeypot")]
    pub honeypot: String,
    #[serde(default)]
    pub success_redirect_url: String,
    #[serde(default = "crate::services::statuses::default_definitions")]
    pub statuses: Vec<StatusDefinition>,
    #[serde(default)]
    pub public_results: bool,
    /// When `true`, runtime errors/timeouts in `before_submission_create` hooks
    /// allow the submission to continue instead of failing closed. Default: `false`.
    #[serde(default)]
    pub pre_hook_fail_open: bool,
    /// How unauthenticated public submissions carrying `admin_only` fields are handled:
    /// `"strip"` (default, silently ignore) or `"reject"` (return HTTP 403).
    #[serde(default = "default_admin_only_policy")]
    pub admin_only_policy: String,
    /// Optional form-level HTML sanitization profiles (tag/attribute/scheme whitelists).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub sanitize_profiles: HashMap<String, SanitizeProfileConfig>,
}

fn default_admin_only_policy() -> String {
    "strip".to_string()
}

impl Default for FormSettings {
    fn default() -> Self {
        Self {
            cap_enabled: false,
            challenge_provider: String::new(),
            honeypot: default_honeypot(),
            success_redirect_url: String::new(),
            statuses: crate::services::statuses::default_definitions(),
            public_results: false,
            pre_hook_fail_open: false,
            admin_only_policy: default_admin_only_policy(),
            sanitize_profiles: HashMap::new(),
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

    pub fn validate_security_policies(&mut self) -> Result<(), String> {
        let policy = self.admin_only_policy.trim().to_ascii_lowercase();
        if policy.is_empty() {
            self.admin_only_policy = "strip".to_string();
        } else if matches!(policy.as_str(), "strip" | "reject") {
            self.admin_only_policy = policy;
        } else {
            return Err("admin_only_policy 仅支持 strip 或 reject".to_string());
        }
        if self.sanitize_profiles.len() > 16 {
            return Err("sanitize_profiles 不能超过 16 个".to_string());
        }
        for (name, cfg) in &self.sanitize_profiles {
            if name.trim().is_empty()
                || name.len() > 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(format!("sanitize profile 名称无效: {name}"));
            }
            crate::services::sanitize::validate_profile_config(cfg)?;
        }
        Ok(())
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

/// Only environment variables explicitly namespaced with `RFORM_WEBHOOK_` (or
/// legacy `RFORM_HOOK_`) may be referenced by outbound webhook headers or
/// signing secrets. Prevents exfiltrating `DATABASE_URL`, `SMTP_PASSWORD`, etc.
pub fn valid_webhook_secret_env_name(name: &str) -> bool {
    let prefix = if name.starts_with(WEBHOOK_SECRET_ENV_PREFIX) {
        WEBHOOK_SECRET_ENV_PREFIX
    } else if name.starts_with(LEGACY_HOOK_SECRET_ENV_PREFIX) {
        LEGACY_HOOK_SECRET_ENV_PREFIX
    } else {
        return false;
    };
    name.len() > prefix.len()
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
    !host.contains('.')
}

pub fn configured_webhook_allowed_hosts() -> Vec<String> {
    let raw = std::env::var("WEBHOOK_ALLOWED_HOSTS")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("HOOK_ALLOWED_HOSTS").ok())
        .unwrap_or_default();
    raw.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn is_host_explicitly_allowed(host: &str, port: Option<u16>) -> bool {
    let normalized = host.trim().trim_end_matches('.');
    let allowed = configured_webhook_allowed_hosts();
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

pub fn is_host_name_explicitly_allowed(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    configured_webhook_allowed_hosts().iter().any(|entry| {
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

/// Validates an outbound Webhook HTTP URL. HTTPS is required unless
/// `WEBHOOK_ALLOW_INSECURE=true` (or legacy `HOOK_ALLOW_INSECURE=true`).
pub fn validate_webhook_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|_| "Webhook URL 无效".to_string())?;
    let allow_insecure = env_flag("WEBHOOK_ALLOW_INSECURE") || env_flag("HOOK_ALLOW_INSECURE");
    if parsed.scheme() != "https" && !(allow_insecure && parsed.scheme() == "http") {
        return Err("Webhook URL 必须使用 https://".to_string());
    }
    if !parsed.has_host() || parsed.username() != "" || parsed.password().is_some() {
        return Err("Webhook URL 不能包含凭据且必须有有效主机".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("Webhook URL 不能包含 fragment".to_string());
    }

    let host_str = parsed.host_str().unwrap_or("");
    let port = parsed.port();
    let allowed = configured_webhook_allowed_hosts();

    if !allowed.is_empty() {
        if !is_host_explicitly_allowed(host_str, port) {
            return Err(format!("Webhook 主机不在允许列表中: {host_str}"));
        }
        return Ok(parsed);
    }

    if !allow_insecure {
        if let Some(p) = port {
            if p != 443 {
                return Err(format!(
                    "Webhook 端口 {p} 不被默认允许；如需非 443 端口请配置 WEBHOOK_ALLOWED_HOSTS"
                ));
            }
        }
    }

    match parsed.host() {
        Some(Host::Ipv4(v4)) if is_non_global_v4(v4) => {
            return Err("Webhook 不能指向本机或私网 IPv4 地址".to_string());
        }
        Some(Host::Ipv6(v6)) if is_non_global_v6(v6) => {
            return Err("Webhook 不能指向本机或私网 IPv6 地址".to_string());
        }
        Some(Host::Domain(domain)) if is_local_or_internal_domain(domain) => {
            return Err("Webhook 不能指向本机或内网域名".to_string());
        }
        None => return Err("Webhook URL 缺少主机名".to_string()),
        _ => {}
    }

    Ok(parsed)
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

    #[test]
    fn enforces_webhook_secret_env_prefix() {
        assert!(valid_webhook_secret_env_name("RFORM_WEBHOOK_OPENAI_KEY"));
        assert!(valid_webhook_secret_env_name("RFORM_HOOK_LEGACY_KEY"));
        assert!(!valid_webhook_secret_env_name("RFORM_WEBHOOK_"));
        assert!(!valid_webhook_secret_env_name("DATABASE_URL"));
        assert!(!valid_webhook_secret_env_name("POSTGRES_PASSWORD"));
        assert!(!valid_webhook_secret_env_name("SMTP_PASSWORD"));
        assert!(!valid_webhook_secret_env_name("CAP_SECRET"));
    }

    #[test]
    fn blocks_ssrf_targets() {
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
                validate_webhook_url(bad).is_err(),
                "expected SSRF guard to block {bad}"
            );
        }
        assert!(validate_webhook_url("https://api.example.com/v1/chat/completions").is_ok());
    }

    #[test]
    fn status_definition_migrates_legacy_public_alias() {
        let parsed: StatusDefinition = serde_json::from_value(
            serde_json::json!({"key": "approved", "label": "已通过", "public": true}),
        )
        .unwrap();
        assert!(parsed.public_read);
        assert!(parsed.author_read);
        assert!(parsed.admin_read);
        assert!(parsed.webhook_read);
    }
}
