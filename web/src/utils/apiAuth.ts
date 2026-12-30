const STORAGE_KEY = 'yuncai_intel_gateway_token';

export const AUTH_REQUIRED_EVENT = 'yuncai:auth-required';

export function getGatewayToken(): string {
  try {
    return window.localStorage.getItem(STORAGE_KEY)?.trim() ?? '';
  } catch {
    return '';
  }
}

export function setGatewayToken(token: string): void {
  try {
    const clean = token.trim();
    if (clean) {
      window.localStorage.setItem(STORAGE_KEY, clean);
    } else {
      window.localStorage.removeItem(STORAGE_KEY);
    }
  } catch {
    /* ignore storage failures */
  }
}

/** Appends `?token=...` for browser-native WS / SSE / img URLs when a gateway token is configured. */
export function withQueryToken(url: string): string {
  const token = getGatewayToken();
  if (!token) return url;
  const sep = url.includes('?') ? '&' : '?';
  return `${url}${sep}token=${encodeURIComponent(token)}`;
}

let installed = false;

/** Transparently attaches `Authorization: Bearer <token>` on same-origin `/api/*` and `/mcp` calls
 *  and dispatches `yuncai:auth-required` whenever the server responds with HTTP 401. */
export function installAuthFetchInterceptor(): void {
  if (installed || typeof window === 'undefined') return;
  installed = true;
  const origFetch = window.fetch.bind(window);
  window.fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const urlStr = typeof input === 'string' ? input : input instanceof URL ? input.pathname : input.url;
    const isProtected = urlStr.startsWith('/api/') || urlStr === '/mcp';
    const token = getGatewayToken();
    let nextInit = init;
    if (isProtected && token) {
      const headers = new Headers(init?.headers ?? (input instanceof Request ? input.headers : undefined));
      if (!headers.has('Authorization')) {
        headers.set('Authorization', `Bearer ${token}`);
      }
      nextInit = { ...init, headers };
    }
    const resp = await origFetch(input, nextInit);
    if (isProtected && resp.status === 401 && !urlStr.startsWith('/api/v1/health')) {
      window.dispatchEvent(new CustomEvent(AUTH_REQUIRED_EVENT));
    }
    return resp;
  };
}
