// Browser adapter for Iris Web Share.
// In Electron, preload.cjs injects `window.iris`; in a browser served by irisd,
// this module mounts an identical `window.iris` backed by `/ws` and `/api/auth/*`.

export const isWebMode = () => typeof window !== 'undefined' && Boolean(window.__irisWeb);

/** Copies text to the clipboard, falling back to execCommand for plain-HTTP LAN origins. */
export async function copyText(text) {
  const value = String(text ?? '');
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(value);
      return true;
    }
  } catch { /* fall through to textarea fallback */ }
  try {
    const area = document.createElement('textarea');
    area.value = value;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.top = '-9999px';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(area);
    return ok;
  } catch {
    return false;
  }
}

function downloadBase64(name, base64) {
  const binary = atob(base64 || '');
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  const blob = new Blob([bytes]);
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = name || 'download';
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
  return name;
}

if (typeof window !== 'undefined' && !window.iris) {
  window.__irisWeb = true;
  document.documentElement.dataset.web = 'true';
  // Never leave a pasted invite `#token=...` sitting in the URL bar when already authenticated.
  if (/(?:^#|&)token=/i.test(location.hash)) {
    try { history.replaceState(null, '', location.pathname + location.search); } catch { /* ignore */ }
  }

  const listeners = new Set();
  const pending = new Map();
  const queued = [];
  let nextId = 1;
  let socket = null;
  let everConnected = false;
  let retryDelay = 600;
  let retryTimer = null;
  let authCache = null;

  const emit = (channel, payload) => {
    for (const listener of listeners) listener({ channel, payload });
  };

  async function fetchAuth() {
    if (authCache) return authCache;
    try {
      const response = await fetch('/api/auth/status', { cache: 'no-store' });
      const data = await response.json().catch(() => ({}));
      if (!data.authenticated) {
        location.reload();
        return { host_label: '', visitor: null };
      }
      authCache = data;
      return data;
    } catch {
      return { host_label: '', visitor: null };
    }
  }

  function flushQueue() {
    while (queued.length && socket && socket.readyState === WebSocket.OPEN) {
      socket.send(queued.shift());
    }
  }

  function rejectAll(reason) {
    for (const [, entry] of pending) entry.reject(new Error(reason));
    pending.clear();
  }

  function connect() {
    clearTimeout(retryTimer);
    const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const ws = new WebSocket(`${scheme}//${location.host}/ws`);
    socket = ws;

    ws.addEventListener('open', () => {
      const wasReconnect = everConnected;
      everConnected = true;
      retryDelay = 600;
      flushQueue();
      if (wasReconnect) emit('connection', { connected: true });
    });

    ws.addEventListener('message', event => {
      let message;
      try { message = JSON.parse(event.data); } catch { return; }
      if (message.id != null) {
        const entry = pending.get(message.id);
        if (!entry) return;
        pending.delete(message.id);
        if (message.error) entry.reject(new Error(message.error.message || 'Request failed'));
        else entry.resolve(message.result);
      } else if (message.event) {
        emit('daemon', message);
      }
    });

    ws.addEventListener('close', event => {
      if (socket === ws) socket = null;
      // 1008 Policy Violation: visitor was revoked or sharing stopped.
      if (event.code === 1008) {
        rejectAll('Session revoked');
        location.reload();
        return;
      }
      rejectAll('Disconnected from host');
      if (everConnected) emit('connection', { connected: false, message: 'Reconnecting…' });
      retryTimer = setTimeout(connect, retryDelay);
      retryDelay = Math.min(retryDelay * 1.6, 5000);
    });

    ws.addEventListener('error', () => {
      // Close event handles cleanup and reconnect.
    });
  }

  connect();

  async function invokeShell(method, params = {}) {
    switch (method) {
      case 'shell.info': {
        const auth = await fetchAuth();
        return {
          version: 'web',
          fullscreen: true,
          web: true,
          hostLabel: auth.host_label || location.hostname,
          visitor: auth.visitor || null,
        };
      }
      case 'shell.appearance':
        return null;
      case 'shell.openExternal':
        if (params?.url && /^(https?|mailto):/i.test(params.url)) {
          window.open(params.url, '_blank', 'noopener,noreferrer');
        }
        return null;
      case 'shell.saveFile':
        return downloadBase64(params?.name, params?.data);
      case 'shell.copy':
        return copyText(params?.text ?? '');
      case 'shell.logout':
        await fetch('/api/auth/logout', {
          method: 'POST',
          headers: { 'x-iris-web': '1' },
        }).catch(() => {});
        location.reload();
        return null;
      case 'shell.pickFolder':
      case 'shell.pickFiles':
      case 'shell.showInFolder':
      case 'shell.installUpdate':
        return null;
      default:
        return null;
    }
  }

  function invokeDaemon(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      const payload = JSON.stringify({ id, method, params });
      pending.set(id, { resolve, reject });
      if (socket && socket.readyState === WebSocket.OPEN) {
        socket.send(payload);
      } else {
        queued.push(payload);
        if (!socket) connect();
      }
    });
  }

  window.iris = {
    invoke: (method, params) => method.startsWith('shell.') ? invokeShell(method, params) : invokeDaemon(method, params),
    pathForFile: () => '',
    subscribe(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
