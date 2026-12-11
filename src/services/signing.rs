//! Declarative request signers for outbound hook HTTP calls.
//!
//! Signers only see the exact request that will be sent. Credentials are
//! referenced through `env:NAME` or `file:/path`; plaintext secrets are not
//! accepted in hook configuration.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::header::HeaderName;
use sha1::Sha1;
use sha2::Sha256;
use url::Url;
use uuid::Uuid;

use crate::services::secret;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

pub struct SignableRequest {
    pub method: String,
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub content_type: String,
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
                .unwrap_or("X-Signature");
            HeaderName::from_bytes(header.as_bytes())
                .map_err(|_| format!("generic_hmac.header 无效: {header}"))?;
            let timestamp_header = cfg
                .get("timestamp_header")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("X-Timestamp");
            if !timestamp_header.is_empty() {
                HeaderName::from_bytes(timestamp_header.as_bytes()).map_err(|_| {
                    format!("generic_hmac.timestamp_header 无效: {timestamp_header}")
                })?;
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
            let _ = action;
            let version = cfg
                .get("version")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| "aliyun_rpc.version 必填".to_string())?;
            let _ = version;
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
        .unwrap_or("X-Signature");
    let timestamp_header = cfg
        .get("timestamp_header")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("X-Timestamp");
    let encoding = cfg
        .get("encoding")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("hex");
    let prefix = cfg
        .get("prefix")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");

