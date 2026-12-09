//! Form groups: one template per group, plus template-derived forms.
//!
//! Every template field is explicitly either `follow` (the group template is
//! authoritative and updates are applied to existing forms) or `seedonce`
//! (copied at form creation and then left alone). Group settings always follow.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::models::{form_group_template_versions, form_groups, forms};
use crate::services::schema::{parse_schema, Field, FormSchema};
use crate::services::settings::{validate_hooks, validate_redirect_url, FormSettings};

pub const SYNC_FOLLOW: &str = "follow";
pub const SYNC_SEEDONCE: &str = "seedonce";
pub const MAX_TEMPLATE_FIELDS: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateField {
    #[serde(flatten)]
    pub field: Field,
    #[serde(default)]
    pub sync: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GroupTemplate {
    #[serde(default)]
    pub fields: Vec<TemplateField>,
    #[serde(default)]
    pub settings: FormSettings,
}

impl GroupTemplate {
    pub fn from_value(value: &Value) -> Result<Self, String> {
        serde_json::from_value(value.clone()).map_err(|e| format!("表单组模板无效: {e}"))
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    pub fn validate(&mut self) -> Result<(), String> {
        if self.fields.is_empty() {
            return Err("模板至少需要一个字段".to_string());
        }
        if self.fields.len() > MAX_TEMPLATE_FIELDS {
            return Err(format!("模板字段不能超过 {MAX_TEMPLATE_FIELDS} 个"));
        }
        for template_field in &mut self.fields {
            template_field.sync = template_field.sync.trim().to_string();
            if !matches!(template_field.sync.as_str(), SYNC_FOLLOW | SYNC_SEEDONCE) {
                return Err(format!(
                    "字段 {} 的 sync 必须是 follow 或 seedonce",
                    template_field.field.name
                ));
            }
        }

        let schema_value = serde_json::to_value(FormSchema {
            fields: self
                .fields
                .iter()
                .map(|field| field.field.clone())
                .collect(),
        })
        .map_err(|e| format!("模板字段序列化失败: {e}"))?;
        parse_schema(&schema_value)?;

        validate_template_settings(&mut self.settings)?;
        Ok(())
    }
}

pub fn validate_template_settings(settings: &mut FormSettings) -> Result<(), String> {
    if !matches!(settings.challenge_provider_id(), "" | "cap") {
        return Err("不支持的验证方式".to_string());
    }
    settings.cap_enabled = settings.challenge_provider_id() == "cap";
    settings.notify_emails = settings.notify_emails.trim().to_string();
    if !settings.notify_emails.is_empty() {
        crate::services::email::validate_recipients(&settings.notify_emails)?;
    }
    settings.honeypot = settings.honeypot.trim().to_string();
    if settings.honeypot.chars().count() > 64
        || !settings
            .honeypot
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(
            "Honeypot 字段名仅支持字母、数字、下划线和连字符，且不超过 64 字符".to_string(),
        );
    }
    settings.success_redirect_url = settings.success_redirect_url.trim().to_string();
    settings.success_redirect_url = validate_redirect_url(&settings.success_redirect_url)?;
    validate_hooks(&mut settings.hooks)?;
    crate::services::statuses::validate_and_normalize(settings)?;
    if settings.public_results
        && !crate::services::statuses::views(settings)
            .iter()
            .any(|status| status.public)
    {
        return Err("启用公开结果时至少需要一个公开状态".to_string());
    }
    Ok(())
}
/// Builds the concrete schema for one form.
///
/// `existing` is `None` when creating a form (everything is seeded) and
/// `Some(form.schema)` when applying a template update.
/// `previous` is the template the group is migrating from; any field marked
/// `follow` in `previous` and absent from `template` is removed from the form,
/// while removed `seedonce` or legacy fields are preserved.
pub fn resolve_schema(
    template: &GroupTemplate,
    existing: Option<&Value>,
    previous: Option<&GroupTemplate>,
) -> Result<(Value, FormSchema), String> {
    let existing_fields = match existing {
        Some(value) => parse_schema(value)?.fields,
        None => Vec::new(),
    };
    let existing_map: HashMap<String, Field> = existing_fields
        .iter()
        .cloned()
        .map(|field| (field.name.clone(), field))
        .collect();
    let previous_follow: HashSet<&str> = previous
        .map(|prev| {
            prev.fields
                .iter()
                .filter(|field| field.sync == SYNC_FOLLOW)
                .map(|field| field.field.name.as_str())
                .collect()
        })
        .unwrap_or_default();

    let mut fields: Vec<Field> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for template_field in &template.fields {
        let field = if template_field.sync == SYNC_SEEDONCE {
            existing_map
                .get(&template_field.field.name)
                .cloned()
                .unwrap_or_else(|| template_field.field.clone())
        } else {
            template_field.field.clone()
        };
        seen.insert(field.name.clone());
        fields.push(field);
    }
    // Keep removed seedonce / legacy fields on existing forms, but drop fields
    // that were explicitly `follow` in the previous template version.
    for field in existing_fields {
        if !seen.contains(&field.name) && !previous_follow.contains(field.name.as_str()) {
            fields.push(field);
        }
    }

    let schema = FormSchema { fields };
    let value = serde_json::to_value(&schema).map_err(|e| format!("schema 序列化失败: {e}"))?;
    let parsed = parse_schema(&value)?;
    Ok((value, parsed))
}

pub fn is_valid_form_key(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

pub fn valid_slug(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn slugify_key(key: &str) -> String {
    let mut out = String::new();
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

pub async fn generate_unique_slug(
    db: &DatabaseConnection,
    group_slug: &str,
    form_key: &str,
) -> Result<String, String> {
    let base = {
        let key = slugify_key(form_key);
        let candidate = if key.is_empty() {
            group_slug.to_string()
        } else {
            format!("{group_slug}-{key}")
        };
        let candidate: String = candidate.chars().take(56).collect();
        candidate.trim_matches('-').to_string()
    };
    for suffix in 0..20 {
        let candidate = if suffix == 0 {
            base.clone()
        } else {
            format!("{base}-{suffix}")
        };
        let exists = forms::Entity::find()
            .filter(forms::Column::Slug.eq(candidate.clone()))
            .count(db)
            .await
            .map_err(create_db_failure)?;
        if exists == 0 {
            return Ok(candidate);
        }
    }
    // Extremely unlikely: fall back to a random suffix.
    Ok(format!(
        "{}-{}",
        base.chars().take(50).collect::<String>(),
        crate::services::auth::random_hex(4)
    ))
}

pub fn validate_form_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("表单名称必填".to_string());
    }
    if name.chars().count() > 200 {
        return Err("表单名称过长".to_string());
    }
    if name.chars().any(char::is_control) {
        return Err("表单名称不能包含控制字符".to_string());
    }
    Ok(name.to_string())
}

fn is_unique_violation(err: &DbErr) -> bool {
    let text = err.to_string().to_ascii_lowercase();
    text.contains("unique") || text.contains("duplicate")
}

fn create_db_failure(error: impl std::fmt::Display) -> String {
    tracing::warn!(error = %error, "create form database operation failed");
    "创建表单失败，请稍后重试".to_string()
}

pub async fn create_form(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    form_key: &str,
    name: Option<&str>,
    slug: Option<&str>,
    admin_id: &str,
) -> Result<(forms::Model, bool), String> {
    let form_key = form_key.trim();
    if !is_valid_form_key(form_key) {
        return Err(
            "form_key 只能包含字母、数字、下划线、连字符、点和冒号，且不超过 128 字符".to_string(),
        );
    }
    let group = form_groups::Entity::find_by_id(group.id.clone())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(db)
        .await
        .map_err(create_db_failure)?
        .ok_or_else(|| "表单组不存在".to_string())?;

    if let Some(existing) = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id.clone()))
        .filter(forms::Column::FormKey.eq(form_key))
        .one(db)
        .await
        .map_err(create_db_failure)?
    {
        return Ok((existing, false));
    }

    if crate::services::form_group_apply::active_job(db, &group.id)
        .await
        .map_err(create_db_failure)?
        .is_some()
    {
        return Err("该表单组正在进行模板应用，请稍后再创建表单".to_string());
    }

    let mut template = GroupTemplate::from_value(&group.template)?;
    template.validate()?;
    let (schema_value, _) = resolve_schema(&template, None, None)?;

    let name = validate_form_name(name.unwrap_or(form_key))?;
    let slug = match slug.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => {
            if !valid_slug(value) {
                return Err(
                    "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string(),
                );
            }
            let exists = forms::Entity::find()
                .filter(forms::Column::Slug.eq(value.to_string()))
                .count(db)
                .await
                .map_err(create_db_failure)?;
            if exists > 0 {
                return Err("slug 已存在".to_string());
            }
            value.to_string()
        }
        None => generate_unique_slug(db, &group.slug, form_key).await?,
    };

    let now = Utc::now();
    let model = forms::Model {
        id: Uuid::new_v4().to_string(),
        slug,
        name,
        description: None,
        schema: schema_value,
        settings: template.settings.to_value(),
        is_active: true,
        created_by: admin_id.to_string(),
        created_at: now,
        updated_at: now,
        group_id: Some(group.id.clone()),
        form_key: Some(form_key.to_string()),
        template_version: Some(group.template_version),
        archived_at: None,
        submission_count: 0,
        pending_count: 0,
        last_submission_at: None,
    };
    let active: forms::ActiveModel = model.clone().into();
    match forms::Entity::insert(active).exec(db).await {
        Ok(_) => Ok((model, true)),
        Err(e) if is_unique_violation(&e) => {
            // A concurrent create won the race; return the existing row.
            if let Some(existing) = forms::Entity::find()
                .filter(forms::Column::GroupId.eq(group.id.clone()))
                .filter(forms::Column::FormKey.eq(form_key))
                .one(db)
                .await
                .map_err(create_db_failure)?
            {
                Ok((existing, false))
            } else {
                Err("创建表单失败：唯一约束冲突".to_string())
            }
        }
        Err(e) => Err(create_db_failure(e)),
    }
}

