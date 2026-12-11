//! Declarative request signers for outbound hook HTTP calls.
//!
//! Signers only see the exact request that will be sent. Credentials MUST be
//! referenced through `env:RFORM_WEBHOOK_*` (or legacy `env:RFORM_HOOK_*`),
//! which automatically supports `<NAME>_FILE` via `services::secret::read_secret`.
//! Plaintext secrets and arbitrary `file:/path` references are rejected.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::header::{HeaderName, HeaderValue};
use sha1::Sha1;
use sha2::Sha256;
use url::Url;
use uuid::Uuid;

use crate::services::{secret, settings};

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

pub const ALIYUN_RPC_RESERVED_PARAMS: [&str; 9] = [
    "Action",
    "Version",
    "Format",
    "AccessKeyId",
    "Signature",
    "SignatureMethod",
    "SignatureVersion",
    "SignatureNonce",
    "Timestamp",
];

pub struct SignableRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_type: String,
}

pub fn is_reserved_signer_header(name: &str) -> bool {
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

pub fn is_aliyun_reserved_param(name: &str) -> bool {
    ALIYUN_RPC_RESERVED_PARAMS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(name))
}

pub fn validate_aliyun_rpc_url(url: &Url) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err("aliyun_rpc 必须使用 https 协议".to_string());
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| "aliyun_rpc URL 缺少 host".to_string())?;
    if host != "aliyuncs.com" && !host.ends_with(".aliyuncs.com") {
        return Err(format!("aliyun_rpc 只允许 aliyuncs.com 域名，拒绝: {host}"));
    }
    let path = url.path();
    if !path.is_empty() && path != "/" {
        return Err(format!("aliyun_rpc 仅支持根路径 /，拒绝自定义路径: {path}"));
    }
    Ok(())
}

pub fn validate_signing(signing: &serde_json::Value) -> Result<(), String> {
    let Some(cfg) = signing.as_object() else {
        return Err("http_request signing 必须是对象".to_string());
    };
    let kind = cfg
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "http_request signing.type 必填".to_string())?;
    match kind {
        "generic_hmac" => {
            require_credential(cfg, "secret")?;
            let algorithm = cfg
                .get("algorithm")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("sha256");
            if !matches!(algorithm, "sha256" | "sha1") {
                return Err("generic_hmac.algorithm 仅支持 sha256 或 sha1".to_string());
            }
            let header = cfg
                .get("header")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("X-Signature")
                .trim();
            if header.is_empty()
                || header.len() > 128
                || HeaderName::from_bytes(header.as_bytes()).is_err()
            {
                return Err(format!("generic_hmac.header 无效: {header}"));
            }
            if is_reserved_signer_header(header) {
                return Err(format!("generic_hmac.header 禁止覆盖保留请求头: {header}"));
            }
            let timestamp_header = cfg
                .get("timestamp_header")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("X-Timestamp")
                .trim();
            if !timestamp_header.is_empty() {
                if timestamp_header.len() > 128
                    || HeaderName::from_bytes(timestamp_header.as_bytes()).is_err()
                {
                    return Err(format!(
                        "generic_hmac.timestamp_header 无效: {timestamp_header}"
                    ));
                }
                if is_reserved_signer_header(timestamp_header) {
                    return Err(format!(
                        "generic_hmac.timestamp_header 禁止覆盖保留请求头: {timestamp_header}"
                    ));
                }
                if timestamp_header.eq_ignore_ascii_case(header) {
                    return Err("generic_hmac.header 与 timestamp_header 不能相同".to_string());
                }
            }
            if let Some(prefix_val) = cfg.get("prefix") {
                let Some(prefix) = prefix_val.as_str() else {
                    return Err("generic_hmac.prefix 必须是字符串".to_string());
                };
                if prefix.len() > 64
                    || prefix.chars().any(char::is_control)
                    || HeaderValue::from_str(prefix).is_err()
                {
                    return Err("generic_hmac.prefix 长度超限或包含非法字符".to_string());
                }
            }
            let encoding = cfg
                .get("encoding")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("hex");
            if !matches!(encoding, "hex" | "base64") {
                return Err("generic_hmac.encoding 仅支持 hex 或 base64".to_string());
            }
            Ok(())
        }
        "aliyun_rpc" => {
            require_credential(cfg, "access_key_id")?;
            require_credential(cfg, "access_key_secret")?;
            let action = cfg
                .get("action")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "aliyun_rpc.action 必填".to_string())?;
            if action.len() > 64 || action.chars().any(char::is_control) {
                return Err("aliyun_rpc.action 无效".to_string());
            }
            let version = cfg
                .get("version")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "aliyun_rpc.version 必填".to_string())?;
            if version.len() > 32 || version.chars().any(char::is_control) {
                return Err("aliyun_rpc.version 无效".to_string());
            }
            if let Some(fmt_val) = cfg.get("format") {
                let Some(fmt) = fmt_val.as_str() else {
                    return Err("aliyun_rpc.format 必须是字符串".to_string());
                };
                if !matches!(fmt, "JSON" | "XML") {
                    return Err("aliyun_rpc.format 仅支持 JSON 或 XML".to_string());
                }
            }
            Ok(())
        }
        other => Err(format!("不支持的 signing.type: {other}")),
    }
}

