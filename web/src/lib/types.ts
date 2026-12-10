export interface ServerMeta {
  app_url: string;
  cap_server_enabled: boolean;
  webhook_allowed_hosts: string[];
}

export interface AuthSession {
  authenticated: true;
  admin: {
    id: string;
    email: string;
  };
  csrf: string;
  active_sessions: number;
  server: ServerMeta;
}

export interface Pagination {
  page: number;
  total_pages: number;
  total_count: number;
  page_size: number;
}

export interface FormSummary {
  id: string;
  name: string;
  slug: string;
  description: string;
  is_active: boolean;
  group_id?: string | null;
  archived_at?: string | null;
  challenge_provider: string;
  webhook_count: number;
  created_at: string;
  updated_at: string;
  total_count: number;
  unread_count: number;
}

export interface DerivedField {
  from: string;
  digest?: 'none' | 'md5' | 'sha256' | string;
  encoding?: 'none' | 'hex' | 'base32' | 'base64' | string;
  normalize?: '' | 'none' | 'email' | string;
}

export interface FieldItem {
  name: string;
  label: string;
  type: 'text' | 'email' | 'textarea' | 'html' | 'url' | 'select' | 'checkbox';
  required: boolean;
  max_length: number;
  options: string[];
  admin_only: boolean;
  /** Include this field in anonymous public results (ignored when admin_only). */
  public: boolean;
  /** Read-only server-computed field (derived from another field). */
  derived?: DerivedField;
  /** Optional named HTML sanitize profile for html/rich-text fields. */
  sanitize_profile?: string;
}

export interface StatusDefinition {
  key: string;
  label: string;
  public_read: boolean;
  author_read: boolean;
  admin_read: boolean;
  webhook_read: boolean;
  builtin?: boolean;
}

export interface FormSettingsDto {
  challenge_provider: string;
  honeypot: string;
  success_redirect_url: string;
  statuses: StatusDefinition[];
  public_results: boolean;
  pre_hook_fail_open?: boolean;
  admin_only_policy?: 'strip' | 'reject' | string;
  sanitize_profiles?: Record<string, unknown>;
}

export interface FormDetail {
  id: string;
  name: string;
  slug: string;
  description: string;
  is_active: boolean;
  group_id: string | null;
  form_key: string | null;
  template_version: number | null;
  archived_at: string | null;
  submission_count: number;
  pending_count: number;
  last_submission_at: string | null;
  created_at: string;
  updated_at: string;
  fields: FieldItem[];
  settings: FormSettingsDto;
}

export interface FormSnippets {
  meta_url: string;
  submit_url: string;
  results_url?: string;
  html: string;
  fetch: string;
}

export interface FormDetailResponse {
  statuses: StatusDefinition[];
  form: FormDetail;
  snippets: FormSnippets;
}

export interface SubmissionListItem {
  id: string;
  status: string;
  status_label?: string;
  version: number;
  deleted_at: string | null;
  ip: string | null;
  created_at: string;
  summary: string;
}

export interface SubmissionsListResponse {
  form: {
    id: string;
    name: string;
    slug: string;
    is_active: boolean;
  };
  submissions: SubmissionListItem[];
  statuses: StatusDefinition[];
  deleted_only: boolean;
  deleted_count: number;
  pagination: Pagination;
}

export interface PayloadRow {
  name: string;
  label: string;
  kind: string;
  admin_only?: boolean;
  value: string;
}

export interface SubmissionDeliveryItem {
  id: string;
  event_id: string;
  endpoint_id: string;
  endpoint_name: string;
  status: string;
  attempts: number;
  response_status: number | null;
  last_error: string | null;
  execution_log: unknown;
  created_at: string;
  updated_at: string;
  next_attempt_at: string;
  can_retry: boolean;
}

export interface AdminFieldItem {
  name: string;
  label: string;
  kind: string;
  required: boolean;
  max_length: number;
  options: string[];
  value: unknown;
}

export interface SubmissionDetailResponse {
  submission: {
    id: string;
    form_id: string;
    status: string;
    status_label?: string;
    version: number;
    deleted_at: string | null;
    ip: string | null;
    user_agent: string | null;
    notes: string;
    payload: Record<string, unknown>;
    created_at: string;
    updated_at: string;
  };
  form: {
    id: string;
    name: string;
    slug: string;
  };
  payload_rows: PayloadRow[];
  webhook_deliveries: SubmissionDeliveryItem[];
  statuses: StatusDefinition[];
  admin_fields: AdminFieldItem[];
}

