use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use chrono::{Duration as ChronoDuration, Utc};
use loco_rs::boot::{create_app, StartMode};
use loco_rs::config::Config;
use loco_rs::environment::Environment;
use migration::{Migrator, MigratorTrait};
use rform::app::App;
use rform::models::{
    admins, email_outbox, form_groups, forms, pre_hook_runs, submission_admin_tokens,
    submission_events, submissions, webhook_actions, webhook_deliveries, webhook_endpoints,
};
use rform::services::auth::hash_password_async;
use rform::services::sanitize::{self, SanitizeProfileConfig};
use rform::services::schema;
use rform::services::settings::FormSettings;
use rform::services::webhooks::{
    self, ActionInput, EndpointInput, PreHookOutcome, SubmitAuthContext,
};
use rform::services::{events, submission_tokens, system_settings};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Database, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, Set,
};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

async fn setup_db() -> DatabaseConnection {
    let db = Database::connect("sqlite::memory:").await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    db
}

async fn boot_app_server() -> (DatabaseConnection, String, tokio::task::JoinHandle<()>) {
    let mut config = Config::new(&Environment::Test).expect("load test config");
    config.database.uri = "sqlite::memory:".to_string();
    config.database.auto_migrate = true;
    config.cache = loco_rs::config::CacheConfig::Null;
    let boot = create_app::<App, Migrator>(StartMode::ServerOnly, &Environment::Test, config)
        .await
        .expect("boot test app");
    let db = boot.app_context.db.clone();
    let router = boot.router.expect("router");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (db, format!("http://{addr}"), handle)
}

async fn insert_admin(db: &DatabaseConnection, email: &str, password: &str) -> admins::Model {
    let now = Utc::now();
    let hash = hash_password_async(password.to_string()).await.unwrap();
    let admin = admins::Model {
        id: Uuid::new_v4().to_string(),
        email: email.to_ascii_lowercase(),
        password_hash: hash,
        created_at: now,
    };
    let active: admins::ActiveModel = admin.clone().into();
    admins::Entity::insert(active).exec(db).await.unwrap();
    admin
}

async fn insert_form(
    db: &DatabaseConnection,
    slug: &str,
    group_id: Option<&str>,
    schema_val: Value,
    settings: FormSettings,
) -> forms::Model {
    let now = Utc::now();
    let model = forms::Model {
        id: Uuid::new_v4().to_string(),
        slug: slug.to_string(),
        name: format!("Form {slug}"),
        description: None,
        schema: schema_val,
        settings: settings.to_value(),
        is_active: true,
        created_by: "admin-1".to_string(),
        created_at: now,
        updated_at: now,
        group_id: group_id.map(ToString::to_string),
        form_key: group_id.map(|_| slug.to_string()),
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

#[allow(clippy::too_many_arguments)]
async fn insert_pre_hook(
    db: &DatabaseConnection,
    id: &str,
    form_id: Option<&str>,
    group_id: Option<&str>,
    position: i32,
    created_at: chrono::DateTime<Utc>,
    timeout_ms: i32,
    actions: Vec<ActionInput>,
) -> webhook_endpoints::Model {
    let mut input = EndpointInput {
        name: format!("prehook-{id}"),
        form_id: form_id.map(ToString::to_string),
        group_id: group_id.map(ToString::to_string),
        phase: webhooks::PHASE_BEFORE_SUBMISSION_CREATE.to_string(),
        position,
        event_types: vec![],
        filters: json!({}),
        permissions: vec![],
        enabled: true,
        max_attempts: 1,
        backoff_secs: 30,
        timeout_ms,
        allow_self_events: false,
        secret: None,
        actions,
    };
    webhooks::validate_endpoint_input(&mut input).expect("valid pre-hook input");
    let ep = webhook_endpoints::Model {
        id: id.to_string(),
        name: input.name,
        form_id: input.form_id,
        group_id: input.group_id,
        phase: input.phase,
        position: input.position,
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
        created_at,
        updated_at: created_at,
    };
    let active: webhook_endpoints::ActiveModel = ep.clone().into();
    webhook_endpoints::Entity::insert(active)
        .exec(db)
        .await
        .unwrap();
    for (idx, act) in input.actions.into_iter().enumerate() {
        webhook_actions::Entity::insert(webhook_actions::ActiveModel {
            id: Set(format!("wa_{}", Uuid::new_v4().simple())),
            endpoint_id: Set(ep.id.clone()),
            position: Set(idx as i32),
            action_type: Set(act.action_type),
            config: Set(act.config),
            enabled: Set(act.enabled),
            created_at: Set(created_at),
            updated_at: Set(created_at),
        })
        .exec(db)
        .await
        .unwrap();
    }
    ep
}

#[tokio::test]
async fn pre_hooks_execute_serially_in_position_created_at_id_order_and_propagate_mutations() {
    let db = setup_db().await;
    let form_schema = json!({
        "fields": [
            { "name": "content", "type": "html", "required": true, "max_length": 2000, "public": true }
        ]
    });
    let form = insert_form(
        &db,
        "order-test",
        None,
        form_schema,
        FormSettings::default(),
    )
    .await;
    let parsed_schema = schema::parse_schema(&form.schema).unwrap();
    let settings = FormSettings::from_value(&form.settings);

    let t0 = Utc::now() - ChronoDuration::seconds(20);
    let t1 = Utc::now() - ChronoDuration::seconds(10);

    // Insert intentionally out of order to verify (position ASC, created_at ASC, id ASC).
    insert_pre_hook(
        &db,
        "wh_pos10",
        Some(&form.id),
        None,
        10,
        t0,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "content", "value": "{{draft.content}}->4<script>alert(1)</script>" }),
                enabled: true,
            },
            ActionInput {
                action_type: "sanitize".into(),
                config: json!({ "field": "content", "profile": "html" }),
                enabled: true,
            },
        ],
    )
    .await;

    insert_pre_hook(
        &db,
        "wh_pos0_later",
        Some(&form.id),
        None,
        0,
        t1,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "content", "value": "{{draft.content}}->3" }),
                enabled: true,
            },
        ],
    )
    .await;

    // Same position 0 and same created_at t0 -> tie-break by id ASC (`wh_pos0_a` before `wh_pos0_b`).
    insert_pre_hook(
        &db,
        "wh_pos0_b",
        Some(&form.id),
        None,
        0,
        t0,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "content", "value": "{{draft.content}}->2" }),
                enabled: true,
            },
        ],
    )
    .await;

    insert_pre_hook(
        &db,
        "wh_pos0_a",
        Some(&form.id),
        None,
        0,
        t0,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "content", "value": "{{draft.content}}->1" }),
                enabled: true,
            },
        ],
    )
    .await;

    let mut initial = serde_json::Map::new();
    initial.insert("content".into(), json!("<p>start</p>"));

    let outcome = webhooks::run_before_submission_create(
        &db,
        &form,
        &parsed_schema,
        &settings,
        initial,
        &SubmitAuthContext::default(),
    )
    .await;

    let final_draft = match outcome {
        PreHookOutcome::Allow(map) => map,
        PreHookOutcome::Reject { code, message, .. } => {
            panic!("expected Allow, got Reject({code}: {message})");
        }
    };
    let final_content = final_draft.get("content").and_then(Value::as_str).unwrap();
    // Script tag stripped by ammonia, serial order 1 -> 2 -> 3 -> 4 preserved!
    assert!(!final_content.contains("<script"));
    assert!(final_content.contains("start"));
    assert!(
        final_content.contains("-&gt;1-&gt;2-&gt;3-&gt;4")
            || final_content.contains("->1->2->3->4")
    );

    // Verify pre_hook_runs logged strictly in order and never stored raw payload.
    let runs = pre_hook_runs::Entity::find()
        .filter(pre_hook_runs::Column::FormId.eq(&form.id))
        .order_by_asc(pre_hook_runs::Column::CreatedAt)
        .all(&db)
        .await
        .unwrap();
    let hook_order: Vec<&str> = runs.iter().map(|r| r.hook_id.as_str()).collect();
    assert_eq!(
        hook_order,
        vec!["wh_pos0_a", "wh_pos0_b", "wh_pos0_later", "wh_pos10"]
    );
    for run in &runs {
        assert_eq!(run.status, "ok");
        assert_eq!(run.submission_draft_hash.len(), 64);
        assert!(!run.submission_draft_hash.contains("start"));
    }
}

