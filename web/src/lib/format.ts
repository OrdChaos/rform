export function formatTime(iso: string | null | undefined): string {
  if (!iso) return '—';
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export const SUBMISSION_STATUS_OPTIONS = [
  { value: 'new', label: '未读' },
  { value: 'read', label: '已读' },
  { value: 'handled', label: '已处理' },
  { value: 'archived', label: '已归档' },
] as const;

export const DELIVERY_STATUS_OPTIONS = [
  { value: 'pending', label: '待投递' },
  { value: 'running', label: '执行中' },
  { value: 'succeeded', label: '已成功' },
  { value: 'failed', label: '失败' },
  { value: 'skipped', label: '已跳过' },
  { value: 'circuit_open', label: '已熔断' },
] as const;

export function statusLabel(status: string): string {
  switch (status) {
    case 'new':
      return '未读';
    case 'read':
      return '已读';
    case 'handled':
      return '已处理';
    case 'archived':
      return '已归档';
    default:
      return status || '未知';
  }
}

export function statusBadgeClass(status: string): string {
  switch (status) {
    case 'new':
      return 'badge badge-accent';
    case 'handled':
    case 'approved':
      return 'badge badge-success';
    case 'rejected':
    case 'spam':
      return 'badge badge-danger';
    case 'archived':
      return 'badge badge-warn';
    default:
      return 'badge';
  }
}

export function deliveryStatusLabel(status: string): string {
  switch (status) {
    case 'pending':
      return '待投递';
    case 'running':
      return '执行中';
    case 'succeeded':
      return '已成功';
    case 'failed':
      return '失败';
    case 'skipped':
      return '已跳过';
    case 'circuit_open':
      return '已熔断';
    default:
      return status || '未知';
  }
}

export function deliveryStatusBadgeClass(status: string): string {
  switch (status) {
    case 'succeeded':
      return 'badge badge-success';
    case 'running':
      return 'badge badge-accent';
    case 'failed':
    case 'circuit_open':
      return 'badge badge-danger';
    case 'pending':
      return 'badge badge-warn';
    default:
      return 'badge';
  }
}

export function outboxStatusLabel(status: string): string {
  switch (status) {
    case 'pending':
      return '待发送';
    case 'sending':
      return '发送中';
    case 'sent':
      return '已发送';
    case 'failed':
      return '失败';
    default:
      return status || '未知';
  }
}

export function outboxBadgeClass(status: string): string {
  switch (status) {
    case 'sent':
      return 'badge badge-success';
    case 'sending':
      return 'badge badge-accent';
    case 'failed':
      return 'badge badge-danger';
    case 'pending':
      return 'badge badge-warn';
    default:
      return 'badge';
  }
}

export async function copyToClipboard(text: string): Promise<boolean> {
  if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to the legacy path.
    }
  }
  return legacyCopy(text);
}

function legacyCopy(text: string): boolean {
  if (typeof document === 'undefined') return false;
  const textarea = document.createElement('textarea');
  textarea.value = text;
  textarea.setAttribute('readonly', '');
  textarea.setAttribute('aria-hidden', 'true');
  textarea.style.position = 'fixed';
  textarea.style.top = '0';
  textarea.style.left = '0';
  textarea.style.width = '1px';
  textarea.style.height = '1px';
  textarea.style.padding = '0';
  textarea.style.border = 'none';
  textarea.style.opacity = '0';
  const selection = document.getSelection();
  const previousRange = selection && selection.rangeCount > 0 ? selection.getRangeAt(0) : null;
  document.body.appendChild(textarea);
  try {
    textarea.focus();
    textarea.select();
    textarea.setSelectionRange(0, textarea.value.length);
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    document.body.removeChild(textarea);
    if (previousRange && selection) {
      selection.removeAllRanges();
      selection.addRange(previousRange);
    }
  }
}

export function parsePageParam(raw: string | null | undefined): number {
  const parsed = Math.trunc(Number(raw ?? '1'));
  if (!Number.isFinite(parsed) || parsed < 1) return 1;
  return parsed;
}

export function clampPage(page: number, totalPages: number): number {
  const max = Math.max(1, Math.trunc(totalPages) || 1);
  return Math.min(Math.max(1, Math.trunc(page) || 1), max);
}

export function safeAdminRedirect(value: unknown): string {
  if (typeof value !== 'string') return '/admin/forms';
  if (!value.startsWith('/admin/')) return '/admin/forms';
  if (value.startsWith('//') || value.startsWith('/\\')) return '/admin/forms';
  if (value === '/admin/login' || value.startsWith('/admin/login?')) return '/admin/forms';
  return value;
}

export function downloadBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = filename;
  anchor.rel = 'noopener';
  anchor.style.display = 'none';
  document.body.appendChild(anchor);
  try {
    anchor.click();
  } finally {
    document.body.removeChild(anchor);
    window.setTimeout(() => URL.revokeObjectURL(url), 0);
  }
}

export function safeFilenamePart(value: string, fallback: string): string {
  const cleaned = value.replace(/[^A-Za-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '');
  return cleaned || fallback;
}
