//! Unified admin API credentials (`admin_api_tokens`).
//!
//! Covers both read-only PATs and scoped short-lived read/write credentials
//! (whether manually issued in `/admin` or obtained via `POST /api/auth/token`).
//!
//! Security properties:
//! - Server stores ONLY the SHA-256 hash; plaintext returned once on creation.
//! - Any token carrying write scopes (`submissions:*`) or issued via public
//!   login (`origin == "login"`) MUST be bound to a single `form_id` XOR
//!   `group_id` and MUST have a short TTL (`60s..=86400s`).
//! - Read-only manual PATs may be global or scoped to a single form/group,
//!   and may be long-lived or non-expiring.
//! - Public Bearer tokens are NEVER accepted by `/api/admin/*` management APIs
//!   (which require same-origin HttpOnly Cookie + CSRF).

use chrono::{Duration, Utc};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{admin_api_tokens, admins, form_groups, forms};
use crate::services::auth::{hash_token, random_hex};

pub const MANUAL_TOKEN_PREFIX: &str = "rform_pat_";
pub const LOGIN_TOKEN_PREFIX: &str = "rform_tok_";

pub const ORIGIN_MANUAL: &str = "manual";
pub const ORIGIN_LOGIN: &str = "login";

pub const SCOPE_RESULTS_READ: &str = "results:read";
pub const SCOPE_RESULTS_ADMIN_FIELDS: &str = "results:admin_fields";
pub const SCOPE_SUBMISSIONS_ADMIN_SUBMIT: &str = "submissions:admin_submit";
pub const SCOPE_SUBMISSIONS_ADMIN_FIELDS: &str = "submissions:admin_fields";

pub const ADMIN_SCOPE_FORMS_READ: &str = "admin:forms:read";
pub const ADMIN_SCOPE_FORMS_WRITE: &str = "admin:forms:write";
pub const ADMIN_SCOPE_GROUPS_READ: &str = "admin:groups:read";
pub const ADMIN_SCOPE_GROUPS_WRITE: &str = "admin:groups:write";
pub const ADMIN_SCOPE_SUBMISSIONS_READ: &str = "admin:submissions:read";
pub const ADMIN_SCOPE_SUBMISSIONS_WRITE: &str = "admin:submissions:write";
pub const ADMIN_SCOPE_WEBHOOKS_READ: &str = "admin:webhooks:read";
pub const ADMIN_SCOPE_WEBHOOKS_WRITE: &str = "admin:webhooks:write";
pub const ADMIN_SCOPE_OUTBOX_READ: &str = "admin:outbox:read";
pub const ADMIN_SCOPE_OUTBOX_WRITE: &str = "admin:outbox:write";
pub const ADMIN_SCOPE_AUDIT_READ: &str = "admin:audit:read";
pub const ADMIN_SCOPE_SETTINGS_READ: &str = "admin:settings:read";

pub const PUBLIC_SCOPES: [&str; 4] = [
    SCOPE_RESULTS_READ,
    SCOPE_RESULTS_ADMIN_FIELDS,
    SCOPE_SUBMISSIONS_ADMIN_SUBMIT,
    SCOPE_SUBMISSIONS_ADMIN_FIELDS,
];

pub const ADMIN_SCOPES: [&str; 12] = [
    ADMIN_SCOPE_FORMS_READ,
    ADMIN_SCOPE_FORMS_WRITE,
    ADMIN_SCOPE_GROUPS_READ,
    ADMIN_SCOPE_GROUPS_WRITE,
    ADMIN_SCOPE_SUBMISSIONS_READ,
    ADMIN_SCOPE_SUBMISSIONS_WRITE,
    ADMIN_SCOPE_WEBHOOKS_READ,
    ADMIN_SCOPE_WEBHOOKS_WRITE,
    ADMIN_SCOPE_OUTBOX_READ,
    ADMIN_SCOPE_OUTBOX_WRITE,
    ADMIN_SCOPE_AUDIT_READ,
    ADMIN_SCOPE_SETTINGS_READ,
];

