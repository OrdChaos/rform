use lettre::{
    message::Mailbox,
    transport::smtp::{authentication::Credentials, AsyncSmtpTransport},
    AsyncTransport, Message, Tokio1Executor,
};
use serde_json::{Map, Value};

use super::cap::env_bool;

pub fn spawn_submission_mail(
    form_name: &str,
    recipients: &str,
    submission_id: &str,
    payload: &Map<String, Value>,
) {
    if !env_bool("EMAIL_ENABLED", false) {
        return;
    }

    let recipients = recipients.trim().to_string();
    let form_name = form_name.to_string();
    let submission_id = submission_id.to_string();
    let payload = payload.clone();

    tokio::spawn(async move {
        if let Err(e) = send_mail(&form_name, &recipients, &submission_id, &payload).await {
            tracing::warn!(error = %e, "submission notification email failed");
        }
    });
}

async fn send_mail(
    form_name: &str,
    recipients: &str,
    submission_id: &str,
    payload: &Map<String, Value>,
) -> Result<(), String> {
    let host = std::env::var("SMTP_HOST").map_err(|_| "SMTP_HOST missing".to_string())?;
    let port = std::env::var("SMTP_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(587);
    let from = std::env::var("SMTP_FROM").map_err(|_| "SMTP_FROM missing".to_string())?;
    let username = std::env::var("SMTP_USERNAME").unwrap_or_default();
    let password = std::env::var("SMTP_PASSWORD").unwrap_or_default();

    let recipients = if recipients.is_empty() {
        std::env::var("NOTIFY_EMAIL").unwrap_or_default()
    } else {
        recipients.to_string()
    };

    let mut builder = Message::builder()
        .from(
            from.parse::<Mailbox>()
                .map_err(|e| format!("invalid SMTP_FROM: {e}"))?,
        )
        .subject(format!("新表单提交：{form_name}"));

    let mut count = 0;
    for addr in recipients
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let mailbox = addr
            .parse::<Mailbox>()
            .map_err(|e| format!("invalid notification recipient {addr}: {e}"))?;
        builder = builder.to(mailbox);
        count += 1;
    }
    if count == 0 {
        return Err("no notification recipient configured".to_string());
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

    let email = builder
        .body(body)
        .map_err(|e| format!("could not build email: {e}"))?;

    let mut transport = AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
        .map_err(|e| format!("invalid SMTP host: {e}"))?
        .port(port);
    if !username.is_empty() {
        transport = transport.credentials(Credentials::new(username, password));
    }
    let transport = transport.build();

    transport
        .send(email)
        .await
        .map_err(|e| format!("SMTP send failed: {e}"))?;
    Ok(())
}
