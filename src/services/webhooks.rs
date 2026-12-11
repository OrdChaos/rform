//! Internal Webhook automation pipeline engine.
//!
//! Architecture:
//!   submission_events (transactional outbox)
//!     -> dispatcher (scope + event type + filter + loop prevention + circuit breaker)
//!     -> webhook_deliveries (unique idempotency_key per event+endpoint)
//!     -> internal action pipeline:
//!          read_submission | read_parent_submission | query_submissions |
//!          condition | render_template | send_email | set_status | archive |
//!          delete (opt-in) | http_request (SSRF-safe + HMAC signed)
//!
//! Internal actions NEVER register public HTTP routes and NEVER require manual
//! rform Webhook API Keys.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderName, HeaderValue};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::models::{
    audit_logs, email_outbox, forms, pre_hook_runs, submission_events, submissions,
    webhook_actions, webhook_deliveries, webhook_endpoints, webhook_templates,
};
use crate::services::cache;
use crate::services::email;
use crate::services::events::{self, EventActor};
use crate::services::form_counters;
use crate::services::html::escape_html;
use crate::services::ratelimit;
use crate::services::sanitize::{self, SanitizeProfileConfig};
use crate::services::schema::{self, FormSchema};
use crate::services::secret;
use crate::services::settings::{self, FormSettings};
use crate::services::signing::{self, SignableRequest};
use crate::services::statuses;

pub const PHASE_EVENT: &str = "event";
pub const PHASE_BEFORE_SUBMISSION_CREATE: &str = "before_submission_create";
pub const ALL_PHASES: [&str; 2] = [PHASE_EVENT, PHASE_BEFORE_SUBMISSION_CREATE];

pub const PERM_FIELDS_PRIVATE: &str = "fields:private";
pub const PERM_FIELDS_ADMIN_ONLY: &str = "fields:admin_only";
pub const PERM_SUBMISSIONS_DELETE: &str = "submissions:delete";
pub const PERM_EMAIL_VERIFIED_AUTHOR: &str = "email:verified_author";

pub const ALL_PERMISSIONS: [&str; 4] = [
    PERM_FIELDS_PRIVATE,
    PERM_FIELDS_ADMIN_ONLY,
    PERM_SUBMISSIONS_DELETE,
    PERM_EMAIL_VERIFIED_AUTHOR,
];

pub const ALL_ACTION_TYPES: [&str; 11] = [
    "read_submission",
    "read_parent_submission",
    "query_submissions",
    "condition",
    "render_template",
    "send_email",
    "set_status",
    "archive",
    "delete",
    "http_request",
    "signed_http_request",
];

pub const PRE_HOOK_ACTION_TYPES: [&str; 9] = [
    "read_payload",
    "read_parent_submission",
    "query_submissions",
    "condition",
    "sanitize",
    "set_field",
    "http_request",
    "signed_http_request",
    "reject",
];

pub const PRE_HOOK_TOTAL_BUDGET_MS: u64 = 8_000;
pub const ALLOWED_REJECT_STATUSES: [u16; 4] = [400, 403, 409, 422];
const MAX_REJECT_CODE_LEN: usize = 64;
const MAX_REJECT_MESSAGE_LEN: usize = 300;
const SYSTEM_FIELDS: [&str; 12] = [
    "id",
    "form_id",
    "group_id",
    "status",
    "version",
    "submitter_hash",
    "ip",
    "user_agent",
    "notes",
    "created_at",
    "updated_at",
    "deleted_at",
];

pub const MAX_ACTIONS_PER_WEBHOOK: usize = 20;
const WORKER_IDLE_INTERVAL: Duration = Duration::from_secs(3);
const WORKER_ACTIVE_INTERVAL: Duration = Duration::from_millis(200);
const MAX_CONCURRENT_DELIVERIES: usize = 4;
const DELIVERY_LEASE_SECS: i64 = 90;
const MAX_HTTP_RESPONSE_BYTES: usize = 32 * 1024;
const MAX_HTTP_REQUEST_BYTES: usize = 256 * 1024;
const MAX_ERROR_CHARS: usize = 1000;
const MAX_TEMPLATE_OUTPUT_BYTES: usize = 32 * 1024;
const SECRET_ROTATION_GRACE_HOURS: i64 = 24;
const MAX_EMAIL_RECIPIENTS: usize = 20;

const RESERVED_CONTEXT_KEYS: [&str; 7] = [
    "event", "form", "vars", "parent", "auth", "draft", "request",
];
const RESERVED_PARENT_ALIAS_KEYS: [&str; 8] = [
    "event",
    "form",
    "submission",
    "vars",
    "parent",
    "auth",
    "draft",
    "request",
];
const BUILTIN_TRUSTED_PARENT_ALIASES: [&str; 3] = ["parent", "root", "mention"];

fn is_reserved_http_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "idempotency-key"
            | "content-type"
    ) || lower.starts_with("x-rform-")
}

fn is_valid_identifier(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_context_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains("{{")
        || trimmed.contains("}}")
        || trimmed.starts_with("env:")
        || trimmed.chars().any(char::is_control)
    {
        return false;
    }
    trimmed.split('.').all(is_valid_identifier)
}

fn validate_context_output_key(cfg: &Map<String, Value>, field: &str) -> Result<(), String> {
    if let Some(val) = cfg.get(field) {
        if val.is_null() {
            return Ok(());
        }
        let Some(raw) = val.as_str().map(str::trim) else {
            return Err("动作输出变量名必须是字符串".to_string());
        };
        if raw.is_empty() {
            return Ok(());
        }
        if !is_valid_identifier(raw) {
            return Err(format!("动作输出变量名 {raw} 无效"));
        }
        if RESERVED_CONTEXT_KEYS.contains(&raw) {
            return Err(format!("动作输出变量名不能使用保留名称: {raw}"));
        }
    }
    Ok(())
}

fn validate_parent_alias_key(cfg: &Map<String, Value>) -> Result<Option<String>, String> {
    let Some(val) = cfg.get("as") else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(raw) = val.as_str().map(str::trim) else {
        return Err("read_parent_submission 的 as 必须是字符串".to_string());
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if !is_valid_identifier(raw) {
        return Err(format!(
            "read_parent_submission 的 as 变量名 {raw} 无效（仅允许字母、数字、_、-，最长 64）"
        ));
    }
    if RESERVED_PARENT_ALIAS_KEYS.contains(&raw) {
        return Err(format!(
            "read_parent_submission 的 as 不能使用保留名称: {raw}"
        ));
    }
    Ok(Some(raw.to_string()))
}

/// Parses an exact `{{<alias>.author_email}}` placeholder and returns `<alias>`.
fn parse_verified_parent_email_placeholder(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix("{{")?.strip_suffix("}}")?;
    if inner.contains("{{") || inner.contains("}}") {
        return None;
    }
    let expr = inner.trim();
    if expr.starts_with("env:") {
        return None;
    }
    let alias = expr.strip_suffix(".author_email")?;
    if !is_valid_identifier(alias) {
        return None;
    }
    if matches!(
        alias,
        "event" | "form" | "submission" | "vars" | "auth" | "draft" | "request"
    ) {
        return None;
    }
    Some(alias)
}

/// Standard RFC 2104 HMAC-SHA256 returning lowercase hex digest.
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut k = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    hex::encode(outer.finalize())
}

/// Custom DNS resolver for outbound webhook HTTP calls.
/// Validates every resolved IP at connection time to prevent DNS rebinding SSRF.
struct SsrfSafeResolver;

impl Resolve for SsrfSafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| io::Error::other(format!("Webhook DNS 解析失败: {e}")))?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Webhook 主机 DNS 解析结果为空",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            if !settings::is_host_name_explicitly_allowed(&host) {
                for addr in &addrs {
                    if settings::is_non_global_ip(addr.ip()) {
                        return Err(Box::new(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Webhook 目标解析到非公网 IP，已拦截",
                        ))
                            as Box<dyn std::error::Error + Send + Sync>);
                    }
                }
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    let res = CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(SsrfSafeResolver))
            .pool_max_idle_per_host(4)
            .build()
            .map_err(|e| format!("无法初始化 Webhook HTTP 客户端: {e}"))
    });
    match res {
        Ok(client) => Ok(client),
        Err(e) => Err(e.clone()),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ActionInput {
    pub action_type: String,
    #[serde(default = "default_json_object")]
    pub config: Value,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EndpointInput {
    pub name: String,
    #[serde(default)]
    pub form_id: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default = "default_phase")]
    pub phase: String,
    #[serde(default)]
    pub position: i32,
    #[serde(default)]
    pub event_types: Vec<String>,
    #[serde(default = "default_json_object")]
    pub filters: Value,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i32,
    #[serde(default = "default_backoff_secs")]
    pub backoff_secs: i32,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: i32,
    #[serde(default)]
    pub allow_self_events: bool,
    /// Optional explicit signing secret or `env:RFORM_WEBHOOK_...` reference.
    /// On update, `None` keeps the existing secret.
    #[serde(default)]
    pub secret: Option<String>,
    pub actions: Vec<ActionInput>,
}

fn default_phase() -> String {
    PHASE_EVENT.to_string()
}

fn default_json_object() -> Value {
    json!({})
}

fn default_true() -> bool {
    true
}

fn default_max_attempts() -> i32 {
    5
}

fn default_backoff_secs() -> i32 {
    30
}

fn default_timeout_ms() -> i32 {
    5000
}

