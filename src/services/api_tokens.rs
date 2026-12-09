use chrono::{Duration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, Set,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{admin_api_tokens, admins};
use crate::services::auth::{hash_token, random_hex};

pub const SCOPE_RESULTS_READ: &str = "results:read";
pub const SCOPE_RESULTS_ADMIN_FIELDS: &str = "results:admin_fields";
pub const ALL_SCOPES: [&str; 2] = [SCOPE_RESULTS_READ, SCOPE_RESULTS_ADMIN_FIELDS];
pub const MAX_ACTIVE_TOKENS_PER_ADMIN: u64 = 50;
const LAST_USED_UPDATE_INTERVAL_SECS: i64 = 300;

#[derive(Debug, Clone)]
pub struct AuthenticatedToken {
    pub token: admin_api_tokens::Model,
    pub admin: admins::Model,
}

pub fn scopes(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn has_scope(token: &admin_api_tokens::Model, scope: &str) -> bool {
    scopes(&token.scopes).iter().any(|s| s == scope)
}

pub fn validate_scopes(requested: &[String]) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    for scope in requested {
        if !ALL_SCOPES.contains(&scope.as_str()) {
            return Err(format!("不支持的 Token scope: {scope}"));
        }
        if !result.iter().any(|s: &String| s == scope) {
            result.push(scope.clone());
        }
    }
    if result.is_empty() {
        result.push(SCOPE_RESULTS_READ.to_string());
    }
    if result.iter().any(|s| s == SCOPE_RESULTS_ADMIN_FIELDS)
        && !result.iter().any(|s| s == SCOPE_RESULTS_READ)
    {
        return Err("results:admin_fields 需要同时具备 results:read".to_string());
    }
    Ok(result)
}

pub fn validate_expires_days(expires_days: Option<i64>) -> Result<Option<i64>, String> {
    match expires_days {
        None => Ok(None),
        Some(days) if (1..=3650).contains(&days) => Ok(Some(days)),
        Some(_) => Err("Token 有效期天数必须在 1 到 3650 之间（留空表示永不过期）".to_string()),
    }
}

use sea_orm::QuerySelect;

#[derive(Debug)]
pub enum CreateTokenError {
    Validation(String),
    Internal(String),
}

pub async fn create(
    db: &DatabaseConnection,
    admin_id: &str,
    name: &str,
    requested_scopes: &[String],
    expires_days: Option<i64>,
) -> Result<(admin_api_tokens::Model, String), CreateTokenError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(|c| c.is_control()) {
        return Err(CreateTokenError::Validation(
            "Token 名称必填、不能超过 100 字符且不能包含控制字符".to_string(),
        ));
    }
    let validated_days =
        validate_expires_days(expires_days).map_err(CreateTokenError::Validation)?;
    let scopes = validate_scopes(requested_scopes).map_err(CreateTokenError::Validation)?;

    let active_count = admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::AdminId.eq(admin_id))
        .filter(admin_api_tokens::Column::RevokedAt.is_null())
        .count(db)
        .await
        .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
    if active_count >= MAX_ACTIVE_TOKENS_PER_ADMIN {
        return Err(CreateTokenError::Validation(format!(
            "最多同时保留 {MAX_ACTIVE_TOKENS_PER_ADMIN} 个未吊销 Token，请先吊销不再使用的 Token"
        )));
    }

    let raw = format!("rform_pat_{}", random_hex(32));
    let now = Utc::now();
    let expires_at = validated_days.map(|days| now + Duration::days(days));
    let model = admin_api_tokens::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin_id.to_string()),
        name: Set(name.to_string()),
        token_hash: Set(hash_token(&raw)),
        scopes: Set(json!(scopes)),
        expires_at: Set(expires_at),
        created_at: Set(now),
        last_used_at: Set(None),
        revoked_at: Set(None),
    };
    let created = admin_api_tokens::Entity::insert(model)
        .exec_with_returning(db)
        .await
        .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
    Ok((created, raw))
}

pub async fn list(
    db: &DatabaseConnection,
    admin_id: &str,
) -> Result<Vec<admin_api_tokens::Model>, String> {
    admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::AdminId.eq(admin_id))
        .order_by_desc(admin_api_tokens::Column::CreatedAt)
        .limit(200)
        .all(db)
        .await
        .map_err(|e| e.to_string())
}

pub async fn revoke(db: &DatabaseConnection, admin_id: &str, id: &str) -> Result<bool, String> {
    let Some(token) = admin_api_tokens::Entity::find_by_id(id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if token.admin_id != admin_id || token.revoked_at.is_some() {
        return Ok(false);
    }
    let mut active: admin_api_tokens::ActiveModel = token.into();
    active.revoked_at = Set(Some(Utc::now()));
    active.update(db).await.map_err(|e| e.to_string())?;
    Ok(true)
}

pub async fn authenticate(
    db: &DatabaseConnection,
    raw_token: &str,
) -> Result<Option<AuthenticatedToken>, String> {
    let raw = raw_token.trim();
    if raw.is_empty() || raw.len() > 256 {
        return Ok(None);
    }
    let hash = hash_token(raw);
    let Some((token, admin_opt)) = admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::TokenHash.eq(hash))
        .filter(admin_api_tokens::Column::RevokedAt.is_null())
        .find_also_related(admins::Entity)
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let now = Utc::now();
    if let Some(expires_at) = token.expires_at {
        if expires_at <= now {
            return Ok(None);
        }
    }
    let Some(admin) = admin_opt else {
        return Ok(None);
    };

    // Throttle `last_used_at` writes to avoid write amplification / SQLite lock
    // contention on high-frequency read-only GET /results requests.
    let should_touch = token
        .last_used_at
        .map(|ts| (now - ts).num_seconds() >= LAST_USED_UPDATE_INTERVAL_SECS)
        .unwrap_or(true);
    if should_touch {
        let mut active: admin_api_tokens::ActiveModel = token.clone().into();
        active.last_used_at = Set(Some(now));
        let _ = active.update(db).await;
    }
    Ok(Some(AuthenticatedToken { token, admin }))
}

pub fn bearer(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .trim();
    let (scheme, rest) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn public_json(token: &admin_api_tokens::Model) -> Value {
    let expired = token.expires_at.map(|ts| ts <= Utc::now()).unwrap_or(false);
    json!({
        "id": token.id,
        "name": token.name,
        "scopes": scopes(&token.scopes),
        "created_at": token.created_at,
        "expires_at": token.expires_at,
        "last_used_at": token.last_used_at,
        "revoked": token.revoked_at.is_some(),
        "expired": expired,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expires_days_rejects_zero_and_negative() {
        assert!(validate_expires_days(None).is_ok());
        assert!(validate_expires_days(Some(1)).is_ok());
        assert!(validate_expires_days(Some(3650)).is_ok());
        assert!(validate_expires_days(Some(0)).is_err());
        assert!(validate_expires_days(Some(-5)).is_err());
        assert!(validate_expires_days(Some(3651)).is_err());
    }

    #[test]
    fn scopes_validation_enforces_dependency() {
        assert_eq!(
            validate_scopes(&[]).unwrap(),
            vec![SCOPE_RESULTS_READ.to_string()]
        );
        assert!(validate_scopes(&[SCOPE_RESULTS_ADMIN_FIELDS.to_string()]).is_err());
        assert!(validate_scopes(&["unknown".to_string()]).is_err());
        assert_eq!(
            validate_scopes(&[
                SCOPE_RESULTS_READ.to_string(),
                SCOPE_RESULTS_ADMIN_FIELDS.to_string()
            ])
            .unwrap()
            .len(),
            2
        );
    }
}
