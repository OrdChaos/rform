use chrono::{Duration, Utc};
use migration::{Migrator, MigratorTrait};
use sea_orm::{
    sea_query::Expr, ColumnTrait, ConnectionTrait, Database, DatabaseConnection, EntityTrait,
    PaginatorTrait, QueryFilter, Set, Statement,
};
use serde_json::{json, Value};
use uuid::Uuid;

use rform::models::{
    audit_logs, email_outbox, forms, submission_events, submissions, webhook_actions,
    webhook_deliveries, webhook_endpoints, webhook_templates,
};
use rform::services::events::{self, EventActor};
use rform::services::form_counters;
use rform::services::maintenance;
use rform::services::settings::{FormSettings, StatusDefinition};
use rform::services::statuses;
use rform::services::webhooks::{self, ActionInput, EndpointInput};

async fn setup_db() -> DatabaseConnection {
    let db = Database::connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite");
    Migrator::up(&db, None).await.expect("migrations up");
    db
}

async fn create_test_form(
    db: &DatabaseConnection,
    slug: &str,
    settings: FormSettings,
) -> forms::Model {
    let now = Utc::now();
    let model = forms::Model {
        id: Uuid::new_v4().to_string(),
        slug: slug.to_string(),
        name: format!("Form {slug}"),
        description: None,
        schema: json!({
            "fields": [
                {"name": "author_name", "label": "昵称", "type": "text", "required": true, "public": true, "admin_only": false},
                {"name": "email", "label": "邮箱", "type": "email", "required": false, "public": false, "admin_only": false},
                {"name": "content", "label": "内容", "type": "textarea", "required": true, "public": true, "admin_only": false},
                {"name": "parent_id", "label": "父提交", "type": "text", "required": false, "public": true, "admin_only": false},
                {"name": "secret_note", "label": "内部标记", "type": "text", "required": false, "public": false, "admin_only": true}
            ]
        }),
        settings: settings.to_value(),
        is_active: true,
        created_by: "admin-1".to_string(),
        created_at: now,
        updated_at: now,
        group_id: None,
        form_key: None,
        template_version: None,
        archived_at: None,
        submission_count: 0,
        pending_count: 0,
        last_submission_at: None,
    };
    let active: forms::ActiveModel = model.clone().into();
    forms::Entity::insert(active).exec(db).await.unwrap();
    model
}

async fn create_test_submission(
    db: &DatabaseConnection,
    form: &forms::Model,
    status: &str,
    payload: Value,
) -> submissions::Model {
    let now = Utc::now();
    let model = submissions::Model {
        id: Uuid::new_v4().to_string(),
        form_id: form.id.clone(),
        payload,
        ip: Some("127.0.0.1".to_string()),
        user_agent: Some("test-agent".to_string()),
        status: status.to_string(),
        notes: None,
        created_at: now,
        updated_at: now,
        group_id: form.group_id.clone(),
        submitter_hash: None,
        status_updated_at: Some(now),
        deleted_at: None,
        version: 1,
    };
    let active: submissions::ActiveModel = model.clone().into();
    submissions::Entity::insert(active).exec(db).await.unwrap();
    form_counters::on_submission_created(db, &form.id, status == statuses::UNREAD, now).await;
    model
}

async fn create_webhook(
    db: &DatabaseConnection,
    mut input: EndpointInput,
) -> webhook_endpoints::Model {
    webhooks::validate_endpoint_input(&mut input).expect("valid webhook input");
    let now = Utc::now();
    let id = format!("wh_{}", Uuid::new_v4().simple());
    let ep = webhook_endpoints::Model {
        id: id.clone(),
        name: input.name,
        form_id: input.form_id,
        group_id: input.group_id,
        event_types: json!(input.event_types),
        filters: input.filters,
        secret: input.secret,
        previous_secret: None,
        secret_rotated_at: None,
        permissions: json!(input.permissions),
        enabled: input.enabled,
        circuit_broken_at: None,
        max_attempts: input.max_attempts,
        backoff_secs: input.backoff_secs,
        timeout_ms: input.timeout_ms,
        allow_self_events: input.allow_self_events,
        created_at: now,
        updated_at: now,
    };
    let active: webhook_endpoints::ActiveModel = ep.clone().into();
    webhook_endpoints::Entity::insert(active)
        .exec(db)
        .await
        .unwrap();
    for (idx, act) in input.actions.into_iter().enumerate() {
        webhook_actions::Entity::insert(webhook_actions::ActiveModel {
            id: Set(format!("wa_{}", Uuid::new_v4().simple())),
            endpoint_id: Set(id.clone()),
            position: Set(idx as i32),
            action_type: Set(act.action_type),
            config: Set(act.config),
            enabled: Set(act.enabled),
            created_at: Set(now),
            updated_at: Set(now),
        })
        .exec(db)
        .await
        .unwrap();
    }
    ep
}

