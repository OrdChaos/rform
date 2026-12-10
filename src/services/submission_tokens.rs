//! Short-lived, form/group-scoped admin submission credentials (`rform_sub_*`).
//!
//! Security properties:
//! - Distinct prefix (`rform_sub_`) from read-only PATs (`rform_pat_`).
//! - Strictly short TTL (60s..=86400s, default 3600s) — never permanent.
//! - Bound to a single `form_id` OR `group_id` (never global).
//! - Server stores ONLY the SHA-256 hash; plaintext returned once on creation.
//! - Revocable immediately; NEVER accepted by `/api/admin/*` management APIs.

use chrono::{Duration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{admins, form_groups, forms, submission_admin_tokens};
use crate::services::auth::{hash_token, random_hex};

pub const TOKEN_PREFIX: &str = "rform_sub_";
pub const SCOPE_ADMIN_SUBMIT: &str = "submissions:admin_submit";
pub const SCOPE_ADMIN_FIELDS: &str = "submissions:admin_fields";
pub const ALL_SCOPES: [&str; 2] = [SCOPE_ADMIN_SUBMIT, SCOPE_ADMIN_FIELDS];

pub const MIN_TTL_SECS: i64 = 60;
pub const MAX_TTL_SECS: i64 = 86_400; // 24 hours max
pub const DEFAULT_TTL_SECS: i64 = 3_600; // 1 hour default
pub const MAX_ACTIVE_PER_ADMIN: u64 = 50;
const LAST_USED_UPDATE_INTERVAL_SECS: i64 = 120;

#[derive(Debug, Clone)]
pub struct VerifiedSubmissionAdmin {
    pub token_id: String,
    pub admin_id: String,
    pub allow_admin_fields: bool,
}

#[derive(Debug)]
pub enum VerifyOutcome {
    Valid(VerifiedSubmissionAdmin),
    Expired,
    Invalid,
    ScopeMismatch,
}

#[derive(Debug)]
pub enum CreateError {
    Validation(String),
    NotFound(String),
    Internal(String),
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

pub fn has_scope(token: &submission_admin_tokens::Model, scope: &str) -> bool {
    scopes(&token.scopes).iter().any(|s| s == scope)
}

pub fn validate_scopes(requested: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for s in requested {
        let s = s.trim();
        if !ALL_SCOPES.contains(&s) {
            return Err(format!("不支持的提交凭证 scope: {s}"));
        }
        if !out.iter().any(|x: &String| x == s) {
            out.push(s.to_string());
        }
    }
    if out.is_empty() {
        out.push(SCOPE_ADMIN_SUBMIT.to_string());
    }
    if out.iter().any(|s| s == SCOPE_ADMIN_FIELDS) && !out.iter().any(|s| s == SCOPE_ADMIN_SUBMIT) {
        return Err("submissions:admin_fields 需要同时具备 submissions:admin_submit".to_string());
    }
    Ok(out)
}

pub fn validate_ttl(ttl_seconds: Option<i64>) -> Result<i64, String> {
    let ttl = ttl_seconds.unwrap_or(DEFAULT_TTL_SECS);
    if !(MIN_TTL_SECS..=MAX_TTL_SECS).contains(&ttl) {
        return Err(format!(
            "短期管理员凭证有效期必须在 {MIN_TTL_SECS} 秒到 {MAX_TTL_SECS} 秒（24小时）之间"
        ));
    }
    Ok(ttl)
}

pub async fn create(
    db: &DatabaseConnection,
    admin_id: &str,
    name: &str,
    form_id: Option<&str>,
    group_id: Option<&str>,
    requested_scopes: &[String],
    ttl_seconds: Option<i64>,
) -> Result<(submission_admin_tokens::Model, String), CreateError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(CreateError::Validation(
            "凭证名称必填、不超过 100 字符且不能包含控制字符".to_string(),
        ));
    }
    let form_id = form_id
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let group_id = group_id
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    match (&form_id, &group_id) {
        (Some(_), Some(_)) | (None, None) => {
            return Err(CreateError::Validation(
                "短期管理员凭证必须且只能绑定一个表单或一个表单组".to_string(),
            ));
        }
        _ => {}
    }

    if let Some(fid) = form_id.as_deref() {
        let exists = forms::Entity::find_by_id(fid.to_string())
            .count(db)
            .await
            .map_err(|e| CreateError::Internal(e.to_string()))?;
        if exists == 0 {
            return Err(CreateError::NotFound("绑定的表单不存在".to_string()));
        }
    }
    if let Some(gid) = group_id.as_deref() {
        let exists = form_groups::Entity::find_by_id(gid.to_string())
            .filter(form_groups::Column::DeletedAt.is_null())
            .count(db)
            .await
            .map_err(|e| CreateError::Internal(e.to_string()))?;
        if exists == 0 {
            return Err(CreateError::NotFound("绑定的表单组不存在".to_string()));
        }
    }

    let validated_scopes = validate_scopes(requested_scopes).map_err(CreateError::Validation)?;
    let ttl = validate_ttl(ttl_seconds).map_err(CreateError::Validation)?;

    let now = Utc::now();
    let active_count = submission_admin_tokens::Entity::find()
        .filter(submission_admin_tokens::Column::AdminId.eq(admin_id))
        .filter(submission_admin_tokens::Column::RevokedAt.is_null())
        .filter(submission_admin_tokens::Column::ExpiresAt.gt(now))
        .count(db)
        .await
        .map_err(|e| CreateError::Internal(e.to_string()))?;
    if active_count >= MAX_ACTIVE_PER_ADMIN {
        return Err(CreateError::Validation(format!(
            "最多同时保留 {MAX_ACTIVE_PER_ADMIN} 个有效短期提交凭证"
        )));
    }

    let raw = format!("{TOKEN_PREFIX}{}", random_hex(24));
    let expires_at = now + Duration::seconds(ttl);
    let model = submission_admin_tokens::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(admin_id.to_string()),
        name: Set(name.to_string()),
        token_hash: Set(hash_token(&raw)),
        scopes: Set(json!(validated_scopes)),
        form_id: Set(form_id),
        group_id: Set(group_id),
        expires_at: Set(expires_at),
        created_at: Set(now),
        last_used_at: Set(None),
        revoked_at: Set(None),
    };
    let created = submission_admin_tokens::Entity::insert(model)
        .exec_with_returning(db)
        .await
        .map_err(|e| CreateError::Internal(e.to_string()))?;
    Ok((created, raw))
}

