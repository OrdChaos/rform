use std::str::FromStr;
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use lettre::{
    message::{Mailbox, MultiPart},
    transport::smtp::{authentication::Credentials, AsyncSmtpTransport},
    AsyncTransport, Message, Tokio1Executor,
};
use sea_orm::{
    sea_query::Expr, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::models::email_outbox;
use crate::services::html::escape_html;
use crate::services::schema::FormSchema;
use crate::services::secret;

use super::cap::env_bool;

const SMTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RECIPIENTS: usize = 20;
const EMAIL_LEASE_SECS: i64 = 60;

pub fn validate_recipients(recipients: &str) -> Result<Vec<String>, String> {
    let mut parsed = Vec::new();
    for addr in recipients
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if addr.chars().any(|c| c.is_control()) {
            return Err(format!("通知邮箱包含非法字符: {addr}"));
        }
        Mailbox::from_str(addr).map_err(|_| format!("通知邮箱格式无效: {addr}"))?;
        parsed.push(addr.to_string());
    }
    if parsed.len() > MAX_RECIPIENTS {
        return Err(format!("通知邮箱数量不能超过 {MAX_RECIPIENTS} 个"));
    }
    Ok(parsed)
}

fn sanitize_header_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

pub struct EnqueueEmail<'a> {
    pub form_name: &'a str,
    pub form_id: &'a str,
    pub submission_id: &'a str,
    pub recipients: &'a str,
    pub schema: Option<&'a FormSchema>,
    pub payload: &'a Map<String, Value>,
    pub app_url: &'a str,
}

pub async fn enqueue<C: ConnectionTrait>(db: &C, req: EnqueueEmail<'_>) -> Result<(), String> {
    if !env_bool("EMAIL_ENABLED", false) {
        return Ok(());
    }

    let recipients = if req.recipients.trim().is_empty() {
        std::env::var("NOTIFY_EMAIL").unwrap_or_default()
    } else {
        req.recipients.to_string()
    };
    let valid_recipients = validate_recipients(&recipients)?;
    if valid_recipients.is_empty() {
        return Ok(());
    }

    let admin_url = build_submission_url(req.app_url, req.submission_id);
    let clean_form_name = sanitize_header_text(req.form_name);
    let (body, html_body) = build_bodies(
        &clean_form_name,
        req.submission_id,
        req.schema,
        req.payload,
        admin_url.as_deref(),
    );

    let now = Utc::now();
    let row = email_outbox::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        form_id: Set(req.form_id.to_string()),
        submission_id: Set(req.submission_id.to_string()),
        recipients: Set(valid_recipients.join(", ")),
        subject: Set(format!("新表单提交：{clean_form_name}")),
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

fn build_submission_url(app_url: &str, submission_id: &str) -> Option<String> {
    let trimmed = app_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return None;
    }
    Some(format!("{trimmed}/admin/submissions/{submission_id}"))
}

pub async fn retry_outbox_row(db: &DatabaseConnection, id: &str) -> Result<bool, String> {
    let Some(existing) = email_outbox::Entity::find_by_id(id.to_string())
        .one(db)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    if matches!(existing.status.as_str(), "sent" | "sending") {
        return Ok(false);
    }
    let res = email_outbox::Entity::update_many()
        .col_expr(email_outbox::Column::Status, Expr::value("pending"))
        .col_expr(email_outbox::Column::Attempts, Expr::value(0i32))
        .col_expr(
            email_outbox::Column::LastError,
            Expr::value(Option::<String>::None),
        )
        .col_expr(email_outbox::Column::NextAttemptAt, Expr::value(Utc::now()))
        .filter(email_outbox::Column::Id.eq(id.to_string()))
        .filter(email_outbox::Column::Status.is_not_in(["sent", "sending"]))
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(res.rows_affected > 0)
}

fn trunc_micros(ts: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp_micros(ts.timestamp_micros()).unwrap_or(ts)
}

