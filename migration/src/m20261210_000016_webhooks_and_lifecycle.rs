use chrono::Utc;
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{DatabaseBackend, Statement};
use serde_json::{json, Map, Value};
use uuid::Uuid;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Submissions {
    Table,
    FormId,
    Status,
    HookStatus,
    DeletedAt,
    Version,
}

#[derive(DeriveIden)]
enum Forms {
    Table,
    Id,
    Settings,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum FormGroups {
    Table,
    Id,
    Template,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum HookJobs {
    Table,
}

#[derive(DeriveIden)]
enum SubmissionEvents {
    Table,
    Id,
    EventType,
    FormId,
    GroupId,
    SubmissionId,
    ActorType,
    ActorId,
    ChainDepth,
    Payload,
    DispatchedAt,
    CreatedAt,
}

#[derive(DeriveIden)]
enum WebhookEndpoints {
    Table,
    Id,
    Name,
    FormId,
    GroupId,
    EventTypes,
    Filters,
    Secret,
    PreviousSecret,
    SecretRotatedAt,
    Permissions,
    Enabled,
    CircuitBrokenAt,
    MaxAttempts,
    BackoffSecs,
    TimeoutMs,
    AllowSelfEvents,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum WebhookActions {
    Table,
    Id,
    EndpointId,
    Position,
    ActionType,
    Config,
    Enabled,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum WebhookDeliveries {
    Table,
    Id,
    EventId,
    EndpointId,
    FormId,
    SubmissionId,
    IdempotencyKey,
    Status,
    Attempts,
    NextAttemptAt,
    ResponseStatus,
    LastError,
    ExecutionLog,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum WebhookTemplates {
    Table,
    Id,
    Key,
    Name,
    Description,
    Category,
    Definition,
    Builtin,
    CreatedAt,
    UpdatedAt,
}

fn upgrade_statuses_array(settings: &mut Map<String, Value>) {
    let Some(statuses) = settings.get_mut("statuses").and_then(Value::as_array_mut) else {
        return;
    };
    for item in statuses.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let legacy_public = obj.remove("public").and_then(|v| v.as_bool());
        if !obj.contains_key("public_read") {
            obj.insert(
                "public_read".to_string(),
                Value::Bool(legacy_public.unwrap_or(false)),
            );
        }
        obj.entry("author_read".to_string())
            .or_insert(Value::Bool(true));
        obj.entry("admin_read".to_string())
            .or_insert(Value::Bool(true));
        obj.entry("webhook_read".to_string())
            .or_insert(Value::Bool(true));
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_migrated_webhook(
    manager: &SchemaManager<'_>,
    name: &str,
    form_id: Option<&str>,
    group_id: Option<&str>,
    enabled: bool,
    max_attempts: i32,
    timeout_ms: i32,
    secret: Option<String>,
    permissions: Value,
    actions: Vec<(&str, Value)>,
) -> Result<(), DbErr> {
    let now = Utc::now();
    let endpoint_id = format!("wh_{}", Uuid::new_v4().simple());
    let stmt = Query::insert()
        .into_table(WebhookEndpoints::Table)
        .columns([
            WebhookEndpoints::Id,
            WebhookEndpoints::Name,
            WebhookEndpoints::FormId,
            WebhookEndpoints::GroupId,
            WebhookEndpoints::EventTypes,
            WebhookEndpoints::Filters,
            WebhookEndpoints::Secret,
            WebhookEndpoints::PreviousSecret,
            WebhookEndpoints::SecretRotatedAt,
            WebhookEndpoints::Permissions,
            WebhookEndpoints::Enabled,
            WebhookEndpoints::CircuitBrokenAt,
            WebhookEndpoints::MaxAttempts,
            WebhookEndpoints::BackoffSecs,
            WebhookEndpoints::TimeoutMs,
            WebhookEndpoints::AllowSelfEvents,
            WebhookEndpoints::CreatedAt,
            WebhookEndpoints::UpdatedAt,
        ])
        .values_panic([
            endpoint_id.clone().into(),
            name.into(),
            form_id.map(ToString::to_string).into(),
            group_id.map(ToString::to_string).into(),
            json!(["submission.created"]).into(),
            json!({}).into(),
            secret.into(),
            Option::<String>::None.into(),
            Option::<chrono::DateTime<Utc>>::None.into(),
            permissions.into(),
            enabled.into(),
            Option::<chrono::DateTime<Utc>>::None.into(),
            max_attempts.clamp(1, 10).into(),
            30i32.into(),
            timeout_ms.clamp(500, 30_000).into(),
            false.into(),
            now.into(),
            now.into(),
        ])
        .to_owned();
    manager.exec_stmt(stmt).await?;

    for (pos, (action_type, config)) in actions.into_iter().enumerate() {
        let action_stmt = Query::insert()
            .into_table(WebhookActions::Table)
            .columns([
                WebhookActions::Id,
                WebhookActions::EndpointId,
                WebhookActions::Position,
                WebhookActions::ActionType,
                WebhookActions::Config,
                WebhookActions::Enabled,
                WebhookActions::CreatedAt,
                WebhookActions::UpdatedAt,
            ])
            .values_panic([
                format!("wa_{}", Uuid::new_v4().simple()).into(),
                endpoint_id.clone().into(),
                (pos as i32).into(),
                action_type.into(),
                config.into(),
                true.into(),
                now.into(),
                now.into(),
            ])
            .to_owned();
        manager.exec_stmt(action_stmt).await?;
    }
    Ok(())
}

async fn migrate_legacy_hooks_and_notify(
    manager: &SchemaManager<'_>,
    form_id: Option<&str>,
    group_id: Option<&str>,
    settings: &Map<String, Value>,
) -> Result<(), DbErr> {
    if let Some(hooks) = settings.get("hooks").and_then(Value::as_array) {
        for hook in hooks {
            let Some(obj) = hook.as_object() else {
                continue;
            };
            let hook_id = obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("legacy_hook");
            let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let timeout_ms = obj
                .get("timeout_ms")
                .and_then(Value::as_i64)
                .unwrap_or(5000) as i32;
            let max_attempts = obj.get("max_attempts").and_then(Value::as_i64).unwrap_or(5) as i32;
            let cfg = obj
                .get("config")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            match kind {
                "http_json" => {
                    let url = cfg
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if url.is_empty() {
                        continue;
                    }
                    let secret_ref = cfg
                        .get("secret_ref")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(|v| format!("env:{v}"));
                    let action_cfg = json!({
                        "url": url,
                        "method": "POST",
                        "headers": {},
                        "body": {
                            "event_id": "{{event.id}}",
                            "event_type": "{{event.type}}",
                            "form_id": "{{form.id}}",
                            "submission_id": "{{submission.id}}",
                            "payload": "{{submission.payload}}"
                        }
                    });
                    insert_migrated_webhook(
                        manager,
                        &format!("迁移 Hook: {hook_id}"),
                        form_id,
                        group_id,
                        enabled,
                        max_attempts,
                        timeout_ms,
                        secret_ref,
                        json!(["fields:private"]),
                        vec![("read_submission", json!({})), ("http_request", action_cfg)],
                    )
                    .await?;
                }
                "openai_compatible" => {
                    let endpoint = cfg
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if endpoint.is_empty() {
                        continue;
                    }
                    let model = cfg
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or("gpt-4o-mini");
                    let api_key_ref = cfg
                        .get("api_key_ref")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("");
                    let system_prompt = cfg
                        .get("system_prompt")
                        .and_then(Value::as_str)
                        .unwrap_or("请评估提交内容并返回 JSON。");
                    let mut headers = Map::new();
                    if !api_key_ref.is_empty() {
                        headers.insert(
                            "Authorization".to_string(),
                            Value::String(format!("Bearer {{{{env:{api_key_ref}}}}}")),
                        );
                    }
                    let action_cfg = json!({
                        "url": endpoint,
                        "method": "POST",
                        "headers": headers,
                        "body": {
                            "model": model,
                            "messages": [
                                {"role": "system", "content": system_prompt},
                                {"role": "user", "content": "{{submission.payload_json}}"}
                            ]
                        }
                    });
                    insert_migrated_webhook(
                        manager,
                        &format!("迁移 HTTP (原 LLM): {hook_id}"),
                        form_id,
                        group_id,
                        enabled,
                        max_attempts,
                        timeout_ms,
                        None,
                        json!(["fields:private"]),
                        vec![("read_submission", json!({})), ("http_request", action_cfg)],
                    )
                    .await?;
                }
                _ => {}
            }
        }
    }

    if let Some(notify_emails) = settings
        .get("notify_emails")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let email_cfg = json!({
            "to": notify_emails,
            "subject": "{{form.name}} 新提交",
            "content": "表单：{{form.name}}\n提交编号：{{submission.id}}\n\n{{submission.payload_text}}",
            "format": "text"
        });
        insert_migrated_webhook(
            manager,
            "迁移邮件通知",
            form_id,
            group_id,
            true,
            5,
            5000,
            None,
            json!(["fields:private"]),
            vec![("read_submission", json!({})), ("send_email", email_cfg)],
        )
        .await?;
    }

    Ok(())
}

async fn seed_builtin_templates(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let now = Utc::now();
    let templates = vec![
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
        let stmt = Query::insert()
            .into_table(WebhookTemplates::Table)
            .columns([
                WebhookTemplates::Id,
                WebhookTemplates::Key,
                WebhookTemplates::Name,
                WebhookTemplates::Description,
                WebhookTemplates::Category,
                WebhookTemplates::Definition,
                WebhookTemplates::Builtin,
                WebhookTemplates::CreatedAt,
                WebhookTemplates::UpdatedAt,
            ])
            .values_panic([
                id.into(),
                key.into(),
                name.into(),
                desc.into(),
                category.into(),
                definition.into(),
                true.into(),
                now.into(),
                now.into(),
            ])
            .to_owned();
        manager.exec_stmt(stmt).await?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. Add lifecycle & optimistic concurrency columns to `submissions`
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .add_column(
                        ColumnDef::new(Submissions::DeletedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .add_column(
                        ColumnDef::new(Submissions::Version)
                            .big_integer()
                            .not_null()
                            .default(1),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. Create `submission_events`
        manager
            .create_table(
                Table::create()
                    .table(SubmissionEvents::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(SubmissionEvents::Id)
                            .string_len(48)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::EventType)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::FormId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::GroupId)
                            .string_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::SubmissionId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::ActorType)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::ActorId)
                            .string_len(64)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::ChainDepth)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(SubmissionEvents::Payload).json().not_null())
                    .col(
                        ColumnDef::new(SubmissionEvents::DispatchedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(SubmissionEvents::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 3. Create `webhook_endpoints`
        manager
            .create_table(
                Table::create()
                    .table(WebhookEndpoints::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(WebhookEndpoints::Id)
                            .string_len(48)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::Name)
                            .string_len(200)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::FormId)
                            .string_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::GroupId)
                            .string_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::EventTypes)
                            .json()
                            .not_null(),
                    )
                    .col(ColumnDef::new(WebhookEndpoints::Filters).json().not_null())
                    .col(
                        ColumnDef::new(WebhookEndpoints::Secret)
                            .string_len(256)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::PreviousSecret)
                            .string_len(256)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::SecretRotatedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::Permissions)
                            .json()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::CircuitBrokenAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::MaxAttempts)
                            .integer()
                            .not_null()
                            .default(5),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::BackoffSecs)
                            .integer()
                            .not_null()
                            .default(30),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::TimeoutMs)
                            .integer()
                            .not_null()
                            .default(5000),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::AllowSelfEvents)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookEndpoints::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 4. Create `webhook_actions`
        manager
            .create_table(
                Table::create()
                    .table(WebhookActions::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(WebhookActions::Id)
                            .string_len(48)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookActions::EndpointId)
                            .string_len(48)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookActions::Position)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(WebhookActions::ActionType)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(ColumnDef::new(WebhookActions::Config).json().not_null())
                    .col(
                        ColumnDef::new(WebhookActions::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(WebhookActions::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookActions::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 5. Create `webhook_deliveries`
        manager
            .create_table(
                Table::create()
                    .table(WebhookDeliveries::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(WebhookDeliveries::Id)
                            .string_len(48)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::EventId)
                            .string_len(48)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::EndpointId)
                            .string_len(48)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::FormId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::SubmissionId)
                            .string_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::IdempotencyKey)
                            .string_len(128)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::Status)
                            .string_len(32)
                            .not_null()
                            .default("pending"),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::Attempts)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::NextAttemptAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::ResponseStatus)
                            .integer()
                            .null(),
                    )
                    .col(ColumnDef::new(WebhookDeliveries::LastError).text().null())
                    .col(
                        ColumnDef::new(WebhookDeliveries::ExecutionLog)
                            .json()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookDeliveries::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 6. Create `webhook_templates`
        manager
            .create_table(
                Table::create()
                    .table(WebhookTemplates::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(WebhookTemplates::Id)
                            .string_len(48)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Key)
                            .string_len(64)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Name)
                            .string_len(200)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Description)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Category)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Definition)
                            .json()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::Builtin)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(WebhookTemplates::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        seed_builtin_templates(manager).await?;

        // 7. Migrate legacy forms settings, hook_status, hooks, and notify_emails
        let backend = manager.get_database_backend();
        let db = manager.get_connection();
        let form_rows = db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, group_id, settings FROM forms".to_string(),
            ))
            .await?;

        for row in form_rows {
            let form_id: String = row.try_get("", "id")?;
            let group_id: Option<String> = row.try_get("", "group_id").ok();
            let settings_val: Value = match backend {
                DatabaseBackend::Sqlite => {
                    let raw: String = row.try_get("", "settings")?;
                    serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
                }
                _ => row.try_get("", "settings").unwrap_or_else(|_| json!({})),
            };
            let Some(mut settings) = settings_val.as_object().cloned() else {
                continue;
            };

            // Map legacy hook_status -> business status per form's old mapping
            let on_approve = settings
                .get("hook_on_approve_status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let on_reject = settings
                .get("hook_on_reject_status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();

            if !on_approve.is_empty() {
                let stmt = Query::update()
                    .table(Submissions::Table)
                    .value(Submissions::Status, on_approve)
                    .and_where(Expr::col(Submissions::FormId).eq(form_id.clone()))
                    .and_where(Expr::col(Submissions::HookStatus).eq("approved"))
                    .and_where(Expr::col(Submissions::Status).eq("new"))
                    .to_owned();
                manager.exec_stmt(stmt).await?;
            }
            if !on_reject.is_empty() {
                let stmt = Query::update()
                    .table(Submissions::Table)
                    .value(Submissions::Status, on_reject)
                    .and_where(Expr::col(Submissions::FormId).eq(form_id.clone()))
                    .and_where(Expr::col(Submissions::HookStatus).eq("rejected"))
                    .and_where(Expr::col(Submissions::Status).eq("new"))
                    .to_owned();
                manager.exec_stmt(stmt).await?;
            }

            // Only migrate standalone forms' hooks/notify here; grouped forms
            // inherit group-level webhooks migrated below so we don't duplicate.
            if group_id.is_none() {
                migrate_legacy_hooks_and_notify(manager, Some(&form_id), None, &settings).await?;
            }

            upgrade_statuses_array(&mut settings);
            settings.remove("hooks");
            settings.remove("notify_emails");
            settings.remove("hook_on_approve_status");
            settings.remove("hook_on_reject_status");

            let update_form = Query::update()
                .table(Forms::Table)
                .value(Forms::Settings, Value::Object(settings))
                .value(Forms::UpdatedAt, Utc::now())
                .and_where(Expr::col(Forms::Id).eq(form_id))
                .to_owned();
            manager.exec_stmt(update_form).await?;
        }

        // 8. Migrate legacy form_groups templates
        let group_rows = db
            .query_all_raw(Statement::from_string(
                backend,
                "SELECT id, template FROM form_groups".to_string(),
            ))
            .await?;
        for row in group_rows {
            let group_id: String = row.try_get("", "id")?;
            let tpl_val: Value = match backend {
                DatabaseBackend::Sqlite => {
                    let raw: String = row.try_get("", "template")?;
                    serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
                }
                _ => row.try_get("", "template").unwrap_or_else(|_| json!({})),
            };
            let Some(mut tpl) = tpl_val.as_object().cloned() else {
                continue;
            };
            if let Some(settings) = tpl.get_mut("settings").and_then(Value::as_object_mut) {
                migrate_legacy_hooks_and_notify(manager, None, Some(&group_id), settings).await?;
                upgrade_statuses_array(settings);
                settings.remove("hooks");
                settings.remove("notify_emails");
                settings.remove("hook_on_approve_status");
                settings.remove("hook_on_reject_status");
            }
            let update_group = Query::update()
                .table(FormGroups::Table)
                .value(FormGroups::Template, Value::Object(tpl))
                .value(FormGroups::UpdatedAt, Utc::now())
                .and_where(Expr::col(FormGroups::Id).eq(group_id))
                .to_owned();
            manager.exec_stmt(update_group).await?;
        }

        // 9. Drop legacy indexes, `hook_jobs`, and `submissions.hook_status`
        for drop_sql in [
            "DROP INDEX IF EXISTS idx_submissions_review_form",
            "DROP INDEX IF EXISTS idx_hook_jobs_status_updated",
            "DROP INDEX IF EXISTS idx_hook_jobs_updated",
            "DROP INDEX IF EXISTS idx_hook_jobs_due",
            "DROP INDEX IF EXISTS idx_hook_jobs_submission",
        ] {
            db.execute_unprepared(drop_sql).await?;
        }

        let mut drop_hook_jobs = Table::drop().table(HookJobs::Table).if_exists().to_owned();
        if backend == DatabaseBackend::Postgres {
            drop_hook_jobs.cascade();
        }
        manager.drop_table(drop_hook_jobs).await?;

        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .drop_column(Submissions::HookStatus)
                    .to_owned(),
            )
            .await?;

        // 10. Create indexes for new lifecycle & webhook queries
        let index_stmts = [
            "CREATE INDEX IF NOT EXISTS idx_submissions_form_deleted_created ON submissions (form_id, deleted_at, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_submissions_deleted_at ON submissions (deleted_at)",
            "CREATE INDEX IF NOT EXISTS idx_submission_events_undispatched ON submission_events (dispatched_at, created_at)",
            "CREATE INDEX IF NOT EXISTS idx_submission_events_submission ON submission_events (submission_id)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_endpoints_form ON webhook_endpoints (form_id)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_endpoints_group ON webhook_endpoints (group_id)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_actions_endpoint_pos ON webhook_actions (endpoint_id, position)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_due ON webhook_deliveries (status, next_attempt_at)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_endpoint_updated ON webhook_deliveries (endpoint_id, updated_at)",
            "CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_submission ON webhook_deliveries (submission_id)",
        ];
        for sql in index_stmts {
            db.execute_unprepared(sql).await?;
        }

        // 11. Recompute form counters after status migration
        db.execute_unprepared(
            "UPDATE forms SET \
             submission_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id AND submissions.deleted_at IS NULL), \
             pending_count = (SELECT COUNT(*) FROM submissions WHERE submissions.form_id = forms.id AND submissions.deleted_at IS NULL AND submissions.status = 'new'), \
             last_submission_at = (SELECT MAX(created_at) FROM submissions WHERE submissions.form_id = forms.id AND submissions.deleted_at IS NULL)",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for sql in [
            "DROP INDEX IF EXISTS idx_webhook_deliveries_submission",
            "DROP INDEX IF EXISTS idx_webhook_deliveries_endpoint_updated",
            "DROP INDEX IF EXISTS idx_webhook_deliveries_due",
            "DROP INDEX IF EXISTS idx_webhook_actions_endpoint_pos",
            "DROP INDEX IF EXISTS idx_webhook_endpoints_group",
            "DROP INDEX IF EXISTS idx_webhook_endpoints_form",
            "DROP INDEX IF EXISTS idx_submission_events_submission",
            "DROP INDEX IF EXISTS idx_submission_events_undispatched",
            "DROP INDEX IF EXISTS idx_submissions_deleted_at",
            "DROP INDEX IF EXISTS idx_submissions_form_deleted_created",
        ] {
            db.execute_unprepared(sql).await?;
        }
        manager
            .drop_table(
                Table::drop()
                    .table(WebhookTemplates::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(WebhookDeliveries::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(WebhookActions::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(WebhookEndpoints::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(SubmissionEvents::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .drop_column(Submissions::Version)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .drop_column(Submissions::DeletedAt)
                    .to_owned(),
            )
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table(Submissions::Table)
                    .add_column(
                        ColumnDef::new(Submissions::HookStatus)
                            .string_len(32)
                            .not_null()
                            .default("none"),
                    )
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