#[tokio::test]
async fn pre_hook_reject_stops_chain_immediately_with_zero_db_side_effects_and_bounds() {
    // 1. Validation bounds for reject (forbid 500, 302, overlong code/message)
    for bad_cfg in [
        json!({ "status": 500, "code": "err", "message": "boom" }),
        json!({ "status": 302, "code": "redir", "message": "go" }),
        json!({ "status": 400, "code": "a".repeat(65), "message": "too long code" }),
        json!({ "status": 400, "code": "ok_code", "message": "x".repeat(301) }),
        json!({ "status": 400, "code": "bad code!", "message": "invalid chars" }),
    ] {
        let mut inp = EndpointInput {
            name: "bad-reject".into(),
            form_id: Some("f1".into()),
            group_id: None,
            phase: webhooks::PHASE_BEFORE_SUBMISSION_CREATE.into(),
            position: 0,
            event_types: vec![],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 30,
            timeout_ms: 1000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "reject".into(),
                config: bad_cfg.clone(),
                enabled: true,
            }],
        };
        assert!(
            webhooks::validate_endpoint_input(&mut inp).is_err(),
            "expected invalid reject config to fail: {bad_cfg}"
        );
    }

    // 2. End-to-end HTTP submit: nickname condition + auth.is_admin == false -> 403 reject
    let (db, base_url, handle) = boot_app_server().await;
    let form_schema = json!({
        "fields": [
            { "name": "nickname", "type": "text", "required": true, "max_length": 64, "public": true },
            { "name": "message", "type": "text", "required": true, "max_length": 500, "public": true }
        ]
    });
    let form = insert_form(
        &db,
        "reject-e2e",
        None,
        form_schema,
        FormSettings::default(),
    )
    .await;
    let now = Utc::now();

    // Hook 0: reject if nickname == "Boss" and auth.is_admin == false
    insert_pre_hook(
        &db,
        "wh_guard",
        Some(&form.id),
        None,
        0,
        now,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "condition".into(),
                config: json!({ "path": "draft.nickname", "op": "equals", "value": "Boss", "on_false": "stop" }),
                enabled: true,
            },
            ActionInput {
                action_type: "condition".into(),
                config: json!({ "path": "auth.is_admin", "op": "equals", "value": false, "on_false": "stop" }),
                enabled: true,
            },
            ActionInput {
                action_type: "reject".into(),
                config: json!({
                    "status": 403,
                    "code": "admin_login_required",
                    "message": "需要管理员登录",
                    "field": "nickname"
                }),
                enabled: true,
            },
        ],
    )
    .await;

    // Hook 1: must NEVER execute when Hook 0 rejects!
    insert_pre_hook(
        &db,
        "wh_after_reject",
        Some(&form.id),
        None,
        1,
        now,
        2000,
        vec![ActionInput {
            action_type: "set_field".into(),
            config: json!({ "field": "message", "value": "should-not-run" }),
            enabled: true,
        }],
    )
    .await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/api/forms/reject-e2e/submit"))
        .json(&json!({ "nickname": "Boss", "message": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["ok"], json!(false));
    assert_eq!(body["code"], json!("admin_login_required"));
    assert_eq!(body["error"], json!("需要管理员登录"));
    assert_eq!(body["field"], json!("nickname"));

    // Zero DB side effects on submissions, events, deliveries, outbox, counters!
    assert_eq!(submissions::Entity::find().count(&db).await.unwrap(), 0);
    assert_eq!(
        submission_events::Entity::find().count(&db).await.unwrap(),
        0
    );
    assert_eq!(
        webhook_deliveries::Entity::find().count(&db).await.unwrap(),
        0
    );
    assert_eq!(email_outbox::Entity::find().count(&db).await.unwrap(), 0);
    let reloaded_form = forms::Entity::find_by_id(form.id.clone())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded_form.submission_count, 0);
    assert_eq!(reloaded_form.pending_count, 0);

    // Only Hook 0 ran (and recorded status=rejected); Hook 1 NEVER ran.
    let runs = pre_hook_runs::Entity::find()
        .filter(pre_hook_runs::Column::FormId.eq(&form.id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].hook_id, "wh_guard");
    assert_eq!(runs[0].status, "rejected");

    handle.abort();
}

