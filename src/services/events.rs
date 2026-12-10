//! Transactional event outbox for submission lifecycle events.
//!
//! All business-state mutations write an immutable event row inside the same
//! database transaction as the `submissions` mutation. The Webhook dispatcher
//! reads undispatched events and fans them out to matching webhook endpoints.

use chrono::Utc;
use sea_orm::{ConnectionTrait, EntityTrait, Set};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::models::{forms, submission_events, submissions};
use crate::services::schema;

pub const EVENT_SUBMISSION_CREATED: &str = "submission.created";
pub const EVENT_SUBMISSION_STATUS_CHANGED: &str = "submission.status_changed";
pub const EVENT_SUBMISSION_ARCHIVED: &str = "submission.archived";
pub const EVENT_SUBMISSION_DELETED: &str = "submission.deleted";

pub const ALL_EVENT_TYPES: [&str; 4] = [
    EVENT_SUBMISSION_CREATED,
    EVENT_SUBMISSION_STATUS_CHANGED,
    EVENT_SUBMISSION_ARCHIVED,
    EVENT_SUBMISSION_DELETED,
];

pub fn max_chain_depth() -> i32 {
    std::env::var("WEBHOOK_MAX_CHAIN_DEPTH")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(5)
        .clamp(1, 20)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventActor {
    #[serde(rename = "type")]
    pub actor_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl EventActor {
    pub fn public() -> Self {
        Self {
            actor_type: "public".to_string(),
            id: None,
        }
    }

    pub fn admin(admin_id: impl Into<String>) -> Self {
        Self {
            actor_type: "admin".to_string(),
            id: Some(admin_id.into()),
        }
    }

    pub fn webhook(webhook_id: impl Into<String>) -> Self {
        Self {
            actor_type: "webhook".to_string(),
            id: Some(webhook_id.into()),
        }
    }

    pub fn system() -> Self {
        Self {
            actor_type: "system".to_string(),
            id: None,
        }
    }
}

/// Safe public-only snapshot included inside event envelopes.
/// Private and admin-only fields are NEVER placed in the generic event
/// snapshot; webhooks that need them must explicitly request `read_submission`
/// with the appropriate endpoint permissions.
pub fn build_safe_snapshot(form: &forms::Model, submission: &submissions::Model) -> Value {
    let parsed_schema = schema::parse_schema(&form.schema).ok();
    let payload_map = submission.payload.as_object();
    let mut public_payload = Map::new();
    if let (Some(parsed), Some(map)) = (parsed_schema.as_ref(), payload_map) {
        for field in &parsed.fields {
            if field.admin_only || !field.public {
                continue;
            }
            if field.derived.is_some() {
                if let Some(val) = schema::derived_value(field, map) {
                    public_payload.insert(field.name.clone(), val);
                }
            } else if let Some(val) = map.get(&field.name) {
                if !val.is_null() {
                    public_payload.insert(field.name.clone(), val.clone());
                }
            }
        }
    }
    json!({
        "id": submission.id,
        "form_id": submission.form_id,
        "group_id": submission.group_id,
        "status": submission.status,
        "version": submission.version,
        "created_at": submission.created_at,
        "updated_at": submission.updated_at,
        "deleted_at": submission.deleted_at,
        "public_payload": public_payload,
    })
}

pub struct RecordEvent<'a> {
    pub event_type: &'a str,
    pub form: &'a forms::Model,
    pub submission: &'a submissions::Model,
    pub from_status: Option<&'a str>,
    pub to_status: Option<&'a str>,
    pub actor: EventActor,
    pub reason: Option<&'a str>,
    pub chain_depth: i32,
}

pub async fn record<C: ConnectionTrait>(
    db: &C,
    input: RecordEvent<'_>,
) -> Result<submission_events::Model, String> {
    let now = Utc::now();
    let id = format!("evt_{}", Uuid::new_v4().simple());
    let snapshot = build_safe_snapshot(input.form, input.submission);
    let mut data = Map::new();
    data.insert(
        "submission_id".to_string(),
        Value::String(input.submission.id.clone()),
    );
    data.insert("form_id".to_string(), Value::String(input.form.id.clone()));
    if let Some(gid) = &input.form.group_id {
        data.insert("group_id".to_string(), Value::String(gid.clone()));
    }
    if let Some(from) = input.from_status {
        data.insert("from_status".to_string(), Value::String(from.to_string()));
    }
    if let Some(to) = input.to_status {
        data.insert("to_status".to_string(), Value::String(to.to_string()));
    }
    data.insert(
        "actor".to_string(),
        serde_json::to_value(&input.actor).unwrap_or_else(|_| json!({"type": "system"})),
    );
    if let Some(reason) = input.reason.map(str::trim).filter(|r| !r.is_empty()) {
        data.insert(
            "reason".to_string(),
            Value::String(reason.chars().take(1000).collect()),
        );
    }
    data.insert("snapshot".to_string(), snapshot);

    let envelope = json!({
        "id": id,
        "type": input.event_type,
        "created_at": now.to_rfc3339(),
        "schema_version": 1,
        "chain_depth": input.chain_depth,
        "data": Value::Object(data),
    });

    let model = submission_events::Model {
        id: id.clone(),
        event_type: input.event_type.to_string(),
        form_id: input.form.id.clone(),
        group_id: input.form.group_id.clone(),
        submission_id: input.submission.id.clone(),
        actor_type: input.actor.actor_type.clone(),
        actor_id: input.actor.id.clone(),
        chain_depth: input.chain_depth,
        payload: envelope,
        dispatched_at: None,
        created_at: now,
    };

    submission_events::Entity::insert(submission_events::ActiveModel {
        id: Set(model.id.clone()),
        event_type: Set(model.event_type.clone()),
        form_id: Set(model.form_id.clone()),
        group_id: Set(model.group_id.clone()),
        submission_id: Set(model.submission_id.clone()),
        actor_type: Set(model.actor_type.clone()),
        actor_id: Set(model.actor_id.clone()),
        chain_depth: Set(model.chain_depth),
        payload: Set(model.payload.clone()),
        dispatched_at: Set(None),
        created_at: Set(model.created_at),
    })
    .exec(db)
    .await
    .map_err(|e| format!("could not record submission event: {e}"))?;

    Ok(model)
}

/// Records `submission.status_changed`, and if `to_status == "archived"` also
/// records `submission.archived` within the same transaction.
#[allow(clippy::too_many_arguments)]
pub async fn record_status_change<C: ConnectionTrait>(
    db: &C,
    form: &forms::Model,
    submission: &submissions::Model,
    from_status: &str,
    to_status: &str,
    actor: EventActor,
    reason: Option<&str>,
    chain_depth: i32,
) -> Result<(), String> {
    if from_status == to_status {
        return Ok(());
    }
    record(
        db,
        RecordEvent {
            event_type: EVENT_SUBMISSION_STATUS_CHANGED,
            form,
            submission,
            from_status: Some(from_status),
            to_status: Some(to_status),
            actor: actor.clone(),
            reason,
            chain_depth,
        },
    )
    .await?;
    if to_status == crate::services::statuses::ARCHIVED {
        record(
            db,
            RecordEvent {
                event_type: EVENT_SUBMISSION_ARCHIVED,
                form,
                submission,
                from_status: Some(from_status),
                to_status: Some(to_status),
                actor,
                reason,
                chain_depth,
            },
        )
        .await?;
    }
    Ok(())
}
