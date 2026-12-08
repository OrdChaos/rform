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
}

export interface HookConfig {
  id: string;
  type: 'llm' | 'http';
  enabled: boolean;
  on_error: 'needs_review' | 'approve' | 'reject';
  timeout_secs: number;
  config: Record<string, unknown>;
}

export interface FormSettingsDto {
  challenge_provider: string;
  notify_emails: string;
  honeypot: string;
  success_redirect_url: string;
  hooks: HookConfig[];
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
  html: string;
  fetch: string;
}

export interface FormDetailResponse {
  form: FormDetail;
  snippets: FormSnippets;
}

export interface SubmissionListItem {
  id: string;
  status: string;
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
  pagination: Pagination;
}

export interface PayloadRow {
  name: string;
  label: string;
  kind: string;
  value: string;
}

export interface HookJobDetail {
  id: string;
  hook_id: string;
  hook_type: string;
  status: string;
  attempts: number;
  last_error: string | null;
  reason: string;
  labels: string;
  created_at: string;
  updated_at: string;
  next_attempt_at: string;
}

export interface SubmissionDetailResponse {
  submission: {
    id: string;
    form_id: string;
    status: string;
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
  hook_status: string;
  created_at: string;
}
