use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use lettre::{
    message::{Mailbox, MultiPart},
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

    let (body, html_body) = build_bodies(form_name, submission_id, payload);

    let now = Utc::now();
    let row = email_outbox::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        form_id: Set(form_id.to_string()),
        submission_id: Set(submission_id.to_string()),
        recipients: Set(recipients),
        subject: Set(format!("新表单提交：{form_name}")),
        body: Set(body),
        html_body: Set(Some(html_body)),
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
        let html = row
            .html_body
            .clone()
            .unwrap_or_else(|| fallback_html(&row.body));
        let result = send_mail(&row.recipients, &row.subject, &row.body, &html).await;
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

fn visible_payload(payload: &Map<String, Value>) -> Vec<(&str, String)> {
    payload
        .iter()
        .filter(|(key, _)| key.as_str() != "cap_token" && key.as_str() != "_gotcha")
        .map(|(key, value)| {
            let raw = match value {
                Value::String(v) => v.clone(),
                other => other.to_string(),
            };
            (key.as_str(), strip_html_tags(&raw))
        })
        .collect()
}

fn build_bodies(
    form_name: &str,
    submission_id: &str,
    payload: &Map<String, Value>,
) -> (String, String) {
    let fields = visible_payload(payload);
    let mut plain = format!("Form: {form_name}\nSubmission: {submission_id}\n\n");
    for (key, value) in &fields {
        plain.push_str(&format!("{key}: {value}\n"));
    }

    let rows = if fields.is_empty() {
        "<tr><td colspan=\"2\" style=\"padding:16px 0;color:#94a3b8;font-size:14px;\">暂无字段</td></tr>".to_string()
    } else {
        fields
            .iter()
            .map(|(key, value)| {
                format!(
                    "<tr><td style=\"width:34%;padding:12px 16px 12px 0;border-bottom:1px solid #eef2f7;vertical-align:top;font-size:13px;line-height:1.55;color:#64748b;\">{}</td><td style=\"padding:12px 0;border-bottom:1px solid #eef2f7;vertical-align:top;font-size:14px;line-height:1.55;color:#0f172a;white-space:pre-wrap;word-break:break-word;\">{}</td></tr>",
                    escape_html(key),
                    escape_html(value).replace('\n', "<br>")
                )
            })
            .collect::<String>()
    };

    let form = escape_html(form_name);
    let id = escape_html(submission_id);
    let html = format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>新表单提交：{form}</title>
</head>
<body style="margin:0;padding:0;background:#f4f6f8;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,'Helvetica Neue',Arial,'PingFang SC','Microsoft YaHei',sans-serif;">
<div style="display:none;max-height:0;overflow:hidden;opacity:0;color:transparent;">来自 {form} 的新表单提交，提交编号 {id}。</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#f4f6f8;padding:28px 12px;">
<tr><td align="center">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:640px;background:#ffffff;border-radius:16px;overflow:hidden;box-shadow:0 10px 30px rgba(15,23,42,.08);">
<tr><td style="background:#0f172a;padding:26px 30px;">
<div style="font-size:11px;letter-spacing:.14em;text-transform:uppercase;color:#93c5fd;font-weight:700;">rform</div>
<div style="margin-top:9px;font-size:23px;line-height:1.3;color:#ffffff;font-weight:700;">新的表单提交</div>
<div style="margin-top:7px;font-size:13px;line-height:1.6;color:#cbd5e1;">来自 <span style="color:#ffffff;font-weight:600;">{form}</span></div>
</td></tr>
<tr><td style="padding:26px 30px 10px;">
<div style="font-size:14px;line-height:1.7;color:#334155;">你好，rform 收到了一条新的表单提交。</div>
</td></tr>
<tr><td style="padding:0 30px 22px;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0">{rows}</table>
</td></tr>
<tr><td style="padding:17px 30px;background:#f8fafc;border-top:1px solid #e2e8f0;">
<div style="font-size:12px;line-height:1.8;color:#64748b;">提交编号：<span style="font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;color:#334155;">{id}</span></div>
<div style="font-size:12px;line-height:1.8;color:#94a3b8;">由 rform 自动发送 · 请勿直接回复此邮件</div>
</td></tr>
</table>
</td></tr>
</table>
</body>
</html>"#,
        form = form,
        id = id,
        rows = rows
    );

    (plain, html)
}

fn fallback_html(plain: &str) -> String {
    format!(
        "<!doctype html><html><body style=\"font-family:sans-serif;padding:24px;background:#f4f6f8;\"><pre style=\"white-space:pre-wrap;background:#fff;padding:20px;border-radius:12px;\">{}</pre></body></html>",
        escape_html(plain)
    )
}

fn strip_html_tags(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut output = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '<' {
            let next = chars.get(index + 1).copied();
            let tag_like = matches!(next, Some('/') | Some('!') | Some('?'))
                || next.map(|c| c.is_ascii_alphabetic()).unwrap_or(false);
            if tag_like {
                if let Some(offset) = chars[index + 1..].iter().position(|c| *c == '>') {
                    index += offset + 2;
                    continue;
                }
            }
        }
        output.push(chars[index]);
        index += 1;
    }
    output
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn send_mail(recipients: &str, subject: &str, plain: &str, html: &str) -> Result<(), String> {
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
        .multipart(MultiPart::alternative_plain_html(
            plain.to_string(),
            html.to_string(),
        ))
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

#[cfg(test)]
mod tests {
    use super::{build_bodies, escape_html, strip_html_tags};
    use serde_json::{Map, Value};

    #[test]
    fn html_body_strips_user_tags() {
        let mut payload = Map::new();
        payload.insert(
            "message".to_string(),
            Value::String("<b>应转义</b>\n<script>alert(\"x\")</script>".to_string()),
        );
        let (plain, html) = build_bodies("反馈 <测试>", "sub-1", &payload);

        assert!(plain.contains("反馈 <测试>"));
        assert!(html.contains("反馈 &lt;测试&gt;"));
        assert!(html.contains("应转义"));
        assert!(html.contains("alert(&quot;x&quot;)"));
        assert!(!html.contains("<b>"));
        assert!(!html.contains("&lt;b&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn html_tag_stripper_keeps_plain_angle_brackets() {
        assert_eq!(strip_html_tags("<b>应转义</b>"), "应转义");
        assert_eq!(strip_html_tags("2 < 3"), "2 < 3");
        assert_eq!(strip_html_tags("<a href=\"x\">link</a>"), "link");
    }

    #[test]
    fn html_escaper_handles_quotes() {
        assert_eq!(
            escape_html("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }
}
