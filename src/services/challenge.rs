use async_trait::async_trait;
use serde_json::{json, Value};

use crate::services::cap;
use crate::services::settings::FormSettings;

/// A pre-submission challenge provider. Cap is the first adapter; the public
/// submission pipeline only depends on this interface.
#[async_trait]
pub trait ChallengeProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn available(&self) -> bool;
    fn public_config(&self) -> Value;
    async fn verify(&self, token: &str) -> bool;
}

struct CapProvider;

#[async_trait]
impl ChallengeProvider for CapProvider {
    fn id(&self) -> &'static str {
        "cap"
    }

    fn available(&self) -> bool {
        cap::enabled()
    }

    fn public_config(&self) -> Value {
        json!({
            "provider": "cap",
            "available": self.available(),
            "sitekey": cap::sitekey(),
            "endpoint": cap::public_endpoint(),
        })
    }

    async fn verify(&self, token: &str) -> bool {
        cap::verify(token).await
    }
}

/// Resolves the provider selected for a form. Legacy forms only have
/// `cap_enabled=true`; `FormSettings::challenge_provider_id` maps that to Cap.
pub fn provider_for(
    settings: &FormSettings,
) -> Result<Option<&'static dyn ChallengeProvider>, String> {
    static CAP: CapProvider = CapProvider;
    match settings.challenge_provider_id() {
        "" => Ok(None),
        "cap" => Ok(Some(&CAP)),
        other => Err(format!("未知的挑战验证 provider: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_provider_by_default() {
        let settings = FormSettings::default();
        assert!(provider_for(&settings).unwrap().is_none());
    }

    #[test]
    fn legacy_cap_flag_selects_cap() {
        let settings = FormSettings {
            cap_enabled: true,
            ..FormSettings::default()
        };
        assert_eq!(provider_for(&settings).unwrap().unwrap().id(), "cap");
    }

    #[test]
    fn unknown_provider_fails_closed() {
        let settings = FormSettings {
            challenge_provider: "unknown".to_string(),
            ..FormSettings::default()
        };
        assert!(provider_for(&settings).is_err());
    }
}
