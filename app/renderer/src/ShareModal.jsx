// Whole-host Web Share dialog (SSH remote hosts only).
import { useEffect, useMemo, useState } from 'react';
import { Icon } from './Icons.jsx';
import { Modal, Spinner } from './ui.jsx';
import { copyText } from './web-bridge.js';
import {
  hostAction,
  loadShare,
  lockShare,
  notify,
  openSession,
  openSettings,
  openShare,
  revokeVisitor,
  rotateShare,
  startShare,
  stopShare,
  useStore,
} from './store.js';

const DEFAULT_CFG = {
  mode: 'addr',
  port: '9009',
  https: false,
  url_kind: 'command',
  publish_command: '',
  unpublish_command: '',
  static_url: '',
};

function mergeConfig(cfg) {
  return {
    mode: cfg?.mode === 'url' ? 'url' : 'addr',
    port: cfg?.port ?? '9009',
    https: Boolean(cfg?.https),
    url_kind: cfg?.url_kind === 'static' ? 'static' : 'command',
    publish_command: cfg?.publish_command ?? '',
    unpublish_command: cfg?.unpublish_command ?? '',
    static_url: cfg?.static_url ?? '',
  };
}

export function ShareModal() {
  const open = useStore(s => s.shareOpen);
  const hosts = useStore(s => s.ssh.hosts);
  const activeId = useStore(s => s.activeId);
  const sessions = useStore(s => s.sessions);
  const shares = useStore(s => s.shares);

  const preferredHost = useMemo(() => {
    const activeHost = activeId?.includes('~') ? activeId.slice(0, activeId.indexOf('~')) : null;
    if (activeHost && hosts.some(h => h.name === activeHost)) return activeHost;
    return hosts.find(h => h.status === 'connected')?.name ?? hosts[0]?.name ?? null;
  }, [activeId, hosts]);

  const [selected, setSelected] = useState(null);
  const hostName = (selected && hosts.some(h => h.name === selected)) ? selected : preferredHost;
  const host = hosts.find(h => h.name === hostName) ?? null;
  const status = hostName ? shares[hostName] ?? null : null;

  const [form, setForm] = useState(DEFAULT_CFG);
  const [configOpen, setConfigOpen] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    if (!open || !hostName || host?.status !== 'connected') return;
    let alive = true;
    setLoading(true);
    setError('');
    loadShare(hostName)
      .then(data => {
        if (!alive || !data) return;
        setForm(mergeConfig(data.config));
        setConfigOpen(!data.active);
      })
      .catch(err => { if (alive) setError(err.message); })
      .finally(() => { if (alive) setLoading(false); });
    return () => { alive = false; };
  }, [open, hostName, host?.status]);

  useEffect(() => {
    if (!status?.config) return;
    setForm(prev => (busy ? prev : mergeConfig(status.config)));
  }, [hostName, status?.active]);

  if (!open) return null;

  const close = () => openShare(false);

  const sessionTitle = sid => {
    if (!sid) return '';
    return sessions.find(s => s.id === sid)?.title || 'Session';
  };

  const run = async fn => {
    setBusy(true);
    setError('');
    try {
      await fn();
    } catch (err) {
      setError(err.message);
    } finally {
      setBusy(false);
    }
  };

  const handleStart = () => run(async () => {
    const patch = {
      mode: form.mode,
      port: form.port.trim() || '9009',
      https: form.https,
      url_kind: form.url_kind,
      publish_command: form.publish_command.trim(),
      unpublish_command: form.unpublish_command.trim(),
      static_url: form.static_url.trim(),
    };
    const next = await startShare(hostName, patch);
    setForm(mergeConfig(next.config));
    setConfigOpen(false);
    notify(`Sharing ${hostName}`);
  });

  const handleStop = () => run(async () => {
    await stopShare(hostName);
    setConfigOpen(true);
    notify(`Stopped sharing ${hostName}`);
  });

  const handleLock = () => run(async () => {
    const next = await lockShare(hostName, !status.locked);
    notify(next.locked ? 'Link locked' : 'Link unlocked');
  });

  const handleRotate = () => run(async () => {
    await rotateShare(hostName);
    notify('Invite link reset');
  });

  const handleRevoke = visitor => run(async () => {
    await revokeVisitor(hostName, visitor.id);
    notify(`Revoked ${visitor.name}`);
  });

  const handleCopy = async () => {
    if (!status?.url) return;
    const ok = await copyText(status.url);
    if (ok) {
      setCopied(true);
      setTimeout(() => setCopied(false), 1600);
    }
  };

  const configForm = (
    <div className="share-form">
      <div className="share-segment" role="tablist" aria-label="Exposure mode">
        <button
          type="button"
          role="tab"
          aria-selected={form.mode === 'addr'}
          className={form.mode === 'addr' ? 'on' : ''}
          onClick={() => setForm(f => ({ ...f, mode: 'addr' }))}
        >
          Address + Port
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={form.mode === 'url'}
          className={form.mode === 'url' ? 'on' : ''}
          onClick={() => setForm(f => ({ ...f, mode: 'url' }))}
        >
          URL
        </button>
      </div>

      {form.mode === 'addr' ? (
        <div className="share-fields">
          <label className="share-field">
            <span>Port</span>
            <input
              value={form.port}
              onChange={e => setForm(f => ({ ...f, port: e.target.value }))}
              placeholder="9009, 9001-9010, $PORT0, or auto"
              spellCheck={false}
            />
          </label>
          <label className="share-check">
            <input
              type="checkbox"
              checked={form.https}
              onChange={e => setForm(f => ({ ...f, https: e.target.checked }))}
            />
            <span>HTTPS (self-signed certificate)</span>
          </label>
        </div>
      ) : (
        <div className="share-fields">
          <div className="share-segment sub" role="tablist" aria-label="URL source">
            <button
              type="button"
              role="tab"
              aria-selected={form.url_kind === 'command'}
              className={form.url_kind === 'command' ? 'on' : ''}
              onClick={() => setForm(f => ({ ...f, url_kind: 'command' }))}
            >
              Command
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={form.url_kind === 'static'}
              className={form.url_kind === 'static' ? 'on' : ''}
              onClick={() => setForm(f => ({ ...f, url_kind: 'static' }))}
            >
              Static URL
            </button>
          </div>
          {form.url_kind === 'command' ? (
            <>
              <label className="share-field">
                <span>Publish command</span>
                <input
                  value={form.publish_command}
                  onChange={e => setForm(f => ({ ...f, publish_command: e.target.value }))}
                  placeholder="my-proxy expose {port}"
                  spellCheck={false}
                />
              </label>
              <label className="share-field">
                <span>Unpublish command (optional)</span>
                <input
                  value={form.unpublish_command}
                  onChange={e => setForm(f => ({ ...f, unpublish_command: e.target.value }))}
                  placeholder="my-proxy close {port}"
                  spellCheck={false}
                />
              </label>
            </>
          ) : (
            <label className="share-field">
              <span>Public URL</span>
              <input
                value={form.static_url}
                onChange={e => setForm(f => ({ ...f, static_url: e.target.value }))}
                placeholder="https://dev.example.com"
                spellCheck={false}
              />
            </label>
          )}
          <label className="share-field">
            <span>Local port</span>
            <input
              value={form.port}
              onChange={e => setForm(f => ({ ...f, port: e.target.value }))}
              placeholder="9009, 9001-9010, $PORT0, or auto"
              spellCheck={false}
            />
          </label>
        </div>
      )}

      <div className="share-submit-row">
        <button type="button" className="button primary share-go" disabled={busy} onClick={handleStart}>
          {busy ? <Spinner size={14} /> : <Icon name="share" size={15} />}
          <span>{status?.active ? 'Save & restart' : 'Start sharing'}</span>
        </button>
      </div>
    </div>
  );

  return (
    <Modal title="Share" width={520} onClose={close}>
      <div className="share-modal">
        {hosts.length === 0 ? (
          <div className="share-empty">
            <div className="share-empty-title">No SSH hosts yet</div>
            <button
              type="button"
              className="button primary"
              onClick={() => { close(); openSettings(true, 'hosts'); }}
            >
              Open SSH hosts
            </button>
          </div>
        ) : (
          <>
            <div className="share-hosts" role="tablist" aria-label="SSH hosts">
              {hosts.map(h => {
                const live = Boolean(shares[h.name]?.active ?? h.share_active);
                const online = shares[h.name]?.online_visitors ?? h.share_online ?? 0;
                return (
                  <button
                    key={h.name}
                    type="button"
                    role="tab"
                    aria-selected={h.name === hostName}
                    className={`share-host-tab ${h.name === hostName ? 'on' : ''}`}
                    onClick={() => { setSelected(h.name); setError(''); }}
                  >
                    <span className={`share-host-dot ${live ? 'live' : h.status === 'connected' ? 'connected' : ''}`} />
                    <span>{h.name}</span>
                    {live && online > 0 && <span className="share-host-count">{online}</span>}
                  </button>
                );
              })}
            </div>

            {host?.status !== 'connected' ? (
              <div className="share-empty">
                <div className="share-empty-title">{hostName} is not connected</div>
                <button
                  type="button"
                  className="button primary"
                  disabled={host?.status === 'connecting'}
                  onClick={() => hostAction('hosts.connect', { name: hostName }).catch(err => setError(err.message))}
                >
                  {host?.status === 'connecting' ? 'Connecting…' : `Connect ${hostName}`}
                </button>
              </div>
            ) : loading && !status ? (
              <div className="share-loading"><Spinner size={16} /></div>
            ) : (
              <>
                {error && <div className="form-error" role="alert">{error}</div>}

                {status?.active ? (
                  <div className="share-live">
                    <div className="share-live-head">
                      <span className={`share-badge ${status.locked ? 'locked' : 'live'}`}>
                        <span className="presence-dot" />
                        <span>{status.locked ? 'Locked' : 'Live'}</span>
                      </span>
                      <span className="share-live-meta">
                        {status.online_visitors} online
                      </span>
                      <span className="spacer" />
                      <button type="button" className="button danger small" disabled={busy} onClick={handleStop}>
                        Stop
                      </button>
                    </div>

                    <div className="share-link-row">
                      <input
                        className="share-link-input"
                        value={status.url || status.base_url}
                        readOnly
                        aria-label="Share link"
                        onFocus={e => e.currentTarget.select()}
                      />
                      <button type="button" className="button primary share-copy" onClick={handleCopy}>
                        <Icon name={copied ? 'check' : 'copy'} size={15} />
                        <span>{copied ? 'Copied' : 'Copy'}</span>
                      </button>
                    </div>

                    <div className="share-actions">
                      <button type="button" className="button" disabled={busy} onClick={handleLock}>
                        <Icon name={status.locked ? 'unlock' : 'lock'} size={15} />
                        <span>{status.locked ? 'Unlock' : 'Lock'}</span>
                      </button>
                      <button type="button" className="button" disabled={busy} onClick={handleRotate}>
                        <Icon name="refresh" size={15} />
                        <span>Reset link</span>
                      </button>
                      <button
                        type="button"
                        className="button ghost"
                        onClick={() => setConfigOpen(v => !v)}
                        aria-expanded={configOpen}
                      >
                        <Icon name="settings" size={15} />
                        <span>Settings</span>
                      </button>
                    </div>

                    {configOpen && <div className="share-config-box">{configForm}</div>}

                    <div className="share-section">
                      <div className="share-section-head">
                        <span>People</span>
                        <span className="share-count">{status.visitors.length}</span>
                      </div>
                      {status.visitors.length === 0 ? (
                        <div className="share-none">No one has joined yet</div>
                      ) : (
                        <div className="share-visitors">
                          {status.visitors.map(v => (
                            <div key={v.id} className="share-visitor">
                              <span className={`share-visitor-dot ${v.online ? 'on' : ''}`} />
                              <div className="share-visitor-info">
                                <span className="share-visitor-name">{v.name}</span>
                                {v.online ? (
                                  v.session_id ? (
                                    <button
                                      type="button"
                                      className="share-visitor-where link"
                                      onClick={() => { close(); openSession(v.session_id); }}
                                    >
                                      {sessionTitle(v.session_id)}{v.typing ? ' · typing…' : ''}
                                    </button>
                                  ) : (
                                    <span className="share-visitor-where">{v.view === 'map' ? 'Map' : 'Online'}</span>
                                  )
                                ) : (
                                  <span className="share-visitor-where">Offline</span>
                                )}
                              </div>
                              <button
                                type="button"
                                className="button small ghost danger"
                                disabled={busy}
                                onClick={() => handleRevoke(v)}
                              >
                                Revoke
                              </button>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  </div>
                ) : (
                  configForm
                )}
              </>
            )}
          </>
        )}
      </div>
    </Modal>
  );
}