pub struct BatchFormInput<'a> {
    pub form_key: &'a str,
    pub name: Option<&'a str>,
    pub slug: Option<&'a str>,
}

pub struct BatchCreateOutcome {
    pub created: Vec<forms::Model>,
    pub existing: Vec<forms::Model>,
    pub errors: Vec<(String, String)>,
}

/// Batch form creation that loads and validates the group, active-job guard,
/// template schema, and existing `form_key`s once instead of repeating them per
/// row.
pub async fn create_forms_batch(
    db: &DatabaseConnection,
    group_id: &str,
    items: &[BatchFormInput<'_>],
    admin_id: &str,
) -> Result<BatchCreateOutcome, String> {
    let group = form_groups::Entity::find_by_id(group_id.to_string())
        .filter(form_groups::Column::DeletedAt.is_null())
        .one(db)
        .await
        .map_err(create_db_failure)?
        .ok_or_else(|| "表单组不存在".to_string())?;

    if crate::services::form_group_apply::active_job(db, &group.id)
        .await
        .map_err(create_db_failure)?
        .is_some()
    {
        return Err("该表单组正在进行模板应用，请稍后再创建表单".to_string());
    }

    let mut template = GroupTemplate::from_value(&group.template)?;
    template.validate()?;
    let (schema_value, _) = resolve_schema(&template, None, None)?;
    let settings_value = template.settings.to_value();

    let valid_keys: Vec<String> = items
        .iter()
        .map(|i| i.form_key.trim().to_string())
        .filter(|k| is_valid_form_key(k))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut existing_by_key: HashMap<String, forms::Model> = if valid_keys.is_empty() {
        HashMap::new()
    } else {
        forms::Entity::find()
            .filter(forms::Column::GroupId.eq(group.id.clone()))
            .filter(forms::Column::FormKey.is_in(valid_keys))
            .all(db)
            .await
            .map_err(create_db_failure)?
            .into_iter()
            .filter_map(|f| f.form_key.clone().map(|k| (k, f)))
            .collect()
    };

    let mut created = Vec::new();
    let mut existing = Vec::new();
    let mut errors = Vec::new();

    for item in items {
        let form_key = item.form_key.trim();
        if !is_valid_form_key(form_key) {
            errors.push((
                item.form_key.to_string(),
                "form_key 只能包含字母、数字、下划线、连字符、点和冒号，且不超过 128 字符"
                    .to_string(),
            ));
            continue;
        }
        if let Some(found) = existing_by_key.get(form_key) {
            existing.push(found.clone());
            continue;
        }

        let name = match validate_form_name(item.name.unwrap_or(form_key)) {
            Ok(name) => name,
            Err(err) => {
                errors.push((form_key.to_string(), err));
                continue;
            }
        };

        let slug = match item.slug.map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => {
                if !valid_slug(value) {
                    errors.push((
                        form_key.to_string(),
                        "slug 只能包含小写字母、数字和连字符，且必须以字母或数字开头".to_string(),
                    ));
                    continue;
                }
                match forms::Entity::find()
                    .filter(forms::Column::Slug.eq(value.to_string()))
                    .count(db)
                    .await
                {
                    Ok(0) => value.to_string(),
                    Ok(_) => {
                        errors.push((form_key.to_string(), "slug 已存在".to_string()));
                        continue;
                    }
                    Err(e) => {
                        errors.push((form_key.to_string(), create_db_failure(e)));
                        continue;
                    }
                }
            }
            None => match generate_unique_slug(db, &group.slug, form_key).await {
                Ok(slug) => slug,
                Err(err) => {
                    errors.push((form_key.to_string(), err));
                    continue;
                }
            },
        };

        let now = Utc::now();
        let model = forms::Model {
            id: Uuid::new_v4().to_string(),
            slug,
            name,
            description: None,
            schema: schema_value.clone(),
            settings: settings_value.clone(),
            is_active: true,
            created_by: admin_id.to_string(),
            created_at: now,
            updated_at: now,
            group_id: Some(group.id.clone()),
            form_key: Some(form_key.to_string()),
            template_version: Some(group.template_version),
            archived_at: None,
            submission_count: 0,
            pending_count: 0,
            last_submission_at: None,
        };
        let active: forms::ActiveModel = model.clone().into();
        match forms::Entity::insert(active).exec(db).await {
            Ok(_) => {
                existing_by_key.insert(form_key.to_string(), model.clone());
                created.push(model);
            }
            Err(e) if is_unique_violation(&e) => {
                if let Ok(Some(found)) = forms::Entity::find()
                    .filter(forms::Column::GroupId.eq(group.id.clone()))
                    .filter(forms::Column::FormKey.eq(form_key))
                    .one(db)
                    .await
                {
                    existing_by_key.insert(form_key.to_string(), found.clone());
                    existing.push(found);
                } else {
                    errors.push((
                        form_key.to_string(),
                        "创建表单失败：唯一约束冲突".to_string(),
                    ));
                }
            }
            Err(e) => errors.push((form_key.to_string(), create_db_failure(e))),
        }
    }

    Ok(BatchCreateOutcome {
        created,
        existing,
        errors,
    })
}