#[tokio::test]
async fn built_in_templates_seeded_without_llm_or_role_templates() {
    let db = setup_db().await;
    let templates = webhook_templates::Entity::find().all(&db).await.unwrap();
    let keys: Vec<String> = templates.iter().map(|t| t.key.clone()).collect();
    assert!(keys.contains(&"email".to_string()));
    assert!(keys.contains(&"http_request".to_string()));
    assert!(keys.contains(&"conditional_webhook".to_string()));
    assert!(keys.contains(&"read_and_act".to_string()));
    assert!(!keys
        .iter()
        .any(|k| k.contains("llm") || k.contains("openai")));
    assert!(!keys
        .iter()
        .any(|k| k.contains("blogger") || k.contains("author")));
}

#[tokio::test]
async fn webhook_pipeline_reads_parent_sends_email_and_changes_any_defined_status() {
    let db = setup_db().await;
    let settings = FormSettings {
        public_results: true,
        statuses: vec![
            StatusDefinition {
                key: "approved".into(),
                label: "已通过".into(),
                public_read: true,
                author_read: true,
                admin_read: true,
                webhook_read: true,
            },
            StatusDefinition {
                key: "hidden".into(),
                label: "已隐藏".into(),
                public_read: false,
                author_read: false,
                admin_read: true,
                webhook_read: false,
            },
        ],
        ..FormSettings::default()
    };
    let form = create_test_form(&db, "comments", settings).await;

    // Parent submission is approved (confirmed) -> its author_email can be notified.
    let parent = create_test_submission(
        &db,
        &form,
        "approved",
        json!({
            "author_name": "Alice",
            "email": "alice@example.com",
            "content": "Parent post"
        }),
    )
    .await;

    // Child reply references parent_id
    let child = create_test_submission(
        &db,
        &form,
        "new",
        json!({
            "author_name": "Bob",
            "email": "bob@example.com",
            "content": "Nice post!",
            "parent_id": parent.id,
            "secret_note": "top-secret"
        }),
    )
    .await;

    // Webhook pipeline: read_submission -> read_parent_submission -> condition(parent.author_email exists)
    // -> render_template -> send_email -> set_status(approved)
    let ep = create_webhook(
        &db,
        EndpointInput {
            name: "Reply notifier + auto approve".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![webhooks::PERM_EMAIL_VERIFIED_AUTHOR.into()],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![
                ActionInput {
                    action_type: "read_submission".into(),
                    config: json!({}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "read_parent_submission".into(),
                    config: json!({"field": "parent_id"}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "condition".into(),
                    config: json!({"path": "parent.author_email", "op": "exists", "on_false": "stop"}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "render_template".into(),
                    config: json!({
                        "output": "msg",
                        "template": "{{submission.payload.author_name}}: {{submission.payload.content}} (secret={{submission.payload.secret_note}})"
                    }),
                    enabled: true,
                },
                ActionInput {
                    action_type: "send_email".into(),
                    config: json!({
                        "to": "{{parent.author_email}}",
                        "subject": "{{form.name}} 新回复",
                        "content": "{{vars.msg}}",
                        "format": "text"
                    }),
                    enabled: true,
                },
                ActionInput {
                    action_type: "set_status".into(),
                    config: json!({"status": "approved", "reason": "auto-approved"}),
                    enabled: true,
                },
            ],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &child,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    let processed = webhooks::process_all_due_once(&db, None).await.unwrap();
    assert_eq!(processed, 1);

    // 1. Verify email was enqueued to confirmed parent email, and secret_note was NOT leaked
    //    because endpoint lacks `fields:admin_only`.
    let outbox = email_outbox::Entity::find().all(&db).await.unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].recipients, "alice@example.com");
    assert!(outbox[0].body.contains("Bob: Nice post!"));
    assert!(!outbox[0].body.contains("top-secret"));

    // 2. Verify submission status changed to `approved`, version bumped to 2, counters updated
    let updated_child = submissions::Entity::find_by_id(child.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_child.status, "approved");
    assert_eq!(updated_child.version, 2);

    let updated_form = forms::Entity::find_by_id(form.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_form.submission_count, 2);
    assert_eq!(updated_form.pending_count, 0);

    // 3. Verify audit log records webhook actor
    let audits = audit_logs::Entity::find().all(&db).await.unwrap();
    assert!(audits
        .iter()
        .any(|a| a.admin_id == format!("webhook:{}", ep.id) && a.action == "set_status"));

    // 4. Verify `submission.status_changed` event was emitted with chain_depth = 1
    let evs = submission_events::Entity::find()
        .filter(submission_events::Column::EventType.eq(events::EVENT_SUBMISSION_STATUS_CHANGED))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].chain_depth, 1);
    assert_eq!(evs[0].actor_type, "webhook");
    assert_eq!(evs[0].actor_id.as_deref(), Some(ep.id.as_str()));
}

#[tokio::test]
async fn webhook_rejects_undefined_status_and_cross_form_access_and_unreadable_status() {
    let db = setup_db().await;
    let settings = FormSettings {
        statuses: vec![StatusDefinition {
            key: "secret_status".into(),
            label: "隐藏状态".into(),
            public_read: false,
            author_read: false,
            admin_read: true,
            webhook_read: false,
        }],
        ..FormSettings::default()
    };
    let form_a = create_test_form(&db, "form-a", settings.clone()).await;
    let form_b = create_test_form(&db, "form-b", settings).await;

    let sub_a = create_test_submission(
        &db,
        &form_a,
        "new",
        json!({"author_name": "A", "content": "hi"}),
    )
    .await;
    let sub_b = create_test_submission(
        &db,
        &form_b,
        "new",
        json!({"author_name": "B", "content": "secret"}),
    )
    .await;
    let hidden_sub = create_test_submission(
        &db,
        &form_a,
        "secret_status",
        json!({"author_name": "Hidden", "content": "no webhook"}),
    )
    .await;

    // 1. Undefined status must fail delivery
    let _ep_bad_status = create_webhook(
        &db,
        EndpointInput {
            name: "bad status".into(),
            form_id: Some(form_a.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_status".into(),
                config: json!({"status": "does_not_exist"}),
                enabled: true,
            }],
        },
    )
    .await;

    // 2. Cross-form read_submission must be rejected
    let _ep_cross_form = create_webhook(
        &db,
        EndpointInput {
            name: "cross form".into(),
            form_id: Some(form_a.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "read_submission".into(),
                config: json!({"submission_id": sub_b.id}),
                enabled: true,
            }],
        },
    )
    .await;

    // 3. Reading a status with webhook_read=false must be rejected
    let _ep_unreadable = create_webhook(
        &db,
        EndpointInput {
            name: "unreadable status".into(),
            form_id: Some(form_a.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "read_submission".into(),
                config: json!({"submission_id": hidden_sub.id}),
                enabled: true,
            }],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form_a,
            submission: &sub_a,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    let processed = webhooks::process_all_due_once(&db, None).await.unwrap();
    assert_eq!(processed, 3);

    let deliveries = webhook_deliveries::Entity::find().all(&db).await.unwrap();
    assert_eq!(deliveries.len(), 3);
    assert!(deliveries.iter().all(|d| d.status == "failed"));
    assert!(deliveries
        .iter()
        .any(|d| d.last_error.as_deref().unwrap_or("").contains("不存在")));
    assert!(deliveries
        .iter()
        .any(|d| d.last_error.as_deref().unwrap_or("").contains("跨表单")));
    assert!(deliveries.iter().any(|d| d
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("不允许 Webhook 读取")));
}