pub const ALL_SCOPES: [&str; 16] = [
    SCOPE_RESULTS_READ,
    SCOPE_RESULTS_ADMIN_FIELDS,
    SCOPE_SUBMISSIONS_ADMIN_SUBMIT,
    SCOPE_SUBMISSIONS_ADMIN_FIELDS,
    ADMIN_SCOPE_FORMS_READ,
    ADMIN_SCOPE_FORMS_WRITE,
    ADMIN_SCOPE_GROUPS_READ,
    ADMIN_SCOPE_GROUPS_WRITE,
    ADMIN_SCOPE_SUBMISSIONS_READ,
    ADMIN_SCOPE_SUBMISSIONS_WRITE,
    ADMIN_SCOPE_WEBHOOKS_READ,
    ADMIN_SCOPE_WEBHOOKS_WRITE,
    ADMIN_SCOPE_OUTBOX_READ,
    ADMIN_SCOPE_OUTBOX_WRITE,
    ADMIN_SCOPE_AUDIT_READ,
    ADMIN_SCOPE_SETTINGS_READ,
];

pub const PUBLIC_LOGIN_DEFAULT_SCOPES: [&str; 4] = PUBLIC_SCOPES;

pub const ADMIN_PAIRS: [(&str, &str); 5] = [
    (ADMIN_SCOPE_FORMS_WRITE, ADMIN_SCOPE_FORMS_READ),
    (ADMIN_SCOPE_GROUPS_WRITE, ADMIN_SCOPE_GROUPS_READ),
    (ADMIN_SCOPE_SUBMISSIONS_WRITE, ADMIN_SCOPE_SUBMISSIONS_READ),
    (ADMIN_SCOPE_WEBHOOKS_WRITE, ADMIN_SCOPE_WEBHOOKS_READ),
    (ADMIN_SCOPE_OUTBOX_WRITE, ADMIN_SCOPE_OUTBOX_READ),
];

pub const WRITE_MIN_TTL_SECS: i64 = 60;
pub const WRITE_MAX_TTL_SECS: i64 = 86_400; // 24 hours max for public write/login tokens
pub const MANUAL_WRITE_DEFAULT_TTL_SECS: i64 = 3_600; // 1 hour default for manual public write tokens
pub const LOGIN_DEFAULT_TTL_SECS: i64 = 86_400; // 24 hours default for public login tokens
pub const ADMIN_WRITE_MAX_DAYS: i64 = 365; // 1 year max for finite admin:*:write tokens; explicit permanent is allowed

pub const MAX_ACTIVE_MANUAL_TOKENS_PER_ADMIN: u64 = 50;
pub const MAX_ACTIVE_LOGIN_TOKENS_PER_ADMIN: usize = 25;
const LAST_USED_UPDATE_INTERVAL_SECS: i64 = 120;

#[derive(Debug, Clone)]
pub struct VerifiedToken {
    pub token: admin_api_tokens::Model,
    pub admin: admins::Model,
}

#[derive(Debug)]
pub enum VerifyOutcome {
    Valid(Box<VerifiedToken>),
    Expired,
    ScopeMismatch,
    Invalid,
}

#[derive(Debug)]
pub enum CreateTokenError {
    Validation(String),
    NotFound(String),
    Internal(String),
}

pub struct CreateTokenInput<'a> {
    pub admin_id: &'a str,
    pub name: &'a str,
    pub requested_scopes: &'a [String],
    pub form_id: Option<&'a str>,
    pub group_id: Option<&'a str>,
    pub expires_days: Option<i64>,
    pub ttl_seconds: Option<i64>,
    pub origin: &'a str,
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

pub fn is_admin_scope(scope: &str) -> bool {
    ADMIN_SCOPES.contains(&scope)
}

pub fn is_admin_write_scope(scope: &str) -> bool {
    ADMIN_PAIRS.iter().any(|(write, _)| *write == scope)
}