    let timestamp = Utc::now().timestamp().to_string();
    if !timestamp_header.is_empty() && !header_exists(&req.headers, timestamp_header) {
        req.headers
            .push((timestamp_header.to_string(), timestamp.clone()));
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
    if !matches!(req.method.as_str(), "POST") {
        return Err("aliyun_rpc 仅支持 POST".to_string());
    }
    let host = req
        .url
        .host_str()
        .ok_or_else(|| "aliyun_rpc URL 缺少 host".to_string())?;
    if host != "aliyuncs.com" && !host.ends_with(".aliyuncs.com") {
        return Err(format!("aliyun_rpc 只允许 aliyuncs.com 域名，拒绝: {host}"));
    }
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

    for (k, v) in [
        ("Action", action),
        ("Version", version),
        ("Format", format),
        ("AccessKeyId", access_key_id.as_str()),
        ("SignatureMethod", "HMAC-SHA1"),
        ("SignatureVersion", "1.0"),
    ] {
        if !query.iter().any(|(key, _)| key == k) && !body_pairs.iter().any(|(key, _)| key == k) {
            query.push((k.to_string(), v.to_string()));
        }
    }
    if !query.iter().any(|(key, _)| key == "SignatureNonce")
        && !body_pairs.iter().any(|(key, _)| key == "SignatureNonce")
    {
        query.push((
            "SignatureNonce".to_string(),
            Uuid::new_v4().simple().to_string(),
        ));
    }
    if !query.iter().any(|(key, _)| key == "Timestamp")
        && !body_pairs.iter().any(|(key, _)| key == "Timestamp")
    {
        query.push((
            "Timestamp".to_string(),
            Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        ));
    }

    let mut all: Vec<(String, String)> = query.clone();
    all.extend(body_pairs);
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let canonical = all
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let string_to_sign = format!("POST&%2F&{}", percent_encode(&canonical));
    let mut mac = HmacSha1::new_from_slice(format!("{access_key_secret}&").as_bytes())
        .map_err(|e| format!("aliyun_rpc 初始化 HMAC 失败: {e}"))?;
    mac.update(string_to_sign.as_bytes());
    let signature = BASE64.encode(mac.finalize().into_bytes());

    query.push(("Signature".to_string(), signature));
    let mut url = req.url.clone();
    url.query_pairs_mut().clear().extend_pairs(query);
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
    if let Some(name) = raw.strip_prefix("env:") {
        let name = name.trim();
        if name.is_empty() {
            return Err(format!("signing.{field} env 名称为空"));
        }
        return secret::read_secret(name)
            .ok_or_else(|| format!("signing.{field} 无法读取环境变量 {name}"));
    }
    if let Some(path) = raw.strip_prefix("file:") {
        let path = path.trim();
        if path.is_empty() {
            return Err(format!("signing.{field} file 路径为空"));
        }
        return std::fs::read_to_string(path)
            .map(|v| v.trim_end_matches(['\r', '\n']).to_string())
            .map_err(|e| format!("signing.{field} 读取文件失败: {e}"))
            .and_then(|v| {
                if v.is_empty() {
                    Err(format!("signing.{field} 文件为空"))
                } else {
                    Ok(v)
                }
            });
    }
    Err(format!(
        "signing.{field} 必须使用 env:NAME 或 file:/path，禁止明文密钥"
    ))
}

fn validate_credential_ref(raw: &str) -> Result<(), String> {
    if let Some(name) = raw.strip_prefix("env:") {
        let name = name.trim();
        if name.is_empty() {
            return Err("签名凭据 env: 名称不能为空".to_string());
        }
        if !name.starts_with("RFORM_WEBHOOK_") && !name.starts_with("RFORM_HOOK_") {
            return Err("签名凭据环境变量必须以 RFORM_WEBHOOK_ 或 RFORM_HOOK_ 开头".to_string());
        }
        return Ok(());
    }
    if raw.starts_with("file:") {
        return Ok(());
    }
    Err("签名凭据必须使用 env:NAME 或 file:/path，禁止明文密钥".to_string())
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

fn header_exists(headers: &[(String, String)], name: &str) -> bool {
    headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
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
    fn refuses_plaintext_credentials() {
        assert!(validate_credential_ref("secret").is_err());
        assert!(validate_credential_ref("env:RFORM_WEBHOOK_TEST").is_ok());
        assert!(validate_credential_ref("env:TEST").is_err());
        assert!(validate_credential_ref("file:/tmp/x").is_ok());
    }

    #[test]
    fn aliyun_rejects_non_aliyun_host() {
        let mut req = SignableRequest {
            method: "POST".to_string(),
            url: Url::parse("https://example.com").unwrap(),
            headers: vec![],
            body: b"Service=x".to_vec(),
            content_type: "application/x-www-form-urlencoded".to_string(),
        };
        let signing = serde_json::json!({
            "type": "aliyun_rpc",
            "access_key_id": "env:TEST_AK",
            "access_key_secret": "env:TEST_SK",
            "action": "TextModerationPlus",
            "version": "2022-03-02"
        });
        assert!(apply_signing(&signing, &mut req).is_err());
    }
}

#[cfg(test)]
mod signer_tests {
    use super::*;

    #[test]
    fn generic_hmac_adds_timestamp_and_signature_headers() {
        let name = format!("RFORM_WEBHOOK_SIGNER_TEST_{}", Uuid::new_v4().simple());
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
            headers: vec![],
            body: br#"{"a":1}"#.to_vec(),
            content_type: "application/json".to_string(),
        };
        apply_signing(&signing, &mut req).unwrap();
        assert!(req
            .headers
            .iter()
            .any(|(k, v)| { k == "X-Test-Timestamp" && !v.is_empty() }));
        assert!(req
            .headers
            .iter()
            .any(|(k, v)| { k == "X-Test-Signature" && v.starts_with("sha256=") }));
        std::env::remove_var(name);
    }

    #[test]
    fn aliyun_rpc_adds_common_params_and_signature() {
        let ak = format!("RFORM_WEBHOOK_ALIYUN_AK_{}", Uuid::new_v4().simple());
        let sk = format!("RFORM_WEBHOOK_ALIYUN_SK_{}", Uuid::new_v4().simple());
        std::env::set_var(&ak, "test-ak");
        std::env::set_var(&sk, "test-sk");
        let signing = serde_json::json!({
            "type": "aliyun_rpc",
            "access_key_id": format!("env:{ak}"),
            "access_key_secret": format!("env:{sk}"),
            "action": "TextModerationPlus",
            "version": "2022-03-02"
        });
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
