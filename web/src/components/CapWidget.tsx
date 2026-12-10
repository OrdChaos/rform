import { createElement, useEffect, useRef, useState } from 'react';
import capWasmUrl from '@cap.js/wasm/browser/cap_wasm_bg.wasm?url';
import hashwxWasmUrl from '@cap.js/wasm/browser/hashwx.wasm?url';

interface CapWidgetElement extends HTMLElement {
  reset?: () => void;
}

interface CapWidgetProps {
  apiEndpoint: string;
  resetSeq?: number;
  onVerify: (token: string) => void;
  onReset?: () => void;
  onError?: (message: string) => void;
}

let capWidgetLoadPromise: Promise<void> | null = null;

function ensureCapWidgetLoaded(): Promise<void> {
  if (typeof window === 'undefined') {
    return Promise.resolve();
  }
  if (customElements.get('cap-widget')) {
    return Promise.resolve();
  }
  if (!capWidgetLoadPromise) {
    // Pin both WASM binaries to our self-hosted Vite assets BEFORE importing
    // `@cap.js/widget`, so no request ever goes out to a third-party CDN.
    window.CAP_CUSTOM_WASM_URL = new URL(capWasmUrl, window.location.origin).toString();
    window.CAP_CUSTOM_HASHWX_URL = new URL(hashwxWasmUrl, window.location.origin).toString();
    capWidgetLoadPromise = import('@cap.js/widget').then(() => undefined);
  }
  return capWidgetLoadPromise;
}

export function CapWidget({
  apiEndpoint,
  resetSeq = 0,
  onVerify,
  onReset,
  onError,
}: CapWidgetProps) {
  const widgetRef = useRef<CapWidgetElement | null>(null);
  const [ready, setReady] = useState(() =>
    typeof customElements !== 'undefined' && Boolean(customElements.get('cap-widget'))
  );
  const [loadError, setLoadError] = useState('');

  const callbacksRef = useRef({ onVerify, onReset, onError });
  callbacksRef.current = { onVerify, onReset, onError };

  useEffect(() => {
    let active = true;
    ensureCapWidgetLoaded()
      .then(() => {
        if (active) setReady(true);
      })
      .catch((err) => {
        if (!active) return;
        const msg = err instanceof Error ? err.message : '无法加载 Cap 验证组件';
        setLoadError(msg);
        callbacksRef.current.onError?.(msg);
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    const el = widgetRef.current;
    if (!ready || !el) return;

    const handleSolve = (event: Event) => {
      const detail = (event as CustomEvent<{ token?: string }>).detail;
      const token = typeof detail?.token === 'string' ? detail.token.trim() : '';
      if (token) {
        callbacksRef.current.onVerify(token);
      }
    };

    const handleReset = () => {
      callbacksRef.current.onReset?.();
    };

    const handleError = (event: Event) => {
      const detail = (event as CustomEvent<{ message?: string; code?: string }>).detail;
      const msg = detail?.message || detail?.code || 'Cap 验证失败，请重试';
      callbacksRef.current.onError?.(msg);
    };

    el.addEventListener('solve', handleSolve);
    el.addEventListener('reset', handleReset);
    el.addEventListener('error', handleError);
    return () => {
      el.removeEventListener('solve', handleSolve);
      el.removeEventListener('reset', handleReset);
      el.removeEventListener('error', handleError);
    };
  }, [ready, apiEndpoint]);

  const initialReset = useRef(true);
  useEffect(() => {
    if (initialReset.current) {
      initialReset.current = false;
      return;
    }
    widgetRef.current?.reset?.();
  }, [resetSeq]);

  if (loadError) {
    return <div className="alert alert-danger">Cap 验证组件加载失败：{loadError}</div>;
  }

  return (
    <div className="cap-widget-wrap">
      {ready ? (
        createElement('cap-widget', {
          ref: widgetRef,
          'data-cap-api-endpoint': apiEndpoint,
          'data-cap-hidden-field-name': 'challenge_token',
          'data-cap-i18n-initial-state': '点击进行人机验证',
          'data-cap-i18n-verifying-label': '正在验证...',
          'data-cap-i18n-solved-label': '验证已通过',
          'data-cap-i18n-error-label': '验证失败，请重试',
        })
      ) : (
        <div className="cap-widget-loading">正在加载 Cap 验证组件...</div>
      )}
    </div>
  );
}