pub fn is_write_scope(scope: &str) -> bool {
    matches!(
        scope,
        SCOPE_SUBMISSIONS_ADMIN_SUBMIT | SCOPE_SUBMISSIONS_ADMIN_FIELDS
    ) || is_admin_write_scope(scope)
}

pub fn has_any_write_scope(list: &[String]) -> bool {
    list.iter().any(|s| is_write_scope(s))
}

pub fn has_any_admin_scope(list: &[String]) -> bool {
    list.iter().any(|s| is_admin_scope(s))
}

pub fn has_any_admin_write_scope(list: &[String]) -> bool {
    list.iter().any(|s| is_admin_write_scope(s))
}

pub fn has_any_public_scope(list: &[String]) -> bool {
    list.iter().any(|s| PUBLIC_SCOPES.contains(&s.as_str()))
}

pub fn validate_scopes(requested: &[String]) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    for raw in requested {
        let scope = raw.trim();
        if !ALL_SCOPES.contains(&scope) {
            return Err(format!("不支持的 Token scope: {scope}"));
        }
        if !result.iter().any(|s: &String| s == scope) {
            result.push(scope.to_string());
        }
    }
    if result.is_empty() {
        result.push(SCOPE_RESULTS_READ.to_string());
    }

    let admin_scopes = result.iter().filter(|s| is_admin_scope(s)).count();
    if admin_scopes > 0 && admin_scopes != result.len() {
        return Err("管理员权限与公开 API 权限不能混在同一把 Token 中".to_string());
    }

    for (write, read) in ADMIN_PAIRS {
        if result.iter().any(|s| s == write) && !result.iter().any(|s| s == read) {
            return Err(format!("{write} 需要同时具备 {read}"));
        }
    }
    if result.iter().any(|s| s == SCOPE_RESULTS_ADMIN_FIELDS)
        && !result.iter().any(|s| s == SCOPE_RESULTS_READ)
    {
        return Err("results:admin_fields 需要同时具备 results:read".to_string());
    }
    if result.iter().any(|s| s == SCOPE_SUBMISSIONS_ADMIN_FIELDS)
        && !result.iter().any(|s| s == SCOPE_SUBMISSIONS_ADMIN_SUBMIT)
    {
        return Err("submissions:admin_fields 需要同时具备 submissions:admin_submit".to_string());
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

pub fn validate_short_ttl_seconds(ttl_seconds: i64) -> Result<i64, String> {
    if !(WRITE_MIN_TTL_SECS..=WRITE_MAX_TTL_SECS).contains(&ttl_seconds) {
        return Err(format!(
            "含写入权限或外部登录签发的凭证有效期必须在 {WRITE_MIN_TTL_SECS} 秒到 {WRITE_MAX_TTL_SECS} 秒（24 小时）之间"
        ));
    }
    Ok(ttl_seconds)
}

pub fn resolve_expiration(
    require_short_lived: bool,
    require_admin_write_expiry: bool,
    origin: &str,
    expires_days: Option<i64>,
    ttl_seconds: Option<i64>,
) -> Result<Option<Duration>, String> {
    if expires_days.is_some() && ttl_seconds.is_some() {
        return Err("不能同时指定 expires_days 和 ttl_seconds".to_string());
    }
    if require_short_lived {
        let secs = if let Some(ttl) = ttl_seconds {
            validate_short_ttl_seconds(ttl)?
        } else if let Some(days) = expires_days {
            if days == 1 {
                WRITE_MAX_TTL_SECS
            } else {
                return Err(
                    "含公开写入权限或外部登录签发的凭证最长有效期为 24 小时（86400 秒）"
                        .to_string(),
                );
            }
        } else if origin == ORIGIN_LOGIN {
            LOGIN_DEFAULT_TTL_SECS
        } else {
            MANUAL_WRITE_DEFAULT_TTL_SECS
        };
        return Ok(Some(Duration::seconds(secs)));
    }

    if require_admin_write_expiry {
        let max_admin_write_secs = ADMIN_WRITE_MAX_DAYS * 86_400;
        if let Some(ttl) = ttl_seconds {
            if !(WRITE_MIN_TTL_SECS..=max_admin_write_secs).contains(&ttl) {
                return Err(format!(
                    "含管理员写入权限的凭证有效期必须在 {WRITE_MIN_TTL_SECS} 秒至 {ADMIN_WRITE_MAX_DAYS} 天之间"
                ));
            }
            return Ok(Some(Duration::seconds(ttl)));
        }
        if let Some(days) = expires_days {
            if !(1..=ADMIN_WRITE_MAX_DAYS).contains(&days) {
                return Err(format!(
                    "含管理员写入权限的凭证有效期天数必须在 1 到 {ADMIN_WRITE_MAX_DAYS} 天之间"
                ));
            }
            return Ok(Some(Duration::days(days)));
        }
        // No expires_days/ttl_seconds means an explicit permanent admin token.
        return Ok(None);
    }

    if let Some(ttl) = ttl_seconds {
        let max_read_ttl = 3650 * 86_400;
        if !(WRITE_MIN_TTL_SECS..=max_read_ttl).contains(&ttl) {
            return Err("Token 有效期秒数超出允许范围（60 秒至 3650 天）".to_string());
        }
        return Ok(Some(Duration::seconds(ttl)));
    }
    Ok(validate_expires_days(expires_days)?.map(Duration::days))
}

pub fn matches_form(token: &admin_api_tokens::Model, form: &forms::Model) -> bool {
    if let Some(fid) = token.form_id.as_deref() {
        fid == form.id
    } else if let Some(gid) = token.group_id.as_deref() {
        form.group_id.as_deref() == Some(gid)
    } else {
        true
    }
}

pub async fn create(
    db: &DatabaseConnection,
    input: CreateTokenInput<'_>,
) -> Result<(admin_api_tokens::Model, String), CreateTokenError> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(CreateTokenError::Validation(
            "Token 名称必填、不能超过 100 字符且不能包含控制字符".to_string(),
        ));
    }

    let origin = if input.origin == ORIGIN_LOGIN {
        ORIGIN_LOGIN
    } else {
        ORIGIN_MANUAL
    };

    let validated_scopes =
        validate_scopes(input.requested_scopes).map_err(CreateTokenError::Validation)?;
    let has_admin = has_any_admin_scope(&validated_scopes);
    if has_admin && origin == ORIGIN_LOGIN {
        return Err(CreateTokenError::Validation(
            "管理员权限只能由后台手动签发".to_string(),
        ));
    }
    let require_scoped_short_lived =
        !has_admin && (has_any_write_scope(&validated_scopes) || origin == ORIGIN_LOGIN);
    let require_admin_write_expiry = has_any_admin_write_scope(&validated_scopes);

    let form_id = input
        .form_id
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let group_id = input
        .group_id
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);

    if has_admin && (form_id.is_some() || group_id.is_some()) {
        return Err(CreateTokenError::Validation(
            "管理员权限 Token 不能绑定单个表单或表单组".to_string(),
        ));
    }
    if form_id.is_some() && group_id.is_some() {
        return Err(CreateTokenError::Validation(
            "凭证不能同时绑定表单和表单组，请二选一".to_string(),
        ));
    }
    if require_scoped_short_lived && form_id.is_none() && group_id.is_none() {
        return Err(CreateTokenError::Validation(
            "含写入权限或外部登录签发的凭证必须绑定一个表单或一个表单组".to_string(),
        ));
    }

    let duration = resolve_expiration(
        require_scoped_short_lived,
        require_admin_write_expiry,
        origin,
        input.expires_days,
        input.ttl_seconds,
    )
    .map_err(CreateTokenError::Validation)?;

    if let Some(fid) = form_id.as_deref() {
        let exists = forms::Entity::find_by_id(fid.to_string())
            .count(db)
            .await
            .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
        if exists == 0 {
            return Err(CreateTokenError::NotFound("绑定的表单不存在".to_string()));
        }
    }
    if let Some(gid) = group_id.as_deref() {
        let exists = form_groups::Entity::find_by_id(gid.to_string())
            .filter(form_groups::Column::DeletedAt.is_null())
            .count(db)
            .await
            .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
        if exists == 0 {
            return Err(CreateTokenError::NotFound("绑定的表单组不存在".to_string()));
        }
    }

    let now = Utc::now();
    let active_filter = Condition::all()
        .add(admin_api_tokens::Column::AdminId.eq(input.admin_id))
        .add(admin_api_tokens::Column::Origin.eq(origin))
        .add(admin_api_tokens::Column::RevokedAt.is_null())
        .add(
            Condition::any()
                .add(admin_api_tokens::Column::ExpiresAt.is_null())
                .add(admin_api_tokens::Column::ExpiresAt.gt(now)),
        );

    if origin == ORIGIN_LOGIN {
        // Bound concurrent public login tokens per admin by automatically
        // revoking the oldest active login tokens when exceeding the cap.
        let active_login_ids: Vec<String> = admin_api_tokens::Entity::find()
            .select_only()
            .column(admin_api_tokens::Column::Id)
            .filter(active_filter)
            .order_by_asc(admin_api_tokens::Column::CreatedAt)
            .into_tuple::<String>()
            .all(db)
            .await
            .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
        if active_login_ids.len() >= MAX_ACTIVE_LOGIN_TOKENS_PER_ADMIN {
            let overflow = active_login_ids.len() - MAX_ACTIVE_LOGIN_TOKENS_PER_ADMIN + 1;
            let to_revoke: Vec<String> = active_login_ids.into_iter().take(overflow).collect();
            let _ = admin_api_tokens::Entity::update_many()
                .col_expr(admin_api_tokens::Column::RevokedAt, Expr::value(Some(now)))
                .filter(admin_api_tokens::Column::Id.is_in(to_revoke))
                .exec(db)
                .await;
        }
    } else {
        let active_count = admin_api_tokens::Entity::find()
            .filter(active_filter)
            .count(db)
            .await
            .map_err(|e| CreateTokenError::Internal(e.to_string()))?;
        if active_count >= MAX_ACTIVE_MANUAL_TOKENS_PER_ADMIN {
            return Err(CreateTokenError::Validation(format!(
                "最多同时保留 {MAX_ACTIVE_MANUAL_TOKENS_PER_ADMIN} 个有效手动 API 凭证，请先吊销不再使用的凭证"
            )));
        }
    }

    let prefix = if origin == ORIGIN_LOGIN {
        LOGIN_TOKEN_PREFIX
    } else {
        MANUAL_TOKEN_PREFIX
    };
    let raw = format!("{prefix}{}", random_hex(32));
    let expires_at = duration.map(|d| now + d);
    let model = admin_api_tokens::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(input.admin_id.to_string()),
        name: Set(name.to_string()),
        token_hash: Set(hash_token(&raw)),
        scopes: Set(json!(validated_scopes)),
        form_id: Set(form_id),
        group_id: Set(group_id),
        origin: Set(origin.to_string()),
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