pub fn endpoint_permissions(endpoint: &webhook_endpoints::Model) -> HashSet<String> {
    endpoint
        .permissions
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

pub fn endpoint_event_types(endpoint: &webhook_endpoints::Model) -> Vec<String> {
    endpoint
        .event_types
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

/// Validates and normalizes an endpoint + ordered action pipeline definition.
pub fn validate_endpoint_input(input: &mut EndpointInput) -> Result<(), String> {
    input.name = input.name.trim().to_string();
    if input.name.is_empty()
        || input.name.chars().count() > 200
        || input.name.chars().any(char::is_control)
    {
        return Err("Webhook 名称必填、不超过 200 字符且不能包含控制字符".to_string());
    }

    input.form_id = input
        .form_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    input.group_id = input
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    match (&input.form_id, &input.group_id) {
        (Some(_), Some(_)) => {
            return Err("Webhook 只能绑定到单个表单或单个表单组，不能同时指定".to_string());
        }
        (None, None) => {
            return Err("Webhook 必须绑定到一个表单或表单组".to_string());
        }
        _ => {}
    }

    let phase = input.phase.trim();
    input.phase = if phase.is_empty() {
        PHASE_EVENT.to_string()
    } else {
        phase.to_string()
    };
    if !ALL_PHASES.contains(&input.phase.as_str()) {
        return Err(format!(
            "不支持的 Webhook 阶段: {}（仅支持 event 或 before_submission_create）",
            input.phase
        ));
    }
    input.position = input.position.clamp(-1000, 10_000);
    let is_pre_hook = input.phase == PHASE_BEFORE_SUBMISSION_CREATE;

    if is_pre_hook {
        input.event_types = Vec::new();
    } else {
        if input.event_types.is_empty() {
            return Err("至少选择一个触发事件".to_string());
        }
        let mut seen_events = HashSet::new();
        let mut normalized_events = Vec::new();
        for ev in &input.event_types {
            let ev = ev.trim();
            if !events::ALL_EVENT_TYPES.contains(&ev) {
                return Err(format!("不支持的事件类型: {ev}"));
            }
            if seen_events.insert(ev.to_string()) {
                normalized_events.push(ev.to_string());
            }
        }
        input.event_types = normalized_events;
    }

    if !input.filters.is_object() {
        return Err("filters 必须是 JSON 对象".to_string());
    }
    if let Some(obj) = input.filters.as_object() {
        if let Some(fe) = obj.get("field_equals") {
            let Some(map) = fe.as_object() else {
                return Err("filters.field_equals 必须是 JSON 对象".to_string());
            };
            if map.len() > 5 {
                return Err("filters.field_equals 最多 5 个字段条件".to_string());
            }
        }
    }

    let mut seen_perms = HashSet::new();
    let mut normalized_perms = Vec::new();
    for perm in &input.permissions {
        let perm = perm.trim();
        if !ALL_PERMISSIONS.contains(&perm) {
            return Err(format!("不支持的 Webhook 权限: {perm}"));
        }
        if seen_perms.insert(perm.to_string()) {
            normalized_perms.push(perm.to_string());
        }
    }
    input.permissions = normalized_perms;

    if let Some(secret) = input.secret.as_mut() {
        let trimmed = secret.trim().to_string();
        if trimmed.is_empty() {
            *secret = String::new();
        } else if let Some(env_name) = trimmed.strip_prefix("env:") {
            if !settings::valid_webhook_secret_env_name(env_name) {
                return Err(format!(
                    "secret 环境变量引用必须以 {} 或 {} 开头且仅含大写字母/数字/下划线",
                    settings::WEBHOOK_SECRET_ENV_PREFIX,
                    settings::LEGACY_HOOK_SECRET_ENV_PREFIX
                ));
            }
            *secret = trimmed;
        } else {
            if trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
                return Err("Webhook secret 格式无效或过长".to_string());
            }
            *secret = trimmed;
        }
    }

    input.max_attempts = if is_pre_hook {
        1
    } else {
        input.max_attempts.clamp(1, 10)
    };
    input.backoff_secs = input.backoff_secs.clamp(5, 3600);
    input.timeout_ms = if is_pre_hook {
        input.timeout_ms.clamp(200, 5_000)
    } else {
        input.timeout_ms.clamp(500, 30_000)
    };

    if input.actions.is_empty() || input.actions.len() > MAX_ACTIONS_PER_WEBHOOK {
        return Err(format!(
            "Webhook 动作数量必须在 1 到 {MAX_ACTIONS_PER_WEBHOOK} 之间"
        ));
    }

    let perms: HashSet<&str> = input.permissions.iter().map(String::as_str).collect();
    let mut allowed_parent_aliases: HashSet<String> = BUILTIN_TRUSTED_PARENT_ALIASES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for (idx, action) in input.actions.iter_mut().enumerate() {
        action.action_type = action.action_type.trim().to_string();
        if is_pre_hook {
            if !PRE_HOOK_ACTION_TYPES.contains(&action.action_type.as_str()) {
                return Err(format!(
                    "第 {} 步动作 {} 不允许在 before_submission_create 前置阶段使用",
                    idx + 1,
                    action.action_type
                ));
            }
        } else if !ALL_ACTION_TYPES.contains(&action.action_type.as_str()) {
            return Err(format!(
                "第 {} 步动作类型在事件阶段不支持: {}",
                idx + 1,
                action.action_type
            ));
        }
        let Some(cfg) = action.config.as_object() else {
            return Err(format!("第 {} 步动作的 config 必须是 JSON 对象", idx + 1));
        };
        match action.action_type.as_str() {
            "read_payload" => {
                if let Some(fields) = cfg.get("fields").filter(|v| !v.is_null()) {
                    let Some(arr) = fields.as_array() else {
                        return Err("read_payload 的 fields 必须是字符串数组".to_string());
                    };
                    if arr.len() > 64 {
                        return Err("read_payload 的 fields 最多 64 项".to_string());
                    }
                    for item in arr {
                        let Some(name) = item.as_str().map(str::trim) else {
                            return Err("read_payload 的 fields 项必须是字符串".to_string());
                        };
                        if !is_valid_identifier(name) {
                            return Err(format!("read_payload 字段名无效: {name}"));
                        }
                    }
                }
            }
            "reject" => {
                if let Some(status_val) = cfg.get("status").filter(|v| !v.is_null()) {
                    let Some(code_num) = status_val.as_u64() else {
                        return Err("reject 的 status 必须是整数 (400/403/409/422)".to_string());
                    };
                    if !u16::try_from(code_num)
                        .map(|s| ALLOWED_REJECT_STATUSES.contains(&s))
                        .unwrap_or(false)
                    {
                        return Err(format!(
                            "reject 的 status 仅允许 400 / 403 / 409 / 422，收到: {code_num}"
                        ));
                    }
                }
                let code = cfg
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if code.is_empty() || code.len() > MAX_REJECT_CODE_LEN || !is_valid_identifier(code)
                {
                    return Err(format!(
                        "第 {} 步 reject 的 code 必填且仅允许字母/数字/_/-，最长 {MAX_REJECT_CODE_LEN} 字符",
                        idx + 1
                    ));
                }
                let message = cfg
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if message.is_empty()
                    || message.chars().count() > MAX_REJECT_MESSAGE_LEN
                    || message.chars().any(char::is_control)
                {
                    return Err(format!(
                        "第 {} 步 reject 的 message 必填、不能包含控制字符且最长 {MAX_REJECT_MESSAGE_LEN} 字符",
                        idx + 1
                    ));
                }
                if let Some(field_val) = cfg.get("field").filter(|v| !v.is_null()) {
                    let Some(field) = field_val.as_str().map(str::trim) else {
                        return Err("reject 的 field 必须是字符串".to_string());
                    };
                    if !field.is_empty() && !is_valid_identifier(field) {
                        return Err(format!("reject 的 field 无效: {field}"));
                    }
                }
            }
            "set_field" => {
                let field = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if field.is_empty() || !is_valid_identifier(field) {
                    return Err(format!("第 {} 步 set_field 的 field 无效或缺失", idx + 1));
                }
                if SYSTEM_FIELDS.contains(&field) {
                    return Err(format!(
                        "第 {} 步 set_field 禁止修改系统字段: {field}",
                        idx + 1
                    ));
                }
                let Some(val) = cfg.get("value") else {
                    return Err(format!("第 {} 步 set_field 必须指定 value", idx + 1));
                };
                if value_contains_env_placeholder(val) {
                    return Err(format!(
                        "第 {} 步 set_field 的 value 禁止引用 env: 环境变量",
                        idx + 1
                    ));
                }
            }
            "sanitize" => {
                let field = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if field.is_empty() || !is_valid_identifier(field) {
                    return Err(format!("第 {} 步 sanitize 的 field 无效或缺失", idx + 1));
                }
                if SYSTEM_FIELDS.contains(&field) {
                    return Err(format!(
                        "第 {} 步 sanitize 不能作用于系统字段: {field}",
                        idx + 1
                    ));
                }
                if let Some(profile_val) = cfg.get("profile").filter(|v| !v.is_null()) {
                    let Some(profile) = profile_val.as_str().map(str::trim) else {
                        return Err("sanitize 的 profile 必须是字符串".to_string());
                    };
                    if !profile.is_empty() && !is_valid_identifier(profile) {
                        return Err(format!("sanitize 的 profile 名称无效: {profile}"));
                    }
                }
                if let Some(inline_cfg) = cfg.get("config").filter(|v| !v.is_null()) {
                    let parsed: SanitizeProfileConfig = serde_json::from_value(inline_cfg.clone())
                        .map_err(|e| format!("sanitize 的 config 格式无效: {e}"))?;
                    sanitize::validate_profile_config(&parsed)?;
                }
            }
            "delete" => {
                if !perms.contains(PERM_SUBMISSIONS_DELETE) {
                    return Err(
                        "delete 动作需要显式授予 submissions:delete 权限（默认仅允许归档）"
                            .to_string(),
                    );
                }
            }
            "set_status" => {
                let status = cfg
                    .get("status")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if status.is_empty() || status.len() > 128 {
                    return Err(format!("第 {} 步 set_status 必须指定目标状态", idx + 1));
                }
            }
            "send_email" => {
                if cfg.contains_key("from") {
                    return Err(
                        "send_email 动作禁止指定 From，发件人固定为系统 SMTP_FROM".to_string()
                    );
                }
                let Some(to_val) = cfg.get("to") else {
                    return Err(format!("第 {} 步 send_email 缺少收件人 to", idx + 1));
                };
                validate_email_to_value(to_val, &perms, &allowed_parent_aliases)?;
                if let Some(dedupe) = cfg.get("dedupe_recipients") {
                    if !dedupe.is_boolean() {
                        return Err("send_email dedupe_recipients 必须是布尔值".to_string());
                    }
                }
                let subject = cfg
                    .get("subject")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let content = cfg
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if subject.is_empty() || subject.chars().count() > 500 {
                    return Err(format!(
                        "第 {} 步 send_email 的 subject 必填且不能过长",
                        idx + 1
                    ));
                }
                if content.is_empty() || content.chars().count() > 32_000 {
                    return Err(format!(
                        "第 {} 步 send_email 的 content 必填且不能过长",
                        idx + 1
                    ));
                }
                if let Some(fmt) = cfg.get("format").and_then(Value::as_str) {
                    if !matches!(fmt.trim(), "" | "text" | "html") {
                        return Err("send_email format 仅支持 text 或 html".to_string());
                    }
                }
            }
            "read_submission" => {
                validate_context_output_key(cfg, "as")?;
            }
            "read_parent_submission" => {
                let alias = validate_parent_alias_key(cfg)?;
                if let Some(field_val) = cfg.get("field") {
                    let Some(field_str) = field_val.as_str().map(str::trim) else {
                        return Err("read_parent_submission 的 field 必须是非空字符串".to_string());
                    };
                    if field_str.is_empty()
                        || field_str.len() > 128
                        || field_str.chars().any(char::is_control)
                    {
                        return Err(format!(
                            "第 {} 步 read_parent_submission 的 field 无效或为空",
                            idx + 1
                        ));
                    }
                }
                if let Some(alias_name) = alias {
                    allowed_parent_aliases.insert(alias_name);
                }
            }
            "http_request" => {
                validate_context_output_key(cfg, "as")?;
                let url = cfg
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                settings::validate_webhook_url(url)?;
                let method = cfg
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("POST")
                    .to_ascii_uppercase();
                if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH") {
                    return Err(format!("http_request 不支持的 HTTP 方法: {method}"));
                }
                if let Some(headers) = cfg.get("headers") {
                    let Some(hmap) = headers.as_object() else {
                        return Err("http_request headers 必须是键值对象".to_string());
                    };
                    if hmap.len() > 20 {
                        return Err("http_request headers 不能超过 20 项".to_string());
                    }
                    for (k, v) in hmap {
                        let Some(val_str) = v.as_str() else {
                            return Err(format!("http_request header {k} 值必须是字符串"));
                        };
                        if k.is_empty()
                            || k.len() > 128
                            || k.chars().any(char::is_control)
                            || val_str.chars().any(char::is_control)
                            || HeaderName::from_bytes(k.as_bytes()).is_err()
                        {
                            return Err(format!("http_request header {k} 包含非法字符"));
                        }
                        if is_reserved_http_header(k) {
                            return Err(format!("http_request 禁止覆盖保留请求头: {k}"));
                        }
                        validate_env_placeholders_in_str(val_str)?;
                    }
                }
            }
            "signed_http_request" => {
                validate_context_output_key(cfg, "as")?;
                let url = cfg
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let parsed_url = settings::validate_webhook_url(url)?;
                let method = cfg
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("POST")
                    .to_ascii_uppercase();
                if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "PATCH") {
                    return Err(format!("signed_http_request 不支持的 HTTP 方法: {method}"));
                }
                let body_type = cfg
                    .get("body_type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("json");
                if !matches!(body_type, "json" | "form" | "raw") {
                    return Err("signed_http_request body_type 仅支持 json/form/raw".to_string());
                }
                if body_type == "raw" {
                    if let Some(ct_val) = cfg.get("content_type") {
                        let Some(ct) = ct_val.as_str().map(str::trim) else {
                            return Err("signed_http_request content_type 必须是字符串".to_string());
                        };
                        if ct.len() > 128
                            || ct.chars().any(char::is_control)
                            || (!ct.is_empty() && HeaderValue::from_str(ct).is_err())
                        {
                            return Err("signed_http_request content_type 包含非法字符".to_string());
                        }
                    }
                }
                if let Some(query) = cfg.get("query") {
                    let Some(q) = query.as_object() else {
                        return Err("signed_http_request query 必须是对象".to_string());
                    };
                    if q.len() > 50 {
                        return Err("signed_http_request query 不能超过 50 项".to_string());
                    }
                    for (k, v) in q {
                        if k.is_empty() || k.len() > 128 || k.chars().any(char::is_control) {
                            return Err("signed_http_request query 参数名无效".to_string());
                        }
                        if !v.is_string() {
                            return Err(format!("signed_http_request query.{k} 必须是字符串"));
                        }
                    }
                }
                if let Some(headers) = cfg.get("headers") {
                    let Some(hmap) = headers.as_object() else {
                        return Err("signed_http_request headers 必须是键值对象".to_string());
                    };
                    if hmap.len() > 20 {
                        return Err("signed_http_request headers 不能超过 20 项".to_string());
                    }
                    for (k, v) in hmap {
                        let Some(val_str) = v.as_str() else {
                            return Err(format!("signed_http_request header {k} 值必须是字符串"));
                        };
                        if k.is_empty()
                            || k.len() > 128
                            || k.chars().any(char::is_control)
                            || val_str.chars().any(char::is_control)
                            || HeaderName::from_bytes(k.as_bytes()).is_err()
                        {
                            return Err(format!("signed_http_request header {k} 包含非法字符"));
                        }
                        if is_reserved_http_header(k) {
                            return Err(format!("signed_http_request 禁止覆盖保留请求头: {k}"));
                        }
                        validate_env_placeholders_in_str(val_str)?;
                    }
                }
                let signing = cfg
                    .get("signing")
                    .ok_or_else(|| "signed_http_request 缺少 signing".to_string())?;
                signing::validate_signing(signing)?;
                if signing.get("type").and_then(Value::as_str) == Some("aliyun_rpc") {
                    if body_type != "form" {
                        return Err("aliyun_rpc 要求 body_type=form".to_string());
                    }
                    if method != "POST" {
                        return Err("aliyun_rpc 仅支持 POST".to_string());
                    }
                    signing::validate_aliyun_rpc_url(&parsed_url)?;
                    for (k, _) in parsed_url.query_pairs() {
                        if signing::is_aliyun_reserved_param(&k) {
                            return Err(format!(
                                "aliyun_rpc 禁止在 URL query 中预设签名保留参数: {k}"
                            ));
                        }
                    }
                    if let Some(q) = cfg.get("query").and_then(Value::as_object) {
                        for k in q.keys() {
                            if signing::is_aliyun_reserved_param(k) {
                                return Err(format!(
                                    "aliyun_rpc 禁止在 query 中预设签名保留参数: {k}"
                                ));
                            }
                        }
                    }
                    if let Some(b) = cfg.get("body").and_then(Value::as_object) {
                        for k in b.keys() {
                            if signing::is_aliyun_reserved_param(k) {
                                return Err(format!(
                                    "aliyun_rpc 禁止在 body 中预设签名保留参数: {k}"
                                ));
                            }
                        }
                    }
                }
            }
            "condition" => {
                let path = cfg
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let op = cfg
                    .get("op")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("exists");
                if !is_valid_context_path(path) {
                    return Err(format!("第 {} 步 condition 的 path 缺失或无效", idx + 1));
                }
                if !matches!(
                    op,
                    "exists"
                        | "not_exists"
                        | "equals"
                        | "not_equals"
                        | "contains"
                        | "in"
                        | "gt"
                        | "lt"
                ) {
                    return Err(format!("第 {} 步 condition 不支持操作符: {op}", idx + 1));
                }
                let has_value = cfg.get("value").is_some_and(|v| !v.is_null());
                let has_value_path = cfg.get("value_path").is_some_and(|v| !v.is_null());
                if has_value && has_value_path {
                    return Err(format!(
                        "第 {} 步 condition 不能同时指定 value 和 value_path",
                        idx + 1
                    ));
                }
                if has_value_path {
                    let Some(vp) = cfg.get("value_path").and_then(Value::as_str).map(str::trim)
                    else {
                        return Err(format!(
                            "第 {} 步 condition 的 value_path 必须是字符串",
                            idx + 1
                        ));
                    };
                    if !is_valid_context_path(vp) {
                        return Err(format!(
                            "第 {} 步 condition 的 value_path 无效: {vp}",
                            idx + 1
                        ));
                    }
                }
                if !matches!(op, "exists" | "not_exists") && !has_value && !has_value_path {
                    return Err(format!(
                        "第 {} 步 condition 必须指定 value 或 value_path",
                        idx + 1
                    ));
                }
                if let Some(norm) = cfg.get("normalize").filter(|v| !v.is_null()) {
                    let Some(norm_str) = norm.as_str().map(str::trim) else {
                        return Err("condition normalize 仅支持 none 或 email".to_string());
                    };
                    if !matches!(norm_str, "none" | "email") {
                        return Err(format!(
                            "condition 不支持的 normalize 模式: {norm_str}（仅支持 none 或 email）"
                        ));
                    }
                }
                if let Some(on_false) = cfg.get("on_false").filter(|v| !v.is_null()) {
                    let Some(of_str) = on_false.as_str().map(str::trim) else {
                        return Err("condition on_false 仅支持 stop 或 skip_next".to_string());
                    };
                    if !matches!(of_str, "stop" | "skip_next") {
                        return Err(format!("condition 不支持的 on_false 模式: {of_str}"));
                    }
                }
            }
            "query_submissions" => {
                validate_context_output_key(cfg, "as")?;
                if let Some(limit) = cfg.get("limit").and_then(Value::as_u64) {
                    if limit == 0 || limit > 50 {
                        return Err("query_submissions limit 必须在 1 到 50 之间".to_string());
                    }
                }
                if let Some(fe) = cfg.get("field_equals") {
                    let Some(map) = fe.as_object() else {
                        return Err("query_submissions field_equals 必须是 JSON 对象".to_string());
                    };
                    if map.len() > 5 {
                        return Err("query_submissions field_equals 最多 5 个字段".to_string());
                    }
                }
            }
            "render_template" => {
                let output = cfg
                    .get("output")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if output.is_empty()
                    || output.len() > 64
                    || !output
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(format!(
                        "第 {} 步 render_template 的 output 变量名无效",
                        idx + 1
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Validates `send_email.to` (either a string or an array of up to 20 strings):
/// - Static email addresses must pass mailbox validation.
/// - Template variables may NEVER point to arbitrary current-submission payload
///   fields (`submission.payload.*`), `env:*`, or ordinary template variables.
/// - Dynamic author emails (`{{parent.author_email}}`, `{{root.author_email}}`,
///   `{{mention.author_email}}`, or aliases produced by preceding
///   `read_parent_submission` steps) require explicit `email:verified_author`
///   permission and only resolve at runtime from DB-verified non-`new` parent rows.
fn validate_email_to_value(
    to_val: &Value,
    perms: &HashSet<&str>,
    allowed_parent_aliases: &HashSet<String>,
) -> Result<(), String> {
    match to_val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("send_email 收件人不能为空".to_string());
            }
            validate_single_email_to_entry(trimmed, perms, allowed_parent_aliases).map(|_| ())
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err("send_email 收件人数组不能为空".to_string());
            }
            if items.len() > MAX_EMAIL_RECIPIENTS {
                return Err(format!(
                    "send_email 收件人数组最多 {MAX_EMAIL_RECIPIENTS} 个地址"
                ));
            }
            let mut total_count = 0usize;
            for item in items {
                let Some(raw) = item.as_str().map(str::trim) else {
                    return Err("send_email 收件人数组的每一项必须是字符串".to_string());
                };
                if raw.is_empty() {
                    return Err("send_email 收件人数组中不能包含空字符串".to_string());
                }
                total_count += validate_single_email_to_entry(raw, perms, allowed_parent_aliases)?;
                if total_count > MAX_EMAIL_RECIPIENTS {
                    return Err(format!(
                        "send_email 收件人总数不能超过 {MAX_EMAIL_RECIPIENTS} 个"
                    ));
                }
            }
            Ok(())
        }
        _ => Err("send_email 的 to 必须是字符串或字符串数组".to_string()),
    }
}

fn validate_single_email_to_entry(
    entry: &str,
    perms: &HashSet<&str>,
    allowed_parent_aliases: &HashSet<String>,
) -> Result<usize, String> {
    if !entry.contains("{{") {
        let valid = email::validate_recipients(entry)?;
        if valid.is_empty() {
            return Err("send_email 收件人不能为空".to_string());
        }
        return Ok(valid.len());
    }
    if let Some(alias) = parse_verified_parent_email_placeholder(entry) {
        if !allowed_parent_aliases.contains(alias) {
            return Err(format!(
                "send_email 收件人引用了未授权的父提交别名: {alias}"
            ));
        }
        if !perms.contains(PERM_EMAIL_VERIFIED_AUTHOR) {
            return Err(
                "向已验证父提交作者发信需要显式授予 email:verified_author 权限".to_string(),
            );
        }
        return Ok(1);
    }
    Err(
        "send_email 收件人仅允许静态配置邮箱地址或已授权的父提交作者邮箱（如 {{parent.author_email}} / {{root.author_email}} / {{mention.author_email}}），不允许使用任意提交字段作为收件人"
            .to_string(),
    )
}

fn validate_env_placeholders_in_str(s: &str) -> Result<(), String> {
    let mut rest = s;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            break;
        };
        let expr = after[..end].trim();
        if let Some(env_name) = expr.strip_prefix("env:") {
            if !settings::valid_webhook_secret_env_name(env_name) {
                return Err(format!(
                    "环境变量引用 {env_name} 无效：必须以 {} 或 {} 开头",
                    settings::WEBHOOK_SECRET_ENV_PREFIX,
                    settings::LEGACY_HOOK_SECRET_ENV_PREFIX
                ));
            }
        }
        rest = &after[end + 2..];
    }
    Ok(())
}

fn value_contains_env_placeholder(val: &Value) -> bool {
    match val {
        Value::String(s) => {
            let mut rest = s.as_str();
            while let Some(start) = rest.find("{{") {
                let after = &rest[start + 2..];
                let Some(end) = after.find("}}") else {
                    break;
                };
                if after[..end].trim().starts_with("env:") {
                    return true;
                }
                rest = &after[end + 2..];
            }
            false
        }
        Value::Array(items) => items.iter().any(value_contains_env_placeholder),
        Value::Object(map) => map.values().any(value_contains_env_placeholder),
        _ => false,
    }
}

fn trunc_micros(ts: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(ts.timestamp_micros()).unwrap_or(ts)
}

fn is_unique_violation(err: &sea_orm::DbErr) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("unique") || text.contains("duplicate")
}

/// Checks if an event matches an endpoint's structured trigger filters.
fn event_matches_filters(event: &submission_events::Model, filters: &Value) -> bool {
    let Some(map) = filters.as_object() else {
        return true;
    };
    if map.is_empty() {
        return true;
    }
    let data = event.payload.get("data").and_then(Value::as_object);
    let snapshot = data
        .and_then(|d| d.get("snapshot"))
        .and_then(Value::as_object);

    if let Some(expected_status) = map
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let actual = data
            .and_then(|d| d.get("to_status"))
            .and_then(Value::as_str)
            .or_else(|| {
                snapshot
                    .and_then(|s| s.get("status"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("");
        if actual != expected_status {
            return false;
        }
    }
    if let Some(expected_from) = map
        .get("from_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let actual = data
            .and_then(|d| d.get("from_status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if actual != expected_from {
            return false;
        }
    }
    if let Some(expected_to) = map
        .get("to_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let actual = data
            .and_then(|d| d.get("to_status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if actual != expected_to {
            return false;
        }
    }
    if let Some(field_eq) = map.get("field_equals").and_then(Value::as_object) {
        let pub_payload = snapshot
            .and_then(|s| s.get("public_payload"))
            .and_then(Value::as_object);
        for (k, expected) in field_eq {
            let actual_str = pub_payload
                .and_then(|p| p.get(k))
                .map(value_to_string)
                .unwrap_or_default();
            let expected_str = value_to_string(expected);
            if actual_str != expected_str {
                return false;
            }
        }
    }
    true
}

/// Dispatches undispatched `submission_events` into `webhook_deliveries`.
/// Safe to run concurrently and idempotent via `webhook_deliveries.idempotency_key`.
pub async fn dispatch_pending_events(db: &DatabaseConnection) -> Result<usize, String> {
    let pending = submission_events::Entity::find()
        .filter(submission_events::Column::DispatchedAt.is_null())
        .order_by_asc(submission_events::Column::CreatedAt)
        .limit(50)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let mut created_deliveries = 0usize;
    let max_depth = events::max_chain_depth();

    for event in pending {
        let now = Utc::now();
        if event.chain_depth >= max_depth {
            tracing::warn!(
                event_id = %event.id,
                chain_depth = event.chain_depth,
                max_depth,
                "stopping webhook dispatch: event chain depth exceeded"
            );
            let _ = submission_events::Entity::update_many()
                .col_expr(
                    submission_events::Column::DispatchedAt,
                    Expr::value(Some(now)),
                )
                .filter(submission_events::Column::Id.eq(&event.id))
                .filter(submission_events::Column::DispatchedAt.is_null())
                .exec(db)
                .await;
            continue;
        }

        let mut scope = Condition::any().add(webhook_endpoints::Column::FormId.eq(&event.form_id));
        if let Some(gid) = &event.group_id {
            scope = scope.add(webhook_endpoints::Column::GroupId.eq(gid.clone()));
        }
        let endpoints = webhook_endpoints::Entity::find()
            .filter(webhook_endpoints::Column::Phase.eq(PHASE_EVENT))
            .filter(webhook_endpoints::Column::Enabled.eq(true))
            .filter(webhook_endpoints::Column::CircuitBrokenAt.is_null())
            .filter(scope)
            .all(db)
            .await
            .map_err(|e| e.to_string())?;

        for endpoint in endpoints {
            let subscribed = endpoint_event_types(&endpoint);
            if !subscribed.iter().any(|t| t == &event.event_type) {
                continue;
            }
            // Loop prevention: by default never re-deliver events caused by this same webhook.
            if !endpoint.allow_self_events
                && event.actor_type == "webhook"
                && event.actor_id.as_deref() == Some(endpoint.id.as_str())
            {
                continue;
            }
            if !event_matches_filters(&event, &endpoint.filters) {
                continue;
            }
            let idempotency_key = format!("{}:{}", event.id, endpoint.id);
            let delivery = webhook_deliveries::ActiveModel {
                id: Set(format!("del_{}", Uuid::new_v4().simple())),
                event_id: Set(event.id.clone()),
                endpoint_id: Set(endpoint.id.clone()),
                form_id: Set(event.form_id.clone()),
                submission_id: Set(event.submission_id.clone()),
                idempotency_key: Set(idempotency_key),
                status: Set("pending".to_string()),
                attempts: Set(0),
                next_attempt_at: Set(now),
                response_status: Set(None),
                last_error: Set(None),
                execution_log: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
            };
            match webhook_deliveries::Entity::insert(delivery).exec(db).await {
                Ok(_) => created_deliveries += 1,
                Err(e) if is_unique_violation(&e) => {
                    // Idempotent duplicate delivery ignored.
                }
                Err(e) => return Err(format!("could not enqueue webhook delivery: {e}")),
            }
        }

        submission_events::Entity::update_many()
            .col_expr(
                submission_events::Column::DispatchedAt,
                Expr::value(Some(now)),
            )
            .filter(submission_events::Column::Id.eq(&event.id))
            .filter(submission_events::Column::DispatchedAt.is_null())
            .exec(db)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(created_deliveries)
}

async fn recover_stale_running_deliveries(db: &DatabaseConnection) {
    let now = Utc::now();
    match webhook_deliveries::Entity::update_many()
        .col_expr(webhook_deliveries::Column::Status, Expr::value("pending"))
        .col_expr(webhook_deliveries::Column::NextAttemptAt, Expr::value(now))
        .col_expr(webhook_deliveries::Column::UpdatedAt, Expr::value(now))
        .filter(webhook_deliveries::Column::Status.eq("running"))
        .filter(webhook_deliveries::Column::NextAttemptAt.lt(now))
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::warn!(
                rows = res.rows_affected,
                "recovered stale running webhook deliveries"
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not recover stale running webhook deliveries"),
    }
}

pub fn spawn_worker(db: DatabaseConnection, cache: Arc<loco_rs::cache::Cache>) {
    tokio::spawn(async move {
        recover_stale_running_deliveries(&db).await;
        let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DELIVERIES));
        let mut last_recover = Instant::now();
        loop {
            if last_recover.elapsed() >= Duration::from_secs(60) {
                recover_stale_running_deliveries(&db).await;
                last_recover = Instant::now();
            }
            if let Err(e) = dispatch_pending_events(&db).await {
                tracing::warn!(error = %e, "webhook event dispatcher failed");
            }
            let slots = semaphore.available_permits();
            let dispatched = if slots > 0 {
                match claim_and_spawn_due(&db, &cache, &semaphore, slots as u64).await {
                    Ok(count) => count,
                    Err(e) => {
                        tracing::warn!(error = %e, "webhook delivery worker failed");
                        0
                    }
                }
            } else {
                0
            };
            if dispatched > 0 || slots == 0 {
                tokio::time::sleep(WORKER_ACTIVE_INTERVAL).await;
            } else {
                tokio::time::sleep(WORKER_IDLE_INTERVAL).await;
            }
        }
    });
}

async fn claim_and_spawn_due(
    db: &DatabaseConnection,
    cache: &Arc<loco_rs::cache::Cache>,
    semaphore: &Arc<Semaphore>,
    limit: u64,
) -> Result<usize, String> {
    if limit == 0 {
        return Ok(0);
    }
    let now = Utc::now();
    let due = webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::Status.eq("pending"))
        .filter(webhook_deliveries::Column::NextAttemptAt.lte(now))
        .order_by_asc(webhook_deliveries::Column::NextAttemptAt)
        .limit(limit)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let mut count = 0usize;
    for delivery in due {
        let Ok(permit) = semaphore.clone().try_acquire_owned() else {
            break;
        };
        let claim_now = Utc::now();
        let lease_until = trunc_micros(claim_now + ChronoDuration::seconds(DELIVERY_LEASE_SECS));
        let claimed = webhook_deliveries::Entity::update_many()
            .col_expr(webhook_deliveries::Column::Status, Expr::value("running"))
            .col_expr(
                webhook_deliveries::Column::NextAttemptAt,
                Expr::value(lease_until),
            )
            .col_expr(
                webhook_deliveries::Column::UpdatedAt,
                Expr::value(claim_now),
            )
            .filter(webhook_deliveries::Column::Id.eq(&delivery.id))
            .filter(webhook_deliveries::Column::Status.eq("pending"))
            .filter(webhook_deliveries::Column::NextAttemptAt.lte(now))
            .exec(db)
            .await
            .map_err(|e| e.to_string())?;
        if claimed.rows_affected == 0 {
            drop(permit);
            continue;
        }
        count += 1;
        let db = db.clone();
        let cache = cache.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) =
                execute_claimed_delivery(&db, Some(&cache), &delivery, lease_until).await
            {
                tracing::warn!(error = %e, delivery = %delivery.id, "webhook delivery failed");
            }
        });
    }
    Ok(count)
}

