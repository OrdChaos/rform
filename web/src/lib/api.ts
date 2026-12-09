export class ApiError extends Error {
  status: number;

  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

let csrfToken = '';
let onUnauthorized: (() => void) | null = null;

export function setCsrfToken(token: string) {
  csrfToken = token;
}

export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn;
}

// Lightweight in-memory SWR cache for instant route switching. Entries are only
// served while fresh (TTL) and the cache is capped so long sessions cannot grow
// without bound (LRU: `getCached` re-inserts touched entries).
const CACHE_TTL_MS = 30_000;
const CACHE_MAX_ENTRIES = 50;

const cache = new Map<string, { data: unknown; ts: number }>();

export function getCached<T>(key: string): T | undefined {
  const entry = cache.get(key);
  if (!entry) return undefined;
  if (Date.now() - entry.ts > CACHE_TTL_MS) {
    cache.delete(key);
    return undefined;
  }
  // Touch the entry so the eviction below behaves like an LRU.
  cache.delete(key);
  cache.set(key, entry);
  return entry.data as T;
}

export function setCached<T>(key: string, data: T): void {
  cache.delete(key);
  cache.set(key, { data, ts: Date.now() });
  while (cache.size > CACHE_MAX_ENTRIES) {
    const oldest = cache.keys().next();
    if (oldest.done) break;
    cache.delete(oldest.value);
  }
}

export function invalidateCache(prefix?: string): void {
  if (!prefix) {
    cache.clear();
    return;
  }
  for (const key of cache.keys()) {
    if (key.startsWith(prefix)) {
      cache.delete(key);
    }
  }
}

export interface FetchOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  body?: unknown;
  skipAuthRedirect?: boolean;
  /** Caller-owned cancellation signal, merged with the default timeout. */
  signal?: AbortSignal;
  /** Resolve with the raw `Response` instead of parsed JSON (e.g. file downloads). */
  raw?: boolean;
}

const DEFAULT_TIMEOUT_MS = 15_000;

function requestSignal(caller?: AbortSignal): AbortSignal {
  const timeout = AbortSignal.timeout(DEFAULT_TIMEOUT_MS);
  if (!caller) return timeout;
  // AbortSignal.any is not available in every supported browser; fall back to
  // the caller signal so explicit cancellation still works.
  if (typeof AbortSignal.any === 'function') {
    return AbortSignal.any([caller, timeout]);
  }
  return caller;
}

async function readError(res: Response, opts: FetchOptions): Promise<never> {
  if (res.status === 401 && !opts.skipAuthRedirect && onUnauthorized) {
    invalidateCache();
    onUnauthorized();
  }
  let message = `请求失败 (${res.status})`;
  try {
    const text = await res.text();
    if (text) {
      const parsed: unknown = JSON.parse(text);
      if (
        parsed &&
        typeof parsed === 'object' &&
        'error' in parsed &&
        typeof (parsed as { error: unknown }).error === 'string'
      ) {
        message = (parsed as { error: string }).error;
      }
    }
  } catch {
    // Non-JSON error body; keep the generic message.
  }
  throw new ApiError(res.status, message);
}

export async function apiFetch(path: string, opts: FetchOptions & { raw: true }): Promise<Response>;
export async function apiFetch<T = unknown>(path: string, opts?: FetchOptions): Promise<T>;
export async function apiFetch<T = unknown>(
  path: string,
  opts: FetchOptions = {}
): Promise<T | Response> {
  const method = opts.method ?? 'GET';
  const headers: Record<string, string> = {
    Accept: 'application/json',
  };
  if (opts.body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  if (method !== 'GET' && csrfToken) {
    headers['X-CSRF-Token'] = csrfToken;
  }

  let res: Response;
  try {
    res = await fetch(path, {
      method,
      credentials: 'same-origin',
      headers,
      body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
      signal: requestSignal(opts.signal),
    });
  } catch (err) {
    if (err instanceof DOMException && err.name === 'TimeoutError') {
      throw new ApiError(0, '请求超时，请稍后重试');
    }
    if (err instanceof DOMException && err.name === 'AbortError') {
      throw new ApiError(0, '请求已取消');
    }
    throw new ApiError(0, '网络错误，请检查网络连接后重试');
  }

  if (!res.ok) {
    return readError(res, opts);
  }

  if (opts.raw) {
    return res;
  }

  const text = await res.text();
  let parsed: unknown = null;
  if (text) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
  }

  return parsed as T;
}
