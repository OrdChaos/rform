use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use lettre::{
    message::Mailbox,
    transport::smtp::{authentication::Credentials, AsyncSmtpTransport},
    AsyncTransport, Message, Tokio1Executor,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::models::email_outbox;

use super::cap::env_bool;

pub async fn enqueue(
    db: &DatabaseConnection,
    form_name: &str,
    form_id: &str,
    submission_id: &str,
    recipients: &str,
    payload: &Map<String, Value>,
) -> Result<(), String> {
    if !env_bool("EMAIL_ENABLED", false) {
        return Ok(());
    }

    let recipients = if recipients.trim().is_empty() {
        std::env::var("NOTIFY_EMAIL").unwrap_or_default()
    } else {
        recipients.to_string()
    };
    if recipients
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .count()
        == 0
    {
        return Ok(());
    }

    let mut body = format!("Form: {form_name}\nSubmission: {submission_id}\n\n");
    for (key, value) in payload {
        if key == "cap_token" || key == "_gotcha" {
            continue;
        }
        let text = match value {
            Value::String(v) => v.clone(),
            other => other.to_string(),
        };
        body.push_str(&format!("{key}: {text}\n"));
    }

    let now = Utc::now();
    let row = email_outbox::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        form_id: Set(form_id.to_string()),
        submission_id: Set(submission_id.to_string()),
        recipients: Set(recipients),
        subject: Set(format!("新表单提交：{form_name}")),
        body: Set(body),
        status: Set("pending".to_string()),
        attempts: Set(0),
        last_error: Set(None),
        next_attempt_at: Set(now),
        created_at: Set(now),
        sent_at: Set(None),
    };
    email_outbox::Entity::insert(row)
        .exec(db)
        .await
        .map_err(|e| format!("could not enqueue email: {e}"))?;
    Ok(())
}

pub fn spawn_worker(db: DatabaseConnection) {
    if !env_bool("EMAIL_ENABLED", false) {
        return;
    }
    tokio::spawn(async move {
        loop {
            if let Err(e) = process_due(&db).await {
                tracing::warn!(error = %e, "email outbox worker failed");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn process_due(db: &DatabaseConnection) -> Result<(), String> {
    let due = email_outbox::Entity::find()
        .filter(email_outbox::Column::Status.eq("pending"))
        .filter(email_outbox::Column::NextAttemptAt.lte(Utc::now()))
        .order_by_asc(email_outbox::Column::NextAttemptAt)
        .limit(10)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    for row in due {
        let result = send_mail(&row.recipients, &row.subject, &row.body).await;
        let attempts = row.attempts + 1;
        let mut active: email_outbox::ActiveModel = row.into();
        match result {
            Ok(()) => {
                active.status = Set("sent".to_string());
                active.sent_at = Set(Some(Utc::now()));
                active.last_error = Set(None);
            }
            Err(e) => {
                active.attempts = Set(attempts);
                active.last_error = Set(Some(e));
                if attempts >= 5 {
                    active.status = Set("failed".to_string());
                } else {
                    active.next_attempt_at =
                        Set(Utc::now() + ChronoDuration::minutes(i64::from(attempts) * 2));
                }
            }
        }
        if let Err(e) = active.update(db).await {
            tracing::warn!(error = %e, "could not update email outbox row");
        }
    }
    Ok(())
}

async fn send_mail(recipients: &str, subject: &str, body: &str) -> Result<(), String> {
    let host = std::env::var("SMTP_HOST").map_err(|_| "SMTP_HOST missing".to_string())?;
    let port = std::env::var("SMTP_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(587);
    let from = std::env::var("SMTP_FROM").map_err(|_| "SMTP_FROM missing".to_string())?;
    let username = std::env::var("SMTP_USERNAME").unwrap_or_default();
    let password = std::env::var("SMTP_PASSWORD").unwrap_or_default();

    let mut builder = Message::builder()
        .from(
            from.parse::<Mailbox>()
                .map_err(|e| format!("invalid SMTP_FROM: {e}"))?,
        )
        .subject(subject);

    let mut count = 0;
    for addr in recipients
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        builder = builder.to(addr
            .parse::<Mailbox>()
            .map_err(|e| format!("invalid notification recipient {addr}: {e}"))?);
        count += 1;
    }
    if count == 0 {
        return Err("no notification recipient configured".to_string());
    }

    let email = builder
        .body(body.to_string())
        .map_err(|e| format!("could not build email: {e}"))?;

    let mut transport = if port == 465 {
        AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
            .map_err(|e| format!("invalid SMTP host: {e}"))?
            .port(port)
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)
            .map_err(|e| format!("invalid SMTP host: {e}"))?
            .port(port)
    };
    if !username.is_empty() {
        transport = transport.credentials(Credentials::new(username, password));
    }
    transport
        .build()
        .send(email)
        .await
        .map_err(|e| format!("SMTP send failed: {e}"))?;
    Ok(())
}