/// Deterministically processes all due pending deliveries once (useful in tests).
pub async fn process_all_due_once(
    db: &DatabaseConnection,
    cache_opt: Option<&loco_rs::cache::Cache>,
) -> Result<usize, String> {
    dispatch_pending_events(db).await?;
    let now = Utc::now();
    let due = webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::Status.eq("pending"))
        .filter(webhook_deliveries::Column::NextAttemptAt.lte(now))
        .order_by_asc(webhook_deliveries::Column::NextAttemptAt)
        .limit(100)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let mut processed = 0usize;
    for delivery in due {
        let claim_now = Utc::now();
        let lease_until = trunc_micros(claim_now + ChronoDuration::seconds(DELIVERY_LEASE_SECS));
        let claimed = webhook_deliveries::Entity::update_many()
            .col_expr(webhook_deliveries::Column::Status, Expr::value("running"))
            .col_expr(
                webhook_deliveries::Column::NextAttemptAt,
                Expr::value(lease_until),
            )
            .col_expr(
                webhook_deliveries::Column::UpdatedAt,
                Expr::value(claim_now),
            )
            .filter(webhook_deliveries::Column::Id.eq(&delivery.id))
            .filter(webhook_deliveries::Column::Status.eq("pending"))
            .exec(db)
            .await
            .map_err(|e| e.to_string())?;
        if claimed.rows_affected == 1 {
            execute_claimed_delivery(db, cache_opt, &delivery, lease_until).await?;
            processed += 1;
        }
    }
    Ok(processed)
}

pub async fn retry_delivery(db: &DatabaseConnection, delivery_id: &str) -> Result<bool, String> {
    let Some(existing) = webhook_deliveries::Entity::find_by_id(delivery_id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if existing.status == "running" {
        return Ok(false);
    }
    let now = Utc::now();
    let res = webhook_deliveries::Entity::update_many()
        .col_expr(webhook_deliveries::Column::Status, Expr::value("pending"))
        .col_expr(webhook_deliveries::Column::Attempts, Expr::value(0i32))
        .col_expr(
            webhook_deliveries::Column::LastError,
            Expr::value(Option::<String>::None),
        )
        .col_expr(
            webhook_deliveries::Column::ResponseStatus,
            Expr::value(Option::<i32>::None),
        )
        .col_expr(webhook_deliveries::Column::NextAttemptAt, Expr::value(now))
        .col_expr(webhook_deliveries::Column::UpdatedAt, Expr::value(now))
        .filter(webhook_deliveries::Column::Id.eq(delivery_id.to_string()))
        .filter(webhook_deliveries::Column::Status.ne("running"))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.rows_affected > 0)
}

/// Trips or resets the manual circuit breaker for an endpoint.
pub async fn set_circuit_breaker(
    db: &DatabaseConnection,
    endpoint_id: &str,
    trip: bool,
) -> Result<bool, String> {
    let now = Utc::now();
    let val = if trip { Some(now) } else { None };
    let res = webhook_endpoints::Entity::update_many()
        .col_expr(webhook_endpoints::Column::CircuitBrokenAt, Expr::value(val))
        .col_expr(webhook_endpoints::Column::UpdatedAt, Expr::value(now))
        .filter(webhook_endpoints::Column::Id.eq(endpoint_id.to_string()))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    if res.rows_affected == 0 {
        return Ok(false);
    }
    if trip {
        let _ = webhook_deliveries::Entity::update_many()
            .col_expr(
                webhook_deliveries::Column::Status,
                Expr::value("circuit_open"),
            )
            .col_expr(
                webhook_deliveries::Column::LastError,
                Expr::value(Some("Webhook 已手动熔断".to_string())),
            )
            .col_expr(webhook_deliveries::Column::UpdatedAt, Expr::value(now))
            .filter(webhook_deliveries::Column::EndpointId.eq(endpoint_id.to_string()))
            .filter(webhook_deliveries::Column::Status.eq("pending"))
            .exec(db)
            .await;
    }
    Ok(true)
}

struct PipelineContext {
    root: Map<String, Value>,
    last_http_status: Option<i32>,
    verified_parent_emails: HashMap<String, String>,
    logs: Vec<Value>,
}

impl PipelineContext {
    fn new(event: &submission_events::Model, form: &forms::Model) -> Self {
        let mut root = Map::new();
        root.insert("event".to_string(), event.payload.clone());
        root.insert(
            "form".to_string(),
            json!({
                "id": form.id,
                "slug": form.slug,
                "name": form.name,
                "description": form.description,
                "group_id": form.group_id,
            }),
        );
        root.insert("vars".to_string(), json!({}));
        Self {
            root,
            last_http_status: None,
            verified_parent_emails: HashMap::new(),
            logs: Vec::new(),
        }
    }

    fn resolve_path(&self, path: &str) -> Option<&Value> {
        let mut parts = path.trim().split('.');
        let first = parts.next()?;
        let mut current = self
            .root
            .get(first)
            .or_else(|| self.root.get("vars").and_then(|v| v.get(first)))?;
        for segment in parts {
            current = match current {
                Value::Array(arr) => segment.parse::<usize>().ok().and_then(|idx| arr.get(idx))?,
                _ => current.get(segment)?,
            };
        }
        Some(current)
    }

    fn render_string_inner(
        &self,
        template: &str,
        allow_env: bool,
        html_escape_vars: bool,
    ) -> Result<String, String> {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            };
            let expr = after[..end].trim();
            if let Some(env_name) = expr.strip_prefix("env:") {
                if !allow_env {
                    return Err("此处不允许引用环境变量".to_string());
                }
                if !settings::valid_webhook_secret_env_name(env_name) {
                    return Err(format!("非法环境变量引用: {env_name}"));
                }
                let val = secret::read_secret(env_name)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| format!("环境变量未配置: {env_name}"))?;
                out.push_str(&val);
            } else if let Some(val) = self.resolve_path(expr) {
                let text = value_to_string(val);
                if html_escape_vars {
                    out.push_str(&escape_html(&text));
                } else {
                    out.push_str(&text);
                }
            }
            if out.len() > MAX_TEMPLATE_OUTPUT_BYTES {
                return Err("模板渲染输出超出 32KB 限制".to_string());
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        if out.len() > MAX_TEMPLATE_OUTPUT_BYTES {
            return Err("模板渲染输出超出 32KB 限制".to_string());
        }
        Ok(out)
    }

    fn render_string(&self, template: &str, allow_env: bool) -> Result<String, String> {
        self.render_string_inner(template, allow_env, false)
    }

    fn render_string_html_escaped(&self, template: &str) -> Result<String, String> {
        self.render_string_inner(template, false, true)
    }

    fn render_json(&self, value: &Value) -> Result<Value, String> {
        match value {
            Value::String(s) => {
                // If the entire string is a single `{{path}}` placeholder, preserve
                // its native JSON type (object/array/bool/number) when possible.
                let trimmed = s.trim();
                if trimmed.starts_with("{{")
                    && trimmed.ends_with("}}")
                    && trimmed[2..trimmed.len() - 2].find("{{").is_none()
                {
                    let expr = trimmed[2..trimmed.len() - 2].trim();
                    if !expr.starts_with("env:") {
                        if let Some(found) = self.resolve_path(expr) {
                            return Ok(found.clone());
                        }
                    }
                }
                Ok(Value::String(self.render_string(s, false)?))
            }
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.render_json(item)?);
                }
                Ok(Value::Array(out))
            }
            Value::Object(map) => {
                let mut out = Map::new();
                for (k, v) in map {
                    out.insert(k.clone(), self.render_json(v)?);
                }
                Ok(Value::Object(out))
            }
            other => Ok(other.clone()),
        }
    }
}

fn value_to_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Verifies that a target form belongs to the webhook endpoint's authorized scope.
fn form_in_endpoint_scope(endpoint: &webhook_endpoints::Model, form: &forms::Model) -> bool {
    if let Some(fid) = &endpoint.form_id {
        return fid == &form.id;
    }
    if let Some(gid) = &endpoint.group_id {
        return form.group_id.as_deref() == Some(gid.as_str());
    }
    false
}

/// Projects a submission payload according to the webhook endpoint's field permissions
/// and optional action-level field subset.
fn filter_submission_payload(
    schema: Option<&FormSchema>,
    payload: &Map<String, Value>,
    perms: &HashSet<String>,
    requested_fields: Option<&HashSet<String>>,
) -> Map<String, Value> {
    let allow_private = perms.contains(PERM_FIELDS_PRIVATE);
    let allow_admin = perms.contains(PERM_FIELDS_ADMIN_ONLY);
    let mut out = Map::new();

    if let Some(schema) = schema {
        for field in &schema.fields {
            if let Some(req) = requested_fields {
                if !req.contains(&field.name) {
                    continue;
                }
            }
            let permitted = if field.public {
                true
            } else if field.admin_only {
                allow_admin
            } else {
                allow_private
            };
            if !permitted {
                continue;
            }
            if field.derived.is_some() {
                if let Some(val) = schema::derived_value(field, payload) {
                    out.insert(field.name.clone(), val);
                }
            } else if let Some(val) = payload.get(&field.name) {
                if !val.is_null() {
                    out.insert(field.name.clone(), val.clone());
                }
            }
        }
    }
    out
}

fn format_payload_text(schema: Option<&FormSchema>, filtered: &Map<String, Value>) -> String {
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    if let Some(schema) = schema {
        for field in &schema.fields {
            if let Some(val) = filtered.get(&field.name) {
                seen.insert(field.name.as_str());
                lines.push(format!(
                    "{}: {}",
                    field.label_or_name(),
                    value_to_string(val)
                ));
            }
        }
    }
    for (k, v) in filtered {
        if !seen.contains(k.as_str()) {
            lines.push(format!("{k}: {}", value_to_string(v)));
        }
    }
    lines.join("\n")
}

/// Extracts a verified author email from an existing parent submission ONLY when:
/// 1. The parent submission is not deleted and its status is NOT `new` (i.e. confirmed/reviewed).
/// 2. The form schema defines an `email`-typed non-admin field and its value is a valid email.
fn extract_verified_author_email(
    schema: Option<&FormSchema>,
    parent: &submissions::Model,
) -> Option<String> {
    if parent.deleted_at.is_some() || parent.status == statuses::UNREAD {
        return None;
    }
    let map = parent.payload.as_object()?;
    let schema = schema?;
    for field in &schema.fields {
        if field.admin_only || field.kind != "email" {
            continue;
        }
        if let Some(raw) = map.get(&field.name).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && !trimmed.contains([',', ';'])
                && email::validate_recipients(trimmed)
                    .map(|list| list.len() == 1)
                    .unwrap_or(false)
            {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn build_submission_view(
    sub: &submissions::Model,
    form_schema: Option<&FormSchema>,
    perms: &HashSet<String>,
    requested_fields: Option<&HashSet<String>>,
    include_verified_author_email: bool,
) -> Value {
    let raw_map = sub.payload.as_object().cloned().unwrap_or_default();
    let filtered = filter_submission_payload(form_schema, &raw_map, perms, requested_fields);
    let payload_text = format_payload_text(form_schema, &filtered);
    let payload_json = serde_json::to_string(&filtered).unwrap_or_else(|_| "{}".to_string());
    let mut obj = Map::new();
    obj.insert("id".to_string(), json!(sub.id));
    obj.insert("form_id".to_string(), json!(sub.form_id));
    obj.insert("group_id".to_string(), json!(sub.group_id));
    obj.insert("status".to_string(), json!(sub.status));
    obj.insert("version".to_string(), json!(sub.version));
    obj.insert("created_at".to_string(), json!(sub.created_at));
    obj.insert("updated_at".to_string(), json!(sub.updated_at));
    obj.insert("payload".to_string(), Value::Object(filtered));
    obj.insert("payload_text".to_string(), Value::String(payload_text));
    obj.insert("payload_json".to_string(), Value::String(payload_json));
    if include_verified_author_email {
        if let Some(addr) = extract_verified_author_email(form_schema, sub) {
            obj.insert("author_email".to_string(), Value::String(addr));
        }
    }
    Value::Object(obj)
}

fn value_is_present(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(arr)) => !arr.is_empty(),
        _ => true,
    }
}

fn normalized_value_string(val: &Value, normalize: &str) -> String {
    let raw = value_to_string(val);
    if normalize == "email" {
        raw.trim().to_ascii_lowercase()
    } else {
        raw
    }
}

struct SignedHttpResult {
    status: i32,
    body: String,
    json: Option<Value>,
}

enum SignedHttpError {
    Timeout(String),
    Transient(String),
}

async fn execute_signed_http_action(
    ctx: &PipelineContext,
    cfg: &Map<String, Value>,
    default_body: Value,
    base_headers: Vec<(String, String)>,
    timeout: Duration,
) -> std::result::Result<SignedHttpResult, SignedHttpError> {
    let raw_url = cfg
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let mut url = settings::validate_webhook_url(raw_url).map_err(SignedHttpError::Transient)?;
    let method_str = cfg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("POST")
        .trim()
        .to_ascii_uppercase();
    let method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|_| SignedHttpError::Transient(format!("无效 HTTP 方法: {method_str}")))?;

    if let Some(query) = cfg.get("query").and_then(Value::as_object) {
        for (k, v) in query {
            let raw = v.as_str().unwrap_or("");
            // Never expand `{{env:*}}` into URL query strings (prevents secret leakage into logs/proxies).
            let rendered = ctx
                .render_string(raw, false)
                .map_err(SignedHttpError::Transient)?;
            if rendered.chars().any(char::is_control) {
                return Err(SignedHttpError::Transient(format!(
                    "query 参数 {k} 渲染结果包含控制字符"
                )));
            }
            url.query_pairs_mut().append_pair(k, &rendered);
        }
    }

    let body_type = cfg
        .get("body_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("json");
    let (body_bytes, content_type) = if method == reqwest::Method::GET {
        (Vec::new(), "application/json".to_string())
    } else {
        match body_type {
            "json" => {
                let rendered = match cfg.get("body") {
                    Some(b) if !b.is_null() => ctx.render_json(b),
                    _ => Ok(default_body),
                }
                .map_err(SignedHttpError::Transient)?;
                let bytes = serde_json::to_vec(&rendered).map_err(|e| {
                    SignedHttpError::Transient(format!("无法序列化 HTTP 请求体: {e}"))
                })?;
                (bytes, "application/json".to_string())
            }
            "form" => {
                let rendered = match cfg.get("body") {
                    Some(b) if !b.is_null() => ctx.render_json(b),
                    _ => Ok(default_body),
                }
                .map_err(SignedHttpError::Transient)?;
                let Some(obj) = rendered.as_object() else {
                    return Err(SignedHttpError::Transient(
                        "body_type=form 时 body 必须是对象".to_string(),
                    ));
                };
                let mut serializer = url::form_urlencoded::Serializer::new(String::new());
                for (k, v) in obj {
                    // Serialize nested objects/arrays cleanly as JSON strings so
                    // structured fields like Aliyun `ServiceParameters` cannot
                    // suffer JSON injection from untrusted user submissions.
                    let value = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        Value::Null => String::new(),
                        Value::Object(_) | Value::Array(_) => {
                            serde_json::to_string(v).map_err(|e| {
                                SignedHttpError::Transient(format!(
                                    "无法将 form 字段 {k} 序列化为 JSON: {e}"
                                ))
                            })?
                        }
                    };
                    serializer.append_pair(k, &value);
                }
                (
                    serializer.finish().into_bytes(),
                    "application/x-www-form-urlencoded".to_string(),
                )
            }
            "raw" => {
                let rendered = cfg
                    .get("body")
                    .and_then(Value::as_str)
                    .map(|s| ctx.render_string(s, false))
                    .transpose()
                    .map_err(SignedHttpError::Transient)?
                    .unwrap_or_default();
                let ct = cfg
                    .get("content_type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("text/plain");
                if ct.len() > 128
                    || ct.chars().any(char::is_control)
                    || HeaderValue::from_str(ct).is_err()
                {
                    return Err(SignedHttpError::Transient(
                        "signed_http_request content_type 无效".to_string(),
                    ));
                }
                (rendered.into_bytes(), ct.to_string())
            }
            _ => {
                return Err(SignedHttpError::Transient(
                    "body_type 仅支持 json/form/raw".to_string(),
                ))
            }
        }
    };
    if body_bytes.len() > MAX_HTTP_REQUEST_BYTES {
        return Err(SignedHttpError::Transient(
            "HTTP 请求体超出 256KB 限制".to_string(),
        ));
    }

    let mut headers = base_headers;
    if let Some(headers_map) = cfg.get("headers").and_then(Value::as_object) {
        for (k, v) in headers_map {
            if is_reserved_http_header(k) {
                return Err(SignedHttpError::Transient(format!(
                    "禁止覆盖保留请求头: {k}"
                )));
            }
            let raw = v.as_str().unwrap_or("");
            let rendered = ctx
                .render_string(raw, true)
                .map_err(SignedHttpError::Transient)?;
            if rendered.chars().any(char::is_control) {
                return Err(SignedHttpError::Transient(format!(
                    "请求头 {k} 渲染结果包含控制字符"
                )));
            }
            HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| SignedHttpError::Transient(format!("无效请求头名称: {k}")))?;
            headers.push((k.clone(), rendered));
        }
    }

    let signing_cfg = cfg
        .get("signing")
        .ok_or_else(|| SignedHttpError::Transient("缺少 signing 配置".to_string()))?;
    let mut signable = SignableRequest {
        method: method_str,
        url,
        headers,
        body: body_bytes,
        content_type,
    };
    signing::apply_signing(signing_cfg, &mut signable).map_err(SignedHttpError::Transient)?;

    let client = shared_http_client().map_err(SignedHttpError::Transient)?;
    let mut req = client
        .request(method.clone(), signable.url)
        .timeout(timeout);
    for (name, value) in &signable.headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| SignedHttpError::Transient("无效签名请求头名称".to_string()))?;
        let value = HeaderValue::from_str(value)
            .map_err(|_| SignedHttpError::Transient("无效签名请求头值".to_string()))?;
        req = req.header(name, value);
    }
    if method != reqwest::Method::GET {
        req = req
            .header(reqwest::header::CONTENT_TYPE, signable.content_type)
            .body(signable.body);
    }

    // Strip URL from reqwest errors so signed query parameters (e.g. Aliyun
    // AccessKeyId / Signature) never leak into delivery or pre-hook error logs.
    let mut resp = match req.send().await {
        Ok(r) => r,
        Err(e) if e.is_timeout() => {
            return Err(SignedHttpError::Timeout(format!(
                "HTTP 请求超时: {}",
                e.without_url()
            )))
        }
        Err(e) => {
            return Err(SignedHttpError::Transient(format!(
                "HTTP 请求失败: {}",
                e.without_url()
            )))
        }
    };
    let status = resp.status().as_u16() as i32;
    let mut buf = Vec::new();
    while let Some(chunk) = match resp.chunk().await {
        Ok(c) => c,
        Err(e) if e.is_timeout() => {
            return Err(SignedHttpError::Timeout(format!(
                "读取响应超时: {}",
                e.without_url()
            )))
        }
        Err(e) => {
            return Err(SignedHttpError::Transient(format!(
                "读取响应失败: {}",
                e.without_url()
            )))
        }
    } {
        let remaining = MAX_HTTP_RESPONSE_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    let body = String::from_utf8_lossy(&buf).to_string();
    let json = serde_json::from_str(&body).ok();
    Ok(SignedHttpResult { status, body, json })
}