/// Revokes a single public-login token (`origin == "login"`) presented via
/// Bearer header (self-logout). Manual PATs and admin-scope tokens cannot be
/// revoked through this endpoint.
/// Returns `Ok(Some((token_id, admin_id)))` when an active login token was revoked.
pub async fn revoke_by_raw(
    db: &DatabaseConnection,
    raw_token: &str,
) -> Result<Option<(String, String)>, String> {
    let raw = raw_token.trim();
    if raw.is_empty() || raw.len() > 256 || raw.chars().any(char::is_control) {
        return Ok(None);
    }
    let hash = hash_token(raw);
    let Some(token) = admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::TokenHash.eq(hash))
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if token.revoked_at.is_some() || token.origin != ORIGIN_LOGIN {
        return Ok(None);
    }
    let token_id = token.id.clone();
    let admin_id = token.admin_id.clone();
    let mut active: admin_api_tokens::ActiveModel = token.into();
    active.revoked_at = Set(Some(Utc::now()));
    active.update(db).await.map_err(|e| e.to_string())?;
    Ok(Some((token_id, admin_id)))
}

/// Revokes all active tokens issued via public login (`origin == "login"`) for
/// `admin_id`. Called on password change and `logout-all`.
pub async fn revoke_login_tokens(db: &DatabaseConnection, admin_id: &str) -> Result<u64, String> {
    let now = Utc::now();
    let res = admin_api_tokens::Entity::update_many()
        .col_expr(admin_api_tokens::Column::RevokedAt, Expr::value(Some(now)))
        .filter(admin_api_tokens::Column::AdminId.eq(admin_id))
        .filter(admin_api_tokens::Column::Origin.eq(ORIGIN_LOGIN))
        .filter(admin_api_tokens::Column::RevokedAt.is_null())
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.rows_affected)
}