export interface OutboxRow {
  id: string;
  submission_id: string;
  status: string;
  status_label?: string;
  attempts: number;
  recipients: string;
  last_error: string | null;
  created_at: string;
  can_retry: boolean;
}

export interface AuditLogRow {
  id: string;
  created_at: string;
  action: string;
  target_type: string;
  target_id: string | null;
  target_url: string | null;
  admin_display: string;
  detail: string | null;
}

export interface LookupMatch {
  id: string;
  status: string;
  status_label?: string;
  deleted_at: string | null;
  created_at: string;
}

export interface ApiTokenRecord {
  id: string;
  name: string;
  scopes: string[];
  created_at: string;
  expires_at: string | null;
  last_used_at: string | null;
  revoked: boolean;
  expired?: boolean;
}

export interface ApiTokensResponse {
  tokens: ApiTokenRecord[];
  available_scopes: string[];
}

export interface LoginConfigResponse {
  cap_enabled: boolean;
  sitekey: string;
  cap_endpoint: string;
  cap_configured: boolean;
  cap_config_error: string | null;
}

export interface SecuritySettingsResponse {
  admin_login_cap_enabled: boolean;
  stored_enabled: boolean;
  env_override: 'forced_disabled' | 'env_default_enabled' | 'none' | string;
  cap_configured: boolean;
  cap_config_error: string | null;
  sitekey: string;
  cap_endpoint: string;
}

export interface SubmissionTokenRecord {
  id: string;
  name: string;
  form_id: string | null;
  group_id: string | null;
  scopes: string[];
  created_at: string;
  expires_at: string;
  last_used_at: string | null;
  revoked: boolean;
  expired: boolean;
}

export interface SubmissionTokensResponse {
  tokens: SubmissionTokenRecord[];
  available_scopes: string[];
  min_ttl_seconds: number;
  max_ttl_seconds: number;
  default_ttl_seconds: number;
}

export interface PasswordChangeResponse {
  ok: true;
  csrf: string;
  active_sessions: number;
}

/* ---------------- Webhooks ---------------- */

export interface WebhookActionDto {
  id?: string;
  position?: number;
  action_type: string;
  config: Record<string, unknown>;
  enabled: boolean;
}

export interface WebhookEndpointDto {
  id: string;
  name: string;
  form_id: string | null;
  group_id: string | null;
  phase: 'event' | 'before_submission_create' | string;
  position: number;
  event_types: string[];
  filters: Record<string, unknown>;
  secret_mode: string;
  has_secret: boolean;
  secret_rotated_at: string | null;
  permissions: string[];
  enabled: boolean;
  circuit_broken_at: string | null;
  max_attempts: number;
  backoff_secs: number;
  timeout_ms: number;
  allow_self_events: boolean;
  created_at: string;
  updated_at: string;
  actions: WebhookActionDto[];
}

export interface WebhooksListResponse {
  webhooks: WebhookEndpointDto[];
  available_phases?: string[];
  available_events: string[];
  available_actions: string[];
  pre_hook_actions?: string[];
  available_permissions: string[];
}

export interface PreHookRunRow {
  id: string;
  form_id: string;
  form_name: string;
  form_slug: string;
  submission_draft_hash: string;
  hook_id: string;
  hook_name: string;
  position: number;
  status: string;
  error: string | null;
  duration_ms: number;
  created_at: string;
}

export interface PreHookRunsResponse {
  runs: PreHookRunRow[];
  pagination: Pagination;
}

export interface WebhookTemplateDto {
  id: string;
  key: string;
  name: string;
  description: string;
  category: string;
  definition: {
    event_types?: string[];
    filters?: Record<string, unknown>;
    permissions?: string[];
    actions?: WebhookActionDto[];
  };
  builtin: boolean;
}

export interface WebhookDeliveryRow {
  id: string;
  event_id: string;
  endpoint_id: string;
  endpoint_name: string;
  form_id: string;
  form_name: string;
  form_slug: string;
  submission_id: string;
  idempotency_key: string;
  status: string;
  attempts: number;
  response_status: number | null;
  last_error: string | null;
  execution_log: unknown;
  next_attempt_at: string;
  created_at: string;
  updated_at: string;
  can_retry: boolean;
}