#[tokio::test]
async fn pre_hook_http_timeout_fail_closed_vs_fail_open_and_cross_submission_concurrency() {
    let _guard = ENV_LOCK.lock().await;
    std::env::set_var("WEBHOOK_ALLOW_INSECURE", "true");
    std::env::set_var("WEBHOOK_ALLOWED_HOSTS", "127.0.0.1");

    // Mock HTTP server that sleeps for a configurable duration
    async fn slow_handler(State(delay_ms): State<u64>, Json(_payload): Json<Value>) -> Json<Value> {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        Json(json!({ "ok": true }))
    }

    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_addr = slow_listener.local_addr().unwrap();
    let slow_app = Router::new()
        .route("/slow", post(slow_handler))
        .with_state(450u64);
    let slow_srv = tokio::spawn(async move {
        let _ = axum::serve(slow_listener, slow_app).await;
    });

    let conc_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let conc_addr = conc_listener.local_addr().unwrap();
    let conc_app = Router::new()
        .route("/delay", post(slow_handler))
        .with_state(200u64);
    let conc_srv = tokio::spawn(async move {
        let _ = axum::serve(conc_listener, conc_app).await;
    });

    let db = setup_db().await;
    let form_schema = json!({
        "fields": [
            { "name": "title", "type": "text", "required": true, "max_length": 200, "public": true }
        ]
    });

    // 1. Fail-closed (default): timeout rejects submission
    let closed_form = insert_form(
        &db,
        "fail-closed",
        None,
        form_schema.clone(),
        FormSettings::default(),
    )
    .await;
    let now = Utc::now();
    insert_pre_hook(
        &db,
        "wh_slow_closed",
        Some(&closed_form.id),
        None,
        0,
        now,
        200, // 200ms timeout < 450ms server delay
        vec![ActionInput {
            action_type: "http_request".into(),
            config: json!({ "url": format!("http://{slow_addr}/slow"), "method": "POST" }),
            enabled: true,
        }],
    )
    .await;

    let parsed = schema::parse_schema(&closed_form.schema).unwrap();
    let mut draft = serde_json::Map::new();
    draft.insert("title".into(), json!("orig"));
    let res = webhooks::run_before_submission_create(
        &db,
        &closed_form,
        &parsed,
        &FormSettings::from_value(&closed_form.settings),
        draft.clone(),
        &SubmitAuthContext::default(),
    )
    .await;
    match res {
        PreHookOutcome::Reject { status, code, .. } => {
            assert_eq!(status, 422);
            assert_eq!(code, "pre_hook_timeout");
        }
        other => panic!("expected timeout reject, got {other:?}"),
    }

    // 2. Fail-open: failing hook rolls back its partial set_field, then next hook runs
    let open_settings = FormSettings {
        pre_hook_fail_open: true,
        ..Default::default()
    };
    let open_form = insert_form(&db, "fail-open", None, form_schema.clone(), open_settings).await;
    insert_pre_hook(
        &db,
        "wh_slow_open",
        Some(&open_form.id),
        None,
        0,
        now,
        200,
        vec![
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "title", "value": "dirty-from-failed-hook" }),
                enabled: true,
            },
            ActionInput {
                action_type: "http_request".into(),
                config: json!({ "url": format!("http://{slow_addr}/slow"), "method": "POST" }),
                enabled: true,
            },
        ],
    )
    .await;
    insert_pre_hook(
        &db,
        "wh_next_open",
        Some(&open_form.id),
        None,
        1,
        now,
        2000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": "title", "value": "{{draft.title}}-ok" }),
                enabled: true,
            },
        ],
    )
    .await;
    let open_res = webhooks::run_before_submission_create(
        &db,
        &open_form,
        &parsed,
        &FormSettings::from_value(&open_form.settings),
        draft.clone(),
        &SubmitAuthContext::default(),
    )
    .await;
    match open_res {
        PreHookOutcome::Allow(map) => {
            // Dirty mutation was rolled back before wh_next_open ran!
            assert_eq!(map.get("title"), Some(&json!("orig-ok")));
        }
        other => panic!("expected fail-open Allow, got {other:?}"),
    }

    // 3. Concurrency: different submissions run concurrently (no global lock) while
    //    hooks within the same submission run strictly serially.
    let conc_form = insert_form(&db, "conc-form", None, form_schema, FormSettings::default()).await;
    insert_pre_hook(
        &db,
        "wh_conc_1",
        Some(&conc_form.id),
        None,
        0,
        now,
        2000,
        vec![ActionInput {
            action_type: "http_request".into(),
            config: json!({ "url": format!("http://{conc_addr}/delay"), "method": "POST" }),
            enabled: true,
        }],
    )
    .await;
    insert_pre_hook(
        &db,
        "wh_conc_2",
        Some(&conc_form.id),
        None,
        1,
        now,
        2000,
        vec![ActionInput {
            action_type: "http_request".into(),
            config: json!({ "url": format!("http://{conc_addr}/delay"), "method": "POST" }),
            enabled: true,
        }],
    )
    .await;
    let conc_settings = FormSettings::from_value(&conc_form.settings);
    let anon_auth = SubmitAuthContext::default();
    let started = Instant::now();
    let (r1, r2) = tokio::join!(
        webhooks::run_before_submission_create(
            &db,
            &conc_form,
            &parsed,
            &conc_settings,
            draft.clone(),
            &anon_auth,
        ),
        webhooks::run_before_submission_create(
            &db,
            &conc_form,
            &parsed,
            &conc_settings,
            draft,
            &anon_auth,
        ),
    );
    let elapsed = started.elapsed();
    assert!(matches!(r1, PreHookOutcome::Allow(_)));
    assert!(matches!(r2, PreHookOutcome::Allow(_)));
    // Each submission runs 2 x 200ms hooks serially (>= 380ms), and 2 submissions
    // overlap concurrently (< 720ms, whereas a global lock would take >= 800ms).
    assert!(
        elapsed >= Duration::from_millis(380),
        "single submission hooks must run serially, elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(750),
        "different submissions must run concurrently, elapsed={elapsed:?}"
    );

    slow_srv.abort();
    conc_srv.abort();
    std::env::remove_var("WEBHOOK_ALLOW_INSECURE");
    std::env::remove_var("WEBHOOK_ALLOWED_HOSTS");
}

