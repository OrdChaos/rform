use std::time::Duration;

use serde_json::json;

pub fn enabled() -> bool {
    env_bool("CAP_ENABLED", false)
}

pub async fn verify(token: &str) -> bool {
    if token.trim().is_empty() {
        return false;
    }
    let Some(url) = std::env::var("CAP_VERIFY_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        tracing::error!("CAP_ENABLED is true but CAP_VERIFY_URL is missing");
        return false;
    };
    let Some(secret) = std::env::var("CAP_SECRET")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        tracing::error!("CAP_ENABLED is true but CAP_SECRET is missing");
        return false;
    };

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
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

    match response.json::<serde_json::Value>().await {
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
