use serde::Serialize;

use crate::services::settings::{FormSettings, StatusDefinition};

pub const UNREAD: &str = "new";
pub const ARCHIVED: &str = "archived";

#[derive(Debug, Clone, Serialize)]
pub struct StatusView {
    pub key: String,
    pub label: String,
    pub public_read: bool,
    pub author_read: bool,
    pub admin_read: bool,
    pub webhook_read: bool,
    pub builtin: bool,
}

pub fn views(settings: &FormSettings) -> Vec<StatusView> {
    let mut result = vec![
        StatusView {
            key: UNREAD.to_string(),
            label: "未读".to_string(),
            public_read: false,
            author_read: true,
            admin_read: true,
            webhook_read: true,
            builtin: true,
        },
        StatusView {
            key: ARCHIVED.to_string(),
            label: "已归档".to_string(),
            public_read: false,
            author_read: false,
            admin_read: true,
            webhook_read: true,
            builtin: true,
        },
    ];
    for status in &settings.statuses {
        result.push(StatusView {
            key: status.key.clone(),
            label: status.label.clone(),
            public_read: status.public_read,
            author_read: status.author_read,
            admin_read: status.admin_read,
            webhook_read: status.webhook_read,
            builtin: false,
        });
    }
    result
}

pub fn allowed(settings: &FormSettings, key: &str) -> bool {
    key == UNREAD || key == ARCHIVED || settings.statuses.iter().any(|s| s.key == key)
}

pub fn can_public_read(settings: &FormSettings, key: &str) -> bool {
    // Built-in statuses (`new`, `archived`) are never publicly readable.
    if key == UNREAD || key == ARCHIVED {
        return false;
    }
    settings
        .statuses
        .iter()
        .any(|s| s.key == key && s.public_read)
}

pub fn can_author_read(settings: &FormSettings, key: &str) -> bool {
    match key {
        UNREAD => true,
        ARCHIVED => false,
        _ => settings
            .statuses
            .iter()
            .any(|s| s.key == key && s.author_read),
    }
}

pub fn can_admin_read(settings: &FormSettings, key: &str) -> bool {
    match key {
        UNREAD | ARCHIVED => true,
        _ => settings
            .statuses
            .iter()
            .any(|s| s.key == key && s.admin_read),
    }
}

pub fn can_webhook_read(settings: &FormSettings, key: &str) -> bool {
    match key {
        UNREAD | ARCHIVED => true,
        _ => settings
            .statuses
            .iter()
            .any(|s| s.key == key && s.webhook_read),
    }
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
            UNREAD
                | ARCHIVED
                | "delete"
                | "deleted"
                | "soft_delete"
                | "restore"
                | "purge"
                | "hook_approve"
                | "hook_reject"
                | "hook_retry"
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
    Ok(())
}

pub fn default_definitions() -> Vec<StatusDefinition> {
    vec![
        StatusDefinition {
            key: "read".to_string(),
            label: "已读".to_string(),
            public_read: false,
            author_read: true,
            admin_read: true,
            webhook_read: true,
        },
        StatusDefinition {
            key: "handled".to_string(),
            label: "已处理".to_string(),
            public_read: false,
            author_read: true,
            admin_read: true,
            webhook_read: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::settings::StatusDefinition;

    #[test]
    fn builtins_are_immutable_and_custom_permissions_apply() {
        let settings = FormSettings {
            statuses: vec![
                StatusDefinition {
                    key: "approved".to_string(),
                    label: "已通过".to_string(),
                    public_read: true,
                    author_read: true,
                    admin_read: true,
                    webhook_read: true,
                },
                StatusDefinition {
                    key: "spam".to_string(),
                    label: "垃圾信息".to_string(),
                    public_read: false,
                    author_read: false,
                    admin_read: true,
                    webhook_read: false,
                },
            ],
            ..FormSettings::default()
        };
        let list = views(&settings);
        assert_eq!(list[0].key, UNREAD);
        assert!(list[0].builtin);
        assert!(!list[0].public_read);
        assert!(list[0].author_read);
        assert!(list[0].admin_read);
        assert!(list[0].webhook_read);

        assert_eq!(list[1].key, ARCHIVED);
        assert!(list[1].builtin);
        assert!(!list[1].public_read);
        assert!(!list[1].author_read);
        assert!(list[1].admin_read);
        assert!(list[1].webhook_read);

        assert!(can_public_read(&settings, "approved"));
        assert!(!can_public_read(&settings, "spam"));
        assert!(!can_author_read(&settings, "spam"));
        assert!(!can_webhook_read(&settings, "spam"));
        assert!(can_admin_read(&settings, "spam"));
    }

    #[test]
    fn rejects_redefining_builtins_and_deleted_status() {
        for forbidden in [UNREAD, ARCHIVED, "deleted", "delete", "purge"] {
            let mut settings = FormSettings {
                statuses: vec![StatusDefinition {
                    key: forbidden.to_string(),
                    label: "invalid".to_string(),
                    public_read: false,
                    author_read: true,
                    admin_read: true,
                    webhook_read: true,
                }],
                ..FormSettings::default()
            };
            assert!(
                validate_and_normalize(&mut settings).is_err(),
                "expected forbidden status key to fail: {forbidden}"
            );
        }
    }

    #[test]
    fn custom_status_validation_normalizes_keys_and_labels() {
        let mut settings = FormSettings {
            statuses: vec![StatusDefinition {
                key: " approved ".to_string(),
                label: " 已通过 ".to_string(),
                public_read: true,
                author_read: true,
                admin_read: true,
                webhook_read: true,
            }],
            ..FormSettings::default()
        };
        assert!(validate_and_normalize(&mut settings).is_ok());
        assert_eq!(settings.statuses[0].key, "approved");
        assert_eq!(settings.statuses[0].label, "已通过");
        assert!(allowed(&settings, "approved"));
    }
}
