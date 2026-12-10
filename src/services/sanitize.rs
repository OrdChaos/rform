//! Configurable HTML/text sanitization powered by `ammonia`.
//!
//! Security invariants:
//! - Dangerous tags (`script`, `style`, `iframe`, `object`, `embed`, `svg`,
//!   `math`, `form`, `meta`, `base`, `link`, `applet`, etc.) are ALWAYS stripped
//!   along with their content, even if a caller attempts to list them.
//! - Event handler attributes (`on*`), `style`, `srcdoc`, and `formaction` are
//!   NEVER allowed.
//! - Only explicitly whitelisted safe URL schemes (`http`, `https`, `mailto`)
//!   are allowed; `javascript:`, `vbscript:`, `data:`, etc. are always rejected.
//! - Output length is strictly bounded.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_SANITIZED_CHARS: usize = 20_000;

const FORBIDDEN_TAGS: [&str; 22] = [
    "script", "style", "iframe", "object", "embed", "svg", "math", "form", "input", "button",
    "textarea", "select", "option", "meta", "base", "link", "applet", "frame", "frameset",
    "noscript", "template", "portal",
];

const ALLOWED_SAFE_SCHEMES: [&str; 3] = ["http", "https", "mailto"];

const DEFAULT_HTML_TAGS: [&str; 16] = [
    "p",
    "br",
    "b",
    "i",
    "em",
    "strong",
    "u",
    "s",
    "code",
    "pre",
    "blockquote",
    "ul",
    "ol",
    "li",
    "a",
    "hr",
];

#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq, Eq)]
pub struct SanitizeProfileConfig {
    /// Allowed HTML tags (lowercase). Empty in `"text"`/`"strict"` profile strips all tags.
    #[serde(default)]
    pub allowed_tags: Vec<String>,
    /// Per-tag allowed attributes (e.g. `{ "a": ["href", "title"] }`).
    #[serde(default)]
    pub allowed_attributes: HashMap<String, Vec<String>>,
    /// Allowed URL schemes (subset of `http`, `https`, `mailto`).
    #[serde(default)]
    pub allowed_schemes: Vec<String>,
    /// Optional output length cap in Unicode scalar values.
    #[serde(default)]
    pub max_length: Option<usize>,
}

fn is_forbidden_tag(tag: &str) -> bool {
    FORBIDDEN_TAGS.contains(&tag)
}

fn is_forbidden_attr(attr: &str) -> bool {
    let lower = attr.to_ascii_lowercase();
    lower.starts_with("on")
        || matches!(
            lower.as_str(),
            "style" | "srcdoc" | "formaction" | "xlink:href" | "xmlns" | "autofocus"
        )
}

fn valid_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn validate_profile_config(cfg: &SanitizeProfileConfig) -> Result<(), String> {
    if cfg.allowed_tags.len() > 64 {
        return Err("sanitize allowed_tags 不能超过 64 个".to_string());
    }
    for tag in &cfg.allowed_tags {
        let lower = tag.trim().to_ascii_lowercase();
        if !valid_ident(&lower) {
            return Err(format!("sanitize 标签名无效: {tag}"));
        }
        if is_forbidden_tag(&lower) {
            return Err(format!("sanitize 禁止允许危险标签: {lower}"));
        }
    }
    if cfg.allowed_attributes.len() > 64 {
        return Err("sanitize allowed_attributes 过多".to_string());
    }
    for (tag, attrs) in &cfg.allowed_attributes {
        let tag_l = tag.trim().to_ascii_lowercase();
        if tag_l != "*" && !valid_ident(&tag_l) {
            return Err(format!("sanitize 属性配置中的标签名无效: {tag}"));
        }
        if attrs.len() > 32 {
            return Err(format!("sanitize 标签 {tag} 允许属性过多"));
        }
        for attr in attrs {
            let attr_l = attr.trim().to_ascii_lowercase();
            if !valid_ident(&attr_l) {
                return Err(format!("sanitize 属性名无效: {attr}"));
            }
            if is_forbidden_attr(&attr_l) {
                return Err(format!("sanitize 禁止允许危险属性: {attr_l}"));
            }
        }
    }
    for scheme in &cfg.allowed_schemes {
        let s = scheme.trim().to_ascii_lowercase();
        if !ALLOWED_SAFE_SCHEMES.contains(&s.as_str()) {
            return Err(format!(
                "sanitize 不支持的 URL 协议: {scheme}（仅允许 http / https / mailto）"
            ));
        }
    }
    if let Some(max_len) = cfg.max_length {
        if max_len == 0 || max_len > DEFAULT_MAX_SANITIZED_CHARS {
            return Err(format!(
                "sanitize max_length 必须在 1 到 {DEFAULT_MAX_SANITIZED_CHARS} 之间"
            ));
        }
    }
    Ok(())
}