#[tokio::test]
async fn loop_prevention_idempotency_circuit_breaker_and_retry() {
    let db = setup_db().await;
    let form = create_test_form(&db, "loop-form", FormSettings::default()).await;
    let sub = create_test_submission(
        &db,
        &form,
        "new",
        json!({"author_name": "Loop", "content": "test"}),
    )
    .await;

    // Webhook subscribes to status_changed AND updates status to `archived` ->
    // its own status_changed event must NOT re-trigger itself (allow_self_events=false).
    let ep = create_webhook(
        &db,
        EndpointInput {
            name: "archive on created/status_changed".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![
                events::EVENT_SUBMISSION_CREATED.into(),
                events::EVENT_SUBMISSION_STATUS_CHANGED.into(),
            ],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "archive".into(),
                config: json!({}),
                enabled: true,
            }],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &sub,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    assert_eq!(webhooks::process_all_due_once(&db, None).await.unwrap(), 1);
    // Second pass processes newly emitted status_changed/archived events; self-suppression prevents loop!
    assert_eq!(webhooks::process_all_due_once(&db, None).await.unwrap(), 0);
    let deliveries = webhook_deliveries::Entity::find().all(&db).await.unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].status, "succeeded");

    // Manual retry re-queues delivery
    assert!(webhooks::retry_delivery(&db, &deliveries[0].id)
        .await
        .unwrap());
    // Circuit breaker immediately pauses pending deliveries
    assert!(webhooks::set_circuit_breaker(&db, &ep.id, true)
        .await
        .unwrap());
    let after_trip = webhook_deliveries::Entity::find_by_id(deliveries[0].id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_trip.status, "circuit_open");

    // Leaving archived status is allowed (no transition whitelist)
    let archived_sub = submissions::Entity::find_by_id(sub.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(archived_sub.status, "archived");
    assert!(statuses::allowed(&FormSettings::default(), "handled"));
}

