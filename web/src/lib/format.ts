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

export const HOOK_STATUS_OPTIONS = [
  { value: 'needs_review', label: '待人工' },
  { value: 'error', label: '审核异常' },
  { value: 'pending', label: '审核中' },
  { value: 'approved', label: '已通过' },
  { value: 'rejected', label: '已拒绝' },
  { value: 'skipped', label: '人工跳过' },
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
      return 'badge badge-success';
    default:
      return 'badge';
  }
}

export function hookStatusLabel(status: string): string {
  switch (status) {
    case 'none':
      return '未配置';
    case 'pending':
      return '审核中';
    case 'approved':
      return '已通过';
    case 'rejected':
      return '已拒绝';
    case 'needs_review':
      return '待人工';
    case 'error':
      return '审核异常';
    case 'skipped':
      return '人工跳过';
    default:
      return status || '未知';
  }
}

export function hookStatusBadgeClass(status: string): string {
  switch (status) {
    case 'approved':
      return 'badge badge-success';
    case 'rejected':
    case 'error':
      return 'badge badge-danger';
    case 'needs_review':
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
    case 'failed':
      return 'badge badge-danger';
    case 'pending':
      return 'badge badge-warn';
    default:
      return 'badge';
  }
}

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