/// Resolves a profile by name from form-level config, falling back to safe built-in defaults.
pub fn resolve_profile(
    profile_name: &str,
    form_profiles: &HashMap<String, SanitizeProfileConfig>,
    inline_override: Option<&SanitizeProfileConfig>,
) -> SanitizeProfileConfig {
    if let Some(cfg) = inline_override {
        if !cfg.allowed_tags.is_empty()
            || !cfg.allowed_attributes.is_empty()
            || !cfg.allowed_schemes.is_empty()
            || cfg.max_length.is_some()
        {
            return cfg.clone();
        }
    }
    let name = profile_name.trim();
    if let Some(custom) = form_profiles.get(name) {
        return custom.clone();
    }
    match name.to_ascii_lowercase().as_str() {
        "text" | "strict" | "plain" => SanitizeProfileConfig {
            allowed_tags: Vec::new(),
            allowed_attributes: HashMap::new(),
            allowed_schemes: vec!["http".to_string(), "https".to_string()],
            max_length: None,
        },
        _ => {
            let mut attrs = HashMap::new();
            attrs.insert(
                "a".to_string(),
                vec!["href".to_string(), "title".to_string()],
            );
            SanitizeProfileConfig {
                allowed_tags: DEFAULT_HTML_TAGS.iter().map(|s| (*s).to_string()).collect(),
                allowed_attributes: attrs,
                allowed_schemes: vec![
                    "http".to_string(),
                    "https".to_string(),
                    "mailto".to_string(),
                ],
                max_length: None,
            }
        }
    }
}

