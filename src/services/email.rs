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
use uuid::Uuid;

use crate::models::email_outbox;
use crate::services::html::escape_html;
use crate::services::secret;

use super::cap::env_bool;

const SMTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RECIPIENTS: usize = 20;
const EMAIL_LEASE_SECS: i64 = 60;
const MAX_SUBJECT_CHARS: usize = 300;
const MAX_CONTENT_CHARS: usize = 32_000;

pub fn validate_recipients(recipients: &str) -> Result<Vec<String>, String> {
    let mut parsed = Vec::new();
    for addr in recipients
        .split([',', ';'])
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if addr.chars().any(|c| c.is_control()) {
            return Err(format!("收件人邮箱包含非法字符: {addr}"));
        }
        Mailbox::from_str(addr).map_err(|_| format!("收件人邮箱格式无效: {addr}"))?;
        parsed.push(addr.to_string());
    }
    if parsed.len() > MAX_RECIPIENTS {
        return Err(format!("收件人邮箱数量不能超过 {MAX_RECIPIENTS} 个"));
    }
    Ok(parsed)
}

pub fn sanitize_header_text(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SUBJECT_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

pub struct GenericEmail<'a> {
    pub form_id: &'a str,
    pub submission_id: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
    pub content: &'a str,
    pub format: &'a str,
}

/// Single generic email template enqueuer used exclusively by the internal
/// Webhook `send_email` action. From is always fixed to `SMTP_FROM`.
pub async fn enqueue_generic<C: ConnectionTrait>(
    db: &C,
    req: GenericEmail<'_>,
) -> Result<Option<String>, String> {
    let valid_recipients = validate_recipients(req.to)?;
    if valid_recipients.is_empty() {
        return Err("收件人邮箱不能为空".to_string());
    }
    let clean_subject = sanitize_header_text(req.subject);
    if clean_subject.is_empty() {
        return Err("邮件主题不能为空".to_string());
    }
    let clean_content: String = req.content.chars().take(MAX_CONTENT_CHARS).collect();
    if clean_content.trim().is_empty() {
        return Err("邮件内容不能为空".to_string());
    }
    let (plain_body, html_body) = match req.format.trim().to_ascii_lowercase().as_str() {
        "" | "text" => {
            let html = render_generic_html(&clean_subject, &clean_content, false);
            (clean_content, html)
        }
        "html" => {
            // Strip raw script/style tags as defense-in-depth; HTML body is
            // rendered inside the generic frame and accompanied by a plain copy.
            let safe_html = sanitize_basic_html(&clean_content);
            let html = render_generic_html(&clean_subject, &safe_html, true);
            (clean_content, html)
        }
        other => return Err(format!("不支持的邮件格式: {other}（仅支持 text 或 html）")),
    };

    let id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let row = email_outbox::ActiveModel {
        id: Set(id.clone()),
        form_id: Set(req.form_id.to_string()),
        submission_id: Set(req.submission_id.to_string()),
        recipients: Set(valid_recipients.join(", ")),
        subject: Set(clean_subject),
        body: Set(plain_body),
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
    Ok(Some(id))
}

fn has_inline_event_handler(lower_html: &str) -> bool {
    let bytes = lower_html.as_bytes();
    let mut in_tag = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            in_tag = true;
            i += 1;
            continue;
        }
        if bytes[i] == b'>' {
            in_tag = false;
            i += 1;
            continue;
        }
        if in_tag && i + 3 < bytes.len() {
            let boundary = matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'"' | b'\'' | b'<'
            );
            if boundary
                && bytes[i] == b'o'
                && bytes[i + 1] == b'n'
                && bytes[i + 2].is_ascii_lowercase()
            {
                let mut j = i + 2;
                while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                    j += 1;
                }
                while j < bytes.len() && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

fn sanitize_basic_html(raw: &str) -> String {
    // Defense-in-depth: neutralize dangerous tags, protocol schemes (including
    // whitespace/control-char obfuscated protocols), and inline `on*=` event
    // handlers by falling back to full HTML escaping.
    let cleaned = raw.replace('\0', "");
    let lower = cleaned.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
        .collect();
    for needle in [
        "<script",
        "</script",
        "<iframe",
        "</iframe",
        "<object",
        "</object",
        "<embed",
        "<form",
        "</form",
        "<svg",
        "</svg",
        "<style",
        "</style",
        "<link",
        "<meta",
        "<base",
        "<applet",
        "<math",
    ] {
        if lower.contains(needle) {
            return escape_html(&cleaned).replace('\n', "<br>");
        }
    }
    for proto in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:image/svg",
    ] {
        if compact.contains(proto) {
            return escape_html(&cleaned).replace('\n', "<br>");
        }
    }
    if has_inline_event_handler(&lower) {
        return escape_html(&cleaned).replace('\n', "<br>");
    }
    cleaned
}