pub fn apply_signing(signing: &serde_json::Value, req: &mut SignableRequest) -> Result<(), String> {
    validate_signing(signing)?;
    let cfg = signing.as_object().expect("validated object");
    match cfg
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
    {
        "generic_hmac" => apply_generic_hmac(cfg, req),
        "aliyun_rpc" => apply_aliyun_rpc(cfg, req),
        _ => unreachable!("validated signer type"),
    }
}

fn apply_generic_hmac(
    cfg: &serde_json::Map<String, serde_json::Value>,
    req: &mut SignableRequest,
) -> Result<(), String> {
    let secret = resolve_credential(cfg, "secret")?;
    let algorithm = cfg
        .get("algorithm")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("sha256");
    let header = cfg
        .get("header")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("X-Signature")
        .trim();
    let timestamp_header = cfg
        .get("timestamp_header")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("X-Timestamp")
        .trim();
    let encoding = cfg
        .get("encoding")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("hex");
    let prefix = cfg
        .get("prefix")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    // Always write the signed timestamp to `timestamp_header` (overwriting any
    // pre-existing header) so the transmitted header and signed payload never
    // drift across second boundaries.
    let timestamp = Utc::now().timestamp().to_string();
    if !timestamp_header.is_empty() {
        set_header(&mut req.headers, timestamp_header, timestamp.clone());
    }
    let body = String::from_utf8_lossy(&req.body);
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}",
        req.method,
        req.url.path(),
        req.url.query().unwrap_or(""),
        timestamp,
        body
    );
    let digest = hmac_bytes(algorithm, secret.as_bytes(), canonical.as_bytes())?;
    let encoded = match encoding {
        "base64" => BASE64.encode(digest),
        _ => hex::encode(digest),
    };
    let value = format!("{prefix}{encoded}");
    set_header(&mut req.headers, header, value);
    Ok(())
}

fn apply_aliyun_rpc(
    cfg: &serde_json::Map<String, serde_json::Value>,
    req: &mut SignableRequest,
) -> Result<(), String> {
    if req.method.as_str() != "POST" {
        return Err("aliyun_rpc 仅支持 POST".to_string());
    }
    validate_aliyun_rpc_url(&req.url)?;
    if !req
        .content_type
        .to_ascii_lowercase()
        .starts_with("application/x-www-form-urlencoded")
    {
        return Err("aliyun_rpc 要求 body_type=form".to_string());
    }

    let access_key_id = resolve_credential(cfg, "access_key_id")?;
    let access_key_secret = resolve_credential(cfg, "access_key_secret")?;
    let action = cfg
        .get("action")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let version = cfg
        .get("version")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim();
    let format = cfg
        .get("format")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("JSON");

    let mut query: Vec<(String, String)> = req
        .url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let body_pairs: Vec<(String, String)> = url::form_urlencoded::parse(&req.body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    for (k, _) in query.iter().chain(body_pairs.iter()) {
        if is_aliyun_reserved_param(k) {
            return Err(format!(
                "aliyun_rpc 禁止在 query 或 body 中预设签名保留参数: {k}"
            ));
        }
    }

    for (k, v) in [
        ("Action", action.to_string()),
        ("Version", version.to_string()),
        ("Format", format.to_string()),
        ("AccessKeyId", access_key_id),
        ("SignatureMethod", "HMAC-SHA1".to_string()),
        ("SignatureVersion", "1.0".to_string()),
        ("SignatureNonce", Uuid::new_v4().simple().to_string()),
        (
            "Timestamp",
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        ),
    ] {
        query.push((k.to_string(), v));
    }

    let mut encoded_all: Vec<(String, String)> = query
        .iter()
        .chain(body_pairs.iter())
        .map(|(k, v)| (percent_encode(k), percent_encode(v)))
        .collect();
    encoded_all.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let canonical = encoded_all
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let string_to_sign = format!("POST&%2F&{}", percent_encode(&canonical));
    let mut mac = HmacSha1::new_from_slice(format!("{access_key_secret}&").as_bytes())
        .map_err(|e| format!("aliyun_rpc 初始化 HMAC 失败: {e}"))?;
    mac.update(string_to_sign.as_bytes());
    let signature = BASE64.encode(mac.finalize().into_bytes());

    query.push(("Signature".to_string(), signature));
    let encoded_query = query
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let mut url = req.url.clone();
    url.set_query(Some(&encoded_query));
    req.url = url;
    Ok(())
}

fn require_credential(
    cfg: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<(), String> {
    let raw = cfg
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("signing.{field} 必填"))?;
    validate_credential_ref(raw)
}

fn resolve_credential(
    cfg: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<String, String> {
    let raw = cfg
        .get(field)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("signing.{field} 必填"))?;
    validate_credential_ref(raw)?;
    let name = raw
        .strip_prefix("env:")
        .map(str::trim)
        .ok_or_else(|| format!("signing.{field} 必须使用 env:RFORM_WEBHOOK_* 引用"))?;
    secret::read_secret(name)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("signing.{field} 无法读取环境变量 {name}"))
}