pub async fn list(
    db: &DatabaseConnection,
    admin_id: &str,
) -> Result<Vec<submission_admin_tokens::Model>, String> {
    submission_admin_tokens::Entity::find()
        .filter(submission_admin_tokens::Column::AdminId.eq(admin_id))
        .order_by_desc(submission_admin_tokens::Column::CreatedAt)
        .limit(200)
        .all(db)
        .await
        .map_err(|e| e.to_string())
}

pub async fn revoke(db: &DatabaseConnection, admin_id: &str, id: &str) -> Result<bool, String> {
    let Some(token) = submission_admin_tokens::Entity::find_by_id(id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if token.admin_id != admin_id || token.revoked_at.is_some() {
        return Ok(false);
    }
    let mut active: submission_admin_tokens::ActiveModel = token.into();
    active.revoked_at = Set(Some(Utc::now()));
    active.update(db).await.map_err(|e| e.to_string())?;
    Ok(true)
}

/// Verifies a short-lived `rform_sub_*` credential against `target_form`.
pub async fn verify_for_form(
    db: &DatabaseConnection,
    raw_token: &str,
    target_form: &forms::Model,
) -> Result<VerifyOutcome, String> {
    let raw = raw_token.trim();
    if !raw.starts_with(TOKEN_PREFIX) || raw.len() > 256 {
        return Ok(VerifyOutcome::Invalid);
    }
    let hash = hash_token(raw);
    let Some((token, admin_opt)) = submission_admin_tokens::Entity::find()
        .filter(submission_admin_tokens::Column::TokenHash.eq(hash))
        .find_also_related(admins::Entity)
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(VerifyOutcome::Invalid);
    };
    if token.revoked_at.is_some() {
        return Ok(VerifyOutcome::Invalid);
    }
    let now = Utc::now();
    if token.expires_at <= now {
        return Ok(VerifyOutcome::Expired);
    }
    let Some(admin) = admin_opt else {
        return Ok(VerifyOutcome::Invalid);
    };
    if !has_scope(&token, SCOPE_ADMIN_SUBMIT) {
        return Ok(VerifyOutcome::ScopeMismatch);
    }
    let in_scope = if let Some(fid) = token.form_id.as_deref() {
        fid == target_form.id
    } else if let Some(gid) = token.group_id.as_deref() {
        target_form.group_id.as_deref() == Some(gid)
    } else {
        false
    };
    if !in_scope {
        return Ok(VerifyOutcome::ScopeMismatch);
    }

    let should_touch = token
        .last_used_at
        .map(|ts| (now - ts).num_seconds() >= LAST_USED_UPDATE_INTERVAL_SECS)
        .unwrap_or(true);
    if should_touch {
        let mut active: submission_admin_tokens::ActiveModel = token.clone().into();
        active.last_used_at = Set(Some(now));
        let _ = active.update(db).await;
    }

    Ok(VerifyOutcome::Valid(VerifiedSubmissionAdmin {
        token_id: token.id.clone(),
        admin_id: admin.id,
        allow_admin_fields: has_scope(&token, SCOPE_ADMIN_FIELDS),
    }))
}

pub fn public_json(token: &submission_admin_tokens::Model) -> Value {
    let expired = token.expires_at <= Utc::now();
    json!({
        "id": token.id,
        "name": token.name,
        "scopes": scopes(&token.scopes),
        "form_id": token.form_id,
        "group_id": token.group_id,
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
    fn ttl_is_strictly_short_lived() {
        assert!(validate_ttl(None).is_ok());
        assert!(validate_ttl(Some(60)).is_ok());
        assert!(validate_ttl(Some(86_400)).is_ok());
        assert!(validate_ttl(Some(59)).is_err());
        assert!(validate_ttl(Some(86_401)).is_err());
        assert!(validate_ttl(Some(0)).is_err());
        assert!(validate_ttl(Some(-1)).is_err());
    }

    #[test]
    fn scope_validation_enforces_dependency() {
        assert_eq!(
            validate_scopes(&[]).unwrap(),
            vec![SCOPE_ADMIN_SUBMIT.to_string()]
        );
        assert!(validate_scopes(&[SCOPE_ADMIN_FIELDS.to_string()]).is_err());
        assert!(validate_scopes(&["results:read".to_string()]).is_err());
        assert_eq!(
            validate_scopes(&[
                SCOPE_ADMIN_SUBMIT.to_string(),
                SCOPE_ADMIN_FIELDS.to_string(),
            ])
            .unwrap()
            .len(),
            2
        );
    }
}