fn evaluate_condition(ctx: &PipelineContext, cfg: &Map<String, Value>) -> bool {
    let path = cfg
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let op = cfg
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("exists");
    let normalize = cfg
        .get("normalize")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("none");

    // `value_path` resolves strictly from the in-memory pipeline context (never env).
    let expected = match cfg
        .get("value_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(vp) => ctx.resolve_path(vp),
        None => cfg.get("value"),
    };
    let actual = ctx.resolve_path(path);
    let actual_present = value_is_present(actual);
    let expected_present = value_is_present(expected);

    match op {
        "exists" => actual_present,
        "not_exists" => !actual_present,
        "equals" => {
            if actual_present && expected_present {
                normalized_value_string(actual.unwrap(), normalize)
                    == normalized_value_string(expected.unwrap(), normalize)
            } else {
                false
            }
        }
        "not_equals" => {
            if actual_present && expected_present {
                normalized_value_string(actual.unwrap(), normalize)
                    != normalized_value_string(expected.unwrap(), normalize)
            } else {
                false
            }
        }
        "contains" => match (actual, expected) {
            (Some(Value::Array(arr)), Some(e)) if expected_present => {
                let needle = normalized_value_string(e, normalize);
                arr.iter()
                    .any(|item| normalized_value_string(item, normalize) == needle)
            }
            (Some(a), Some(e)) if actual_present && expected_present => {
                normalized_value_string(a, normalize)
                    .contains(&normalized_value_string(e, normalize))
            }
            _ => false,
        },
        "in" => match (actual, expected) {
            (Some(a), Some(Value::Array(arr))) if actual_present => {
                let actual_str = normalized_value_string(a, normalize);
                arr.iter()
                    .any(|item| normalized_value_string(item, normalize) == actual_str)
            }
            _ => false,
        },
        "gt" | "lt" => {
            let a_num = actual.and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .or_else(|| v.as_array().map(|arr| arr.len() as f64))
            });
            let e_num = expected.and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
            });
            match (a_num, e_num) {
                (Some(a), Some(e)) if op == "gt" => a > e,
                (Some(a), Some(e)) => a < e,
                _ => false,
            }
        }
        _ => false,
    }
}

fn resolve_secret_value(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Some(env_name) = trimmed.strip_prefix("env:") {
        if !settings::valid_webhook_secret_env_name(env_name) {
            return Err(format!("非法密钥环境变量名: {env_name}"));
        }
        secret::read_secret(env_name)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("密钥环境变量未设置: {env_name}"))
    } else {
        Ok(trimmed.to_string())
    }
}

async fn write_webhook_audit(
    db: &DatabaseConnection,
    endpoint_id: &str,
    action: &str,
    target_type: &str,
    target_id: &str,
    detail: &str,
) {
    let _ = audit_logs::Entity::insert(audit_logs::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        admin_id: Set(format!("webhook:{endpoint_id}")),
        action: Set(action.to_string()),
        target_type: Set(target_type.to_string()),
        target_id: Set(Some(target_id.to_string())),
        detail: Set(Some(detail.chars().take(1000).collect())),
        created_at: Set(Utc::now()),
    })
    .exec(db)
    .await;
}