fn validate_credential_ref(raw: &str) -> Result<(), String> {
    if let Some(name) = raw.strip_prefix("env:") {
        let name = name.trim();
        if !settings::valid_webhook_secret_env_name(name) {
            return Err(format!(
                "签名凭据环境变量无效：必须以 {} 或 {} 开头且仅包含字母、数字与下划线",
                settings::WEBHOOK_SECRET_ENV_PREFIX,
                settings::LEGACY_HOOK_SECRET_ENV_PREFIX
            ));
        }
        return Ok(());
    }
    Err(
        "签名凭据仅支持 env:RFORM_WEBHOOK_*（支持 <NAME>_FILE 文件挂载），禁止明文或任意 file: 路径"
            .to_string(),
    )
}

fn hmac_bytes(algorithm: &str, key: &[u8], message: &[u8]) -> Result<Vec<u8>, String> {
    match algorithm {
        "sha1" => {
            let mut mac =
                HmacSha1::new_from_slice(key).map_err(|e| format!("初始化 HMAC-SHA1 失败: {e}"))?;
            mac.update(message);
            Ok(mac.finalize().into_bytes().to_vec())
        }
        _ => {
            let mut mac = HmacSha256::new_from_slice(key)
                .map_err(|e| format!("初始化 HMAC-SHA256 失败: {e}"))?;
            mac.update(message);
            Ok(mac.finalize().into_bytes().to_vec())
        }
    }
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        *existing = value;
    } else {
        headers.push((name.to_string(), value));
    }
}

fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_encoding_matches_rfc3986() {
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
        assert_eq!(percent_encode("~_.-"), "~_.-");
    }

    #[test]
    fn refuses_plaintext_arbitrary_files_and_non_prefixed_env_vars() {
        assert!(validate_credential_ref("secret").is_err());
        assert!(validate_credential_ref("file:/etc/passwd").is_err());
        assert!(validate_credential_ref("file:/tmp/x").is_err());
        assert!(validate_credential_ref("env:TEST").is_err());
        assert!(validate_credential_ref("env:RFORM_WEBHOOK_").is_err());
        assert!(validate_credential_ref("env:RFORM_WEBHOOK_BAD-CHAR").is_err());
        assert!(validate_credential_ref("env:RFORM_WEBHOOK_TEST").is_ok());
        assert!(validate_credential_ref("env:RFORM_HOOK_LEGACY").is_ok());
    }

    #[test]
    fn aliyun_rejects_non_aliyun_host_http_scheme_and_custom_path() {
        let signing = serde_json::json!({
            "type": "aliyun_rpc",
            "access_key_id": "env:RFORM_WEBHOOK_TEST_AK",
            "access_key_secret": "env:RFORM_WEBHOOK_TEST_SK",
            "action": "TextModerationPlus",
            "version": "2022-03-02"
        });
        let mut bad_host = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://example.com").unwrap(),
            headers: vec![],
            body: b"Service=x".to_vec(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        let err = apply_signing(&signing, &mut bad_host).unwrap_err();
        assert!(err.contains("aliyuncs.com"), "unexpected error: {err}");

        let mut bad_scheme = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("http://green-cip.cn-shanghai.aliyuncs.com").unwrap(),
            headers: vec![],
            body: b"Service=x".to_vec(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        let err = apply_signing(&signing, &mut bad_scheme).unwrap_err();
        assert!(err.contains("https"), "unexpected error: {err}");

        let mut bad_path = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://green-cip.cn-shanghai.aliyuncs.com/custom").unwrap(),
            headers: vec![],
            body: b"Service=x".to_vec(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        let err = apply_signing(&signing, &mut bad_path).unwrap_err();
        assert!(err.contains("根路径"), "unexpected error: {err}");
    }

    #[test]
    fn generic_hmac_rejects_reserved_headers_and_control_prefix() {
        let reserved_header = serde_json::json!({
            "type": "generic_hmac",
            "secret": "env:RFORM_WEBHOOK_S",
            "header": "Host"
        });
        assert!(validate_signing(&reserved_header).is_err());

        let reserved_ts = serde_json::json!({
            "type": "generic_hmac",
            "secret": "env:RFORM_WEBHOOK_S",
            "timestamp_header": "X-RForm-Timestamp"
        });
        assert!(validate_signing(&reserved_ts).is_err());

        let crlf_prefix = serde_json::json!({
            "type": "generic_hmac",
            "secret": "env:RFORM_WEBHOOK_S",
            "prefix": "sha256=\r\nInjected: 1"
        });
        assert!(validate_signing(&crlf_prefix).is_err());
    }
}

#[cfg(test)]
mod signer_tests {
    use super::*;

    #[test]
    fn generic_hmac_overwrites_stale_timestamp_and_matches_signature() {
        let name = format!(
            "RFORM_WEBHOOK_SIGNER_TEST_{}",
            Uuid::new_v4().simple().to_string().to_ascii_uppercase()
        );
        std::env::set_var(&name, "test-secret");
        let signing = serde_json::json!({
            "type": "generic_hmac",
            "secret": format!("env:{name}"),
            "algorithm": "sha256",
            "header": "X-Test-Signature",
            "timestamp_header": "X-Test-Timestamp",
            "prefix": "sha256="
        });
        let mut req = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://example.com/hook?x=1").unwrap(),
            headers: vec![("X-Test-Timestamp".to_string(), "1".to_string())],
            body: br#"{"a":1}"#.to_vec(),
            content_type: "application/json".to_string(),
        };
        apply_signing(&signing, &mut req).unwrap();
        let ts = req
            .headers
            .iter()
            .find(|(k, _)| k == "X-Test-Timestamp")
            .unwrap()
            .1
            .clone();
        assert_ne!(ts, "1", "stale timestamp header must be overwritten");
        let sig = req
            .headers
            .iter()
            .find(|(k, _)| k == "X-Test-Signature")
            .unwrap()
            .1
            .clone();
        let expected_canonical = format!("POST\n/hook\nx=1\n{ts}\n{{\"a\":1}}");
        let expected = format!(
            "sha256={}",
            hex::encode(
                hmac_bytes("sha256", b"test-secret", expected_canonical.as_bytes()).unwrap()
            )
        );
        assert_eq!(sig, expected);
        std::env::remove_var(name);
    }

    #[test]
    fn aliyun_rpc_adds_common_params_and_blocks_reserved_overrides() {
        let ak = format!(
            "RFORM_WEBHOOK_ALIYUN_AK_{}",
            Uuid::new_v4().simple().to_string().to_ascii_uppercase()
        );
        let sk = format!(
            "RFORM_WEBHOOK_ALIYUN_SK_{}",
            Uuid::new_v4().simple().to_string().to_ascii_uppercase()
        );
        std::env::set_var(&ak, "test-ak");
        std::env::set_var(&sk, "test-sk");
        let signing = serde_json::json!({
            "type": "aliyun_rpc",
            "access_key_id": format!("env:{ak}"),
            "access_key_secret": format!("env:{sk}"),
            "action": "TextModerationPlus",
            "version": "2022-03-02"
        });

        // Presetting reserved param like Action or Signature must be rejected
        let mut spoofed = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://green-cip.cn-shanghai.aliyuncs.com/?Action=DeleteUser")
                .unwrap(),
            headers: vec![],
            body: b"Service=x".to_vec(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        assert!(apply_signing(&signing, &mut spoofed).is_err());

        let mut req = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://green-cip.cn-shanghai.aliyuncs.com").unwrap(),
            headers: vec![],
            body: url::form_urlencoded::Serializer::new(String::new())
                .append_pair("Service", "ugc_moderation_byllm_ec")
                .append_pair("ServiceParameters", r#"{"content":"ok"}"#)
                .finish()
                .into_bytes(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        apply_signing(&signing, &mut req).unwrap();
        let params: std::collections::HashMap<_, _> = req
            .url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            params.get("Action").map(String::as_str),
            Some("TextModerationPlus")
        );
        assert_eq!(
            params.get("Version").map(String::as_str),
            Some("2022-03-02")
        );
        assert_eq!(
            params.get("AccessKeyId").map(String::as_str),
            Some("test-ak")
        );
        assert!(params.contains_key("Signature"));
        assert!(params.contains_key("SignatureNonce"));
        assert!(params.contains_key("Timestamp"));
        std::env::remove_var(ak);
        std::env::remove_var(sk);
    }
}
