/// <reference types="vite/client" />

import type { DetailedHTMLProps, HTMLAttributes } from 'react';

declare global {
  interface Window {
    CAP_CUSTOM_WASM_URL?: string;
    CAP_CUSTOM_HASHWX_URL?: string;
    CAP_SCRIPT_NONCE?: string;
    CAP_CSS_NONCE?: string;
  }

  namespace JSX {
    interface IntrinsicElements {
      'cap-widget': DetailedHTMLProps<HTMLAttributes<HTMLElement>, HTMLElement> & {
        'data-cap-api-endpoint'?: string;
        'data-cap-hidden-field-name'?: string;
        'data-cap-i18n-initial-state'?: string;
        'data-cap-i18n-verifying-label'?: string;
        'data-cap-i18n-solved-label'?: string;
        'data-cap-i18n-error-label'?: string;
      };
    }
  }
}