/// Verifies any unified admin API token without checking form scope.
pub async fn verify_token(
    db: &DatabaseConnection,
    raw_token: &str,
) -> Result<VerifyOutcome, String> {
    let raw = raw_token.trim();
    if raw.is_empty() || raw.len() > 256 || raw.chars().any(char::is_control) {
        return Ok(VerifyOutcome::Invalid);
    }
    let hash = hash_token(raw);
    let Some((token, admin_opt)) = admin_api_tokens::Entity::find()
        .filter(admin_api_tokens::Column::TokenHash.eq(hash))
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
    if let Some(expires_at) = token.expires_at {
        if expires_at <= now {
            return Ok(VerifyOutcome::Expired);
        }
    }
    let Some(admin) = admin_opt else {
        return Ok(VerifyOutcome::Invalid);
    };

    // Throttle `last_used_at` writes to avoid write amplification / SQLite lock
    // contention on high-frequency read requests.
    let should_touch = token
        .last_used_at
        .map(|ts| (now - ts).num_seconds() >= LAST_USED_UPDATE_INTERVAL_SECS)
        .unwrap_or(true);
    if should_touch {
        let mut active: admin_api_tokens::ActiveModel = token.clone().into();
        active.last_used_at = Set(Some(now));
        let _ = active.update(db).await;
    }
    Ok(VerifyOutcome::Valid(Box::new(VerifiedToken {
        token,
        admin,
    })))
}