async fn execute_claimed_delivery(
    db: &DatabaseConnection,
    cache_opt: Option<&loco_rs::cache::Cache>,
    delivery: &webhook_deliveries::Model,
    lease_token: DateTime<Utc>,
) -> Result<(), String> {
    let Some(endpoint) = webhook_endpoints::Entity::find_by_id(delivery.endpoint_id.clone())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "skipped",
            None,
            Some("Webhook 已删除"),
            None,
        )
        .await?;
        return Ok(());
    };
    if endpoint.circuit_broken_at.is_some() {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "circuit_open",
            None,
            Some("Webhook 处于熔断状态"),
            None,
        )
        .await?;
        return Ok(());
    }
    if !endpoint.enabled {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "skipped",
            None,
            Some("Webhook 已停用"),
            None,
        )
        .await?;
        return Ok(());
    }

    let Some(event) = submission_events::Entity::find_by_id(delivery.event_id.clone())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "failed",
            None,
            Some("事件记录不存在"),
            None,
        )
        .await?;
        return Ok(());
    };
    let Some(form) = forms::Entity::find_by_id(delivery.form_id.clone())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "failed",
            None,
            Some("表单不存在"),
            None,
        )
        .await?;
        return Ok(());
    };
    if !form_in_endpoint_scope(&endpoint, &form) {
        mark_delivery_terminal(
            db,
            delivery,
            lease_token,
            "failed",
            None,
            Some("跨表单访问被拒绝：目标表单不在 Webhook 授权范围内"),
            None,
        )
        .await?;
        return Ok(());
    }

    let actions = webhook_actions::Entity::find()
        .filter(webhook_actions::Column::EndpointId.eq(&endpoint.id))
        .filter(webhook_actions::Column::Enabled.eq(true))
        .order_by_asc(webhook_actions::Column::Position)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let mut ctx = PipelineContext::new(&event, &form);
    let outcome = run_pipeline(
        db, cache_opt, &endpoint, &event, delivery, &form, &actions, &mut ctx,
    )
    .await;

    let log_value = Some(Value::Array(ctx.logs));
    match outcome {
        Ok(()) => {
            mark_delivery_terminal(
                db,
                delivery,
                lease_token,
                "succeeded",
                ctx.last_http_status,
                None,
                log_value,
            )
            .await
        }
        Err(err) => {
            let attempts = delivery.attempts + 1;
            let max_attempts = endpoint.max_attempts.clamp(1, 10);
            let backoff = i64::from(endpoint.backoff_secs.clamp(5, 3600));
            let truncated: String = err.chars().take(MAX_ERROR_CHARS).collect();
            let now = Utc::now();
            let (next_status, next_attempt_at) = if attempts >= max_attempts {
                ("failed", now)
            } else {
                (
                    "pending",
                    now + ChronoDuration::seconds(backoff * i64::from(attempts)),
                )
            };
            webhook_deliveries::Entity::update_many()
                .col_expr(webhook_deliveries::Column::Status, Expr::value(next_status))
                .col_expr(webhook_deliveries::Column::Attempts, Expr::value(attempts))
                .col_expr(
                    webhook_deliveries::Column::ResponseStatus,
                    Expr::value(ctx.last_http_status),
                )
                .col_expr(
                    webhook_deliveries::Column::LastError,
                    Expr::value(Some(truncated)),
                )
                .col_expr(
                    webhook_deliveries::Column::ExecutionLog,
                    Expr::value(log_value),
                )
                .col_expr(
                    webhook_deliveries::Column::NextAttemptAt,
                    Expr::value(next_attempt_at),
                )
                .col_expr(webhook_deliveries::Column::UpdatedAt, Expr::value(now))
                .filter(webhook_deliveries::Column::Id.eq(&delivery.id))
                .filter(webhook_deliveries::Column::Status.eq("running"))
                .filter(webhook_deliveries::Column::NextAttemptAt.eq(lease_token))
                .exec(db)
                .await
                .map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

async fn mark_delivery_terminal(
    db: &DatabaseConnection,
    delivery: &webhook_deliveries::Model,
    lease_token: DateTime<Utc>,
    status: &str,
    response_status: Option<i32>,
    last_error: Option<&str>,
    execution_log: Option<Value>,
) -> Result<(), String> {
    let now = Utc::now();
    webhook_deliveries::Entity::update_many()
        .col_expr(webhook_deliveries::Column::Status, Expr::value(status))
        .col_expr(
            webhook_deliveries::Column::Attempts,
            Expr::value(delivery.attempts + 1),
        )
        .col_expr(
            webhook_deliveries::Column::ResponseStatus,
            Expr::value(response_status),
        )
        .col_expr(
            webhook_deliveries::Column::LastError,
            Expr::value(last_error.map(|s| s.chars().take(MAX_ERROR_CHARS).collect::<String>())),
        )
        .col_expr(
            webhook_deliveries::Column::ExecutionLog,
            Expr::value(execution_log),
        )
        .col_expr(webhook_deliveries::Column::NextAttemptAt, Expr::value(now))
        .col_expr(webhook_deliveries::Column::UpdatedAt, Expr::value(now))
        .filter(webhook_deliveries::Column::Id.eq(&delivery.id))
        .filter(webhook_deliveries::Column::Status.eq("running"))
        .filter(webhook_deliveries::Column::NextAttemptAt.eq(lease_token))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_pipeline(
    db: &DatabaseConnection,
    cache_opt: Option<&loco_rs::cache::Cache>,
    endpoint: &webhook_endpoints::Model,
    event: &submission_events::Model,
    delivery: &webhook_deliveries::Model,
    form: &forms::Model,
    actions: &[webhook_actions::Model],
    ctx: &mut PipelineContext,
) -> Result<(), String> {
    let perms = endpoint_permissions(endpoint);
    let form_settings = FormSettings::from_value(&form.settings);
    let form_schema = schema::parse_schema(&form.schema).ok();
    let mut skip_next = false;

    for action in actions {
        if skip_next {
            skip_next = false;
            ctx.logs.push(json!({
                "position": action.position,
                "action_type": action.action_type,
                "status": "skipped",
            }));
            continue;
        }
        let cfg = action.config.as_object().cloned().unwrap_or_default();
        match action.action_type.as_str() {
            "read_submission" => {
                let target_id = match cfg.get("submission_id").and_then(Value::as_str) {
                    Some(tpl) if !tpl.trim().is_empty() => ctx.render_string(tpl, false)?,
                    _ => delivery.submission_id.clone(),
                };
                let Some(sub) = submissions::Entity::find_by_id(target_id.clone())
                    .one(db)
                    .await
                    .map_err(|e| e.to_string())?
                else {
                    return Err(format!("read_submission: 提交 {target_id} 不存在"));
                };
                let target_form = if sub.form_id == form.id {
                    form.clone()
                } else {
                    let Some(other) = forms::Entity::find_by_id(sub.form_id.clone())
                        .one(db)
                        .await
                        .map_err(|e| e.to_string())?
                    else {
                        return Err("read_submission: 目标表单不存在".to_string());
                    };
                    if !form_in_endpoint_scope(endpoint, &other) {
                        return Err("read_submission: 跨表单读取被拒绝".to_string());
                    }
                    other
                };
                if sub.deleted_at.is_some() {
                    return Err("read_submission: 目标提交已删除".to_string());
                }
                let t_settings = FormSettings::from_value(&target_form.settings);
                if !statuses::can_webhook_read(&t_settings, &sub.status) {
                    return Err(format!(
                        "read_submission: 状态 {} 不允许 Webhook 读取",
                        sub.status
                    ));
                }
                let t_schema = schema::parse_schema(&target_form.schema).ok();
                let req_fields = cfg.get("fields").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect::<HashSet<_>>()
                });
                let view = build_submission_view(
                    &sub,
                    t_schema.as_ref(),
                    &perms,
                    req_fields.as_ref(),
                    false,
                );
                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("submission");
                ctx.verified_parent_emails.remove(out_key);
                ctx.root.insert(out_key.to_string(), view);
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "read_submission",
                    "status": "ok",
                    "as": out_key,
                    "submission_id": sub.id,
                }));
            }
            "read_parent_submission" => {
                let alias = match validate_parent_alias_key(&cfg)? {
                    Some(name) => name,
                    None => "parent".to_string(),
                };
                let parent_field = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("parent_id");
                let parent_id = if let Some(explicit) = cfg
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    ctx.render_string(explicit, false)?
                } else {
                    let current_sub =
                        submissions::Entity::find_by_id(delivery.submission_id.clone())
                            .one(db)
                            .await
                            .map_err(|e| e.to_string())?;
                    current_sub
                        .and_then(|s| {
                            s.payload
                                .get(parent_field)
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .map(ToString::to_string)
                        })
                        .unwrap_or_default()
                };
                if parent_id.is_empty() || parent_id == delivery.submission_id {
                    ctx.root.insert(alias.clone(), Value::Null);
                    ctx.verified_parent_emails.remove(&alias);
                    ctx.logs.push(json!({
                        "position": action.position,
                        "action_type": "read_parent_submission",
                        "status": "ok",
                        "as": alias,
                        "found": false,
                    }));
                    continue;
                }
                let parent = submissions::Entity::find_by_id(parent_id.clone())
                    .filter(submissions::Column::FormId.eq(&form.id))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .one(db)
                    .await
                    .map_err(|e| e.to_string())?;
                match parent {
                    Some(p) if statuses::can_webhook_read(&form_settings, &p.status) => {
                        let verified_email =
                            extract_verified_author_email(form_schema.as_ref(), &p);
                        if let Some(addr) = verified_email {
                            ctx.verified_parent_emails.insert(alias.clone(), addr);
                        } else {
                            ctx.verified_parent_emails.remove(&alias);
                        }
                        let allow_author_email = perms.contains(PERM_EMAIL_VERIFIED_AUTHOR);
                        let view = build_submission_view(
                            &p,
                            form_schema.as_ref(),
                            &perms,
                            None,
                            allow_author_email,
                        );
                        ctx.root.insert(alias.clone(), view);
                        ctx.logs.push(json!({
                            "position": action.position,
                            "action_type": "read_parent_submission",
                            "status": "ok",
                            "as": alias,
                            "found": true,
                            "parent_id": p.id,
                        }));
                    }
                    _ => {
                        ctx.root.insert(alias.clone(), Value::Null);
                        ctx.verified_parent_emails.remove(&alias);
                        ctx.logs.push(json!({
                            "position": action.position,
                            "action_type": "read_parent_submission",
                            "status": "ok",
                            "as": alias,
                            "found": false,
                        }));
                    }
                }
            }
            "query_submissions" => {
                let target_form_id = match cfg
                    .get("form_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => ctx.render_string(tpl, false)?,
                    None => form.id.clone(),
                };
                let target_form = if target_form_id == form.id {
                    form.clone()
                } else {
                    let Some(other) = forms::Entity::find_by_id(target_form_id.clone())
                        .one(db)
                        .await
                        .map_err(|e| e.to_string())?
                    else {
                        return Err("query_submissions: 目标表单不存在".to_string());
                    };
                    if !form_in_endpoint_scope(endpoint, &other) {
                        return Err("query_submissions: 跨表单查询被拒绝".to_string());
                    }
                    other
                };
                let t_settings = FormSettings::from_value(&target_form.settings);
                let t_schema = schema::parse_schema(&target_form.schema).ok();
                let readable_statuses: Vec<String> = statuses::views(&t_settings)
                    .into_iter()
                    .filter(|s| s.webhook_read)
                    .map(|s| s.key)
                    .collect();

                let status_filter = match cfg
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => {
                        let s = ctx.render_string(tpl, false)?;
                        if !readable_statuses.iter().any(|k| k == &s) {
                            return Err(format!(
                                "query_submissions: 状态 {s} 不存在或不允许 Webhook 读取"
                            ));
                        }
                        Some(s)
                    }
                    None => None,
                };
                let parent_filter = match cfg
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => Some(ctx.render_string(tpl, false)?),
                    None => None,
                };
                let limit = cfg
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 50);

                let mut query = submissions::Entity::find()
                    .filter(submissions::Column::FormId.eq(&target_form.id))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .filter(submissions::Column::Status.is_in(readable_statuses));
                if let Some(sf) = status_filter {
                    query = query.filter(submissions::Column::Status.eq(sf));
                }
                // Fetch bounded candidates so structured payload filters (parent_id /
                // field_equals) run safely without raw SQL interpolation.
                let fetch_limit = if parent_filter.is_some() || cfg.contains_key("field_equals") {
                    200
                } else {
                    limit
                };
                let rows = query
                    .order_by_desc(submissions::Column::CreatedAt)
                    .order_by_desc(submissions::Column::Id)
                    .limit(fetch_limit)
                    .all(db)
                    .await
                    .map_err(|e| e.to_string())?;

                let mut rendered_field_eq: Vec<(String, String)> = Vec::new();
                if let Some(fe) = cfg.get("field_equals").and_then(Value::as_object) {
                    for (k, v) in fe.iter().take(5) {
                        let expected = ctx.render_string(&value_to_string(v), false)?;
                        rendered_field_eq.push((k.clone(), expected));
                    }
                }
                let parent_field = cfg
                    .get("parent_field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("parent_id");

                let mut matched = Vec::new();
                for row in rows {
                    let payload_map = row.payload.as_object();
                    if let Some(pid) = parent_filter.as_deref() {
                        let actual = payload_map
                            .and_then(|m| m.get(parent_field))
                            .map(value_to_string)
                            .unwrap_or_default();
                        if actual != pid {
                            continue;
                        }
                    }
                    let mut eq_ok = true;
                    for (k, expected) in &rendered_field_eq {
                        let actual = payload_map
                            .and_then(|m| m.get(k))
                            .map(value_to_string)
                            .unwrap_or_default();
                        if actual != *expected {
                            eq_ok = false;
                            break;
                        }
                    }
                    if !eq_ok {
                        continue;
                    }
                    matched.push(build_submission_view(
                        &row,
                        t_schema.as_ref(),
                        &perms,
                        None,
                        false,
                    ));
                    if matched.len() as u64 >= limit {
                        break;
                    }
                }
                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("submissions");
                let count = matched.len();
                ctx.verified_parent_emails.remove(out_key);
                ctx.root.insert(out_key.to_string(), Value::Array(matched));
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "query_submissions",
                    "status": "ok",
                    "count": count,
                }));
            }
            "condition" => {
                let passed = evaluate_condition(ctx, &cfg);
                let on_false = cfg
                    .get("on_false")
                    .and_then(Value::as_str)
                    .unwrap_or("stop");
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "condition",
                    "status": "ok",
                    "passed": passed,
                }));
                if !passed {
                    if on_false == "skip_next" {
                        skip_next = true;
                    } else {
                        return Ok(());
                    }
                }
            }
            "render_template" => {
                let output = cfg
                    .get("output")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("rendered");
                let tpl = cfg.get("template").and_then(Value::as_str).unwrap_or("");
                let rendered = ctx.render_string(tpl, false)?;
                if let Some(vars) = ctx.root.get_mut("vars").and_then(Value::as_object_mut) {
                    vars.insert(output.to_string(), Value::String(rendered));
                }
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "render_template",
                    "status": "ok",
                    "output": output,
                }));
            }
            "send_email" => {
                if cfg.contains_key("from") {
                    return Err("send_email 禁止指定 From".to_string());
                }
                let Some(to_val) = cfg.get("to") else {
                    return Err("send_email 缺少收件人 to".to_string());
                };
                let is_array = to_val.is_array();
                let dedupe = cfg
                    .get("dedupe_recipients")
                    .and_then(Value::as_bool)
                    .unwrap_or(is_array);

                let raw_entries: Vec<&str> = match to_val {
                    Value::String(s) => vec![s.as_str()],
                    Value::Array(items) => {
                        if items.len() > MAX_EMAIL_RECIPIENTS {
                            return Err(format!(
                                "send_email 收件人数组最多 {MAX_EMAIL_RECIPIENTS} 个地址"
                            ));
                        }
                        let mut list = Vec::with_capacity(items.len());
                        for item in items {
                            let Some(s) = item.as_str() else {
                                return Err("send_email 收件人数组的每一项必须是字符串".to_string());
                            };
                            list.push(s);
                        }
                        list
                    }
                    _ => return Err("send_email 的 to 必须是字符串或字符串数组".to_string()),
                };

                let mut raw_candidates: Vec<String> = Vec::new();
                let mut skipped_count = 0usize;
                let mut deduped_count = 0usize;

                for entry in raw_entries {
                    let trimmed = entry.trim();
                    if trimmed.is_empty() {
                        skipped_count += 1;
                        continue;
                    }
                    if let Some(alias) = parse_verified_parent_email_placeholder(trimmed) {
                        if !perms.contains(PERM_EMAIL_VERIFIED_AUTHOR) {
                            return Err("send_email: 缺少 email:verified_author 权限".to_string());
                        }
                        if let Some(addr) = ctx.verified_parent_emails.get(alias) {
                            raw_candidates.push(addr.clone());
                        } else {
                            skipped_count += 1;
                        }
                    } else if trimmed.contains("{{") {
                        return Err("send_email 收件人不允许使用未授权的动态模板变量".to_string());
                    } else {
                        for piece in trimmed.split([',', ';']) {
                            let piece = piece.trim();
                            if piece.is_empty() {
                                continue;
                            }
                            raw_candidates.push(piece.to_string());
                        }
                    }
                }

                let mut final_recipients: Vec<String> = Vec::new();
                let mut seen_lower: HashSet<String> = HashSet::new();
                for candidate in raw_candidates {
                    let trimmed = candidate.trim();
                    if trimmed.is_empty() {
                        skipped_count += 1;
                        continue;
                    }
                    if trimmed.contains([',', ';'])
                        || !email::validate_recipients(trimmed)
                            .map(|list| list.len() == 1)
                            .unwrap_or(false)
                    {
                        skipped_count += 1;
                        continue;
                    }
                    if dedupe {
                        let lower = trimmed.to_ascii_lowercase();
                        if !seen_lower.insert(lower.clone()) {
                            deduped_count += 1;
                            continue;
                        }
                        final_recipients.push(lower);
                    } else {
                        final_recipients.push(trimmed.to_string());
                    }
                }

                if final_recipients.len() > MAX_EMAIL_RECIPIENTS {
                    return Err(format!(
                        "send_email 收件人总数不能超过 {MAX_EMAIL_RECIPIENTS} 个"
                    ));
                }

                if final_recipients.is_empty() {
                    ctx.logs.push(json!({
                        "position": action.position,
                        "action_type": "send_email",
                        "status": "skipped",
                        "reason": "no_recipients",
                        "recipient_count": 0,
                        "skipped_count": skipped_count,
                        "deduped_count": deduped_count,
                        "outbox_ids": [],
                    }));
                    continue;
                }

                if !ratelimit::allow(
                    &format!("webhook_email:{}", endpoint.id),
                    30,
                    Duration::from_secs(60),
                ) {
                    return Err("send_email 触发速率限制，请稍后重试".to_string());
                }

                let subject_tpl = cfg.get("subject").and_then(Value::as_str).unwrap_or("");
                let content_tpl = cfg.get("content").and_then(Value::as_str).unwrap_or("");
                let format = cfg.get("format").and_then(Value::as_str).unwrap_or("text");
                let subject = ctx.render_string(subject_tpl, false)?;
                let clean_subject = email::sanitize_header_text(&subject);
                // Always HTML-escape interpolated template variables when format == "html"
                // so untrusted submission data can never inject tags or attributes into emails.
                let content = if format.trim().eq_ignore_ascii_case("html") {
                    ctx.render_string_html_escaped(content_tpl)?
                } else {
                    ctx.render_string(content_tpl, false)?
                };

                // Idempotent retry guard: skip recipients that already have an outbox row
                // for the same (form_id, submission_id, recipient, subject) so webhook retries
                // never send duplicate emails to the same recipient.
                let existing_rows = email_outbox::Entity::find()
                    .filter(email_outbox::Column::FormId.eq(&form.id))
                    .filter(email_outbox::Column::SubmissionId.eq(&delivery.submission_id))
                    .all(db)
                    .await
                    .map_err(|e| e.to_string())?;
                let existing_keys: HashSet<String> = existing_rows
                    .into_iter()
                    .filter(|row| row.subject == clean_subject)
                    .flat_map(|row| {
                        row.recipients
                            .split([',', ';'])
                            .map(|s| s.trim().to_ascii_lowercase())
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                    })
                    .collect();

                let mut outbox_ids: Vec<String> = Vec::new();
                for recipient in &final_recipients {
                    if existing_keys.contains(&recipient.to_ascii_lowercase()) {
                        deduped_count += 1;
                        continue;
                    }
                    if let Some(oid) = email::enqueue_generic(
                        db,
                        email::GenericEmail {
                            form_id: &form.id,
                            submission_id: &delivery.submission_id,
                            to: recipient,
                            subject: &subject,
                            content: &content,
                            format,
                        },
                    )
                    .await?
                    {
                        outbox_ids.push(oid);
                    }
                }

                // Never log full recipient email addresses in audit or execution logs.
                write_webhook_audit(
                    db,
                    &endpoint.id,
                    "send_email",
                    "submission",
                    &delivery.submission_id,
                    &format!(
                        "recipient_count={}, skipped={}, deduped={}, outbox_ids={}",
                        outbox_ids.len(),
                        skipped_count,
                        deduped_count,
                        outbox_ids.join(",")
                    ),
                )
                .await;
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "send_email",
                    "status": if outbox_ids.is_empty() { "skipped" } else { "ok" },
                    "recipient_count": outbox_ids.len(),
                    "skipped_count": skipped_count,
                    "deduped_count": deduped_count,
                    "outbox_ids": outbox_ids,
                }));
            }
            "set_status" | "archive" => {
                let target_status = if action.action_type == "archive" {
                    statuses::ARCHIVED.to_string()
                } else {
                    let tpl = cfg.get("status").and_then(Value::as_str).unwrap_or("");
                    ctx.render_string(tpl, false)?.trim().to_string()
                };
                let reason = match cfg.get("reason").and_then(Value::as_str) {
                    Some(tpl) if !tpl.trim().is_empty() => Some(ctx.render_string(tpl, false)?),
                    _ => None,
                };
                let target_sub_id = match cfg
                    .get("submission_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => ctx.render_string(tpl, false)?,
                    None => delivery.submission_id.clone(),
                };
                let Some(current) = submissions::Entity::find_by_id(target_sub_id.clone())
                    .one(db)
                    .await
                    .map_err(|e| e.to_string())?
                else {
                    return Err(format!("提交不存在: {target_sub_id}"));
                };
                let target_form = if current.form_id == form.id {
                    form.clone()
                } else {
                    let Some(other) = forms::Entity::find_by_id(current.form_id.clone())
                        .one(db)
                        .await
                        .map_err(|e| e.to_string())?
                    else {
                        return Err("目标表单不存在".to_string());
                    };
                    if !form_in_endpoint_scope(endpoint, &other) {
                        return Err("跨表单状态修改被拒绝".to_string());
                    }
                    other
                };
                let target_form_settings = FormSettings::from_value(&target_form.settings);
                if !statuses::allowed(&target_form_settings, &target_status) {
                    return Err(format!("目标状态不存在: {target_status}"));
                }
                if current.deleted_at.is_some() {
                    return Err("已删除的提交不能修改状态".to_string());
                }
                let old_status = current.status.clone();
                if old_status != target_status {
                    let now = Utc::now();
                    let next_version = current.version + 1;
                    let tx = db.begin().await.map_err(|e| e.to_string())?;
                    let res = submissions::Entity::update_many()
                        .col_expr(
                            submissions::Column::Status,
                            Expr::value(target_status.clone()),
                        )
                        .col_expr(submissions::Column::Version, Expr::value(next_version))
                        .col_expr(submissions::Column::StatusUpdatedAt, Expr::value(Some(now)))
                        .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
                        .filter(submissions::Column::Id.eq(&current.id))
                        .filter(submissions::Column::Version.eq(current.version))
                        .filter(submissions::Column::DeletedAt.is_null())
                        .exec(&tx)
                        .await
                        .map_err(|e| e.to_string())?;
                    if res.rows_affected == 0 {
                        return Err("提交版本发生并发冲突，将稍后重试".to_string());
                    }
                    let delta = i64::from(target_status == statuses::UNREAD)
                        - i64::from(old_status == statuses::UNREAD);
                    form_counters::adjust_pending(&tx, &current.form_id, delta).await;
                    let mut updated_model = current.clone();
                    updated_model.status = target_status.clone();
                    updated_model.version = next_version;
                    updated_model.updated_at = now;
                    updated_model.status_updated_at = Some(now);
                    events::record_status_change(
                        &tx,
                        &target_form,
                        &updated_model,
                        &old_status,
                        &target_status,
                        EventActor::webhook(endpoint.id.clone()),
                        reason.as_deref(),
                        event.chain_depth + 1,
                    )
                    .await?;
                    tx.commit().await.map_err(|e| e.to_string())?;
                    if let Some(c) = cache_opt {
                        cache::bump_form_results_with_cache(c, &current.form_id).await;
                    }
                    write_webhook_audit(
                        db,
                        &endpoint.id,
                        if target_status == statuses::ARCHIVED {
                            "archive"
                        } else {
                            "set_status"
                        },
                        "submission",
                        &current.id,
                        &format!(
                            "status: {old_status} -> {target_status}, delivery={}, idempotency={}",
                            delivery.id, delivery.idempotency_key
                        ),
                    )
                    .await;
                }
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": action.action_type,
                    "status": "ok",
                    "from": old_status,
                    "to": target_status,
                }));
            }
            "delete" => {
                if !perms.contains(PERM_SUBMISSIONS_DELETE) {
                    return Err("delete 动作未获得 submissions:delete 权限授权".to_string());
                }
                let Some(current) = submissions::Entity::find_by_id(delivery.submission_id.clone())
                    .one(db)
                    .await
                    .map_err(|e| e.to_string())?
                else {
                    return Err("目标提交不存在".to_string());
                };
                if current.form_id != form.id {
                    return Err("跨表单删除被拒绝".to_string());
                }
                if current.deleted_at.is_none() {
                    let now = Utc::now();
                    let next_version = current.version + 1;
                    let tx = db.begin().await.map_err(|e| e.to_string())?;
                    let res = submissions::Entity::update_many()
                        .col_expr(submissions::Column::DeletedAt, Expr::value(Some(now)))
                        .col_expr(submissions::Column::Version, Expr::value(next_version))
                        .col_expr(submissions::Column::UpdatedAt, Expr::value(now))
                        .filter(submissions::Column::Id.eq(&current.id))
                        .filter(submissions::Column::Version.eq(current.version))
                        .filter(submissions::Column::DeletedAt.is_null())
                        .exec(&tx)
                        .await
                        .map_err(|e| e.to_string())?;
                    if res.rows_affected == 0 {
                        return Err("提交版本发生并发冲突，将稍后重试".to_string());
                    }
                    form_counters::on_submission_deleted(
                        &tx,
                        &current.form_id,
                        current.status == statuses::UNREAD,
                    )
                    .await;
                    let mut deleted_model = current.clone();
                    deleted_model.deleted_at = Some(now);
                    deleted_model.version = next_version;
                    deleted_model.updated_at = now;
                    events::record(
                        &tx,
                        events::RecordEvent {
                            event_type: events::EVENT_SUBMISSION_DELETED,
                            form,
                            submission: &deleted_model,
                            from_status: Some(&current.status),
                            to_status: None,
                            actor: EventActor::webhook(endpoint.id.clone()),
                            reason: cfg.get("reason").and_then(Value::as_str),
                            chain_depth: event.chain_depth + 1,
                        },
                    )
                    .await?;
                    tx.commit().await.map_err(|e| e.to_string())?;
                    if let Some(c) = cache_opt {
                        cache::bump_form_results_with_cache(c, &current.form_id).await;
                    }
                    write_webhook_audit(
                        db,
                        &endpoint.id,
                        "soft_delete",
                        "submission",
                        &current.id,
                        &format!("delivery={}", delivery.id),
                    )
                    .await;
                }
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "delete",
                    "status": "ok",
                }));
            }
            "http_request" => {
                let raw_url = cfg
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let parsed_url = settings::validate_webhook_url(raw_url)?;
                let method_str = cfg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("POST")
                    .trim()
                    .to_ascii_uppercase();
                let method = reqwest::Method::from_bytes(method_str.as_bytes())
                    .map_err(|_| format!("无效 HTTP 方法: {method_str}"))?;

                let body_bytes = if method == reqwest::Method::GET {
                    Vec::new()
                } else {
                    let rendered_body = match cfg.get("body") {
                        Some(b) if !b.is_null() => ctx.render_json(b)?,
                        _ => event.payload.clone(),
                    };
                    let bytes = serde_json::to_vec(&rendered_body)
                        .map_err(|e| format!("无法序列化 HTTP 请求体: {e}"))?;
                    if bytes.len() > MAX_HTTP_REQUEST_BYTES {
                        return Err("Webhook HTTP 请求体超出 256KB 限制".to_string());
                    }
                    bytes
                };

                let client = shared_http_client()?;
                let timeout = Duration::from_millis(endpoint.timeout_ms.clamp(500, 30_000) as u64);
                let mut req = client.request(method.clone(), parsed_url).timeout(timeout);

                let timestamp = Utc::now().timestamp().to_string();
                req = req
                    .header("X-RForm-Event-Id", &event.id)
                    .header("X-RForm-Event-Type", &event.event_type)
                    .header("X-RForm-Delivery-Id", &delivery.id)
                    .header("X-RForm-Timestamp", &timestamp)
                    .header("Idempotency-Key", &delivery.idempotency_key);

                if let Some(secret_raw) =
                    endpoint.secret.as_deref().filter(|s| !s.trim().is_empty())
                {
                    let secret = resolve_secret_value(secret_raw)?;
                    let mut sign_input = Vec::with_capacity(timestamp.len() + 1 + body_bytes.len());
                    sign_input.extend_from_slice(timestamp.as_bytes());
                    sign_input.push(b'.');
                    sign_input.extend_from_slice(&body_bytes);
                    let sig = hmac_sha256_hex(secret.as_bytes(), &sign_input);
                    req = req.header("X-RForm-Signature", format!("sha256={sig}"));

                    if let (Some(prev_raw), Some(rotated_at)) = (
                        endpoint
                            .previous_secret
                            .as_deref()
                            .filter(|s| !s.trim().is_empty()),
                        endpoint.secret_rotated_at,
                    ) {
                        if Utc::now() - rotated_at
                            <= ChronoDuration::hours(SECRET_ROTATION_GRACE_HOURS)
                        {
                            if let Ok(prev_secret) = resolve_secret_value(prev_raw) {
                                let prev_sig = hmac_sha256_hex(prev_secret.as_bytes(), &sign_input);
                                req = req.header(
                                    "X-RForm-Signature-Previous",
                                    format!("sha256={prev_sig}"),
                                );
                            }
                        }
                    }
                }

                if let Some(headers_map) = cfg.get("headers").and_then(Value::as_object) {
                    for (k, v) in headers_map {
                        if is_reserved_http_header(k) {
                            return Err(format!("http_request 禁止覆盖保留请求头: {k}"));
                        }
                        let val_tpl = v.as_str().unwrap_or("");
                        let rendered_val = ctx.render_string(val_tpl, true)?;
                        if rendered_val.chars().any(char::is_control) {
                            return Err(format!("请求头 {k} 渲染结果包含非法控制字符"));
                        }
                        let name = HeaderName::from_bytes(k.as_bytes())
                            .map_err(|_| format!("无效请求头名称: {k}"))?;
                        let value = HeaderValue::from_str(&rendered_val)
                            .map_err(|_| format!("无效请求头值: {k}"))?;
                        req = req.header(name, value);
                    }
                }
                if method != reqwest::Method::GET {
                    req = req
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .body(body_bytes);
                }

                let mut resp = req
                    .send()
                    .await
                    .map_err(|e| format!("Webhook HTTP 请求失败: {e}"))?;
                let status_code = resp.status().as_u16() as i32;
                ctx.last_http_status = Some(status_code);

                let mut buf = Vec::new();
                while let Some(chunk) = resp
                    .chunk()
                    .await
                    .map_err(|e| format!("读取 Webhook 响应失败: {e}"))?
                {
                    let remaining = MAX_HTTP_RESPONSE_BYTES.saturating_sub(buf.len());
                    if remaining == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
                let body_str = String::from_utf8_lossy(&buf).to_string();
                let parsed_json: Value = serde_json::from_str(&body_str).unwrap_or(Value::Null);

                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("http");
                ctx.verified_parent_emails.remove(out_key);
                ctx.root.insert(
                    out_key.to_string(),
                    json!({
                        "status": status_code,
                        "body": body_str,
                        "json": parsed_json,
                    }),
                );

                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "http_request",
                    "status": if (200..300).contains(&status_code) { "ok" } else { "error" },
                    "http_status": status_code,
                }));

                if !(200..300).contains(&status_code) {
                    return Err(format!("Webhook HTTP 返回非 2xx 状态码: {status_code}"));
                }
            }
            "signed_http_request" => {
                let timestamp = Utc::now().timestamp().to_string();
                let base_headers = vec![
                    ("X-RForm-Event-Id".to_string(), event.id.clone()),
                    ("X-RForm-Event-Type".to_string(), event.event_type.clone()),
                    ("X-RForm-Delivery-Id".to_string(), delivery.id.clone()),
                    ("X-RForm-Timestamp".to_string(), timestamp),
                    (
                        "Idempotency-Key".to_string(),
                        delivery.idempotency_key.clone(),
                    ),
                ];
                let timeout = Duration::from_millis(endpoint.timeout_ms.clamp(500, 30_000) as u64);
                let result = execute_signed_http_action(
                    ctx,
                    &cfg,
                    event.payload.clone(),
                    base_headers,
                    timeout,
                )
                .await;
                let result = match result {
                    Ok(result) => result,
                    Err(SignedHttpError::Timeout(e)) | Err(SignedHttpError::Transient(e)) => {
                        return Err(e)
                    }
                };
                ctx.last_http_status = Some(result.status);
                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("http");
                ctx.verified_parent_emails.remove(out_key);
                ctx.root.insert(
                    out_key.to_string(),
                    json!({
                        "status": result.status,
                        "body": result.body,
                        "json": result.json.unwrap_or(Value::Null),
                    }),
                );
                ctx.logs.push(json!({
                    "position": action.position,
                    "action_type": "signed_http_request",
                    "status": if (200..300).contains(&result.status) { "ok" } else { "error" },
                    "http_status": result.status,
                }));
                if !(200..300).contains(&result.status) {
                    return Err(format!(
                        "signed_http_request 返回非 2xx 状态码: {}",
                        result.status
                    ));
                }
            }
            other => {
                return Err(format!("未知动作类型: {other}"));
            }
        }
    }

    Ok(())
}