#[tokio::test]
async fn query_submissions_and_field_permissions_and_soft_delete_purge_counters() {
    let db = setup_db().await;
    let form = create_test_form(&db, "query-form", FormSettings::default()).await;

    let parent = create_test_submission(
        &db,
        &form,
        "handled",
        json!({"author_name": "P", "email": "p@example.com", "content": "root"}),
    )
    .await;
    let c1 = create_test_submission(
        &db,
        &form,
        "new",
        json!({"author_name": "C1", "email": "c1@example.com", "content": "r1", "parent_id": parent.id}),
    )
    .await;
    let c2 = create_test_submission(
        &db,
        &form,
        "new",
        json!({"author_name": "C2", "email": "c2@example.com", "content": "r2", "parent_id": parent.id}),
    )
    .await;

    // Soft-delete c2 and verify counters + purge
    let now = Utc::now();
    submissions::Entity::update_many()
        .col_expr(submissions::Column::DeletedAt, Expr::value(Some(now)))
        .filter(submissions::Column::Id.eq(&c2.id))
        .exec(&db)
        .await
        .unwrap();
    form_counters::on_submission_deleted(&db, &form.id, true).await;

    let f_after_soft = forms::Entity::find_by_id(form.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f_after_soft.submission_count, 2);
    assert_eq!(f_after_soft.pending_count, 1);

    // Webhook queries submissions by parent_id; must only see non-deleted c1 (count = 1)
    let _ep = create_webhook(
        &db,
        EndpointInput {
            name: "query children".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![webhooks::PERM_FIELDS_PRIVATE.into()],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 10,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![
                ActionInput {
                    action_type: "query_submissions".into(),
                    config: json!({"status": "new", "parent_id": parent.id, "limit": 20, "as": "children"}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "condition".into(),
                    config: json!({"path": "children", "op": "gt", "value": 0, "on_false": "stop"}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "set_status".into(),
                    config: json!({"status": "read"}),
                    enabled: true,
                },
            ],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &c1,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    assert_eq!(webhooks::process_all_due_once(&db, None).await.unwrap(), 1);
    let deliveries = webhook_deliveries::Entity::find().all(&db).await.unwrap();
    assert_eq!(deliveries[0].status, "succeeded");
    let log = deliveries[0]
        .execution_log
        .as_ref()
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(log[0]["count"], json!(1));

    // Recompute counters matches live rows (2 total, 0 pending because c1 became read)
    form_counters::recompute(&db, &form.id).await.unwrap();
    let f_reconciled = forms::Entity::find_by_id(form.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(f_reconciled.submission_count, 2);
    assert_eq!(f_reconciled.pending_count, 0);

    // Purge c2 physically cleans submission + dependent records
    let purged = maintenance::purge_submissions_batch(&db, std::slice::from_ref(&c2.id))
        .await
        .unwrap();
    assert_eq!(purged, 1);
    assert!(submissions::Entity::find_by_id(c2.id)
        .one(&db)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn legacy_migration_000016_preserves_hook_status_hooks_and_notify_emails() {
    let db = Database::connect("sqlite::memory:").await.unwrap();
    // Run migrations 1..=15 (everything BEFORE 000016)
    Migrator::up(&db, Some(15)).await.unwrap();

    let now = Utc::now().to_rfc3339();
    let form_id = Uuid::new_v4().to_string();
    let legacy_settings = json!({
        "cap_enabled": false,
        "challenge_provider": "",
        "notify_emails": "ops@example.com",
        "honeypot": "_gotcha",
        "success_redirect_url": "",
        "public_results": true,
        "statuses": [
            {"key": "approved", "label": "已通过", "public": true},
            {"key": "rejected", "label": "已拒绝", "public": false}
        ],
        "hook_on_approve_status": "approved",
        "hook_on_reject_status": "rejected",
        "hooks": [
            {
                "id": "h_http",
                "type": "http_json",
                "enabled": true,
                "config": {"url": "https://api.example.com/hook", "secret_ref": "RFORM_HOOK_SIG"}
            },
            {
                "id": "h_llm",
                "type": "openai_compatible",
                "enabled": true,
                "config": {
                    "endpoint": "https://api.openai.com/v1/chat/completions",
                    "model": "gpt-4o-mini",
                    "api_key_ref": "RFORM_HOOK_OPENAI_KEY"
                }
            }
        ]
    });

    db.execute_raw(Statement::from_sql_and_values(
        sea_orm::DatabaseBackend::Sqlite,
        "INSERT INTO forms (id, slug, name, schema, settings, is_active, created_by, created_at, updated_at, submission_count, pending_count) VALUES (?, ?, ?, ?, ?, 1, 'admin-1', ?, ?, 2, 2)",
        vec![
            form_id.clone().into(),
            "legacy-form".into(),
            "Legacy".into(),
            json!({"fields": [{"name": "msg", "type": "text"}]}).to_string().into(),
            legacy_settings.to_string().into(),
            now.clone().into(),
            now.clone().into(),
        ],
    ))
    .await
    .unwrap();

    let sub_approved = Uuid::new_v4().to_string();
    let sub_rejected = Uuid::new_v4().to_string();
    for (sid, hstat) in [(&sub_approved, "approved"), (&sub_rejected, "rejected")] {
        db.execute_raw(Statement::from_sql_and_values(
            sea_orm::DatabaseBackend::Sqlite,
            "INSERT INTO submissions (id, form_id, payload, status, hook_status, created_at, updated_at) VALUES (?, ?, ?, 'new', ?, ?, ?)",
            vec![
                sid.clone().into(),
                form_id.clone().into(),
                json!({"msg": "hi"}).to_string().into(),
                hstat.into(),
                now.clone().into(),
                now.clone().into(),
            ],
        ))
        .await
        .unwrap();
    }

    // Seed a legacy row into `hook_jobs` to verify migration 000016 cleanly drops the table.
    db.execute_raw(Statement::from_sql_and_values(
        sea_orm::DatabaseBackend::Sqlite,
        "INSERT INTO hook_jobs (id, form_id, submission_id, hook_id, hook_type, status, attempts, next_attempt_at, created_at, updated_at) VALUES (?, ?, ?, 'h_http', 'http_json', 'approved', 1, ?, ?, ?)",
        vec![
            Uuid::new_v4().to_string().into(),
            form_id.clone().into(),
            sub_approved.clone().into(),
            now.clone().into(),
            now.clone().into(),
            now.clone().into(),
        ],
    ))
    .await
    .unwrap();

    // Now run migration 000016!
    Migrator::up(&db, None).await.unwrap();

    // 0. Legacy `hook_jobs` table, legacy hook indexes, and `submissions.hook_status` column were dropped
    let hook_jobs_exists = db
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type='table' AND name='hook_jobs'".to_string(),
        ))
        .await
        .unwrap();
    assert!(
        hook_jobs_exists.is_none(),
        "legacy hook_jobs table must be dropped by migration 000016"
    );
    let legacy_indexes = db
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type='index' AND name IN ('idx_submissions_review_form', 'idx_hook_jobs_status_updated', 'idx_hook_jobs_updated', 'idx_hook_jobs_due', 'idx_hook_jobs_submission')".to_string(),
        ))
        .await
        .unwrap();
    assert!(
        legacy_indexes.is_empty(),
        "legacy hook indexes must be dropped by migration 000016"
    );
    let submission_cols = db
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA table_info(submissions)".to_string(),
        ))
        .await
        .unwrap();
    let has_hook_status_col = submission_cols
        .iter()
        .any(|row| row.try_get::<String>("", "name").ok().as_deref() == Some("hook_status"));
    assert!(
        !has_hook_status_col,
        "submissions.hook_status column must be dropped by migration 000016"
    );

    // 1. Legacy hook_status was mapped into business status before hook_status was dropped
    let s1 = submissions::Entity::find_by_id(sub_approved)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let s2 = submissions::Entity::find_by_id(sub_rejected)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s1.status, "approved");
    assert_eq!(s2.status, "rejected");

    // 2. Form settings stripped old keys & upgraded statuses to 4 permissions
    let migrated_form = forms::Entity::find_by_id(form_id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let settings_obj = migrated_form.settings.as_object().unwrap();
    assert!(!settings_obj.contains_key("hooks"));
    assert!(!settings_obj.contains_key("notify_emails"));
    assert!(!settings_obj.contains_key("hook_on_approve_status"));
    assert!(!settings_obj.contains_key("hook_on_reject_status"));
    let parsed_settings = FormSettings::from_value(&migrated_form.settings);
    assert!(statuses::can_public_read(&parsed_settings, "approved"));
    assert!(statuses::can_author_read(&parsed_settings, "approved"));
    assert!(statuses::can_webhook_read(&parsed_settings, "approved"));

    // 3. 3 webhooks were migrated (http_json -> http_request, openai_compatible -> http_request, notify_emails -> send_email)
    let migrated_eps = webhook_endpoints::Entity::find()
        .filter(webhook_endpoints::Column::FormId.eq(&form_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(migrated_eps.len(), 3);

    let all_actions = webhook_actions::Entity::find().all(&db).await.unwrap();
    let http_actions = all_actions
        .iter()
        .filter(|a| a.action_type == "http_request")
        .count();
    let email_actions = all_actions
        .iter()
        .filter(|a| a.action_type == "send_email")
        .count();
    assert_eq!(http_actions, 2);
    assert_eq!(email_actions, 1);

    // 4. Counters were recomputed cleanly (neither approved nor rejected is 'new')
    assert_eq!(migrated_form.submission_count, 2);
    assert_eq!(migrated_form.pending_count, 0);

    // 5. Grace-period cleanup test on a soft-deleted submission older than 30 days
    let old_deleted = Utc::now() - Duration::days(35);
    submissions::Entity::update_many()
        .col_expr(
            submissions::Column::DeletedAt,
            Expr::value(Some(old_deleted)),
        )
        .filter(submissions::Column::Id.eq(&s2.id))
        .exec(&db)
        .await
        .unwrap();
    maintenance::run_cleanup(&db).await;
    assert_eq!(submissions::Entity::find().count(&db).await.unwrap(), 1);
}

fn custom_status_settings() -> FormSettings {
    FormSettings {
        public_results: true,
        statuses: vec![
            StatusDefinition {
                key: "approved".into(),
                label: "已通过".into(),
                public_read: true,
                author_read: true,
                admin_read: true,
                webhook_read: true,
            },
            StatusDefinition {
                key: "rejected".into(),
                label: "已拒绝".into(),
                public_read: false,
                author_read: true,
                admin_read: true,
                webhook_read: true,
            },
        ],
        ..FormSettings::default()
    }
}

#[tokio::test]
async fn send_email_html_escapes_untrusted_submission_payload() {
    let db = setup_db().await;
    let form = create_test_form(&db, "xss-mail", custom_status_settings()).await;
    let sub = create_test_submission(
        &db,
        &form,
        "new",
        json!({
            "author_name": "Mallory",
            "content": "<img src=x onerror=alert(1)><b>hi</b>",
            "email": "attacker@example.com"
        }),
    )
    .await;

    create_webhook(
        &db,
        EndpointInput {
            name: "html-notify".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![
                ActionInput {
                    action_type: "read_submission".into(),
                    config: json!({}),
                    enabled: true,
                },
                ActionInput {
                    action_type: "send_email".into(),
                    config: json!({
                        "to": "ops@example.com",
                        "subject": "新提交",
                        "content": "<p>消息：{{submission.payload.content}}</p>",
                        "format": "html"
                    }),
                    enabled: true,
                },
            ],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &sub,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    webhooks::process_all_due_once(&db, None).await.unwrap();

    let mail = email_outbox::Entity::find()
        .one(&db)
        .await
        .unwrap()
        .expect("email enqueued");
    let html = mail.html_body.expect("html body");
    assert!(
        !html.contains("<img src=x onerror="),
        "untrusted submission HTML must be escaped: {html}"
    );
    assert!(
        html.contains("&lt;img src=x onerror=alert(1)&gt;"),
        "expected escaped payload in HTML email: {html}"
    );
}

#[tokio::test]
async fn chain_depth_limit_breaks_mutual_webhook_loop() {
    let db = setup_db().await;
    let form = create_test_form(&db, "ping-pong", custom_status_settings()).await;
    let sub = create_test_submission(
        &db,
        &form,
        "new",
        json!({"author_name": "Bob", "content": "loop"}),
    )
    .await;

    // Webhook A: status -> approved => sets status to rejected
    create_webhook(
        &db,
        EndpointInput {
            name: "wh-a".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_STATUS_CHANGED.into()],
            filters: json!({ "to_status": "approved" }),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_status".into(),
                config: json!({ "status": "rejected" }),
                enabled: true,
            }],
        },
    )
    .await;

    // Webhook B: status -> rejected => sets status to approved
    create_webhook(
        &db,
        EndpointInput {
            name: "wh-b".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            event_types: vec![events::EVENT_SUBMISSION_STATUS_CHANGED.into()],
            filters: json!({ "to_status": "rejected" }),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_status".into(),
                config: json!({ "status": "approved" }),
                enabled: true,
            }],
        },
    )
    .await;

    // Seed initial status_changed event at chain_depth = 0 -> approved
    submissions::Entity::update_many()
        .col_expr(submissions::Column::Status, Expr::value("approved"))
        .filter(submissions::Column::Id.eq(&sub.id))
        .exec(&db)
        .await
        .unwrap();
    let mut after = sub.clone();
    after.status = "approved".to_string();
    events::record_status_change(
        &db,
        &form,
        &after,
        "new",
        "approved",
        EventActor::admin("admin-1"),
        None,
        0,
    )
    .await
    .unwrap();

    // Run up to 15 cycles; the loop MUST terminate at WEBHOOK_MAX_CHAIN_DEPTH (default 5).
    let mut total_processed = 0usize;
    for _ in 0..15 {
        let n = webhooks::process_all_due_once(&db, None).await.unwrap();
        total_processed += n;
        if n == 0 {
            break;
        }
    }
    let max_depth = events::max_chain_depth() as usize;
    assert_eq!(
        total_processed, max_depth,
        "mutual webhook loop must stop cleanly at max chain depth"
    );
    let undispatched = submission_events::Entity::find()
        .filter(submission_events::Column::DispatchedAt.is_null())
        .count(&db)
        .await
        .unwrap();
    assert_eq!(undispatched, 0);
}

