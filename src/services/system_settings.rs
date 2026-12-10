//! Persistent runtime security settings with emergency environment recovery.
//!
//! Specifically manages `admin_login_cap_enabled`:
//! - If `ADMIN_LOGIN_CAP_ENABLED` env var is explicitly set to false/0/no/off,
//!   it ALWAYS forces Cap login protection off (guaranteed recovery escape hatch).
//! - Otherwise, checks `system_settings["admin_login_cap_enabled"]` in DB.
//! - If absent in DB, falls back to `ADMIN_LOGIN_CAP_ENABLED` env var (default false).

use chrono::Utc;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};
use serde_json::{json, Value};

use crate::models::system_settings;
use crate::services::cap;

pub const KEY_ADMIN_LOGIN_CAP_ENABLED: &str = "admin_login_cap_enabled";

#[derive(Debug, Clone)]
pub struct AdminLoginCapStatus {
    pub enabled: bool,
    pub db_value: Option<bool>,
    pub env_override: &'static str, // "forced_disabled" | "env_default_enabled" | "none"
    pub cap_configured: bool,
    pub sitekey: Option<String>,
    pub cap_endpoint: Option<String>,
    pub config_error: Option<String>,
}

fn parse_env_tri_state(name: &str) -> Option<bool> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

pub async fn get_admin_login_cap_status(db: &DatabaseConnection) -> AdminLoginCapStatus {
    let env_state = parse_env_tri_state("ADMIN_LOGIN_CAP_ENABLED");
    let db_val = system_settings::Entity::find_by_id(KEY_ADMIN_LOGIN_CAP_ENABLED.to_string())
        .one(db)
        .await
        .ok()
        .flatten()
        .and_then(|row| row.value.as_bool());

    let (enabled, env_override) = match env_state {
        Some(false) => (false, "forced_disabled"),
        Some(true) => (db_val.unwrap_or(true), "env_default_enabled"),
        None => (db_val.unwrap_or(false), "none"),
    };

    let config_error = cap::config_error();
    let cap_configured = config_error.is_none();

    AdminLoginCapStatus {
        enabled,
        db_value: db_val,
        env_override,
        cap_configured,
        sitekey: cap::sitekey(),
        cap_endpoint: cap::public_endpoint(),
        config_error,
    }
}

pub async fn set_admin_login_cap_enabled(
    db: &DatabaseConnection,
    enabled: bool,
) -> Result<(), String> {
    if enabled {
        if let Some(err) = cap::config_error() {
            return Err(format!("无法启用管理员登录 Cap：{err}"));
        }
    }
    let now = Utc::now();
    if let Some(existing) =
        system_settings::Entity::find_by_id(KEY_ADMIN_LOGIN_CAP_ENABLED.to_string())
            .one(db)
            .await
            .map_err(|e| e.to_string())?
    {
        let mut active: system_settings::ActiveModel = existing.into();
        active.value = Set(Value::Bool(enabled));
        active.updated_at = Set(now);
        active.update(db).await.map_err(|e| e.to_string())?;
    } else {
        system_settings::Entity::insert(system_settings::ActiveModel {
            key: Set(KEY_ADMIN_LOGIN_CAP_ENABLED.to_string()),
            value: Set(Value::Bool(enabled)),
            updated_at: Set(now),
        })
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl AdminLoginCapStatus {
    pub fn to_admin_json(&self) -> Value {
        json!({
            "admin_login_cap_enabled": self.enabled,
            "db_value": self.db_value,
            "env_override": self.env_override,
            "cap_configured": self.cap_configured,
            "cap_sitekey": self.sitekey,
            "cap_endpoint": self.cap_endpoint,
            "config_error": self.config_error,
        })
    }

    pub fn to_public_login_config_json(&self) -> Value {
        json!({
            "ok": true,
            "cap_enabled": self.enabled,
            "cap_available": self.cap_configured,
            "sitekey": if self.enabled { self.sitekey.clone() } else { None },
            "cap_endpoint": if self.enabled { self.cap_endpoint.clone() } else { None },
            "config_error": if self.enabled && !self.cap_configured {
                Some("管理员登录验证码配置异常，请联系运维检查 Cap 配置".to_string())
            } else {
                None
            },
        })
    }
}