/// Backend-verified authentication context passed read-only into `before_submission_create`
/// pre-hooks as `auth.is_admin` and `auth.admin_id`. Never derived from request payload.
#[derive(Debug, Clone, Default)]
pub struct SubmitAuthContext {
    pub is_admin: bool,
    pub admin_id: Option<String>,
    pub allow_admin_fields: bool,
    pub token_id: Option<String>,
}

/// Read-only request metadata exposed to `before_submission_create` pre-hooks as
/// `request.ip` and `request.user_agent`. Never accepted from the submitted payload.
#[derive(Debug, Clone, Default)]
pub struct SubmitRequestContext {
    pub ip: String,
    pub user_agent: Option<String>,
}

/// Result of running the synchronous serial `before_submission_create` pre-hook chain.
#[derive(Debug, Clone)]
pub enum PreHookOutcome {
    Allow(Map<String, Value>),
    Reject {
        status: u16,
        code: String,
        message: String,
        field: String,
    },
}

enum PreHookStepOutcome {
    Continue,
    Reject {
        status: u16,
        code: String,
        message: String,
        field: String,
    },
    /// Security invariant violation (e.g. unauthorized `set_field` on admin_only/system field).
    /// Never fails open even when `form_settings.pre_hook_fail_open` is enabled.
    PolicyViolation {
        status: u16,
        code: String,
        message: String,
        field: String,
    },
    Timeout(String),
    TransientError(String),
}

fn hash_draft_payload(draft: &Map<String, Value>) -> String {
    let serialized = serde_json::to_vec(draft).unwrap_or_default();
    hex::encode(Sha256::digest(&serialized))
}

#[allow(clippy::too_many_arguments)]
async fn record_pre_hook_run(
    db: &DatabaseConnection,
    form_id: &str,
    draft_hash: &str,
    hook_id: &str,
    position: i32,
    status: &str,
    error: Option<&str>,
    duration_ms: i64,
) {
    let truncated_err = error.map(|msg| {
        msg.chars()
            .filter(|c| !c.is_control())
            .take(500)
            .collect::<String>()
    });
    let row = pre_hook_runs::ActiveModel {
        id: Set(format!("phr_{}", Uuid::new_v4().simple())),
        form_id: Set(form_id.to_string()),
        submission_draft_hash: Set(draft_hash.to_string()),
        hook_id: Set(hook_id.to_string()),
        position: Set(position),
        status: Set(status.to_string()),
        error: Set(truncated_err),
        duration_ms: Set(duration_ms.max(0)),
        created_at: Set(Utc::now()),
    };
    if let Err(e) = pre_hook_runs::Entity::insert(row).exec(db).await {
        tracing::warn!(error = %e, hook_id, "failed to record pre_hook_runs entry");
    }
}

/// Runs all enabled `before_submission_create` pre-hooks for a single submission
/// strictly serially in `(position ASC, created_at ASC, id ASC)` order.
///
/// Different submissions execute concurrently (no global lock). Any `reject`
/// immediately stops the chain before INSERT with zero submission/event/outbox
/// side effects.
///
/// Compatibility wrapper for callers that do not have request metadata.
pub async fn run_before_submission_create(
    db: &DatabaseConnection,
    form: &forms::Model,
    form_schema: &FormSchema,
    form_settings: &FormSettings,
    initial_draft: Map<String, Value>,
    auth: &SubmitAuthContext,
) -> PreHookOutcome {
    let request = SubmitRequestContext::default();
    run_before_submission_create_with_request(
        db,
        form,
        form_schema,
        form_settings,
        initial_draft,
        auth,
        &request,
    )
    .await
}

pub async fn run_before_submission_create_with_request(
    db: &DatabaseConnection,
    form: &forms::Model,
    form_schema: &FormSchema,
    form_settings: &FormSettings,
    initial_draft: Map<String, Value>,
    auth: &SubmitAuthContext,
    request: &SubmitRequestContext,
) -> PreHookOutcome {
    let mut scope = Condition::any().add(webhook_endpoints::Column::FormId.eq(&form.id));
    if let Some(gid) = &form.group_id {
        scope = scope.add(webhook_endpoints::Column::GroupId.eq(gid.clone()));
    }
    let endpoints = match webhook_endpoints::Entity::find()
        .filter(webhook_endpoints::Column::Phase.eq(PHASE_BEFORE_SUBMISSION_CREATE))
        .filter(webhook_endpoints::Column::Enabled.eq(true))
        .filter(webhook_endpoints::Column::CircuitBrokenAt.is_null())
        .filter(scope)
        .order_by_asc(webhook_endpoints::Column::Position)
        .order_by_asc(webhook_endpoints::Column::CreatedAt)
        .order_by_asc(webhook_endpoints::Column::Id)
        .all(db)
        .await
    {
        Ok(list) => list,
        Err(e) => {
            tracing::error!(error = %e, form_id = %form.id, "failed to load pre-hooks");
            if form_settings.pre_hook_fail_open {
                return PreHookOutcome::Allow(initial_draft);
            }
            return PreHookOutcome::Reject {
                status: 422,
                code: "pre_hook_failed".to_string(),
                message: "submission pre-check failed".to_string(),
                field: String::new(),
            };
        }
    };

    if endpoints.is_empty() {
        return PreHookOutcome::Allow(initial_draft);
    }

    let draft_hash = hash_draft_payload(&initial_draft);
    let mut current_draft = initial_draft;
    let chain_start = Instant::now();
    let total_budget = Duration::from_millis(PRE_HOOK_TOTAL_BUDGET_MS);

    for endpoint in endpoints {
        let elapsed_total = chain_start.elapsed();
        if elapsed_total >= total_budget {
            record_pre_hook_run(
                db,
                &form.id,
                &draft_hash,
                &endpoint.id,
                endpoint.position,
                "timeout",
                Some("pre-hook total chain time budget exceeded"),
                0,
            )
            .await;
            if form_settings.pre_hook_fail_open {
                break;
            }
            return PreHookOutcome::Reject {
                status: 422,
                code: "pre_hook_timeout".to_string(),
                message: "submission pre-check timed out".to_string(),
                field: String::new(),
            };
        }
        let remaining_budget = total_budget - elapsed_total;
        let hook_timeout = Duration::from_millis(endpoint.timeout_ms.clamp(200, 5_000) as u64)
            .min(remaining_budget);

        let actions = match webhook_actions::Entity::find()
            .filter(webhook_actions::Column::EndpointId.eq(&endpoint.id))
            .filter(webhook_actions::Column::Enabled.eq(true))
            .order_by_asc(webhook_actions::Column::Position)
            .all(db)
            .await
        {
            Ok(list) => list,
            Err(e) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "error",
                    Some(&format!("load actions failed: {e}")),
                    0,
                )
                .await;
                if form_settings.pre_hook_fail_open {
                    continue;
                }
                return PreHookOutcome::Reject {
                    status: 422,
                    code: "pre_hook_failed".to_string(),
                    message: "submission pre-check failed".to_string(),
                    field: String::new(),
                };
            }
        };

        let hook_start = Instant::now();
        let mut working_draft = current_draft.clone();
        let step_result = tokio::time::timeout(
            hook_timeout,
            run_pre_hook_actions(
                db,
                &endpoint,
                form,
                form_schema,
                form_settings,
                &actions,
                &mut working_draft,
                auth,
                request,
                hook_timeout,
            ),
        )
        .await;
        let duration_ms = hook_start.elapsed().as_millis().min(i64::MAX as u128) as i64;

        match step_result {
            Ok(PreHookStepOutcome::Continue) => {
                current_draft = working_draft;
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "ok",
                    None,
                    duration_ms,
                )
                .await;
            }
            Ok(PreHookStepOutcome::Reject {
                status,
                code,
                message,
                field,
            }) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "rejected",
                    Some(&format!("{code}: {message}")),
                    duration_ms,
                )
                .await;
                return PreHookOutcome::Reject {
                    status,
                    code,
                    message,
                    field,
                };
            }
            Ok(PreHookStepOutcome::PolicyViolation {
                status,
                code,
                message,
                field,
            }) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "error",
                    Some(&format!("{code}: {message}")),
                    duration_ms,
                )
                .await;
                return PreHookOutcome::Reject {
                    status,
                    code,
                    message,
                    field,
                };
            }
            Ok(PreHookStepOutcome::Timeout(err)) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "timeout",
                    Some(&err),
                    duration_ms,
                )
                .await;
                if form_settings.pre_hook_fail_open {
                    continue;
                }
                return PreHookOutcome::Reject {
                    status: 422,
                    code: "pre_hook_timeout".to_string(),
                    message: "submission pre-check timed out".to_string(),
                    field: String::new(),
                };
            }
            Ok(PreHookStepOutcome::TransientError(err)) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "error",
                    Some(&err),
                    duration_ms,
                )
                .await;
                if form_settings.pre_hook_fail_open {
                    // Roll back any partial modifications made by the failed hook.
                    continue;
                }
                return PreHookOutcome::Reject {
                    status: 422,
                    code: "pre_hook_failed".to_string(),
                    message: "submission pre-check failed".to_string(),
                    field: String::new(),
                };
            }
            Err(_elapsed) => {
                record_pre_hook_run(
                    db,
                    &form.id,
                    &draft_hash,
                    &endpoint.id,
                    endpoint.position,
                    "timeout",
                    Some("pre-hook execution timed out"),
                    duration_ms,
                )
                .await;
                if form_settings.pre_hook_fail_open {
                    continue;
                }
                return PreHookOutcome::Reject {
                    status: 422,
                    code: "pre_hook_timeout".to_string(),
                    message: "submission pre-check timed out".to_string(),
                    field: String::new(),
                };
            }
        }
    }

    PreHookOutcome::Allow(current_draft)
}

