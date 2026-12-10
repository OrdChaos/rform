use std::sync::OnceLock;
use std::time::Duration;

use serde_json::json;

const MAX_CAP_RESPONSE_BYTES: usize = 16 * 1024;

fn http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())
    });
    match res {
        Ok(client) => Ok(client),
        Err(e) => Err(e.clone()),
    }
}

pub fn enabled() -> bool {
    env_bool("CAP_ENABLED", false)
}

/// Validates whether Cap has both a valid verify URL and non-empty secret configured.
/// Returns `None` when ready, or a human-readable diagnostic error string.
pub fn config_error() -> Option<String> {
    let raw_url = std::env::var("CAP_VERIFY_URL")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let Some(raw_url) = raw_url else {
        return Some("CAP_VERIFY_URL 未配置".to_string());
    };
    if let Err(err) = validate_verify_url(&raw_url) {
        return Some(err);
    }
    let has_secret = crate::services::secret::read_secret("CAP_SECRET")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if !has_secret {
        return Some("CAP_SECRET 未配置".to_string());
    }
    if sitekey().is_none() {
        return Some("无法从 CAP_SITEKEY 或 CAP_VERIFY_URL 解析 sitekey".to_string());
    }
    None
}

/// Derives the public Cap endpoint prefix (up to `/<sitekey>/`, without `/siteverify`
/// and without exposing `CAP_SECRET`).
pub fn public_endpoint() -> Option<String> {
    let raw = std::env::var("CAP_VERIFY_URL").ok()?;
    let mut parsed = validate_verify_url(raw.trim()).ok()?;
    let trimmed_path = parsed.path().trim_end_matches('/');
    let prefix = trimmed_path.strip_suffix("/siteverify")?;
    if prefix.is_empty() {
        return None;
    }
    parsed.set_path(&format!("{prefix}/"));
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

/// Derives the normalized origin (`scheme://host[:port]`) of the configured Cap
/// server for strictly scoped CSP `connect-src` allowlisting.
pub fn public_origin() -> Option<String> {
    let endpoint = public_endpoint()?;
    let parsed = url::Url::parse(&endpoint).ok()?;
    let host = parsed.host_str()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let origin = match parsed.port() {
        Some(port) => format!("{scheme}://{}:{port}", host.to_ascii_lowercase()),
        None => format!("{scheme}://{}", host.to_ascii_lowercase()),
    };
    if origin
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return None;
    }
    Some(origin)
}

/// Safely appends a validated Cap origin to a CSP header's `connect-src` directive.
pub fn append_csp_connect_src(csp: &str, origin: &str) -> String {
    let origin = origin.trim();
    if origin.is_empty()
        || origin
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
    {
        return csp.to_string();
    }
    let mut directives: Vec<String> = csp
        .split(';')
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(ToString::to_string)
        .collect();
    let mut updated = false;
    for dir in &mut directives {
        if dir
            .split_whitespace()
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("connect-src"))
        {
            if !dir.split_whitespace().skip(1).any(|tok| tok == origin) {
                dir.push(' ');
                dir.push_str(origin);
            }
            updated = true;
            break;
        }
    }
    if !updated {
        directives.push(format!("connect-src 'self' {origin}"));
    }
    directives.join("; ")
}

/// Builds the application Content-Security-Policy.
///
/// `nonce` is set only for the admin HTML document. It lets the Cap widget's
/// `srcdoc` instrumentation frame run its nonce-marked inline script while
/// keeping `script-src` free of `'unsafe-inline'`.
pub fn csp_policy(nonce: Option<&str>) -> String {
    let mut connect_src = "'self'".to_string();
    let mut frame_src = "'self'".to_string();
    if let Some(origin) = public_origin() {
        connect_src.push(' ');
        connect_src.push_str(&origin);
        frame_src.push(' ');
        frame_src.push_str(&origin);
    }

    let valid_nonce =
        nonce.filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_alphanumeric()));
    let script_nonce = valid_nonce
        .map(|value| format!(" 'nonce-{value}'"))
        .unwrap_or_default();
    let style_nonce = script_nonce.clone();

    format!(
        "default-src 'self'; connect-src {connect_src}; font-src 'self' data:; \
         img-src 'self' data:; object-src 'none'; \
         script-src 'self' 'wasm-unsafe-eval'{script_nonce}; \
         worker-src 'self' blob:; \
         style-src 'self' 'sha256-/LPaC0EvLjMDBG5fklnTrRLANUtULJJw4EpAfdyynYo='{style_nonce}; \
         form-action 'self'; frame-src {frame_src}; frame-ancestors 'none'; base-uri 'self'"
    )
}

pub fn sitekey() -> Option<String> {
    if let Ok(value) = std::env::var("CAP_SITEKEY") {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let raw = std::env::var("CAP_VERIFY_URL").ok()?;
    extract_sitekey_from_url(&raw)
}

fn extract_sitekey_from_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    // Standard Cap URLs look like `https://host[/prefix]/<sitekey>/siteverify`.
    if let Some(pos) = segments
        .iter()
        .rposition(|s| s.eq_ignore_ascii_case("siteverify"))
    {
        if pos > 0 {
            return Some(segments[pos - 1].to_string());
        }
    }
    None
}