pub fn diff_templates(old: &GroupTemplate, new: &GroupTemplate) -> Value {
    let old_map: HashMap<&str, &TemplateField> = old
        .fields
        .iter()
        .map(|field| (field.field.name.as_str(), field))
        .collect();
    let new_map: HashMap<&str, &TemplateField> = new
        .fields
        .iter()
        .map(|field| (field.field.name.as_str(), field))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut sync_changed = Vec::new();

    for (name, field) in &new_map {
        match old_map.get(name) {
            None => added.push((*name).to_string()),
            Some(old_field) => {
                let old_value = serde_json::to_value(&old_field.field).unwrap_or(Value::Null);
                let new_value = serde_json::to_value(&field.field).unwrap_or(Value::Null);
                if old_value != new_value {
                    changed.push((*name).to_string());
                }
                if old_field.sync != field.sync {
                    sync_changed.push(json!({
                        "field": name,
                        "from": old_field.sync,
                        "to": field.sync,
                    }));
                }
            }
        }
    }
    for name in old_map.keys() {
        if !new_map.contains_key(name) {
            removed.push((*name).to_string());
        }
    }

    json!({
        "fields_added": added,
        "fields_removed": removed,
        "fields_changed": changed,
        "sync_changed": sync_changed,
        "settings_changed": serde_json::to_value(&old.settings).ok()
            != serde_json::to_value(&new.settings).ok(),
    })
}

