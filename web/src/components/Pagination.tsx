import { clampPage } from '../lib/format';
import type { Pagination as PaginationMeta } from '../lib/types';

interface Props {
  pagination: PaginationMeta;
  onPageChange: (nextPage: number) => void;
}

export function Pagination({ pagination, onPageChange }: Props) {
  if (pagination.total_count === 0) return null;

  const totalPages = Math.max(1, Math.trunc(pagination.total_pages) || 1);
  const current = clampPage(pagination.page, totalPages);

  return (
    <div className="pagination">
      <span>
        共 {pagination.total_count} 条 · 第 {current} / {totalPages} 页
      </span>
      <div className="pagination-btns">
        <button
          type="button"
          className="btn btn-sm"
          disabled={current <= 1}
          onClick={() => onPageChange(clampPage(current - 1, totalPages))}
        >
          上一页
        </button>
        <button
          type="button"
          className="btn btn-sm"
          disabled={current >= totalPages}
          onClick={() => onPageChange(clampPage(current + 1, totalPages))}
        >
          下一页
        </button>
      </div>
    </div>
  );
}

interface FallbackProps {
  page: number;
  onPageChange: (nextPage: number) => void;
}

/**
 * Pager shown when the current page failed to load, so an out-of-range
 * `?page=` value can always be escaped without editing the URL by hand.
 */
export function PaginationFallback({ page, onPageChange }: FallbackProps) {
  const current = Math.max(1, Math.trunc(page) || 1);

  return (
    <div className="pagination">
      <span>第 {current} 页加载失败</span>
      <div className="pagination-btns">
        <button
          type="button"
          className="btn btn-sm"
          disabled={current <= 1}
          onClick={() => onPageChange(Math.max(1, current - 1))}
        >
          上一页
        </button>
        <button type="button" className="btn btn-sm" onClick={() => onPageChange(1)}>
          回到第 1 页
        </button>
      </div>
    </div>
  );
}