#[allow(clippy::too_many_arguments)]
async fn run_pre_hook_actions(
    db: &DatabaseConnection,
    endpoint: &webhook_endpoints::Model,
    form: &forms::Model,
    form_schema: &FormSchema,
    form_settings: &FormSettings,
    actions: &[webhook_actions::Model],
    working_draft: &mut Map<String, Value>,
    auth: &SubmitAuthContext,
    request: &SubmitRequestContext,
    hook_timeout: Duration,
) -> PreHookStepOutcome {
    let perms = endpoint_permissions(endpoint);
    let mut root = Map::new();
    root.insert(
        "form".to_string(),
        json!({
            "id": form.id,
            "slug": form.slug,
            "name": form.name,
            "description": form.description,
            "group_id": form.group_id,
        }),
    );
    root.insert(
        "auth".to_string(),
        json!({
            "is_admin": auth.is_admin,
            "admin_id": auth.admin_id,
        }),
    );
    root.insert(
        "request".to_string(),
        json!({
            "ip": request.ip.clone(),
            "user_agent": request.user_agent.clone(),
        }),
    );
    root.insert("draft".to_string(), Value::Object(working_draft.clone()));
    root.insert("vars".to_string(), json!({}));

    let mut ctx = PipelineContext {
        root,
        last_http_status: None,
        verified_parent_emails: HashMap::new(),
        logs: Vec::new(),
    };

    let mut skip_next = false;

    for action in actions {
        if skip_next {
            skip_next = false;
            continue;
        }
        let cfg = action.config.as_object().cloned().unwrap_or_default();
        match action.action_type.as_str() {
            "read_payload" => {
                let view = if let Some(fields) = cfg.get("fields").and_then(Value::as_array) {
                    let mut subset = Map::new();
                    for item in fields {
                        if let Some(name) = item.as_str().map(str::trim) {
                            if let Some(val) = working_draft.get(name) {
                                subset.insert(name.to_string(), val.clone());
                            }
                        }
                    }
                    subset
                } else {
                    working_draft.clone()
                };
                ctx.root.insert("draft".to_string(), Value::Object(view));
            }
            "read_parent_submission" => {
                let alias = match validate_parent_alias_key(&cfg) {
                    Ok(Some(name)) => name,
                    Ok(None) => "parent".to_string(),
                    Err(e) => return PreHookStepOutcome::TransientError(e),
                };
                let parent_field = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("parent_id");
                let parent_id = if let Some(explicit) = cfg
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    match ctx.render_string(explicit, false) {
                        Ok(v) => v.trim().to_string(),
                        Err(e) => return PreHookStepOutcome::TransientError(e),
                    }
                } else {
                    working_draft
                        .get(parent_field)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_string()
                };
                if parent_id.is_empty() {
                    ctx.root.insert(alias, Value::Null);
                    continue;
                }
                let parent = match submissions::Entity::find_by_id(parent_id)
                    .filter(submissions::Column::FormId.eq(&form.id))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .one(db)
                    .await
                {
                    Ok(row) => row,
                    Err(e) => return PreHookStepOutcome::TransientError(e.to_string()),
                };
                match parent {
                    Some(p) if statuses::can_webhook_read(form_settings, &p.status) => {
                        let view =
                            build_submission_view(&p, Some(form_schema), &perms, None, false);
                        ctx.root.insert(alias, view);
                    }
                    _ => {
                        ctx.root.insert(alias, Value::Null);
                    }
                }
            }
            "query_submissions" => {
                let target_form_id = match cfg
                    .get("form_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => match ctx.render_string(tpl, false) {
                        Ok(v) => v,
                        Err(e) => return PreHookStepOutcome::TransientError(e),
                    },
                    None => form.id.clone(),
                };
                let target_form = if target_form_id == form.id {
                    form.clone()
                } else {
                    let other = match forms::Entity::find_by_id(target_form_id).one(db).await {
                        Ok(Some(f)) => f,
                        Ok(None) => {
                            return PreHookStepOutcome::TransientError(
                                "query_submissions: 目标表单不存在".to_string(),
                            );
                        }
                        Err(e) => return PreHookStepOutcome::TransientError(e.to_string()),
                    };
                    if !form_in_endpoint_scope(endpoint, &other) {
                        return PreHookStepOutcome::PolicyViolation {
                            status: 403,
                            code: "cross_form_denied".to_string(),
                            message: "cross-form query denied".to_string(),
                            field: String::new(),
                        };
                    }
                    other
                };
                let t_settings = FormSettings::from_value(&target_form.settings);
                let t_schema = schema::parse_schema(&target_form.schema).ok();
                let readable_statuses: Vec<String> = statuses::views(&t_settings)
                    .into_iter()
                    .filter(|s| s.webhook_read)
                    .map(|s| s.key)
                    .collect();

                let status_filter = match cfg
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => {
                        let s = match ctx.render_string(tpl, false) {
                            Ok(v) => v,
                            Err(e) => return PreHookStepOutcome::TransientError(e),
                        };
                        if !readable_statuses.iter().any(|k| k == &s) {
                            return PreHookStepOutcome::TransientError(format!(
                                "query_submissions: 状态 {s} 不存在或不允许 Webhook 读取"
                            ));
                        }
                        Some(s)
                    }
                    None => None,
                };
                let parent_filter = match cfg
                    .get("parent_id")
                    .and_then(Value::as_str)
                    .filter(|v| !v.trim().is_empty())
                {
                    Some(tpl) => match ctx.render_string(tpl, false) {
                        Ok(v) => Some(v),
                        Err(e) => return PreHookStepOutcome::TransientError(e),
                    },
                    None => None,
                };
                let limit = cfg
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 50);

                let mut query = submissions::Entity::find()
                    .filter(submissions::Column::FormId.eq(&target_form.id))
                    .filter(submissions::Column::DeletedAt.is_null())
                    .filter(submissions::Column::Status.is_in(readable_statuses));
                if let Some(sf) = status_filter {
                    query = query.filter(submissions::Column::Status.eq(sf));
                }
                let fetch_limit = if parent_filter.is_some() || cfg.contains_key("field_equals") {
                    200
                } else {
                    limit
                };
                let rows = match query
                    .order_by_desc(submissions::Column::CreatedAt)
                    .order_by_desc(submissions::Column::Id)
                    .limit(fetch_limit)
                    .all(db)
                    .await
                {
                    Ok(list) => list,
                    Err(e) => return PreHookStepOutcome::TransientError(e.to_string()),
                };

                let mut rendered_field_eq: Vec<(String, String)> = Vec::new();
                if let Some(fe) = cfg.get("field_equals").and_then(Value::as_object) {
                    for (k, v) in fe.iter().take(5) {
                        let expected = match ctx.render_string(&value_to_string(v), false) {
                            Ok(val) => val,
                            Err(e) => return PreHookStepOutcome::TransientError(e),
                        };
                        rendered_field_eq.push((k.clone(), expected));
                    }
                }
                let parent_field = cfg
                    .get("parent_field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("parent_id");

                let mut matched = Vec::new();
                for row in rows {
                    let payload_map = row.payload.as_object();
                    if let Some(pid) = parent_filter.as_deref() {
                        let actual = payload_map
                            .and_then(|m| m.get(parent_field))
                            .map(value_to_string)
                            .unwrap_or_default();
                        if actual != pid {
                            continue;
                        }
                    }
                    let mut eq_ok = true;
                    for (k, expected) in &rendered_field_eq {
                        let actual = payload_map
                            .and_then(|m| m.get(k))
                            .map(value_to_string)
                            .unwrap_or_default();
                        if actual != *expected {
                            eq_ok = false;
                            break;
                        }
                    }
                    if !eq_ok {
                        continue;
                    }
                    matched.push(build_submission_view(
                        &row,
                        t_schema.as_ref(),
                        &perms,
                        None,
                        false,
                    ));
                    if matched.len() as u64 >= limit {
                        break;
                    }
                }
                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("submissions");
                if RESERVED_CONTEXT_KEYS.contains(&out_key) {
                    return PreHookStepOutcome::TransientError(format!(
                        "query_submissions 输出键不能使用保留名称: {out_key}"
                    ));
                }
                ctx.root.insert(out_key.to_string(), Value::Array(matched));
            }
            "condition" => {
                let passed = evaluate_condition(&ctx, &cfg);
                let on_false = cfg
                    .get("on_false")
                    .and_then(Value::as_str)
                    .unwrap_or("stop");
                if !passed {
                    if on_false == "skip_next" {
                        skip_next = true;
                    } else {
                        return PreHookStepOutcome::Continue;
                    }
                }
            }
            "set_field" => {
                let field_name = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if field_name.is_empty() || SYSTEM_FIELDS.contains(&field_name) {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field".to_string(),
                        message: format!("cannot modify system or invalid field: {field_name}"),
                        field: String::new(),
                    };
                }
                let Some(field_def) = form_schema.fields.iter().find(|f| f.name == field_name)
                else {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field".to_string(),
                        message: format!("field is not defined in form schema: {field_name}"),
                        field: String::new(),
                    };
                };
                if field_def.derived.is_some() {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field".to_string(),
                        message: format!("cannot modify derived field: {field_name}"),
                        field: field_name.to_string(),
                    };
                }
                if field_def.admin_only && !auth.allow_admin_fields {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 403,
                        code: "admin_field_forbidden".to_string(),
                        message: "admin authentication required for admin_only field".to_string(),
                        field: field_name.to_string(),
                    };
                }
                let Some(raw_val) = cfg.get("value") else {
                    return PreHookStepOutcome::TransientError("set_field 缺少 value".to_string());
                };
                if value_contains_env_placeholder(raw_val) {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field_value".to_string(),
                        message: "set_field value cannot reference env secrets".to_string(),
                        field: field_name.to_string(),
                    };
                }
                let mut rendered = match ctx.render_json(raw_val) {
                    Ok(v) => v,
                    Err(e) => return PreHookStepOutcome::TransientError(e),
                };
                // Immediately re-sanitize HTML/sanitized fields after modification.
                if field_def.kind == "html" || field_def.sanitize_profile.is_some() {
                    if let Value::String(text) = rendered {
                        let profile_name = field_def.sanitize_profile.as_deref().unwrap_or("html");
                        let profile = sanitize::resolve_profile(
                            profile_name,
                            &form_settings.sanitize_profiles,
                            None,
                        );
                        rendered = Value::String(sanitize::sanitize_with_profile(
                            &text,
                            &profile,
                            field_def.max_length,
                        ));
                    }
                }
                working_draft.insert(field_name.to_string(), rendered.clone());
                if let Some(draft_obj) = ctx.root.get_mut("draft").and_then(Value::as_object_mut) {
                    draft_obj.insert(field_name.to_string(), rendered);
                }
            }
            "sanitize" => {
                let field_name = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if field_name.is_empty() || SYSTEM_FIELDS.contains(&field_name) {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field".to_string(),
                        message: format!("cannot sanitize system or invalid field: {field_name}"),
                        field: String::new(),
                    };
                }
                let Some(field_def) = form_schema.fields.iter().find(|f| f.name == field_name)
                else {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 400,
                        code: "invalid_field".to_string(),
                        message: format!("field is not defined in form schema: {field_name}"),
                        field: String::new(),
                    };
                };
                if field_def.admin_only && !auth.allow_admin_fields {
                    return PreHookStepOutcome::PolicyViolation {
                        status: 403,
                        code: "admin_field_forbidden".to_string(),
                        message: "admin authentication required for admin_only field".to_string(),
                        field: field_name.to_string(),
                    };
                }
                let inline_override =
                    if let Some(inline_cfg) = cfg.get("config").filter(|v| !v.is_null()) {
                        let parsed: SanitizeProfileConfig =
                            match serde_json::from_value(inline_cfg.clone()) {
                                Ok(p) => p,
                                Err(e) => {
                                    return PreHookStepOutcome::TransientError(format!(
                                        "sanitize config 无效: {e}"
                                    ));
                                }
                            };
                        if let Err(e) = sanitize::validate_profile_config(&parsed) {
                            return PreHookStepOutcome::TransientError(e);
                        }
                        Some(parsed)
                    } else {
                        None
                    };
                let profile_name = cfg
                    .get("profile")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .or(field_def.sanitize_profile.as_deref())
                    .unwrap_or("html");
                let profile = sanitize::resolve_profile(
                    profile_name,
                    &form_settings.sanitize_profiles,
                    inline_override.as_ref(),
                );
                if let Some(Value::String(raw_text)) = working_draft.get(field_name) {
                    let cleaned =
                        sanitize::sanitize_with_profile(raw_text, &profile, field_def.max_length);
                    working_draft.insert(field_name.to_string(), Value::String(cleaned.clone()));
                    if let Some(draft_obj) =
                        ctx.root.get_mut("draft").and_then(Value::as_object_mut)
                    {
                        draft_obj.insert(field_name.to_string(), Value::String(cleaned));
                    }
                }
            }
            "http_request" => {
                let raw_url = cfg
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let parsed_url = match settings::validate_webhook_url(raw_url) {
                    Ok(u) => u,
                    Err(e) => return PreHookStepOutcome::TransientError(e),
                };
                let method_str = cfg
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("POST")
                    .trim()
                    .to_ascii_uppercase();
                let method = match reqwest::Method::from_bytes(method_str.as_bytes()) {
                    Ok(m) => m,
                    Err(_) => {
                        return PreHookStepOutcome::TransientError(format!(
                            "无效 HTTP 方法: {method_str}"
                        ));
                    }
                };
                let body_bytes = if method == reqwest::Method::GET {
                    Vec::new()
                } else {
                    let rendered_body = match cfg.get("body") {
                        Some(b) if !b.is_null() => match ctx.render_json(b) {
                            Ok(v) => v,
                            Err(e) => return PreHookStepOutcome::TransientError(e),
                        },
                        _ => json!({
                            "phase": PHASE_BEFORE_SUBMISSION_CREATE,
                            "form": ctx.root.get("form").cloned().unwrap_or(Value::Null),
                            "draft": Value::Object(working_draft.clone()),
                            "auth": ctx.root.get("auth").cloned().unwrap_or(Value::Null),
                        }),
                    };
                    let bytes = match serde_json::to_vec(&rendered_body) {
                        Ok(b) => b,
                        Err(e) => {
                            return PreHookStepOutcome::TransientError(format!(
                                "无法序列化 HTTP 请求体: {e}"
                            ));
                        }
                    };
                    if bytes.len() > MAX_HTTP_REQUEST_BYTES {
                        return PreHookStepOutcome::TransientError(
                            "Webhook HTTP 请求体超出 256KB 限制".to_string(),
                        );
                    }
                    bytes
                };

                let client = match shared_http_client() {
                    Ok(c) => c,
                    Err(e) => return PreHookStepOutcome::TransientError(e),
                };
                let mut req = client
                    .request(method.clone(), parsed_url)
                    .timeout(hook_timeout);

                let timestamp = Utc::now().timestamp().to_string();
                req = req
                    .header("X-RForm-Phase", PHASE_BEFORE_SUBMISSION_CREATE)
                    .header("X-RForm-Form-Id", &form.id)
                    .header("X-RForm-Hook-Id", &endpoint.id)
                    .header("X-RForm-Timestamp", &timestamp);

                if let Some(secret_raw) =
                    endpoint.secret.as_deref().filter(|s| !s.trim().is_empty())
                {
                    let secret = match resolve_secret_value(secret_raw) {
                        Ok(s) => s,
                        Err(e) => return PreHookStepOutcome::TransientError(e),
                    };
                    let mut sign_input = Vec::with_capacity(timestamp.len() + 1 + body_bytes.len());
                    sign_input.extend_from_slice(timestamp.as_bytes());
                    sign_input.push(b'.');
                    sign_input.extend_from_slice(&body_bytes);
                    let sig = hmac_sha256_hex(secret.as_bytes(), &sign_input);
                    req = req.header("X-RForm-Signature", format!("sha256={sig}"));

                    if let (Some(prev_raw), Some(rotated_at)) = (
                        endpoint
                            .previous_secret
                            .as_deref()
                            .filter(|s| !s.trim().is_empty()),
                        endpoint.secret_rotated_at,
                    ) {
                        if Utc::now() - rotated_at
                            <= ChronoDuration::hours(SECRET_ROTATION_GRACE_HOURS)
                        {
                            if let Ok(prev_secret) = resolve_secret_value(prev_raw) {
                                let prev_sig = hmac_sha256_hex(prev_secret.as_bytes(), &sign_input);
                                req = req.header(
                                    "X-RForm-Signature-Previous",
                                    format!("sha256={prev_sig}"),
                                );
                            }
                        }
                    }
                }

                if let Some(headers_map) = cfg.get("headers").and_then(Value::as_object) {
                    for (k, v) in headers_map {
                        if is_reserved_http_header(k) {
                            return PreHookStepOutcome::TransientError(format!(
                                "http_request 禁止覆盖保留请求头: {k}"
                            ));
                        }
                        let val_tpl = v.as_str().unwrap_or("");
                        let rendered_val = match ctx.render_string(val_tpl, true) {
                            Ok(s) => s,
                            Err(e) => return PreHookStepOutcome::TransientError(e),
                        };
                        if rendered_val.chars().any(char::is_control) {
                            return PreHookStepOutcome::TransientError(format!(
                                "请求头 {k} 渲染结果包含非法控制字符"
                            ));
                        }
                        let name = match HeaderName::from_bytes(k.as_bytes()) {
                            Ok(n) => n,
                            Err(_) => {
                                return PreHookStepOutcome::TransientError(format!(
                                    "无效请求头名称: {k}"
                                ));
                            }
                        };
                        let value = match HeaderValue::from_str(&rendered_val) {
                            Ok(val) => val,
                            Err(_) => {
                                return PreHookStepOutcome::TransientError(format!(
                                    "无效请求头值: {k}"
                                ));
                            }
                        };
                        req = req.header(name, value);
                    }
                }
                if method != reqwest::Method::GET {
                    req = req
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .body(body_bytes);
                }

                let mut resp = match req.send().await {
                    Ok(r) => r,
                    Err(e) if e.is_timeout() => {
                        return PreHookStepOutcome::Timeout(format!(
                            "前置 Hook HTTP 请求超时: {e}"
                        ));
                    }
                    Err(e) => {
                        return PreHookStepOutcome::TransientError(format!(
                            "前置 Hook HTTP 请求失败: {e}"
                        ));
                    }
                };
                let status_code = resp.status().as_u16() as i32;
                let mut buf = Vec::new();
                while let Some(chunk) = match resp.chunk().await {
                    Ok(c) => c,
                    Err(e) if e.is_timeout() => {
                        return PreHookStepOutcome::Timeout(format!(
                            "读取前置 Hook HTTP 响应超时: {e}"
                        ));
                    }
                    Err(e) => {
                        return PreHookStepOutcome::TransientError(format!(
                            "读取前置 Hook HTTP 响应失败: {e}"
                        ));
                    }
                } {
                    let remaining = MAX_HTTP_RESPONSE_BYTES.saturating_sub(buf.len());
                    if remaining == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
                }
                let body_str = String::from_utf8_lossy(&buf).to_string();
                let parsed_json_res: Result<Value, _> = serde_json::from_str(&body_str);
                let expect_json = cfg
                    .get("expect_json")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let parsed_json = match parsed_json_res {
                    Ok(v) => v,
                    Err(_) if expect_json => {
                        return PreHookStepOutcome::TransientError(
                            "前置 Hook HTTP 响应不是合法 JSON".to_string(),
                        );
                    }
                    Err(_) => Value::Null,
                };

                if !(200..300).contains(&status_code) {
                    return PreHookStepOutcome::TransientError(format!(
                        "前置 Hook HTTP 返回非 2xx 状态码: {status_code}"
                    ));
                }

                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("http");
                if RESERVED_CONTEXT_KEYS.contains(&out_key) {
                    return PreHookStepOutcome::TransientError(format!(
                        "http_request 输出键不能使用保留名称: {out_key}"
                    ));
                }
                ctx.root.insert(
                    out_key.to_string(),
                    json!({
                        "status": status_code,
                        "body": body_str,
                        "json": parsed_json,
                    }),
                );
            }
            "signed_http_request" => {
                let timestamp = Utc::now().timestamp().to_string();
                let base_headers = vec![
                    (
                        "X-RForm-Phase".to_string(),
                        PHASE_BEFORE_SUBMISSION_CREATE.to_string(),
                    ),
                    ("X-RForm-Form-Id".to_string(), form.id.clone()),
                    ("X-RForm-Hook-Id".to_string(), endpoint.id.clone()),
                    ("X-RForm-Timestamp".to_string(), timestamp),
                ];
                let default_body = json!({
                    "phase": PHASE_BEFORE_SUBMISSION_CREATE,
                    "form": ctx.root.get("form").cloned().unwrap_or(Value::Null),
                    "draft": Value::Object(working_draft.clone()),
                    "auth": ctx.root.get("auth").cloned().unwrap_or(Value::Null),
                });
                let result = match execute_signed_http_action(
                    &ctx,
                    &cfg,
                    default_body,
                    base_headers,
                    hook_timeout,
                )
                .await
                {
                    Ok(result) => result,
                    Err(SignedHttpError::Timeout(e)) => return PreHookStepOutcome::Timeout(e),
                    Err(SignedHttpError::Transient(e)) => {
                        return PreHookStepOutcome::TransientError(e)
                    }
                };
                if !(200..300).contains(&result.status) {
                    return PreHookStepOutcome::TransientError(format!(
                        "signed_http_request 返回非 2xx 状态码: {}",
                        result.status
                    ));
                }
                let expect_json = cfg
                    .get("expect_json")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if expect_json && result.json.is_none() {
                    return PreHookStepOutcome::TransientError(
                        "signed_http_request 响应不是合法 JSON".to_string(),
                    );
                }
                let out_key = cfg
                    .get("as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .unwrap_or("http");
                if RESERVED_CONTEXT_KEYS.contains(&out_key) {
                    return PreHookStepOutcome::TransientError(format!(
                        "signed_http_request 输出键不能使用保留名称: {out_key}"
                    ));
                }
                ctx.root.insert(
                    out_key.to_string(),
                    json!({
                        "status": result.status,
                        "body": result.body,
                        "json": result.json.unwrap_or(Value::Null),
                    }),
                );
            }
            "reject" => {
                let status = cfg
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|n| u16::try_from(n).ok())
                    .filter(|s| ALLOWED_REJECT_STATUSES.contains(s))
                    .unwrap_or(400);
                let raw_code = cfg
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("rejected");
                let code = if !raw_code.is_empty()
                    && raw_code.len() <= MAX_REJECT_CODE_LEN
                    && is_valid_identifier(raw_code)
                {
                    raw_code.to_string()
                } else {
                    "rejected".to_string()
                };
                let raw_message = cfg
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("submission rejected");
                let rendered_msg = ctx
                    .render_string(raw_message, false)
                    .unwrap_or_else(|_| raw_message.to_string());
                let clean_message: String = rendered_msg
                    .trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_REJECT_MESSAGE_LEN)
                    .collect();
                let message = if clean_message.is_empty() {
                    "submission rejected".to_string()
                } else {
                    clean_message
                };
                let raw_field = cfg
                    .get("field")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                let field = if !raw_field.is_empty()
                    && form_schema.fields.iter().any(|f| f.name == raw_field)
                {
                    raw_field.to_string()
                } else {
                    String::new()
                };
                return PreHookStepOutcome::Reject {
                    status,
                    code,
                    message,
                    field,
                };
            }
            other => {
                return PreHookStepOutcome::PolicyViolation {
                    status: 400,
                    code: "invalid_pre_hook_action".to_string(),
                    message: format!("disallowed pre-hook action: {other}"),
                    field: String::new(),
                };
            }
        }
    }

    PreHookStepOutcome::Continue
}

/// Mask outbound signing secret for API responses (never expose raw secret).
pub fn endpoint_public_json(
    endpoint: &webhook_endpoints::Model,
    actions: &[webhook_actions::Model],
) -> Value {
    let secret_mode = match endpoint.secret.as_deref() {
        Some(s) if s.starts_with("env:") => s.to_string(),
        Some(s) if !s.is_empty() => "configured".to_string(),
        _ => "none".to_string(),
    };
    json!({
        "id": endpoint.id,
        "name": endpoint.name,
        "form_id": endpoint.form_id,
        "group_id": endpoint.group_id,
        "phase": endpoint.phase,
        "position": endpoint.position,
        "event_types": endpoint.event_types,
        "filters": endpoint.filters,
        "secret_mode": secret_mode,
        "has_secret": endpoint.secret.as_deref().is_some_and(|s| !s.is_empty()),
        "secret_rotated_at": endpoint.secret_rotated_at,
        "permissions": endpoint.permissions,
        "enabled": endpoint.enabled,
        "circuit_broken_at": endpoint.circuit_broken_at,
        "max_attempts": endpoint.max_attempts,
        "backoff_secs": endpoint.backoff_secs,
        "timeout_ms": endpoint.timeout_ms,
        "allow_self_events": endpoint.allow_self_events,
        "created_at": endpoint.created_at,
        "updated_at": endpoint.updated_at,
        "actions": actions.iter().map(|a| json!({
            "id": a.id,
            "position": a.position,
            "action_type": a.action_type,
            "config": a.config,
            "enabled": a.enabled,
        })).collect::<Vec<_>>(),
    })
}