fn apply_db_failure(error: impl std::fmt::Display) -> String {
    tracing::warn!(error = %error, "sync template apply failed");
    "模板应用失败，请稍后重试".to_string()
}

pub async fn apply_template(
    db: &DatabaseConnection,
    group: &form_groups::Model,
    template_value: &Value,
    admin_id: &str,
) -> Result<Value, String> {
    let mut template = GroupTemplate::from_value(template_value)?;
    template.validate()?;

    if crate::services::form_group_apply::active_job(db, &group.id)
        .await
        .map_err(apply_db_failure)?
        .is_some()
    {
        return Err("该表单组已有进行中的模板应用任务".to_string());
    }

    let old_template = GroupTemplate::from_value(&group.template)?;
    let diff = diff_templates(&old_template, &template);

    let tx = db.begin().await.map_err(apply_db_failure)?;
    if crate::services::form_group_apply::active_job(&tx, &group.id)
        .await
        .map_err(apply_db_failure)?
        .is_some()
    {
        return Err("该表单组已有进行中的模板应用任务".to_string());
    }
    let version = group.template_version + 1;
    let now = Utc::now();
    let template_json = template.to_value();
    let settings_json = template.settings.to_value();

    let updated_group = form_groups::Entity::update_many()
        .col_expr(
            form_groups::Column::Template,
            Expr::value(template_json.clone()),
        )
        .col_expr(form_groups::Column::TemplateVersion, Expr::value(version))
        .col_expr(form_groups::Column::UpdatedAt, Expr::value(now))
        .filter(form_groups::Column::Id.eq(group.id.clone()))
        .filter(form_groups::Column::TemplateVersion.eq(group.template_version))
        .filter(form_groups::Column::DeletedAt.is_null())
        .exec(&tx)
        .await
        .map_err(apply_db_failure)?;
    if updated_group.rows_affected == 0 {
        return Err("表单组模板已被其他操作更新，请刷新后重试".to_string());
    }

    form_group_template_versions::Entity::insert(form_group_template_versions::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        group_id: Set(group.id.clone()),
        version: Set(version),
        template: Set(template_json.clone()),
        created_by: Set(admin_id.to_string()),
        created_at: Set(now),
    })
    .exec(&tx)
    .await
    .map_err(apply_db_failure)?;

    let group_forms = forms::Entity::find()
        .filter(forms::Column::GroupId.eq(group.id.clone()))
        .order_by_asc(forms::Column::CreatedAt)
        .all(&tx)
        .await
        .map_err(apply_db_failure)?;
    let mut updated = 0u64;
    let mut unchanged_ids = Vec::new();
    for form in group_forms {
        let (schema_value, _) = resolve_schema(&template, Some(&form.schema), Some(&old_template))?;
        if form.schema == schema_value && form.settings == settings_json {
            unchanged_ids.push(form.id);
        } else {
            let mut active: forms::ActiveModel = form.into();
            active.schema = Set(schema_value);
            active.settings = Set(settings_json.clone());
            active.template_version = Set(Some(version));
            active.updated_at = Set(now);
            active.update(&tx).await.map_err(apply_db_failure)?;
        }
        updated += 1;
    }
    if !unchanged_ids.is_empty() {
        forms::Entity::update_many()
            .col_expr(forms::Column::TemplateVersion, Expr::value(Some(version)))
            .filter(forms::Column::Id.is_in(unchanged_ids))
            .exec(&tx)
            .await
            .map_err(apply_db_failure)?;
    }

    tx.commit().await.map_err(apply_db_failure)?;

    Ok(json!({
        "version": version,
        "forms_updated": updated,
        "diff": diff,
        "template": template_json,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn template() -> GroupTemplate {
        GroupTemplate::from_value(&json!({
            "fields": [
                {"name": "nick", "label": "昵称", "type": "text", "required": true, "sync": "follow"},
                {"name": "email", "label": "邮箱", "type": "email", "public": false, "sync": "follow"},
                {"name": "avatar", "label": "头像", "type": "text", "public": true, "sync": "follow",
                 "derived": {"from": "email", "digest": "md5", "encoding": "hex", "normalize": "email"}},
                {"name": "note", "label": "备注", "type": "text", "sync": "seedonce"}
            ],
            "settings": {"statuses": [{"key": "approved", "label": "通过", "public": true}]}
        }))
        .unwrap()
    }

    #[test]
    fn template_requires_explicit_sync_mode() {
        let mut template = GroupTemplate::from_value(&json!({
            "fields": [{"name": "a", "type": "text"}],
        }))
        .unwrap();
        assert!(template.validate().is_err());
    }

    #[test]
    fn follow_fields_update_and_seedonce_fields_stay() {
        let mut template = template();
        template.validate().unwrap();
        let (schema, _) = resolve_schema(&template, None, None).unwrap();

        // Simulate a previous form where seedonce "note" was customized.
        let mut existing = schema.clone();
        existing["fields"][3]["label"] = json!("自定义备注");

        let mut updated = template.clone();
        updated.fields[0].field.label = "昵称（新）".to_string();
        updated.fields[3].field.label = "备注（模板改了）".to_string();
        let (resolved, _) = resolve_schema(&updated, Some(&existing), Some(&template)).unwrap();

        assert_eq!(resolved["fields"][0]["label"], "昵称（新）");
        assert_eq!(resolved["fields"][3]["label"], "自定义备注");
    }

    #[test]
    fn removed_follow_field_is_dropped_while_removed_seedonce_field_stays() {
        let mut old_template = template();
        old_template.validate().unwrap();
        let (existing, _) = resolve_schema(&old_template, None, None).unwrap();

        // Remove `avatar` (follow) and `note` (seedonce) from the new template.
        let mut new_template = old_template.clone();
        new_template
            .fields
            .retain(|f| f.field.name != "avatar" && f.field.name != "note");
        new_template.validate().unwrap();

        let (_, resolved) =
            resolve_schema(&new_template, Some(&existing), Some(&old_template)).unwrap();
        let names: Vec<&str> = resolved.fields.iter().map(|f| f.name.as_str()).collect();
        assert!(names.contains(&"nick"));
        assert!(names.contains(&"email"));
        assert!(
            !names.contains(&"avatar"),
            "removed follow field must be dropped from existing forms"
        );
        assert!(
            names.contains(&"note"),
            "removed seedonce field must be preserved on existing forms"
        );
    }

    #[test]
    fn derived_avatar_is_computed_from_email() {
        let schema = parse_schema(&json!({
            "fields": [
                {"name": "email", "type": "email", "public": false},
                {"name": "avatar", "type": "text", "public": true,
                 "derived": {"from": "email", "digest": "md5", "encoding": "hex", "normalize": "email"}}
            ]
        }))
        .unwrap();
        let mut payload = serde_json::Map::new();
        payload.insert("email".into(), json!(" Alice@Example.COM "));
        // sanitize trims but does not lowercase; derived normalizes for Gravatar.
        let sanitized =
            crate::services::schema::validate_and_sanitize_payload(&schema, &payload).unwrap();
        let value = crate::services::schema::derived_value(&schema.fields[1], &sanitized).unwrap();
        let hash = value.as_str().unwrap();
        assert_eq!(hash.len(), 32);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn invalid_derived_reference_is_rejected() {
        let value = json!({
            "fields": [
                {"name": "avatar", "type": "text", "public": true,
                 "derived": {"from": "missing", "digest": "md5", "encoding": "hex"}}
            ]
        });
        assert!(parse_schema(&value).is_err());
    }
}