fn render_generic_html(subject: &str, content: &str, is_html: bool) -> String {
    let escaped_subject = escape_html(subject);
    let body_fragment = if is_html {
        content.to_string()
    } else {
        escape_html(content).replace('\n', "<br>")
    };
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{escaped_subject}</title>
</head>
<body style="margin:0;padding:0;background:#f4f6f8;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,'Helvetica Neue',Arial,'PingFang SC','Microsoft YaHei',sans-serif;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#f4f6f8;padding:28px 12px;">
<tr><td align="center">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="max-width:640px;background:#ffffff;border-radius:14px;overflow:hidden;box-shadow:0 8px 24px rgba(15,23,42,.06);">
<tr><td style="background:#0f172a;padding:22px 28px;">
<div style="font-size:11px;letter-spacing:.14em;text-transform:uppercase;color:#93c5fd;font-weight:700;">rform</div>
<div style="margin-top:8px;font-size:20px;line-height:1.35;color:#ffffff;font-weight:700;">{escaped_subject}</div>
</td></tr>
<tr><td style="padding:24px 28px;font-size:14px;line-height:1.7;color:#0f172a;white-space:pre-wrap;word-break:break-word;">{body_fragment}</td></tr>
<tr><td style="padding:14px 28px;background:#f8fafc;border-top:1px solid #e2e8f0;font-size:12px;color:#94a3b8;">由 rform 自动发送</td></tr>
</table>
</td></tr>
</table>
</body>
</html>"#
    )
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
            .map_err(|e| format!("invalid recipient {addr}: {e}"))?);
        count += 1;
    }
    if count == 0 {
        return Err("no recipient configured".to_string());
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
    use super::{render_generic_html, sanitize_basic_html, sanitize_header_text, validate_recipients};

    #[test]
    fn generic_html_escapes_text_content_and_subject() {
        let html = render_generic_html("主题 <测试>", "<b>hello</b>\n<script>alert(1)</script>", false);
        assert!(html.contains("主题 &lt;测试&gt;"));
        assert!(html.contains("&lt;b&gt;hello&lt;/b&gt;"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn html_sanitizer_blocks_event_handlers_svg_and_obfuscated_protocols() {
        for payload in [
            "<img src=x onerror=alert(1)>",
            "<svg onload=alert(1)>",
            "<a href=\"java\tscript:alert(1)\">click</a>",
            "<a href=\"vbscript:msgbox(1)\">x</a>",
            "<meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\">",
            "<style>body{display:none}</style>",
        ] {
            let safe = sanitize_basic_html(payload);
            assert!(
                !safe.contains('<') || safe.starts_with("&lt;"),
                "expected dangerous html to be escaped: {payload} -> {safe}"
            );
        }
        let safe_benign = sanitize_basic_html("<p>Hello <b>world</b></p>");
        assert_eq!(safe_benign, "<p>Hello <b>world</b></p>");
    }

    #[test]
    fn header_sanitizer_strips_crlf_injection() {
        assert_eq!(
            sanitize_header_text("Hello\r\nBcc: evil@example.com"),
            "HelloBcc: evil@example.com"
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
