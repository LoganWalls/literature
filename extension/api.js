// Talking to `stacks serve`. Shared by the background worker and the popup.

export const DEFAULT_SERVER = 'http://127.0.0.1:7878';

/** `text` as a server address (`http://host:port`), or null if it is not one. */
export function serverAddress(text) {
  try {
    const u = new URL(text);
    return /^https?:$/.test(u.protocol) && !u.username && !u.password ? u.origin : null;
  } catch {
    return null;
  }
}

export async function serverUrl() {
  const { server } = await chrome.storage.local.get('server');
  return serverAddress(server || '') || DEFAULT_SERVER;
}

/** GET `path`, or POST `body` as JSON. Errors carry `kind: 'offline'` or the HTTP `status`. */
export async function api(path, body) {
  const base = await serverUrl();
  let res;
  try {
    res = await fetch(base + path, body === undefined ? {} : {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
  } catch {
    throw Object.assign(new Error(`Stacks is not running at ${base}.`), { kind: 'offline' });
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw Object.assign(new Error(data.error?.message || `Request failed (${res.status})`), { status: res.status });
  }
  return data;
}

export function base64(buffer) {
  const bytes = new Uint8Array(buffer);
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
  }
  return btoa(binary);
}