async fn recover_stale_sending(db: &DatabaseConnection) {
    let now = Utc::now();
    match email_outbox::Entity::update_many()
        .col_expr(email_outbox::Column::Status, Expr::value("pending"))
        .col_expr(email_outbox::Column::NextAttemptAt, Expr::value(now))
        .filter(email_outbox::Column::Status.eq("sending"))
        .filter(email_outbox::Column::NextAttemptAt.lt(now))
        .exec(db)
        .await
    {
        Ok(res) if res.rows_affected > 0 => {
            tracing::warn!(
                rows = res.rows_affected,
                "recovered stale sending email outbox rows"
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "could not recover stale sending email rows"),
    }
}

pub fn spawn_worker(db: DatabaseConnection) {
    if !env_bool("EMAIL_ENABLED", false) {
        return;
    }
    tokio::spawn(async move {
        recover_stale_sending(&db).await;
        let mut last_purge = Instant::now() - Duration::from_secs(3600);
        let mut last_recover = Instant::now();
        loop {
            if last_recover.elapsed() >= Duration::from_secs(60) {
                recover_stale_sending(&db).await;
                last_recover = Instant::now();
            }
            if let Err(e) = process_due(&db).await {
                tracing::warn!(error = %e, "email outbox worker failed");
            }
            if last_purge.elapsed() >= Duration::from_secs(3600) {
                if let Err(e) = purge_old_outbox(&db).await {
                    tracing::warn!(error = %e, "email outbox retention purge failed");
                }
                last_purge = Instant::now();
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

async fn purge_old_outbox(db: &DatabaseConnection) -> Result<(), String> {
    let days = std::env::var("OUTBOX_RETENTION_DAYS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(30);
    if days <= 0 {
        return Ok(());
    }
    let cutoff = Utc::now() - ChronoDuration::days(days);
    email_outbox::Entity::delete_many()
        .filter(
            Condition::any()
                .add(
                    Condition::all()
                        .add(email_outbox::Column::Status.eq("sent"))
                        .add(email_outbox::Column::SentAt.lt(cutoff)),
                )
                .add(
                    Condition::all()
                        .add(email_outbox::Column::Status.eq("failed"))
                        .add(email_outbox::Column::CreatedAt.lt(cutoff)),
                ),
        )
        .exec(db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn process_due(db: &DatabaseConnection) -> Result<(), String> {
    let now = Utc::now();
    let due = email_outbox::Entity::find()
        .filter(email_outbox::Column::Status.eq("pending"))
        .filter(email_outbox::Column::NextAttemptAt.lte(now))
        .order_by_asc(email_outbox::Column::NextAttemptAt)
        .limit(10)
        .all(db)
        .await
        .map_err(|e| e.to_string())?;

    let mut claimed: Vec<(email_outbox::Model, DateTime<Utc>)> = Vec::new();
    for row in due {
        let lease_until = trunc_micros(Utc::now() + ChronoDuration::seconds(EMAIL_LEASE_SECS));
        let res = email_outbox::Entity::update_many()
            .col_expr(email_outbox::Column::Status, Expr::value("sending"))
            .col_expr(
                email_outbox::Column::NextAttemptAt,
                Expr::value(lease_until),
            )
            .filter(email_outbox::Column::Id.eq(row.id.clone()))
            .filter(email_outbox::Column::Status.eq("pending"))
            .filter(email_outbox::Column::NextAttemptAt.lte(now))
            .exec(db)
            .await
            .map_err(|e| e.to_string())?;
        if res.rows_affected == 1 {
            claimed.push((row, lease_until));
        }
    }
    if claimed.is_empty() {
        return Ok(());
    }

    // Build the SMTP transport once for the entire batch so pooled TLS
    // connections are reused across consecutive emails.
    let smtp_cfg = build_smtp_transport();
    for (row, lease_until) in claimed {
        let html = row
            .html_body
            .clone()
            .unwrap_or_else(|| fallback_html(&row.body));
        let result = match &smtp_cfg {
            Ok((from_addr, transport)) => {
                send_mail_with_transport(
                    from_addr,
                    transport,
                    &row.recipients,
                    &row.subject,
                    &row.body,
                    &html,
                )
                .await
            }
            Err(e) => Err(e.clone()),
        };
        let attempts = row.attempts + 1;
        let writeback = match result {
            Ok(()) => {
                email_outbox::Entity::update_many()
                    .col_expr(email_outbox::Column::Status, Expr::value("sent"))
                    .col_expr(email_outbox::Column::SentAt, Expr::value(Some(Utc::now())))
                    .col_expr(
                        email_outbox::Column::LastError,
                        Expr::value(Option::<String>::None),
                    )
                    .filter(email_outbox::Column::Id.eq(row.id.clone()))
                    .filter(email_outbox::Column::Status.eq("sending"))
                    .filter(email_outbox::Column::NextAttemptAt.eq(lease_until))
                    .exec(db)
                    .await
            }
            Err(e) => {
                let truncated: String = e.chars().take(500).collect();
                let (next_status, next_attempt_at) = if attempts >= 5 {
                    ("failed", Utc::now())
                } else {
                    (
                        "pending",
                        Utc::now() + ChronoDuration::minutes(i64::from(attempts) * 2),
                    )
                };
                email_outbox::Entity::update_many()
                    .col_expr(email_outbox::Column::Status, Expr::value(next_status))
                    .col_expr(email_outbox::Column::Attempts, Expr::value(attempts))
                    .col_expr(
                        email_outbox::Column::LastError,
                        Expr::value(Some(truncated)),
                    )
                    .col_expr(
                        email_outbox::Column::NextAttemptAt,
                        Expr::value(next_attempt_at),
                    )
                    .filter(email_outbox::Column::Id.eq(row.id.clone()))
                    .filter(email_outbox::Column::Status.eq("sending"))
                    .filter(email_outbox::Column::NextAttemptAt.eq(lease_until))
                    .exec(db)
                    .await
            }
        };
        if let Err(e) = writeback {
            tracing::warn!(error = %e, "could not update email outbox row");
        }
    }
    Ok(())
}

fn format_payload_value(kind: Option<&str>, value: &Value) -> String {
    if kind == Some("checkbox") {
        let checked = match value {
            Value::Bool(v) => *v,
            Value::String(v) => matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "on" | "true" | "yes" | "agree"
            ),
            _ => false,
        };
        return if checked {
            "已勾选".to_string()
        } else {
            "未勾选".to_string()
        };
    }
    match value {
        Value::String(v) => v.clone(),
        Value::Bool(v) => {
            if *v {
                "是".to_string()
            } else {
                "否".to_string()
            }
        }
        Value::Null => "—".to_string(),
        other => other.to_string(),
    }
}

fn visible_payload(
    schema: Option<&FormSchema>,
    payload: &Map<String, Value>,
) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut used = std::collections::HashSet::new();

    if let Some(schema) = schema {
        for field in &schema.fields {
            used.insert(field.name.as_str());
            if let Some(value) = payload.get(&field.name) {
                rows.push((
                    field.label_or_name().to_string(),
                    format_payload_value(Some(field.kind.as_str()), value),
                ));
            }
        }
    }

    for (key, value) in payload {
        if used.contains(key.as_str()) || key == "cap_token" || key == "_gotcha" {
            continue;
        }
        rows.push((key.clone(), format_payload_value(None, value)));
    }
    rows
}

fn build_bodies(
    form_name: &str,
    submission_id: &str,
    schema: Option<&FormSchema>,
    payload: &Map<String, Value>,
    admin_url: Option<&str>,
) -> (String, String) {
    let fields = visible_payload(schema, payload);
    let mut plain = format!("表单: {form_name}\n提交编号: {submission_id}\n");
    if let Some(link) = admin_url {
        plain.push_str(&format!("查看详情: {link}\n"));
    }
    plain.push('\n');
    for (label, value) in &fields {
        plain.push_str(&format!("{label}: {value}\n"));
    }

    let rows = if fields.is_empty() {
        "<tr><td colspan=\"2\" style=\"padding:16px 0;color:#94a3b8;font-size:14px;\">暂无字段</td></tr>".to_string()
    } else {
        fields
            .iter()
            .map(|(label, value)| {
                format!(
                    "<tr><td style=\"width:34%;padding:12px 16px 12px 0;border-bottom:1px solid #eef2f7;vertical-align:top;font-size:13px;line-height:1.55;color:#64748b;\">{}</td><td style=\"padding:12px 0;border-bottom:1px solid #eef2f7;vertical-align:top;font-size:14px;line-height:1.55;color:#0f172a;white-space:pre-wrap;word-break:break-word;\">{}</td></tr>",
                    escape_html(label),
                    escape_html(value).replace('\n', "<br>")
                )
            })
            .collect::<String>()
    };

    let cta_html = match admin_url {
        Some(link) => format!(
            "<tr><td style=\"padding:4px 30px 24px;\"><a href=\"{}\" style=\"display:inline-block;padding:10px 18px;border-radius:8px;background:#2563eb;color:#ffffff;text-decoration:none;font-size:14px;font-weight:600;\">在后台查看详情</a></td></tr>",
            escape_html(link)
        ),
        None => String::new(),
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
{cta_html}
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
        rows = rows,
        cta_html = cta_html,
    );

    (plain, html)
}

fn fallback_html(plain: &str) -> String {
    format!(
        "<!doctype html><html><body style=\"font-family:sans-serif;padding:24px;background:#f4f6f8;\"><pre style=\"white-space:pre-wrap;background:#fff;padding:20px;border-radius:12px;\">{}</pre></body></html>",
        escape_html(plain)
    )
}

fn build_smtp_transport() -> Result<(Mailbox, AsyncSmtpTransport<Tokio1Executor>), String> {
    let host = std::env::var("SMTP_HOST").map_err(|_| "SMTP_HOST missing".to_string())?;
    let port = std::env::var("SMTP_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(587);
    let from = std::env::var("SMTP_FROM").map_err(|_| "SMTP_FROM missing".to_string())?;
    let from_mailbox = from
        .parse::<Mailbox>()
        .map_err(|e| format!("invalid SMTP_FROM: {e}"))?;
    let username = std::env::var("SMTP_USERNAME").unwrap_or_default();
    let password = secret::read_secret("SMTP_PASSWORD").unwrap_or_default();

    let mut transport = if port == 465 {
        AsyncSmtpTransport::<Tokio1Executor>::relay(&host)
            .map_err(|e| format!("invalid SMTP host: {e}"))?
            .port(port)
            .timeout(Some(SMTP_TIMEOUT))
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host)
            .map_err(|e| format!("invalid SMTP host: {e}"))?
            .port(port)
            .timeout(Some(SMTP_TIMEOUT))
    };
    if !username.is_empty() {
        transport = transport.credentials(Credentials::new(username, password));
    }
    Ok((from_mailbox, transport.build()))
}

async fn send_mail_with_transport(
    from: &Mailbox,
    transport: &AsyncSmtpTransport<Tokio1Executor>,
    recipients: &str,
    subject: &str,
    plain: &str,
    html: &str,
) -> Result<(), String> {
    let mut builder = Message::builder()
        .from(from.clone())
        .subject(sanitize_header_text(subject));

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

    transport
        .send(email)
        .await
        .map_err(|e| format!("SMTP send failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{build_bodies, validate_recipients};
    use crate::services::html::escape_html;
    use serde_json::{Map, Value};

    #[test]
    fn html_body_escapes_user_tags_losslessly() {
        let mut payload = Map::new();
        payload.insert(
            "message".to_string(),
            Value::String("<b>应转义</b>\n<script>alert(\"x\")</script>\n<a@b.com>".to_string()),
        );
        let (plain, html) = build_bodies(
            "反馈 <测试>",
            "sub-1",
            None,
            &payload,
            Some("https://forms.example.com/admin/submissions/sub-1"),
        );

        assert!(plain.contains("反馈 <测试>"));
        assert!(plain.contains("<a@b.com>"));
        assert!(plain.contains("https://forms.example.com/admin/submissions/sub-1"));
        assert!(html.contains("反馈 &lt;测试&gt;"));
        assert!(html.contains("&lt;b&gt;应转义&lt;/b&gt;"));
        assert!(html.contains("&lt;a@b.com&gt;"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("在后台查看详情"));
    }

    #[test]
    fn html_escaper_handles_quotes() {
        assert_eq!(
            escape_html("<a href=\"x\">'&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn recipient_validator_checks_mailboxes() {
        let ok = validate_recipients("a@example.com, b@example.com").expect("valid");
        assert_eq!(ok.len(), 2);
        assert!(validate_recipients("not-an-email").is_err());
        assert!(validate_recipients("a@example.com\r\nBcc:evil@x.com").is_err());
    }
}