/// Verifies a unified admin API token and enforces its form/group binding
/// against `target_form`.
pub async fn verify_for_form(
    db: &DatabaseConnection,
    raw_token: &str,
    target_form: &forms::Model,
) -> Result<VerifyOutcome, String> {
    match verify_token(db, raw_token).await? {
        VerifyOutcome::Valid(verified) => {
            if !matches_form(&verified.token, target_form) {
                return Ok(VerifyOutcome::ScopeMismatch);
            }
            Ok(VerifyOutcome::Valid(verified))
        }
        other => Ok(other),
    }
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
        "form_id": token.form_id,
        "group_id": token.group_id,
        "origin": token.origin,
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
    fn scopes_validation_enforces_all_dependencies() {
        assert_eq!(
            validate_scopes(&[]).unwrap(),
            vec![SCOPE_RESULTS_READ.to_string()]
        );
        assert!(validate_scopes(&[SCOPE_RESULTS_ADMIN_FIELDS.to_string()]).is_err());
        assert!(validate_scopes(&[SCOPE_SUBMISSIONS_ADMIN_FIELDS.to_string()]).is_err());
        assert!(validate_scopes(&["unknown".to_string()]).is_err());
        assert_eq!(
            validate_scopes(&[
                SCOPE_RESULTS_READ.to_string(),
                SCOPE_RESULTS_ADMIN_FIELDS.to_string(),
                SCOPE_SUBMISSIONS_ADMIN_SUBMIT.to_string(),
                SCOPE_SUBMISSIONS_ADMIN_FIELDS.to_string(),
            ])
            .unwrap()
            .len(),
            4
        );
    }

    #[test]
    fn expiration_rules_enforce_short_ttl_for_write_and_login() {
        // Public write / login requires short TTL (60s..=86400s)
        assert_eq!(
            resolve_expiration(true, false, ORIGIN_LOGIN, None, None).unwrap(),
            Some(Duration::seconds(LOGIN_DEFAULT_TTL_SECS))
        );
        assert_eq!(
            resolve_expiration(true, false, ORIGIN_MANUAL, None, None).unwrap(),
            Some(Duration::seconds(MANUAL_WRITE_DEFAULT_TTL_SECS))
        );
        assert!(resolve_expiration(true, false, ORIGIN_MANUAL, None, Some(59)).is_err());
        assert!(resolve_expiration(true, false, ORIGIN_MANUAL, None, Some(86_401)).is_err());
        assert!(resolve_expiration(true, false, ORIGIN_MANUAL, Some(2), None).is_err());
        assert_eq!(
            resolve_expiration(true, false, ORIGIN_MANUAL, Some(1), None).unwrap(),
            Some(Duration::seconds(86_400))
        );
        // Admin write can be finite (1..=365 days) or explicit permanent
        assert_eq!(
            resolve_expiration(false, true, ORIGIN_MANUAL, None, None).unwrap(),
            None
        );
        assert!(resolve_expiration(false, true, ORIGIN_MANUAL, Some(366), None).is_err());
        assert_eq!(
            resolve_expiration(false, true, ORIGIN_MANUAL, Some(90), None).unwrap(),
            Some(Duration::days(90))
        );
        // Read-only manual allows non-expiring or multi-day
        assert_eq!(
            resolve_expiration(false, false, ORIGIN_MANUAL, None, None).unwrap(),
            None
        );
        assert_eq!(
            resolve_expiration(false, false, ORIGIN_MANUAL, Some(30), None).unwrap(),
            Some(Duration::days(30))
        );
        assert!(resolve_expiration(false, false, ORIGIN_MANUAL, Some(1), Some(60)).is_err());
    }
}

