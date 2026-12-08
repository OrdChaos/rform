use serde::Serialize;

use crate::services::settings::{FormSettings, StatusDefinition};

pub const UNREAD: &str = "new";
pub const ARCHIVED: &str = "archived";

#[derive(Debug, Clone, Serialize)]
pub struct StatusView {
    pub key: String,
    pub label: String,
    pub public: bool,
    pub builtin: bool,
}

pub fn views(settings: &FormSettings) -> Vec<StatusView> {
    let mut result = vec![
        StatusView {
            key: UNREAD.to_string(),
            label: "未读".to_string(),
            public: false,
            builtin: true,
        },
        StatusView {
            key: ARCHIVED.to_string(),
            label: "已归档".to_string(),
            public: false,
            builtin: true,
        },
    ];
    for status in &settings.statuses {
        result.push(StatusView {
            key: status.key.clone(),
            label: status.label.clone(),
            public: status.public,
            builtin: false,
        });
    }
    result
}

pub fn allowed(settings: &FormSettings, key: &str) -> bool {
    key == UNREAD || key == ARCHIVED || settings.statuses.iter().any(|s| s.key == key)
}

pub fn is_public(settings: &FormSettings, key: &str) -> bool {
    settings.statuses.iter().any(|s| s.key == key && s.public)
}

pub fn label(settings: &FormSettings, key: &str) -> String {
    match key {
        UNREAD => "未读".to_string(),
        ARCHIVED => "已归档".to_string(),
        _ => settings
            .statuses
            .iter()
            .find(|s| s.key == key)
            .map(|s| s.label.clone())
            .unwrap_or_else(|| key.to_string()),
    }
}

pub fn validate_and_normalize(settings: &mut FormSettings) -> Result<(), String> {
    if settings.statuses.len() > 20 {
        return Err("自定义状态不能超过 20 个".to_string());
    }
    let mut seen = std::collections::HashSet::new();
    for status in &mut settings.statuses {
        status.key = status.key.trim().to_string();
        status.label = status.label.trim().to_string();
        let key = status.key.as_str();
        if key.is_empty() || key.len() > 32 {
            return Err("状态 key 必填且不能超过 32 字符".to_string());
        }
        if matches!(
            key,
            UNREAD | ARCHIVED | "delete" | "hook_approve" | "hook_reject" | "hook_retry"
        ) {
            return Err("该状态 key 为内置或保留名称，不能使用".to_string());
        }
        if !key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(format!("状态 key 无效: {key}"));
        }
        if status.label.is_empty()
            || status.label.chars().count() > 50
            || status.label.chars().any(|c| c.is_control())
        {
            return Err(format!("状态 {key} 的显示名称无效"));
        }
        if !seen.insert(key.to_string()) {
            return Err(format!("状态 key 重复: {key}"));
        }
    }
    settings.hook_on_approve_status = settings.hook_on_approve_status.trim().to_string();
    settings.hook_on_reject_status = settings.hook_on_reject_status.trim().to_string();
    for key in [
        settings.hook_on_approve_status.as_str(),
        settings.hook_on_reject_status.as_str(),
    ] {
        if !key.is_empty() && !allowed(settings, key) {
            return Err(format!("Hook 状态映射引用了不存在的状态: {key}"));
        }
    }
    Ok(())
}

pub fn default_definitions() -> Vec<StatusDefinition> {
    vec![
        StatusDefinition {
            key: "read".to_string(),
            label: "已读".to_string(),
            public: false,
        },
        StatusDefinition {
            key: "handled".to_string(),
            label: "已处理".to_string(),
            public: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::settings::StatusDefinition;

    #[test]
    fn builtins_are_forced_and_custom_are_listed() {
        let settings = FormSettings {
            statuses: vec![StatusDefinition {
                key: "published".to_string(),
                label: "已公开".to_string(),
                public: true,
            }],
            ..FormSettings::default()
        };
        let views = views(&settings);
        assert_eq!(views[0].key, UNREAD);
        assert_eq!(views[1].key, ARCHIVED);
        assert!(views.iter().any(|s| s.key == "published" && s.public));
        assert!(!views[0].public);
        assert!(!views[1].public);
    }

    #[test]
    fn custom_status_validation_normalizes_and_rejects_invalid_keys() {
        let mut settings = FormSettings {
            statuses: vec![StatusDefinition {
                key: UNREAD.to_string(),
                label: "duplicate".to_string(),
                public: false,
            }],
            ..FormSettings::default()
        };
        assert!(validate_and_normalize(&mut settings).is_err());
        settings.statuses[0].key = "bad key".to_string();
        assert!(validate_and_normalize(&mut settings).is_err());
        settings.statuses[0].key = " published ".to_string();
        settings.statuses[0].label = " 已公开 ".to_string();
        assert!(validate_and_normalize(&mut settings).is_ok());
        assert_eq!(settings.statuses[0].key, "published");
        assert_eq!(settings.statuses[0].label, "已公开");
        assert!(allowed(&settings, "published"));
    }

    #[test]
    fn hook_status_mapping_must_reference_a_defined_status() {
        let mut settings = FormSettings {
            hook_on_approve_status: "missing".to_string(),
            ..FormSettings::default()
        };
        assert!(validate_and_normalize(&mut settings).is_err());
    }
}