export interface WebhookDeliveriesResponse {
  deliveries: WebhookDeliveryRow[];
  status_filter: string;
  pagination: Pagination;
}

/* ---------------- Form Groups ---------------- */

export interface TemplateField {
  name: string;
  label?: string;
  type?: string;
  required?: boolean;
  max_length?: number;
  public?: boolean;
  sync?: 'follow' | 'seedonce';
  derived?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface GroupTemplateSettings {
  statuses?: StatusDefinition[];
  public_results?: boolean;
  [key: string]: unknown;
}

export interface GroupTemplate {
  fields?: TemplateField[];
  settings?: GroupTemplateSettings;
  [key: string]: unknown;
}

export interface FormGroup {
  id: string;
  slug: string;
  name: string;
  template: GroupTemplate;
  template_version: number;
  form_count: number;
  created_at: string;
  updated_at: string;
}

export interface FormGroupListResponse {
  groups: FormGroup[];
  pagination: Pagination;
}

export interface FormGroupResponse {
  group: FormGroup;
}

export interface GroupForm {
  id: string;
  form_key: string | null;
  slug: string;
  name: string;
  description: string;
  is_active: boolean;
  group_id: string;
  template_version: number | null;
  archived_at: string | null;
  submission_count: number;
  pending_count: number;
  last_submission_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface GroupFormListResponse {
  forms: GroupForm[];
  pagination: Pagination | null;
  next_cursor?: string | null;
}

export interface GroupSubmission {
  id: string;
  form_id: string;
  form_key: string | null;
  form_slug: string | null;
  form_name: string | null;
  status: string;
  status_label: string;
  ip: string | null;
  summary: string;
  created_at: string;
}

export interface GroupSubmissionListResponse {
  group: {
    id: string;
    slug: string;
    name: string;
  };
  submissions: GroupSubmission[];
  pagination: Pagination | null;
  next_cursor?: string | null;
}

export interface TemplateSyncChange {
  field: string;
  from: string;
  to: string;
}

export interface TemplateDiff {
  fields_added: string[];
  fields_removed: string[];
  fields_changed: string[];
  sync_changed: TemplateSyncChange[];
  settings_changed: boolean;
}

export interface CreateFormGroupResponse {
  ok: true;
  group: FormGroup;
}

export interface UpdateFormGroupResponse {
  ok: true;
  group: FormGroup;
}

export interface TemplateDryRunResponse {
  ok: true;
  dry_run: true;
  diff: TemplateDiff;
  form_count: number;
}

export interface TemplateApplyResult {
  version: number;
  forms_updated: number;
  diff: TemplateDiff;
  template: GroupTemplate;
}

export interface TemplateApplyJob {
  id: string;
  group_id: string;
  from_version: number;
  target_version: number;
  status: 'pending' | 'running' | 'completed' | 'failed';
  forms_total: number;
  forms_done: number;
  attempts: number;
  next_attempt_at: string | null;
  error: string | null;
  created_at: string;
  updated_at: string;
  started_at: string | null;
  finished_at: string | null;
}

export interface TemplateApplyResponse {
  ok: true;
  mode: 'sync' | 'async';
  result?: TemplateApplyResult;
  job?: TemplateApplyJob;
}

export interface TemplateApplyJobResponse {
  ok: true;
  job: TemplateApplyJob;
}

export interface TemplateApplyJobListResponse {
  jobs: TemplateApplyJob[];
  pagination: Pagination;
}
export interface CreateGroupFormResponse {
  ok: true;
  created: boolean;
  form: GroupForm;
}

export interface GroupFormRef {
  form_key: string | null;
  slug: string;
  id: string;
}

export interface GroupFormBatchError {
  form_key: string;
  error: string;
}

export interface GroupFormBatchResponse {
  ok: true;
  created: GroupFormRef[];
  existing: GroupFormRef[];
  errors: GroupFormBatchError[];
}

export interface FormsIndexSummary {
  total_forms: number;
  total_submissions: number;
  total_unread: number;
  total_webhooks: number;
}

export interface FormsIndexResponse {
  forms: FormSummary[];
  pagination: Pagination;
  summary: FormsIndexSummary;
}