#[cfg(test)]
mod admin_scope_tests {
    use super::*;

    #[test]
    fn admin_write_scope_requires_matching_read_scope() {
        assert!(validate_scopes(&[ADMIN_SCOPE_FORMS_WRITE.to_string()]).is_err());
        let scopes = validate_scopes(&[
            ADMIN_SCOPE_FORMS_READ.to_string(),
            ADMIN_SCOPE_FORMS_WRITE.to_string(),
        ])
        .unwrap();
        assert!(scopes.contains(&ADMIN_SCOPE_FORMS_READ.to_string()));
        assert!(scopes.contains(&ADMIN_SCOPE_FORMS_WRITE.to_string()));
    }

    #[test]
    fn admin_and_public_scopes_cannot_mix() {
        assert!(validate_scopes(&[
            ADMIN_SCOPE_FORMS_READ.to_string(),
            SCOPE_RESULTS_READ.to_string(),
        ])
        .is_err());
    }

    #[test]
    fn token_management_and_settings_write_scopes_are_rejected() {
        assert!(validate_scopes(&["admin:tokens:read".to_string()]).is_err());
        assert!(validate_scopes(&["admin:tokens:write".to_string()]).is_err());
        assert!(validate_scopes(&["admin:settings:write".to_string()]).is_err());
    }

    #[test]
    fn admin_scope_is_recognized_and_is_write() {
        assert!(is_admin_scope(ADMIN_SCOPE_FORMS_READ));
        assert!(is_admin_scope(ADMIN_SCOPE_FORMS_WRITE));
        assert!(is_admin_write_scope(ADMIN_SCOPE_FORMS_WRITE));
        assert!(!is_admin_write_scope(ADMIN_SCOPE_FORMS_READ));
        assert!(has_any_admin_scope(&[ADMIN_SCOPE_AUDIT_READ.to_string()]));
    }
}