#[tokio::test]
async fn post_insert_event_hooks_forbid_pre_hook_actions_and_dispatcher_skips_pre_hooks() {
    // Event phase forbids read_payload / reject / set_field / sanitize
    for action_type in ["read_payload", "reject", "set_field", "sanitize"] {
        let mut ep = EndpointInput {
            name: "bad-event".into(),
            form_id: Some("f1".into()),
            group_id: None,
            phase: webhooks::PHASE_EVENT.into(),
            position: 0,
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
                action_type: action_type.into(),
                config: json!({}),
                enabled: true,
            }],
        };
        assert!(
            webhooks::validate_endpoint_input(&mut ep).is_err(),
            "event phase must forbid {action_type}"
        );
    }

    // Pre-hook phase forbids send_email / set_status / archive / delete
    for action_type in ["send_email", "set_status", "archive", "delete"] {
        let mut ep = EndpointInput {
            name: "bad-pre".into(),
            form_id: Some("f1".into()),
            group_id: None,
            phase: webhooks::PHASE_BEFORE_SUBMISSION_CREATE.into(),
            position: 0,
            event_types: vec![],
            filters: json!({}),
            permissions: vec![webhooks::PERM_SUBMISSIONS_DELETE.into()],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 30,
            timeout_ms: 1000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: action_type.into(),
                config: json!({}),
                enabled: true,
            }],
        };
        assert!(
            webhooks::validate_endpoint_input(&mut ep).is_err(),
            "before_submission_create phase must forbid {action_type}"
        );
    }

    // Dispatcher must ignore `before_submission_create` endpoints and never enqueue them.
    let db = setup_db().await;
    let form_schema = json!({
        "fields": [{ "name": "msg", "type": "text", "required": true, "max_length": 200, "public": true }]
    });
    let form = insert_form(
        &db,
        "dispatch-iso",
        None,
        form_schema,
        FormSettings::default(),
    )
    .await;
    insert_pre_hook(
        &db,
        "wh_pre_only",
        Some(&form.id),
        None,
        0,
        Utc::now(),
        1000,
        vec![ActionInput {
            action_type: "read_payload".into(),
            config: json!({}),
            enabled: true,
        }],
    )
    .await;

    let now = Utc::now();
    let sub = submissions::Model {
        id: Uuid::new_v4().to_string(),
        form_id: form.id.clone(),
        payload: json!({ "msg": "hello" }),
        ip: None,
        user_agent: None,
        status: "new".into(),
        notes: None,
        created_at: now,
        updated_at: now,
        group_id: None,
        submitter_hash: None,
        status_updated_at: Some(now),
        deleted_at: None,
        version: 1,
    };
    submissions::Entity::insert(submissions::ActiveModel::from(sub.clone()))
        .exec(&db)
        .await
        .unwrap();
    events::record(
        &db,
        events::RecordEvent {
            event_type: events::EVENT_SUBMISSION_CREATED,
            form: &form,
            submission: &sub,
            from_status: None,
            to_status: Some("new"),
            actor: events::EventActor::public(),
            reason: None,
            chain_depth: 0,
        },
    )
    .await
    .unwrap();

    let created = webhooks::dispatch_pending_events(&db).await.unwrap();
    assert_eq!(created, 0);
}

