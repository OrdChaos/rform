use chrono::{Duration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{admin_api_tokens, admins};
use crate::services::auth::{hash_token, random_hex};

pub const SCOPE_RESULTS_READ: &str = "results:read";
pub const SCOPE_RESULTS_ADMIN_FIELDS: &str = "results:admin_fields";
pub const ALL_SCOPES: [&str; 2] = [SCOPE_RESULTS_READ, SCOPE_RESULTS_ADMIN_FIELDS];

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

pub async fn create(
    db: &DatabaseConnection,
    admin_id: &str,
    name: &str,
    requested_scopes: &[String],
    expires_days: Option<i64>,
) -> Result<(admin_api_tokens::Model, String), String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err("Token 名称必填且不能超过 100 字符".to_string());
    }
    let scopes = validate_scopes(requested_scopes)?;
    let raw = format!("rform_pat_{}", random_hex(32));
    let now = Utc::now();
    let expires_at = expires_days
        .filter(|days| *days > 0)
        .map(|days| now + Duration::days(days.min(3650)));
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
        .map_err(|e| e.to_string())?;
    Ok((created, raw))
}

pub async fn list(
    db: &DatabaseConnection,
    admin_id: &str,
) -> Result<Vec<admin_api_tokens::Model>, String> {
    admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::AdminId.eq(admin_id))
        .order_by_desc(admin_api_tokens::Column::CreatedAt)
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
    let Some(token) = admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::TokenHash.eq(hash))
        .filter(admin_api_tokens::Column::RevokedAt.is_null())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if let Some(expires_at) = token.expires_at {
        if expires_at <= Utc::now() {
            return Ok(None);
        }
    }
    let Some(admin) = admins::Entity::find_by_id(token.admin_id.clone())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let mut active: admin_api_tokens::ActiveModel = token.clone().into();
    active.last_used_at = Set(Some(Utc::now()));
    let _ = active.update(db).await;
    Ok(Some(AuthenticatedToken { token, admin }))
}

pub fn bearer(headers: &axum::http::HeaderMap) -> Option<String> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .trim();
    let raw = value.strip_prefix("Bearer ")?;
    Some(raw.trim().to_string())
}

pub fn public_json(token: &admin_api_tokens::Model) -> Value {
    json!({
        "id": token.id,
        "name": token.name,
        "scopes": scopes(&token.scopes),
        "created_at": token.created_at,
        "expires_at": token.expires_at,
        "last_used_at": token.last_used_at,
        "revoked": token.revoked_at.is_some(),
    })
}