/// Deletes all webhook configs, actions, deliveries, and events belonging to a form.
pub async fn delete_for_form<C: sea_orm::ConnectionTrait>(
    db: &C,
    form_id: &str,
) -> Result<(), sea_orm::DbErr> {
    let endpoint_ids: Vec<String> = webhook_endpoints::Entity::find()
        .select_only()
        .column(webhook_endpoints::Column::Id)
        .filter(webhook_endpoints::Column::FormId.eq(form_id))
        .into_tuple::<String>()
        .all(db)
        .await?;
    if !endpoint_ids.is_empty() {
        webhook_actions::Entity::delete_many()
            .filter(webhook_actions::Column::EndpointId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        webhook_deliveries::Entity::delete_many()
            .filter(webhook_deliveries::Column::EndpointId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        pre_hook_runs::Entity::delete_many()
            .filter(pre_hook_runs::Column::HookId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        webhook_endpoints::Entity::delete_many()
            .filter(webhook_endpoints::Column::Id.is_in(endpoint_ids))
            .exec(db)
            .await?;
    }
    pre_hook_runs::Entity::delete_many()
        .filter(pre_hook_runs::Column::FormId.eq(form_id))
        .exec(db)
        .await?;
    webhook_deliveries::Entity::delete_many()
        .filter(webhook_deliveries::Column::FormId.eq(form_id))
        .exec(db)
        .await?;
    submission_events::Entity::delete_many()
        .filter(submission_events::Column::FormId.eq(form_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Deletes all group-scoped webhook configs, actions, and deliveries for a form group.
pub async fn delete_for_group<C: sea_orm::ConnectionTrait>(
    db: &C,
    group_id: &str,
) -> Result<(), sea_orm::DbErr> {
    let endpoint_ids: Vec<String> = webhook_endpoints::Entity::find()
        .select_only()
        .column(webhook_endpoints::Column::Id)
        .filter(webhook_endpoints::Column::GroupId.eq(group_id))
        .into_tuple::<String>()
        .all(db)
        .await?;
    if !endpoint_ids.is_empty() {
        webhook_actions::Entity::delete_many()
            .filter(webhook_actions::Column::EndpointId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        webhook_deliveries::Entity::delete_many()
            .filter(webhook_deliveries::Column::EndpointId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        pre_hook_runs::Entity::delete_many()
            .filter(pre_hook_runs::Column::HookId.is_in(endpoint_ids.clone()))
            .exec(db)
            .await?;
        webhook_endpoints::Entity::delete_many()
            .filter(webhook_endpoints::Column::Id.is_in(endpoint_ids))
            .exec(db)
            .await?;
    }
    submission_events::Entity::delete_many()
        .filter(submission_events::Column::GroupId.eq(group_id))
        .exec(db)
        .await?;
    Ok(())
}

/// Ensures built-in generic webhook templates exist and stay up to date without
/// requiring a new database migration on already-upgraded deployments.
pub async fn ensure_builtin_templates(db: &DatabaseConnection) -> Result<(), String> {
    let now = Utc::now();
    let templates: Vec<(&str, &str, &str, &str, &str, Value)> = vec![
        (
            "tpl_email",
            "email",
            "通用 Email 通知",
            "向静态收件人列表或已验证父提交作者邮箱发送邮件，支持收件人数组与自动去重，不绑定特定业务角色。",
            "email",
            json!({
                "event_types": ["submission.created"],
                "filters": {},
                "permissions": [],
                "actions": [
                    {
                        "action_type": "read_submission",
                        "config": {}
                    },
                    {
                        "action_type": "send_email",
                        "config": {
                            "to": ["admin@example.com"],
                            "dedupe_recipients": true,
                            "subject": "{{form.name}} 新提交",
                            "content": "收到新提交 {{submission.id}}\n\n{{submission.payload_text}}",
                            "format": "text"
                        }
                    }
                ]
            }),
        ),
        (
            "tpl_http_request",
            "http_request",
            "通用 HTTP 请求",
            "向外部服务或 OpenAI-compatible 接口发送签名 HTTP 请求。",
            "http",
            json!({
                "event_types": ["submission.created"],
                "filters": {},
                "permissions": [],
                "actions": [
                    {
                        "action_type": "read_submission",
                        "config": {}
                    },
                    {
                        "action_type": "http_request",
                        "config": {
                            "url": "https://api.example.com/webhook",
                            "method": "POST",
                            "headers": {},
                            "body": {
                                "event": "{{event.type}}",
                                "form_slug": "{{form.slug}}",
                                "submission_id": "{{submission.id}}",
                                "payload": "{{submission.payload}}"
                            }
                        }
                    }
                ]
            }),
        ),
        (
            "tpl_conditional",
            "conditional_webhook",
            "条件 Webhook",
            "按事件与条件判断（支持固定值或 value_path 动态路径比较与 email 规范化）决定是否执行后续动作。",
            "conditional",
            json!({
                "event_types": ["submission.created"],
                "filters": {},
                "permissions": [],
                "actions": [
                    {
                        "action_type": "read_submission",
                        "config": {}
                    },
                    {
                        "action_type": "condition",
                        "config": {
                            "path": "submission.status",
                            "op": "equals",
                            "value": "new",
                            "normalize": "none",
                            "on_false": "stop"
                        }
                    },
                    {
                        "action_type": "http_request",
                        "config": {
                            "url": "https://api.example.com/check",
                            "method": "POST",
                            "headers": {},
                            "body": {
                                "submission_id": "{{submission.id}}",
                                "payload": "{{submission.payload}}"
                            }
                        }
                    },
                    {
                        "action_type": "set_status",
                        "config": {
                            "status": "handled",
                            "reason": "automated pipeline"
                        }
                    }
                ]
            }),
        ),
        (
            "tpl_read_and_act",
            "read_and_act",
            "读取后动作流水线",
            "读取当前提交与多个父提交（通过 as 写入独立别名），按条件执行邮件、HTTP 或状态变更。",
            "read_and_act",
            json!({
                "event_types": ["submission.status_changed"],
                "filters": { "to_status": "approved" },
                "permissions": ["fields:private", "email:verified_author"],
                "actions": [
                    {
                        "action_type": "read_submission",
                        "config": { "as": "sub" }
                    },
                    {
                        "action_type": "read_parent_submission",
                        "config": {
                            "field": "root_id",
                            "as": "root"
                        }
                    },
                    {
                        "action_type": "read_parent_submission",
                        "config": {
                            "field": "reply_to_id",
                            "as": "mention"
                        }
                    },
                    {
                        "action_type": "send_email",
                        "config": {
                            "to": ["{{root.author_email}}", "{{mention.author_email}}"],
                            "dedupe_recipients": true,
                            "subject": "{{form.name}} 收到新回复",
                            "content": "你关注的记录收到了新回复 {{sub.id}}：\n\n{{sub.payload_text}}",
                            "format": "text"
                        }
                    }
                ]
            }),
        ),
        (
            "tpl_reply_notification",
            "reply_notification",
            "多父级回复通知",
            "通用动作序列：分别读取 root 与 mention 父提交并向已验证邮箱去重发信（不绑定具体业务角色）。",
            "email",
            json!({
                "event_types": ["submission.status_changed"],
                "filters": { "to_status": "approved" },
                "permissions": ["fields:private", "email:verified_author"],
                "actions": [
                    {
                        "action_type": "read_submission",
                        "config": { "as": "sub" }
                    },
                    {
                        "action_type": "read_parent_submission",
                        "config": {
                            "field": "root_id",
                            "as": "root"
                        }
                    },
                    {
                        "action_type": "read_parent_submission",
                        "config": {
                            "field": "reply_to_id",
                            "as": "mention"
                        }
                    },
                    {
                        "action_type": "send_email",
                        "config": {
                            "to": ["{{root.author_email}}", "{{mention.author_email}}"],
                            "dedupe_recipients": true,
                            "subject": "你的提交有了新回复",
                            "content": "{{sub.payload.author_name}} 回复：{{sub.payload.content}}",
                            "format": "text"
                        }
                    }
                ]
            }),
        ),
    ];

    for (id, key, name, desc, category, definition) in templates {
        if let Some(existing) = webhook_templates::Entity::find()
            .filter(webhook_templates::Column::Key.eq(key))
            .one(db)
            .await
            .map_err(|e| e.to_string())?
        {
            if existing.builtin {
                let mut active: webhook_templates::ActiveModel = existing.into();
                active.name = Set(name.to_string());
                active.description = Set(desc.to_string());
                active.category = Set(category.to_string());
                active.definition = Set(definition);
                active.updated_at = Set(now);
                active.update(db).await.map_err(|e| e.to_string())?;
            }
        } else {
            let active = webhook_templates::ActiveModel {
                id: Set(id.to_string()),
                key: Set(key.to_string()),
                name: Set(name.to_string()),
                description: Set(desc.to_string()),
                category: Set(category.to_string()),
                definition: Set(definition),
                builtin: Set(true),
                created_at: Set(now),
                updated_at: Set(now),
            };
            let _ = webhook_templates::Entity::insert(active).exec(db).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc4231_vector() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            mac,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn email_action_rejects_from_override_and_untrusted_payload_recipient() {
        let mut input = EndpointInput {
            name: "bad email".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.to_string()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "send_email".to_string(),
                config: json!({
                    "from": "spoof@evil.com",
                    "to": "ops@example.com",
                    "subject": "hi",
                    "content": "hello"
                }),
                enabled: true,
            }],
        };
        assert!(validate_endpoint_input(&mut input).is_err());

        // Arbitrary user payload email must be rejected
        input.actions[0].config = json!({
            "to": "{{submission.payload.email}}",
            "subject": "hi",
            "content": "hello"
        });
        assert!(validate_endpoint_input(&mut input).is_err());

        // Verified parent author email requires permission
        input.actions[0].config = json!({
            "to": "{{parent.author_email}}",
            "subject": "hi",
            "content": "hello"
        });
        assert!(validate_endpoint_input(&mut input).is_err());

        input.permissions = vec![PERM_EMAIL_VERIFIED_AUTHOR.to_string()];
        assert!(validate_endpoint_input(&mut input).is_ok());
    }

    #[test]
    fn delete_action_requires_explicit_permission() {
        let mut input = EndpointInput {
            name: "deleter".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.to_string()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "delete".to_string(),
                config: json!({}),
                enabled: true,
            }],
        };
        assert!(validate_endpoint_input(&mut input).is_err());
        input.permissions = vec![PERM_SUBMISSIONS_DELETE.to_string()];
        assert!(validate_endpoint_input(&mut input).is_ok());
    }

    #[test]
    fn http_request_blocks_reserved_headers_and_invalid_output_keys() {
        let mut input = EndpointInput {
            name: "http check".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.to_string()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "http_request".to_string(),
                config: json!({
                    "url": "https://api.example.com/hook",
                    "headers": { "X-RForm-Signature": "sha256=forged" }
                }),
                enabled: true,
            }],
        };
        assert!(validate_endpoint_input(&mut input).is_err());

        input.actions[0].config = json!({
            "url": "https://api.example.com/hook",
            "headers": { "Idempotency-Key": "forged" }
        });
        assert!(validate_endpoint_input(&mut input).is_err());

        input.actions[0].config = json!({
            "url": "https://api.example.com/hook",
            "as": "vars"
        });
        assert!(validate_endpoint_input(&mut input).is_err());

        input.actions[0].config = json!({
            "url": "https://api.example.com/hook",
            "headers": { "Authorization": "Bearer {{env:DATABASE_URL}}" }
        });
        assert!(validate_endpoint_input(&mut input).is_err());

        input.actions[0].config = json!({
            "url": "https://api.example.com/hook",
            "headers": { "Authorization": "Bearer {{env:RFORM_WEBHOOK_TOKEN}}" },
            "as": "llm"
        });
        assert!(validate_endpoint_input(&mut input).is_ok());
    }

    #[test]
    fn resolve_path_traverses_arrays_and_html_escapes_interpolations() {
        let mut root = Map::new();
        root.insert(
            "llm".to_string(),
            json!({
                "json": {
                    "choices": [
                        { "message": { "content": "approve" } }
                    ]
                }
            }),
        );
        root.insert(
            "submission".to_string(),
            json!({
                "payload": { "message": "<img src=x onerror=alert(1)>" }
            }),
        );
        let ctx = PipelineContext {
            root,
            last_http_status: None,
            verified_parent_emails: HashMap::new(),
            logs: Vec::new(),
        };
        assert_eq!(
            ctx.resolve_path("llm.json.choices.0.message.content")
                .and_then(Value::as_str),
            Some("approve")
        );
        let escaped = ctx
            .render_string_html_escaped("<p>内容：{{submission.payload.message}}</p>")
            .expect("render");
        assert_eq!(escaped, "<p>内容：&lt;img src=x onerror=alert(1)&gt;</p>");
    }

    #[test]
    fn read_parent_submission_validation_enforces_alias_and_field_rules() {
        let make = |cfg: Value| EndpointInput {
            name: "parent check".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.to_string()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "read_parent_submission".to_string(),
                config: cfg,
                enabled: true,
            }],
        };

        // Omitting `as` stays valid (defaults to `parent`)
        assert!(validate_endpoint_input(&mut make(json!({"field": "parent_id"}))).is_ok());
        // Valid custom aliases
        assert!(
            validate_endpoint_input(&mut make(json!({"field": "root_id", "as": "root"}))).is_ok()
        );
        assert!(validate_endpoint_input(&mut make(
            json!({"field": "reply_to_id", "as": "mention_1"})
        ))
        .is_ok());

        // Reserved names rejected
        for reserved in ["event", "form", "submission", "vars", "parent"] {
            assert!(
                validate_endpoint_input(&mut make(json!({"field": "root_id", "as": reserved})))
                    .is_err(),
                "expected reserved alias {reserved} to be rejected"
            );
        }
        // Invalid characters / length / empty field rejected
        assert!(
            validate_endpoint_input(&mut make(json!({"field": "root_id", "as": "a.b"}))).is_err()
        );
        assert!(validate_endpoint_input(&mut make(json!({"field": "", "as": "root"}))).is_err());
    }

    #[test]
    fn condition_validation_and_value_path_evaluation_rules() {
        let make = |cfg: Value| EndpointInput {
            name: "cond check".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.to_string()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "condition".to_string(),
                config: cfg,
                enabled: true,
            }],
        };

        // Reject simultaneous value & value_path
        assert!(validate_endpoint_input(&mut make(json!({
            "path": "root.author_email",
            "op": "not_equals",
            "value": "a@example.com",
            "value_path": "mention.author_email"
        })))
        .is_err());

        // Reject missing both value & value_path for binary op
        assert!(validate_endpoint_input(&mut make(json!({
            "path": "root.author_email",
            "op": "not_equals"
        })))
        .is_err());

        // Reject env: or invalid path in value_path, and invalid normalize
        assert!(validate_endpoint_input(&mut make(json!({
            "path": "root.author_email",
            "op": "equals",
            "value_path": "env:DATABASE_URL"
        })))
        .is_err());
        assert!(validate_endpoint_input(&mut make(json!({
            "path": "root.author_email",
            "op": "equals",
            "value_path": "mention.author_email",
            "normalize": "lowercase_all"
        })))
        .is_err());

        // Valid value_path + email normalize
        assert!(validate_endpoint_input(&mut make(json!({
            "path": "root.author_email",
            "op": "not_equals",
            "value_path": "mention.author_email",
            "normalize": "email",
            "on_false": "skip_next"
        })))
        .is_ok());

        // Runtime evaluation semantics
        let mut root = Map::new();
        root.insert(
            "root".to_string(),
            json!({ "author_email": "  Alice@Example.com " }),
        );
        root.insert(
            "mention".to_string(),
            json!({ "author_email": "alice@example.com" }),
        );
        root.insert(
            "other".to_string(),
            json!({ "author_email": "bob@example.com" }),
        );
        root.insert("empty".to_string(), json!({ "author_email": "   " }));
        let ctx = PipelineContext {
            root,
            last_http_status: None,
            verified_parent_emails: HashMap::new(),
            logs: Vec::new(),
        };

        // Case & whitespace insensitive equality when normalize == "email"
        assert!(evaluate_condition(
            &ctx,
            json!({
                "path": "root.author_email",
                "op": "equals",
                "value_path": "mention.author_email",
                "normalize": "email"
            })
            .as_object()
            .unwrap()
        ));
        assert!(!evaluate_condition(
            &ctx,
            json!({
                "path": "root.author_email",
                "op": "not_equals",
                "value_path": "mention.author_email",
                "normalize": "email"
            })
            .as_object()
            .unwrap()
        ));
        // Without normalize, whitespace/case differs
        assert!(evaluate_condition(
            &ctx,
            json!({
                "path": "root.author_email",
                "op": "not_equals",
                "value_path": "mention.author_email",
                "normalize": "none"
            })
            .as_object()
            .unwrap()
        ));
        // Distinct emails -> not_equals true
        assert!(evaluate_condition(
            &ctx,
            json!({
                "path": "root.author_email",
                "op": "not_equals",
                "value_path": "other.author_email",
                "normalize": "email"
            })
            .as_object()
            .unwrap()
        ));
        // Missing or empty side -> BOTH equals and not_equals return false
        for (l, r) in [
            ("root.author_email", "empty.author_email"),
            ("root.author_email", "missing.author_email"),
            ("missing.author_email", "empty.author_email"),
        ] {
            for op in ["equals", "not_equals"] {
                assert!(
                    !evaluate_condition(
                        &ctx,
                        json!({ "path": l, "op": op, "value_path": r, "normalize": "email" })
                            .as_object()
                            .unwrap()
                    ),
                    "expected {l} {op} {r} to be false when a side is missing/empty"
                );
            }
        }
    }

    #[test]
    fn send_email_array_validation_enforces_limits_and_trusted_aliases() {
        let make = |to: Value, perms: Vec<&str>| EndpointInput {
            name: "email array check".to_string(),
            form_id: Some("f1".to_string()),
            group_id: None,
            phase: PHASE_EVENT.to_string(),
            position: 0,
            event_types: vec![events::EVENT_SUBMISSION_STATUS_CHANGED.to_string()],
            filters: json!({}),
            permissions: perms.into_iter().map(ToString::to_string).collect(),
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "send_email".to_string(),
                config: json!({
                    "to": to,
                    "dedupe_recipients": true,
                    "subject": "hello",
                    "content": "world"
                }),
                enabled: true,
            }],
        };

        // Valid mixed static + trusted parent aliases with permission
        assert!(validate_endpoint_input(&mut make(
            json!([
                "ops@example.com",
                "{{root.author_email}}",
                "{{mention.author_email}}"
            ]),
            vec![PERM_EMAIL_VERIFIED_AUTHOR],
        ))
        .is_ok());

        // Missing permission rejected
        assert!(
            validate_endpoint_input(&mut make(json!(["{{root.author_email}}"]), vec![],)).is_err()
        );

        // Untrusted payload field, env ref, or undeclared alias rejected
        for bad in [
            json!(["{{submission.payload.author_email}}"]),
            json!(["{{env:RFORM_WEBHOOK_EMAIL}}"]),
            json!(["{{undeclared.author_email}}"]),
            json!([]),
        ] {
            assert!(
                validate_endpoint_input(&mut make(bad.clone(), vec![PERM_EMAIL_VERIFIED_AUTHOR]))
                    .is_err(),
                "expected invalid to={bad} to fail"
            );
        }

        // Over 20 recipients rejected
        let too_many: Vec<Value> = (0..21)
            .map(|i| Value::String(format!("u{i}@example.com")))
            .collect();
        assert!(validate_endpoint_input(&mut make(Value::Array(too_many), vec![])).is_err());
    }
}