#[tokio::test]
async fn html_field_is_mandatorily_sanitized_before_insert_and_set_field_enforces_all_guards() {
    let (db, base_url, handle) = boot_app_server().await;
    let mut profiles = HashMap::new();
    profiles.insert(
        "strict_html".to_string(),
        SanitizeProfileConfig {
            allowed_tags: vec!["p".into(), "strong".into(), "a".into()],
            allowed_attributes: HashMap::from([("a".into(), vec!["href".into()])]),
            allowed_schemes: vec!["https".into()],
            max_length: Some(2048),
        },
    );
    let settings = FormSettings {
        sanitize_profiles: profiles,
        pre_hook_fail_open: true, // Verify policy violations NEVER fail open!
        ..Default::default()
    };

    let form_schema = json!({
        "fields": [
            { "name": "content", "type": "html", "required": true, "max_length": 2000, "public": true, "sanitize_profile": "strict_html" },
            { "name": "email", "type": "email", "required": true, "max_length": 200, "public": false },
            { "name": "badge", "type": "text", "required": false, "max_length": 50, "admin_only": true, "public": false }
        ]
    });
    let form = insert_form(&db, "sanitize-e2e", None, form_schema, settings).await;
    let client = reqwest::Client::new();

    // 1. Even with ZERO pre-hooks, submitting XSS into an `html` field is mandatorily sanitized before INSERT!
    let resp = client
        .post(format!("{base_url}/api/forms/sanitize-e2e/submit"))
        .json(&json!({
            "email": "user@example.com",
            "content": "<p><strong>Hi</strong><script>alert(1)</script><iframe src=\"https://evil.com\"></iframe><style>body{}</style><svg onload=\"alert(1)\"></svg><a href=\"javascript:alert(1)\" onclick=\"evil()\">bad</a><a href=\"https://example.com\">good</a></p>"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let sub_id = body["id"].as_str().unwrap().to_string();
    let stored = submissions::Entity::find_by_id(sub_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let stored_html = stored.payload["content"].as_str().unwrap();
    assert!(!stored_html.contains("<script"));
    assert!(!stored_html.contains("<iframe"));
    assert!(!stored_html.contains("<style"));
    assert!(!stored_html.contains("<svg"));
    assert!(!stored_html.contains("onclick"));
    assert!(!stored_html.contains("javascript:"));
    assert!(stored_html.contains("<strong>Hi</strong>"));
    assert!(stored_html.contains("https://example.com"));
    assert!(stored_html.contains("noopener"));

    // 2. `set_field` on non-schema field -> rejected even with pre_hook_fail_open=true!
    let parsed_schema = schema::parse_schema(&form.schema).unwrap();
    let form_settings = FormSettings::from_value(&form.settings);
    let now = Utc::now();
    let h_undeclared = insert_pre_hook(
        &db,
        "wh_undeclared",
        Some(&form.id),
        None,
        0,
        now,
        1000,
        vec![ActionInput {
            action_type: "set_field".into(),
            config: json!({ "field": "not_in_schema", "value": "x" }),
            enabled: true,
        }],
    )
    .await;
    let mut draft = serde_json::Map::new();
    draft.insert("email".into(), json!("a@example.com"));
    draft.insert("content".into(), json!("<p>ok</p>"));
    let res = webhooks::run_before_submission_create(
        &db,
        &form,
        &parsed_schema,
        &form_settings,
        draft.clone(),
        &SubmitAuthContext::default(),
    )
    .await;
    assert!(matches!(res, PreHookOutcome::Reject { status: 400, .. }));
    webhook_endpoints::Entity::delete_by_id(h_undeclared.id)
        .exec(&db)
        .await
        .unwrap();

    // 3. `set_field` on system fields rejected at validation time
    for sys in ["id", "status", "form_id", "version", "submitter_hash"] {
        let mut inp = EndpointInput {
            name: "bad-sys".into(),
            form_id: Some(form.id.clone()),
            group_id: None,
            phase: webhooks::PHASE_BEFORE_SUBMISSION_CREATE.into(),
            position: 0,
            event_types: vec![],
            filters: json!({}),
            permissions: vec![],
            enabled: true,
            max_attempts: 1,
            backoff_secs: 30,
            timeout_ms: 1000,
            allow_self_events: false,
            secret: None,
            actions: vec![ActionInput {
                action_type: "set_field".into(),
                config: json!({ "field": sys, "value": "hacked" }),
                enabled: true,
            }],
        };
        assert!(
            webhooks::validate_endpoint_input(&mut inp).is_err(),
            "system field {sys} must be rejected"
        );
    }

    // 4. `set_field` on admin_only field requires admin auth (rejects without auth even when fail_open=true)
    let h_admin_field = insert_pre_hook(
        &db,
        "wh_admin_field",
        Some(&form.id),
        None,
        0,
        now,
        1000,
        vec![ActionInput {
            action_type: "set_field".into(),
            config: json!({ "field": "badge", "value": "verified" }),
            enabled: true,
        }],
    )
    .await;
    let unauth_res = webhooks::run_before_submission_create(
        &db,
        &form,
        &parsed_schema,
        &form_settings,
        draft.clone(),
        &SubmitAuthContext::default(),
    )
    .await;
    assert!(matches!(
        unauth_res,
        PreHookOutcome::Reject { status: 403, .. }
    ));
    let admin_res = webhooks::run_before_submission_create(
        &db,
        &form,
        &parsed_schema,
        &form_settings,
        draft.clone(),
        &SubmitAuthContext {
            is_admin: true,
            admin_id: Some("adm-1".into()),
            allow_admin_fields: true,
            token_id: Some("tok-1".into()),
        },
    )
    .await;
    assert!(
        matches!(admin_res, PreHookOutcome::Allow(m) if m.get("badge") == Some(&json!("verified")))
    );
    webhook_endpoints::Entity::delete_by_id(h_admin_field.id)
        .exec(&db)
        .await
        .unwrap();

    // 5. `set_field` corrupting email type -> caught by Step 7 final schema validation before INSERT!
    let h_bad_type = insert_pre_hook(
        &db,
        "wh_bad_type",
        Some(&form.id),
        None,
        0,
        now,
        1000,
        vec![ActionInput {
            action_type: "set_field".into(),
            config: json!({ "field": "email", "value": "not-an-email" }),
            enabled: true,
        }],
    )
    .await;
    let bad_resp = client
        .post(format!("{base_url}/api/forms/sanitize-e2e/submit"))
        .json(&json!({ "email": "valid@example.com", "content": "<p>ok</p>" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    let bad_body: Value = bad_resp.json().await.unwrap();
    assert_eq!(bad_body["field"], json!("email"));
    webhook_endpoints::Entity::delete_by_id(h_bad_type.id)
        .exec(&db)
        .await
        .unwrap();

    // 6. Output length limit in sanitize
    let capped_profile = SanitizeProfileConfig {
        allowed_tags: vec!["p".into()],
        allowed_attributes: HashMap::new(),
        allowed_schemes: vec!["https".into()],
        max_length: Some(20),
    };
    let truncated =
        sanitize::sanitize_with_profile("<p>abcdefghijklmnopqrstuvwxyz</p>", &capped_profile, 200);
    assert!(truncated.chars().count() <= 20);

    handle.abort();
}

#[tokio::test]
async fn submission_admin_tokens_enforce_scope_expiry_revocation_and_never_unlock_admin_api() {
    let (db, base_url, handle) = boot_app_server().await;
    let admin = insert_admin(&db, "owner@example.com", "super-secret-password-123").await;
    let now = Utc::now();

    let grp = form_groups::Model {
        id: Uuid::new_v4().to_string(),
        slug: "grp-a".into(),
        name: "Group A".into(),
        template: json!({}),
        template_version: 1,
        created_at: now,
        updated_at: now,
        deleted_at: None,
    };
    form_groups::Entity::insert(form_groups::ActiveModel::from(grp.clone()))
        .exec(&db)
        .await
        .unwrap();

    let form_schema = json!({
        "fields": [
            { "name": "nickname", "type": "text", "required": true, "max_length": 64, "public": true },
            { "name": "note", "type": "text", "required": true, "max_length": 500, "public": true },
            { "name": "badge", "type": "text", "required": false, "max_length": 50, "admin_only": true, "public": false }
        ]
    });

    let reject_settings = FormSettings {
        admin_only_policy: "reject".into(),
        ..Default::default()
    };
    let form_in_grp = insert_form(
        &db,
        "grp-form",
        Some(&grp.id),
        form_schema.clone(),
        reject_settings,
    )
    .await;
    let other_form = insert_form(
        &db,
        "other-form",
        None,
        form_schema,
        FormSettings::default(),
    )
    .await;

    // Pre-hook requiring admin auth when nickname == "Admin"
    insert_pre_hook(
        &db,
        "wh_nick_guard",
        None,
        Some(&grp.id),
        0,
        now,
        1000,
        vec![
            ActionInput {
                action_type: "read_payload".into(),
                config: json!({}),
                enabled: true,
            },
            ActionInput {
                action_type: "condition".into(),
                config: json!({ "path": "draft.nickname", "op": "equals", "value": "Admin", "on_false": "stop" }),
                enabled: true,
            },
            ActionInput {
                action_type: "condition".into(),
                config: json!({ "path": "auth.is_admin", "op": "equals", "value": false, "on_false": "stop" }),
                enabled: true,
            },
            ActionInput {
                action_type: "reject".into(),
                config: json!({
                    "status": 403,
                    "code": "admin_login_required",
                    "message": "需要管理员登录",
                    "field": "nickname"
                }),
                enabled: true,
            },
        ],
    )
    .await;

    // Issue group-scoped token with admin_submit + admin_fields
    let (tok_model, raw_token) = submission_tokens::create(
        &db,
        &admin.id,
        "group-admin-submit",
        None,
        Some(&grp.id),
        &[
            submission_tokens::SCOPE_ADMIN_SUBMIT.to_string(),
            submission_tokens::SCOPE_ADMIN_FIELDS.to_string(),
        ],
        Some(3600),
    )
    .await
    .unwrap();
    assert!(raw_token.starts_with(submission_tokens::TOKEN_PREFIX));
    // Server only stores SHA-256 hash, never plaintext
    assert_ne!(tok_model.token_hash, raw_token);

    let client = reqwest::Client::new();

    // 1. Unauthenticated caller submitting admin_only field -> 403 (policy=reject)
    let r_unauth_field = client
        .post(format!("{base_url}/api/forms/grp-form/submit"))
        .json(&json!({ "nickname": "Guest", "note": "hi", "badge": "spoofed" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_unauth_field.status(), StatusCode::FORBIDDEN);

    // 2. Unauthenticated caller with nickname="Admin" -> 403 (nickname never grants auth!)
    let r_spoof_nick = client
        .post(format!("{base_url}/api/forms/grp-form/submit"))
        .json(&json!({ "nickname": "Admin", "note": "spoof" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_spoof_nick.status(), StatusCode::FORBIDDEN);
    let spoof_body: Value = r_spoof_nick.json().await.unwrap();
    assert_eq!(spoof_body["code"], json!("admin_login_required"));

    // 3. Valid group token submits nickname="Admin" + admin_only badge -> 200 OK & stored!
    let r_ok = client
        .post(format!("{base_url}/api/forms/grp-form/submit"))
        .bearer_auth(&raw_token)
        .json(&json!({ "nickname": "Admin", "note": "official", "badge": "staff" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::OK);
    let ok_body: Value = r_ok.json().await.unwrap();
    let sub_id = ok_body["id"].as_str().unwrap().to_string();
    let stored = submissions::Entity::find_by_id(sub_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.payload["badge"], json!("staff"));

    // 4. Token bound to grp-a CANNOT submit to standalone other_form -> 403 scope mismatch!
    let r_mismatch = client
        .post(format!("{base_url}/api/forms/{}/submit", other_form.slug))
        .bearer_auth(&raw_token)
        .json(&json!({ "nickname": "Admin", "note": "wrong form" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_mismatch.status(), StatusCode::FORBIDDEN);
    let mismatch_body: Value = r_mismatch.json().await.unwrap();
    assert_eq!(mismatch_body["code"], json!("admin_token_scope_mismatch"));

    // 5. Short-lived submission token CANNOT access /api/admin/* (neither Bearer nor Cookie)!
    let r_admin_bearer = client
        .get(format!("{base_url}/api/admin/me"))
        .bearer_auth(&raw_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin_bearer.status(), StatusCode::UNAUTHORIZED);
    let r_admin_cookie = client
        .get(format!("{base_url}/api/admin/me"))
        .header("cookie", format!("rform_session={raw_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r_admin_cookie.status(), StatusCode::UNAUTHORIZED);

    // 6. Expired token returns clear 401 admin_token_expired!
    let mut active_tok: submission_admin_tokens::ActiveModel = tok_model.clone().into();
    active_tok.expires_at = Set(Utc::now() - ChronoDuration::seconds(10));
    active_tok.update(&db).await.unwrap();
    let r_expired = client
        .post(format!("{base_url}/api/forms/{}/submit", form_in_grp.slug))
        .bearer_auth(&raw_token)
        .json(&json!({ "nickname": "Admin", "note": "late" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_expired.status(), StatusCode::UNAUTHORIZED);
    let exp_body: Value = r_expired.json().await.unwrap();
    assert_eq!(exp_body["code"], json!("admin_token_expired"));

    // 7. Revoked token rejected as invalid!
    let (_, raw_token_2) = submission_tokens::create(
        &db,
        &admin.id,
        "to-revoke",
        Some(&form_in_grp.id),
        None,
        &[submission_tokens::SCOPE_ADMIN_SUBMIT.to_string()],
        Some(600),
    )
    .await
    .unwrap();
    let list = submission_tokens::list(&db, &admin.id).await.unwrap();
    let revoke_id = list
        .iter()
        .find(|t| t.name == "to-revoke")
        .unwrap()
        .id
        .clone();
    assert!(submission_tokens::revoke(&db, &admin.id, &revoke_id)
        .await
        .unwrap());
    let r_revoked = client
        .post(format!("{base_url}/api/forms/{}/submit", form_in_grp.slug))
        .bearer_auth(&raw_token_2)
        .json(&json!({ "nickname": "Admin", "note": "after revoke" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_revoked.status(), StatusCode::UNAUTHORIZED);
    let rev_body: Value = r_revoked.json().await.unwrap();
    assert_eq!(rev_body["code"], json!("invalid_admin_token"));

    handle.abort();
}

#[tokio::test]
async fn admin_login_cap_verified_before_password_handles_outage_and_supports_recovery() {
    let _guard = ENV_LOCK.lock().await;

    // Mock Cap siteverify server
    #[derive(Clone)]
    struct CapMockState {
        mode: Arc<Mutex<String>>, // "ok" | "500"
    }
    async fn cap_verify_handler(
        State(state): State<CapMockState>,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let mode = state.mode.lock().await.clone();
        if mode == "500" {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false })),
            );
        }
        let token = body["response"].as_str().unwrap_or("");
        let secret = body["secret"].as_str().unwrap_or("");
        let ok = secret == "test-cap-secret" && token == "valid-cap-token";
        (StatusCode::OK, Json(json!({ "success": ok })))
    }

    let cap_state = CapMockState {
        mode: Arc::new(Mutex::new("ok".into())),
    };
    let cap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cap_addr = cap_listener.local_addr().unwrap();
    let cap_app = Router::new()
        .route("/my-sitekey/siteverify", post(cap_verify_handler))
        .with_state(cap_state.clone());
    let cap_srv = tokio::spawn(async move {
        let _ = axum::serve(cap_listener, cap_app).await;
    });

    std::env::set_var("CAP_ALLOW_INSECURE", "true");
    std::env::set_var(
        "CAP_VERIFY_URL",
        format!("http://{cap_addr}/my-sitekey/siteverify"),
    );
    std::env::set_var("CAP_SECRET", "test-cap-secret");
    std::env::remove_var("CAP_SITEKEY");
    std::env::remove_var("ADMIN_LOGIN_CAP_ENABLED");

    let (db, base_url, handle) = boot_app_server().await;
    insert_admin(&db, "admin@example.com", "strong-admin-password-999").await;

    // Enable admin login Cap in DB
    system_settings::set_admin_login_cap_enabled(&db, true)
        .await
        .unwrap();

    let client = reqwest::Client::new();

    // 1. GET /api/admin/login-config exposes cap_enabled, sitekey & public cap_endpoint
    //    (same direct Cap endpoint used by public forms; never leaks CAP_SECRET)
    let cfg_resp = client
        .get(format!("{base_url}/api/admin/login-config"))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    let cfg_body: Value = cfg_resp.json().await.unwrap();
    assert_eq!(cfg_body["cap_enabled"], json!(true));
    assert_eq!(cfg_body["sitekey"], json!("my-sitekey"));
    assert_eq!(
        cfg_body["cap_endpoint"],
        json!(format!("http://{cap_addr}/my-sitekey/"))
    );
    assert_eq!(cfg_body["cap_configured"], json!(true));
    assert!(!cfg_body.to_string().contains("test-cap-secret"));

    // 1a. Verify CSP nonce is injected ONLY on `/admin/login` when login Cap is enabled,
    //     and NEVER on other admin SPA routes (`/admin/forms`).
    let login_html_resp = client
        .get(format!("{base_url}/admin/login"))
        .send()
        .await
        .unwrap();
    if login_html_resp.status() == StatusCode::OK {
        let login_csp = login_html_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let login_cc = login_html_resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let login_html = login_html_resp.text().await.unwrap();
        assert_eq!(login_cc, "no-store");
        assert!(login_csp.contains("'nonce-"));
        assert!(login_csp.contains(&format!("http://{cap_addr}")));
        assert!(login_csp.contains("frame-src 'self';"));
        assert!(login_html.contains("window.CAP_SCRIPT_NONCE=\""));

        let forms_html_resp = client
            .get(format!("{base_url}/admin/forms"))
            .send()
            .await
            .unwrap();
        let forms_csp = forms_html_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let forms_html = forms_html_resp.text().await.unwrap();
        assert!(!forms_csp.contains("'nonce-"));
        assert!(!forms_html.contains("CAP_SCRIPT_NONCE"));
    }

    // 1b. No backend proxy routes exist; browser connects directly to public Cap endpoint.
    let r_no_proxy = client
        .post(format!("{base_url}/api/admin/login-cap/challenge"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_no_proxy.status(), StatusCode::NOT_FOUND);

    // 2. Cap failure with CORRECT password and with WRONG password return IDENTICAL 403 response
    //    (proving Cap runs before password and never leaks password validity!)
    let r_correct_pw_bad_cap = client
        .post(format!("{base_url}/api/admin/login"))
        .json(&json!({
            "email": "admin@example.com",
            "password": "strong-admin-password-999",
            "challenge_token": "bad-token"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_correct_pw_bad_cap.status(), StatusCode::FORBIDDEN);
    let b1: Value = r_correct_pw_bad_cap.json().await.unwrap();
    assert_eq!(
        b1,
        json!({
            "ok": false,
            "code": "captcha_failed",
            "need_captcha": true,
            "error": "需要验证码"
        })
    );

    let r_wrong_pw_bad_cap = client
        .post(format!("{base_url}/api/admin/login"))
        .json(&json!({
            "email": "admin@example.com",
            "password": "wrong-password-000",
            "challenge_token": "bad-token"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_wrong_pw_bad_cap.status(), StatusCode::FORBIDDEN);
    let b2: Value = r_wrong_pw_bad_cap.json().await.unwrap();
    assert_eq!(b1, b2);

    // 3. Upstream Cap service 500 -> explicit 503 captcha_unavailable
    *cap_state.mode.lock().await = "500".into();
    let r_outage = client
        .post(format!("{base_url}/api/admin/login"))
        .json(&json!({
            "email": "admin@example.com",
            "password": "strong-admin-password-999",
            "challenge_token": "valid-cap-token"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_outage.status(), StatusCode::SERVICE_UNAVAILABLE);
    let outage_body: Value = r_outage.json().await.unwrap();
    assert_eq!(outage_body["code"], json!("captcha_unavailable"));
    assert!(!outage_body.to_string().contains(&cap_addr.to_string()));
    *cap_state.mode.lock().await = "ok".into();

    // 4. Valid Cap token + correct password -> 200 OK login succeeds!
    let r_ok = client
        .post(format!("{base_url}/api/admin/login"))
        .json(&json!({
            "email": "admin@example.com",
            "password": "strong-admin-password-999",
            "challenge_token": "valid-cap-token"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ok.status(), StatusCode::OK);
    let ok_body: Value = r_ok.json().await.unwrap();
    assert_eq!(ok_body["authenticated"], json!(true));

    // 5. Emergency recovery: ADMIN_LOGIN_CAP_ENABLED=false overrides DB setting immediately!
    std::env::set_var("ADMIN_LOGIN_CAP_ENABLED", "false");
    let status = system_settings::get_admin_login_cap_status(&db).await;
    assert!(!status.enabled);
    assert_eq!(status.env_override, "forced_disabled");

    // And CLI recovery helper `set_admin_login_cap_enabled(&db, false)` disables it in DB too
    std::env::remove_var("ADMIN_LOGIN_CAP_ENABLED");
    system_settings::set_admin_login_cap_enabled(&db, false)
        .await
        .unwrap();
    let status_after_cli = system_settings::get_admin_login_cap_status(&db).await;
    assert!(!status_after_cli.enabled);

    // When disabled, login-config hides cap_endpoint.
    let cfg_off: Value = client
        .get(format!("{base_url}/api/admin/login-config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_off["cap_enabled"], json!(false));
    assert_eq!(cfg_off["cap_endpoint"], json!(""));

    // When disabled, even `/admin/login` omits the CSP nonce & inline script.
    let login_off_resp = client
        .get(format!("{base_url}/admin/login"))
        .send()
        .await
        .unwrap();
    if login_off_resp.status() == StatusCode::OK {
        let off_csp = login_off_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let off_html = login_off_resp.text().await.unwrap();
        assert!(!off_csp.contains("'nonce-"));
        assert!(!off_html.contains("CAP_SCRIPT_NONCE"));
    }

    // Cleanup env vars
    std::env::remove_var("CAP_ALLOW_INSECURE");
    std::env::remove_var("CAP_VERIFY_URL");
    std::env::remove_var("CAP_SECRET");
    std::env::remove_var("ADMIN_LOGIN_CAP_ENABLED");
    handle.abort();
    cap_srv.abort();
}