fn validate_verify_url(raw: &str) -> Result<url::Url, String> {
    let parsed = url::Url::parse(raw.trim()).map_err(|e| format!("invalid CAP_VERIFY_URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("CAP_VERIFY_URL must not embed credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("CAP_VERIFY_URL must not contain query parameters or fragments".to_string());
    }
    let allow_insecure = env_bool("CAP_ALLOW_INSECURE", false);
    match parsed.scheme() {
        "https" if parsed.has_host() => Ok(parsed),
        "http" if allow_insecure && parsed.has_host() => Ok(parsed),
        "http" => Err(
            "CAP_VERIFY_URL must use https:// (set CAP_ALLOW_INSECURE=true only for local testing)"
                .to_string(),
        ),
        _ => Err("CAP_VERIFY_URL must use https://".to_string()),
    }
}

async fn read_limited_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .map(|len| len as usize > max_bytes)
        .unwrap_or(false)
    {
        return Err("response exceeded size limit".to_string());
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("could not read response chunk: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err("response body exceeded size limit".to_string());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapVerifyResult {
    Valid,
    Invalid,
    ServiceUnavailable(String),
}

pub async fn verify_detailed(token: &str) -> CapVerifyResult {
    if token.trim().is_empty() || token.len() > 4096 {
        return CapVerifyResult::Invalid;
    }
    let Some(raw_url) = std::env::var("CAP_VERIFY_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        tracing::error!("Cap verify called but CAP_VERIFY_URL is missing");
        return CapVerifyResult::ServiceUnavailable("CAP_VERIFY_URL 未配置".to_string());
    };
    let url = match validate_verify_url(&raw_url) {
        Ok(url) => url,
        Err(e) => {
            tracing::error!(error = %e, "invalid CAP_VERIFY_URL");
            return CapVerifyResult::ServiceUnavailable(e);
        }
    };
    let Some(secret) = crate::services::secret::read_secret("CAP_SECRET") else {
        tracing::error!("Cap verify called but CAP_SECRET is missing");
        return CapVerifyResult::ServiceUnavailable("CAP_SECRET 未配置".to_string());
    };

    let client = match http_client() {
        Ok(client) => client,
        Err(e) => {
            tracing::error!(error = %e, "could not build Cap HTTP client");
            return CapVerifyResult::ServiceUnavailable(e);
        }
    };

    let response = match client
        .post(url)
        .json(&json!({ "secret": secret, "response": token }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!(error = %e, "Cap siteverify request failed");
            return CapVerifyResult::ServiceUnavailable(format!("Cap 服务连接失败: {e}"));
        }
    };

    if response.status().is_server_error() {
        let status = response.status();
        tracing::warn!(status = %status, "Cap siteverify returned server error");
        return CapVerifyResult::ServiceUnavailable(format!("Cap 服务异常 ({status})"));
    }

    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "Cap siteverify rejected request");
        return CapVerifyResult::Invalid;
    }

    let bytes = match read_limited_body(response, MAX_CAP_RESPONSE_BYTES).await {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(error = %e, "Cap siteverify response failed size/read check");
            return CapVerifyResult::ServiceUnavailable(format!("Cap 响应异常: {e}"));
        }
    };

    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(value) => {
            if value.get("success").and_then(serde_json::Value::as_bool) == Some(true) {
                CapVerifyResult::Valid
            } else {
                CapVerifyResult::Invalid
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "Cap siteverify returned invalid JSON");
            CapVerifyResult::ServiceUnavailable("Cap 返回了无效的 JSON 响应".to_string())
        }
    }
}

pub async fn verify(token: &str) -> bool {
    matches!(verify_detailed(token).await, CapVerifyResult::Valid)
}

pub fn env_bool(name: &str, default: bool) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::{append_csp_connect_src, csp_policy, extract_sitekey_from_url};

    #[test]
    fn sitekey_extracted_from_standard_and_prefixed_urls() {
        assert_eq!(
            extract_sitekey_from_url("https://verify.example.com/abc123/siteverify").as_deref(),
            Some("abc123")
        );
        assert_eq!(
            extract_sitekey_from_url("https://verify.example.com/cap/v1/abc123/siteverify")
                .as_deref(),
            Some("abc123")
        );
        assert_eq!(
            extract_sitekey_from_url("https://verify.example.com/siteverify"),
            None
        );
    }

    #[test]
    fn csp_policy_allows_cap_frame_and_nonce_without_unsafe_inline() {
        let policy = csp_policy(Some("abc123"));
        assert!(policy.contains("frame-src 'self'"));
        assert!(policy.contains("'nonce-abc123'"));
        assert!(policy.contains("connect-src 'self'"));
        assert!(!policy.contains("'unsafe-inline'"));
        assert!(!csp_policy(Some("bad nonce")).contains("nonce-"));
    }

    #[test]
    fn append_csp_connect_src_updates_safely_and_blocks_injection() {
        let base = "default-src 'self'; connect-src 'self'; script-src 'self'";
        let updated = append_csp_connect_src(base, "https://cap.example.com");
        assert_eq!(
            updated,
            "default-src 'self'; connect-src 'self' https://cap.example.com; script-src 'self'"
        );
        // Idempotent when already present
        assert_eq!(
            append_csp_connect_src(&updated, "https://cap.example.com"),
            updated
        );
        // Rejects CSP directive injection attempts
        assert_eq!(
            append_csp_connect_src(base, "https://cap.example.com; script-src *"),
            base
        );
        // Appends new directive if connect-src was absent
        assert_eq!(
            append_csp_connect_src("default-src 'self'", "https://cap.example.com"),
            "default-src 'self'; connect-src 'self' https://cap.example.com"
        );
    }
}