#[tokio::test]
async fn cross_form_set_status_respects_scope_and_target_form_provenance() {
    let db = setup_db().await;
    let mut form_a = create_test_form(&db, "scope-a", custom_status_settings()).await;
    let mut form_b = create_test_form(&db, "scope-b", custom_status_settings()).await;
    let mut form_outside = create_test_form(&db, "scope-outside", custom_status_settings()).await;

    for (f, gid) in [
        (&mut form_a, "grp-1"),
        (&mut form_b, "grp-1"),
        (&mut form_outside, "grp-other"),
    ] {
        f.group_id = Some(gid.to_string());
        forms::Entity::update_many()
            .col_expr(forms::Column::GroupId, Expr::value(Some(gid.to_string())))
            .filter(forms::Column::Id.eq(&f.id))
            .exec(&db)
            .await
            .unwrap();
    }

    let sub_a = create_test_submission(
        &db,
        &form_a,
        "new",
        json!({"author_name": "A", "content": "trigger"}),
    )
    .await;
    let sub_b = create_test_submission(
        &db,
        &form_b,
        "new",
        json!({"author_name": "B", "content": "sibling"}),
    )
    .await;
    let sub_out = create_test_submission(
        &db,
        &form_outside,
        "new",
        json!({"author_name": "C", "content": "other"}),
    )
    .await;

    // Group-scoped webhook updating a sibling form's submission must succeed AND emit event with form_b.id
    create_webhook(
        &db,
        EndpointInput {
            name: "group-updater".into(),
            form_id: None,
            group_id: Some("grp-1".into()),
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_status".into(),
                config: json!({ "submission_id": sub_b.id, "status": "approved" }),
                enabled: true,
            }],
        },
    )
    .await;

    // Group-scoped webhook trying to update a submission outside grp-1 must fail
    let bad_ep = create_webhook(
        &db,
        EndpointInput {
            name: "out-of-scope-updater".into(),
            form_id: None,
            group_id: Some("grp-1".into()),
            event_types: vec![events::EVENT_SUBMISSION_CREATED.into()],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 3,
            backoff_secs: 30,
            timeout_ms: 5000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_status".into(),
                config: json!({ "submission_id": sub_out.id, "status": "approved" }),
                enabled: true,
            }],
        },
    )
    .await;

    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form_a,
            submission: &sub_a,
            from_status: None,
            to_status: Some("new"),
            actor: EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    webhooks::process_all_due_once(&db, None).await.unwrap();

    // Sibling sub_b updated and event recorded under form_b.id (NOT form_a.id!)
    let reloaded_b = submissions::Entity::find_by_id(sub_b.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded_b.status, "approved");

    let status_evt = submission_events::Entity::find()
        .filter(submission_events::Column::SubmissionId.eq(&sub_b.id))
        .filter(submission_events::Column::EventType.eq(events::EVENT_SUBMISSION_STATUS_CHANGED))
        .one(&db)
        .await
        .unwrap()
        .expect("status changed event for sibling");
    assert_eq!(
        status_evt.form_id, form_b.id,
        "event form_id must match target submission's form, not triggering form"
    );

    // Out-of-scope sub_out must remain untouched and bad_ep delivery recorded an error
    let reloaded_out = submissions::Entity::find_by_id(sub_out.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded_out.status, "new");
    let bad_del = webhook_deliveries::Entity::find()
        .filter(webhook_deliveries::Column::EndpointId.eq(&bad_ep.id))
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert!(
        bad_del
            .last_error
            .as_deref()
            .unwrap_or("")
            .contains("跨表单"),
        "expected cross-form rejection, got {:?}",
        bad_del.last_error
    );
}