/// Sanitizes an HTML/text string according to `profile` and enforces `max_chars`.
pub fn sanitize_with_profile(
    input: &str,
    profile: &SanitizeProfileConfig,
    field_max_chars: usize,
) -> String {
    let cleaned_input = input.replace('\0', "");

    let allowed_tags: HashSet<String> = profile
        .allowed_tags
        .iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| valid_ident(t) && !is_forbidden_tag(t))
        .collect();

    let allowed_schemes: HashSet<String> = if profile.allowed_schemes.is_empty() {
        ["http", "https", "mailto"]
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    } else {
        profile
            .allowed_schemes
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| ALLOWED_SAFE_SCHEMES.contains(&s.as_str()))
            .collect()
    };

    let mut tag_attrs: HashMap<String, HashSet<String>> = HashMap::new();
    let mut generic_attrs: HashSet<String> = HashSet::new();
    for (tag, attrs) in &profile.allowed_attributes {
        let tag_l = tag.trim().to_ascii_lowercase();
        let clean_attrs: HashSet<String> = attrs
            .iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .filter(|a| valid_ident(a) && !is_forbidden_attr(a))
            .collect();
        if clean_attrs.is_empty() {
            continue;
        }
        if tag_l == "*" {
            generic_attrs.extend(clean_attrs);
        } else if allowed_tags.contains(&tag_l) {
            tag_attrs.entry(tag_l).or_default().extend(clean_attrs);
        }
    }

    let tag_refs: HashSet<&str> = allowed_tags.iter().map(String::as_str).collect();
    let scheme_refs: HashSet<&str> = allowed_schemes.iter().map(String::as_str).collect();
    let generic_refs: HashSet<&str> = generic_attrs.iter().map(String::as_str).collect();
    let tag_attr_refs: HashMap<&str, HashSet<&str>> = tag_attrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.iter().map(String::as_str).collect()))
        .collect();
    let clean_content_refs: HashSet<&str> = [
        "script", "style", "iframe", "object", "svg", "math", "noscript", "template", "applet",
    ]
    .into_iter()
    .collect();

    let mut builder = ammonia::Builder::empty();
    builder
        .tags(tag_refs)
        .clean_content_tags(clean_content_refs)
        .url_schemes(scheme_refs)
        .url_relative(ammonia::UrlRelative::Deny)
        .generic_attributes(generic_refs)
        .tag_attributes(tag_attr_refs)
        .link_rel(Some("noopener noreferrer nofollow"))
        .strip_comments(true);

    let sanitized = builder.clean(&cleaned_input).to_string();
    let effective_limit = profile
        .max_length
        .map(|m| m.min(field_max_chars))
        .unwrap_or(field_max_chars)
        .min(DEFAULT_MAX_SANITIZED_CHARS);

    if sanitized.chars().count() <= effective_limit {
        return sanitized;
    }

    // Re-sanitize after cutting so truncation can never leave an unclosed tag or
    // broken attribute (prevents dangling markup injection). If closing tags push
    // length slightly past `effective_limit`, shrink the cut budget; as a final
    // guaranteed-safe fallback, strip all tags and truncate plain text.
    let mut cut = effective_limit;
    for _ in 0..3 {
        let prefix: String = sanitized.chars().take(cut).collect();
        let re_cleaned = builder.clean(&prefix).to_string();
        let len = re_cleaned.chars().count();
        if len <= effective_limit {
            return re_cleaned;
        }
        let overflow = len - effective_limit;
        if cut <= overflow + 1 {
            break;
        }
        cut -= overflow + 1;
    }

    let plain = ammonia::Builder::empty().clean(&sanitized).to_string();
    plain.chars().take(effective_limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_dangerous_tags_event_handlers_and_javascript_urls() {
        let profile = resolve_profile("html", &HashMap::new(), None);
        let dirty = concat!(
            "<p onclick=\"alert(1)\">Hello <strong>world</strong></p>",
            "<script>alert(1)</script>",
            "<iframe src=\"https://evil.example\"></iframe>",
            "<style>body{display:none}</style>",
            "<svg onload=\"alert(2)\"><circle/></svg>",
            "<math><mi>x</mi></math>",
            "<a href=\"javascript:alert(3)\">bad</a>",
            "<a href=\"https://example.com\" onmouseover=\"evil()\">good</a>"
        );
        let clean = sanitize_with_profile(dirty, &profile, 4000);
        assert!(clean.contains("<p>Hello <strong>world</strong></p>"));
        assert!(!clean.contains("<script"));
        assert!(!clean.contains("alert(1)"));
        assert!(!clean.contains("<iframe"));
        assert!(!clean.contains("<style"));
        assert!(!clean.contains("<svg"));
        assert!(!clean.contains("<math"));
        assert!(!clean.contains("onclick"));
        assert!(!clean.contains("onmouseover"));
        assert!(!clean.contains("javascript:"));
        assert!(clean.contains("href=\"https://example.com\""));
        assert!(clean.contains("noopener noreferrer nofollow"));
    }

    #[test]
    fn custom_profile_whitelists_and_enforces_length_limit() {
        let custom = SanitizeProfileConfig {
            allowed_tags: vec!["b".into(), "i".into()],
            allowed_attributes: HashMap::new(),
            allowed_schemes: vec!["https".into()],
            max_length: Some(12),
        };
        assert!(validate_profile_config(&custom).is_ok());
        let out = sanitize_with_profile("<b>hello</b> <em>world</em>", &custom, 100);
        assert!(!out.contains("<em>"));
        assert!(out.chars().count() <= 12);
    }

    #[test]
    fn rejects_forbidden_tags_attrs_and_schemes_in_profile_validation() {
        assert!(validate_profile_config(&SanitizeProfileConfig {
            allowed_tags: vec!["script".into()],
            ..Default::default()
        })
        .is_err());
        let mut attrs = HashMap::new();
        attrs.insert("a".into(), vec!["onclick".into()]);
        assert!(validate_profile_config(&SanitizeProfileConfig {
            allowed_tags: vec!["a".into()],
            allowed_attributes: attrs,
            ..Default::default()
        })
        .is_err());
        assert!(validate_profile_config(&SanitizeProfileConfig {
            allowed_schemes: vec!["javascript".into()],
            ..Default::default()
        })
        .is_err());
    }

    #[test]
    fn denies_protocol_relative_urls_and_keeps_truncated_html_balanced() {
        let profile = resolve_profile("html", &HashMap::new(), None);
        let rel = sanitize_with_profile("<a href=\"//evil.example/x\">click</a>", &profile, 200);
        assert!(!rel.contains("//evil.example"));

        let long_link = "<p><a href=\"https://example.com/very/long/path\">text</a></p>";
        let cut = sanitize_with_profile(long_link, &profile, 25);
        assert!(cut.chars().count() <= 25);
        // Never ends with an unclosed `<...` opening tag
        assert!(!cut.contains("<a href=\"https://ex"));
    }
}
