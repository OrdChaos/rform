import type { Pagination as PaginationMeta } from '../lib/types';

interface Props {
  pagination: PaginationMeta;
  onPageChange: (nextPage: number) => void;
}

export function Pagination({ pagination, onPageChange }: Props) {
  if (pagination.total_count === 0) return null;

  return (
    <div className="pagination">
      <span>
        共 {pagination.total_count} 条 · 第 {pagination.page} / {pagination.total_pages} 页
      </span>
      <div className="pagination-btns">
        <button
          type="button"
          className="btn btn-sm"
          disabled={pagination.page <= 1}
          onClick={() => onPageChange(pagination.page - 1)}
        >
          上一页
        </button>
        <button
          type="button"
          className="btn btn-sm"
          disabled={pagination.page >= pagination.total_pages}
          onClick={() => onPageChange(pagination.page + 1)}
        >
          下一页
        </button>
      </div>
    </div>
  );
}
