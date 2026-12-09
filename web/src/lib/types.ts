export interface ServerMeta {
  app_url: string;
  cap_server_enabled: boolean;
  hook_allowed_hosts: string[];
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
  challenge_provider: string;
  enabled_hooks_count: number;
  created_at: string;
  updated_at: string;
  total_count: number;
  unread_count: number;
  review_count: number;
}

export interface FieldItem {
  name: string;
  label: string;
  type: 'text' | 'email' | 'textarea' | 'url' | 'select' | 'checkbox';
  required: boolean;
  max_length: number;
  options: string[];
  admin_only: boolean;
  /** Include this field in anonymous public results (ignored when admin_only). */
  public: boolean;
}

export interface HookConfig {
  id: string;
  type: 'openai_compatible' | 'http_json';
  enabled: boolean;
  required: boolean;
  timeout_ms: number;
  max_attempts: number;
  config: Record<string, unknown>;
}

export interface StatusDefinition {
  key: string;
  label: string;
  public: boolean;
  builtin?: boolean;
}

export interface FormSettingsDto {
  challenge_provider: string;
  notify_emails: string;
  honeypot: string;
  success_redirect_url: string;
  hooks: HookConfig[];
  statuses: StatusDefinition[];
  public_results: boolean;
  hook_on_approve_status: string;
  hook_on_reject_status: string;
}

export interface FormDetail {
  id: string;
  name: string;
  slug: string;
  description: string;
  is_active: boolean;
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
  hook_status: string;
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
  pagination: Pagination;
}

export interface PayloadRow {
  name: string;
  label: string;
  kind: string;
  admin_only?: boolean;
  value: string;
}

export interface HookJobDetail {
  id: string;
  hook_id: string;
  hook_type: string;
  status: string;
  status_label?: string;
  attempts: number;
  last_error: string | null;
  reason: string;
  labels: string;
  created_at: string;
  updated_at: string;
  next_attempt_at: string;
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
    hook_status: string;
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
  hook_jobs: HookJobDetail[];
  has_enabled_hooks: boolean;
  statuses: StatusDefinition[];
  admin_fields: AdminFieldItem[];
}

export interface HookQueueRow {
  id: string;
  form_id: string;
  form_name: string;
  form_slug: string;
  submission_id: string;
  hook_id: string;
  hook_type: string;
  status: string;
  status_label?: string;
  attempts: number;
  last_error: string | null;
  reason: string;
  next_attempt_at: string;
  updated_at: string;
  can_retry: boolean;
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
  hook_status: string;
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

export interface PasswordChangeResponse {
  ok: true;
  csrf: string;
  active_sessions: number;
}
