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

pub async fn verify(token: &str) -> bool {
    if token.trim().is_empty() || token.len() > 4096 {
        return false;
    }
    let Some(raw_url) = std::env::var("CAP_VERIFY_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        tracing::error!("CAP_ENABLED is true but CAP_VERIFY_URL is missing");
        return false;
    };
    let url = match validate_verify_url(&raw_url) {
        Ok(url) => url,
        Err(e) => {
            tracing::error!(error = %e, "invalid CAP_VERIFY_URL");
            return false;
        }
    };
    let Some(secret) = std::env::var("CAP_SECRET")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        tracing::error!("CAP_ENABLED is true but CAP_SECRET is missing");
        return false;
    };

    let client = match http_client() {
        Ok(client) => client,
        Err(e) => {
            tracing::error!(error = %e, "could not build Cap HTTP client");
            return false;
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
            return false;
        }
    };

    if !response.status().is_success() {
        tracing::warn!(status = %response.status(), "Cap siteverify rejected request");
        return false;
    }

    let bytes = match read_limited_body(response, MAX_CAP_RESPONSE_BYTES).await {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(error = %e, "Cap siteverify response failed size/read check");
            return false;
        }
    };

    match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(value) => value.get("success").and_then(serde_json::Value::as_bool) == Some(true),
        Err(e) => {
            tracing::warn!(error = %e, "Cap siteverify returned invalid JSON");
            false
        }
    }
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
    use super::extract_sitekey_from_url;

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
}
