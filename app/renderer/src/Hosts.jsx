// SSH hosts: the settings page, choosing a folder on one, and the line that says one is away.
import { useEffect, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { MenuItem, Modal, Popover, Spinner } from './ui.jsx';
import { api, askConfirm, hostAction, loadHosts, notify, openSettings, useStore } from './store.js';

const STATUS = {
  disconnected: { dot: '', text: 'Turned off' },
  connecting: { dot: 'connecting', text: 'Connecting…' },
  reconnecting: { dot: 'connecting', text: 'Reconnecting…' },
  connected: { dot: 'connected', text: 'Ready' },
  failed: { dot: 'error', text: 'Could not connect' },
};
const run = (method, params) => hostAction(method, params).catch(e => notify(e.message, 'error'));
const detailOf = (host, available) => host.address
  ? `${host.address}${host.port && host.port !== 22 ? `:${host.port}` : ''}`
  : available.find(alias => alias.name === host.name)?.detail ?? host.name;

function Toggle({ on, onChange, label }) {
  return <button type="button" role="switch" aria-checked={on} aria-label={label} className={`switch ${on ? 'on' : ''}`} onClick={() => onChange(!on)}><span /></button>;
}

// One SSH connection: switched on or off, and what is happening on the host in words.
function ConnectionCard({ host, detail }) {
  const anchor = useRef(null);
  const [menu, setMenu] = useState(false);
  const state = !host.enabled && host.status !== 'failed' ? 'disconnected' : host.status;
  const status = STATUS[state];
  const busy = state === 'connecting' || state === 'reconnecting';
  // Setting a host up takes a while, so each step of it is said; and why it failed.
  // A host that is as it should be says nothing: its switch and dot show it. A line is there only for
  // what is being done or what went wrong; how its model requests go is said on hovering.
  const note = state === 'disconnected' ? ''
    : state === 'connected' ? host.message
    : host.message || status.text;
  const forwarded = host.forwarded.length > 0;
  const spoken = state === 'connected' && forwarded ? `${status.text} · models via this Mac` : state === 'disconnected' || state === 'connected' ? status.text : '';
  const look = state === 'failed' ? 'error' : state === 'connected' ? 'ready' : busy ? 'preparing' : 'off';
  return (
    <li className={`row-card connection ${look}`} aria-label={host.name}>
      <div className="row-head">
        <Toggle on={host.enabled && state !== 'failed'} label={`Use ${host.name}`} onChange={on => run(on ? 'hosts.connect' : 'hosts.disconnect', { name: host.name })} />
        <div className="connection-main">
          <div className="row-identity" title={forwarded ? `${detail}\nModels via this Mac: requests to ${host.forwarded.join(', ')} go through it, so that work pauses while Iris is closed.` : detail}><Icon name={host.address ? 'globe' : 'terminal'} size={15} className="connection-icon" /><span className="row-name">{host.name}</span></div>
          <span className={`connection-detail ${look} ${note ? '' : 'quiet'}`} role="status" title={note || undefined}>
            {spoken && <span className="sr-only">{spoken}</span>}{note}
          </span>
        </div>
        <div className="row-actions">
          <span className={`connection-state ${look}`} title={status.text}>{busy ? <Spinner size={12} /> : <span className={`status-dot ${status.dot}`} />}</span>
          {state === 'failed' && <button type="button" className="button small" title={host.message} onClick={() => run('hosts.connect', { name: host.name })}>Retry</button>}
          <button type="button" ref={anchor} className="icon-button" aria-label={`More for ${host.name}`} onClick={() => setMenu(m => !m)}><Icon name="more" size={16} /></button>
          <Popover anchor={anchor} open={menu} onClose={() => setMenu(false)} width={210} placement="bottom-end">
            <MenuItem icon="refresh" label="Check again" disabled={busy} onClick={async () => { setMenu(false); if (host.enabled) await run('hosts.disconnect', { name: host.name }); run('hosts.connect', { name: host.name }); }} />
            <MenuItem icon="trash" label="Remove" className="danger" onClick={() => { setMenu(false); askConfirm({ title: `Remove ${host.name}?`, message: 'Iris stops connecting to it. Conversations stay on the host, and anything running there keeps running.', action: 'Remove', run: () => run('hosts.remove', { name: host.name }) }); }} />
          </Popover>
        </div>
      </div>
    </li>
  );
}

// What a host added by hand is called here: letters and digits that can be part of a conversation's id.
const nameFrom = text => text.trim().replace(/[^\p{L}\p{N}_.-]+/gu, '-').replace(/^[-.]+|-+$/g, '');

function AddConnectionDialog({ onClose }) {
  const { hosts, available } = useStore(s => s.ssh);
  const candidates = available.filter(alias => !hosts.some(h => h.name === alias.name));
  const [query, setQuery] = useState('');
  const [picked, setPicked] = useState(() => new Set());
  const [manual, setManual] = useState(false);
  const [form, setForm] = useState({ label: '', host: '', port: '', identityFile: '' });
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const q = query.trim().toLowerCase();
  const shown = candidates.filter(alias => !q || `${alias.name} ${alias.detail}`.toLowerCase().includes(q))
    .sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: 'base' }));
  const toggle = name => setPicked(before => { const n = new Set(before); n.has(name) ? n.delete(name) : n.add(name); return n; });
  // What was wrong with the last try is not said of what is being typed now.
  const edit = key => e => { setError(null); setForm({ ...form, [key]: key === 'port' ? e.target.value.replace(/\D/g, '') : e.target.value }); };
  const submit = async e => {
    e?.preventDefault();
    if (manual ? !form.host.trim() : !picked.size) return;
    setBusy(true); setError(null);
    try {
      if (manual) {
        const address = form.host.trim();
        if (!/^([A-Za-z0-9._-]+@)?[A-Za-z0-9._-]+$/.test(address)) throw new Error('Enter a host like user@example.com');
        const name = nameFrom(form.label || address.replace('@', '-at-'));
        if (hosts.some(h => h.name === name)) throw new Error(`There is already a connection named ${name}.`);
        await hostAction('hosts.add', { name, address, port: form.port, identity_file: form.identityFile.trim() });
      } else {
        for (const name of picked) await hostAction('hosts.add', { name });
      }
      onClose();
    } catch (e) { setError(e.message); setBusy(false); }
  };
  return (
    <Modal title="Add SSH connection" onClose={onClose} width={520} footer={<>
      <button type="button" className="link-button" onClick={() => { setManual(m => !m); setError(null); }}>{manual ? <><Icon name="back" size={15} /> Choose from SSH config</> : <><Icon name="edit" size={14} /> Add manually</>}</button>
      <span className="spacer" />
      <button type="button" className="button primary" disabled={busy || (manual ? !form.host.trim() : !picked.size)} onClick={submit}>{busy ? <Spinner size={13} /> : manual || picked.size < 2 ? 'Add' : `Add ${picked.size}`}</button>
    </>}>
      {manual ? (
        <form className="manual-form" onSubmit={submit}>
          <label className="field"><span className="field-label">SSH host</span><input autoFocus value={form.host} onChange={edit('host')} placeholder="user@hostname" spellCheck={false} /></label>
          <div className="field-pair">
            <label className="field"><span className="field-label">Name</span><input value={form.label} onChange={edit('label')} placeholder="Optional" /></label>
            <label className="field small"><span className="field-label">Port</span><input value={form.port} onChange={edit('port')} placeholder="22" /></label>
          </div>
          <label className="field"><span className="field-label">SSH key</span><input value={form.identityFile} onChange={edit('identityFile')} placeholder="~/.ssh/id_ed25519" spellCheck={false} /></label>
          <button type="submit" hidden />
        </form>
      ) : <>
        <div className="search-field"><Icon name="search" size={15} /><input autoFocus placeholder="Search ~/.ssh/config" aria-label="Search hosts" value={query} onChange={e => setQuery(e.target.value)} /></div>
        <div className="pick-list">
          {shown.map(alias => (
            <label key={alias.name} className={`pick-row ${picked.has(alias.name) ? 'on' : ''}`}>
              <Icon name="terminal" size={17} />
              <span className="pick-text" title={alias.detail}><span className="pick-name">{alias.name}</span></span>
              <input type="checkbox" checked={picked.has(alias.name)} onChange={() => toggle(alias.name)} />
            </label>
          ))}
          {!shown.length && <div className="grouped-empty">{candidates.length ? 'No matching hosts' : available.length ? 'Every host in ~/.ssh/config is already added' : 'No hosts in ~/.ssh/config'}</div>}
        </div>
      </>}
      {error && <div className="form-error" role="alert"><Icon name="alert" size={14} /> {error}</div>}
    </Modal>
  );
}

export function HostsPage() {
  const { hosts, available } = useStore(s => s.ssh);
  const [adding, setAdding] = useState(false);
  useEffect(() => { loadHosts(); }, []);
  return (
    <section className="section" aria-label="SSH connections">
      <ul className="rows">
        {hosts.map(host => <ConnectionCard key={host.name} host={host} detail={detailOf(host, available)} />)}
        <li><button type="button" className="add-button" onClick={() => setAdding(true)}><Icon name="plus" size={16} /> Add an SSH connection</button></li>
      </ul>
      {adding && <AddConnectionDialog onClose={() => setAdding(false)} />}
    </section>
  );
}

/** Choosing a folder on a host by walking its folders. */
export function RemoteFolderDialog({ host, label, onPick, onClose }) {
  const [path, setPath] = useState('');
  const [typed, setTyped] = useState('');
  const [listing, setListing] = useState(null);
  const [error, setError] = useState('');
  useEffect(() => {
    let alive = true;
    setError('');
    api('fs.dirs', { ...(host ? { host } : {}), path }).then(result => { if (alive) { setListing(result); setTyped(result.path); } }, e => { if (alive) setError(e.message); });
    return () => { alive = false; };
  }, [host, path]);
  const where = label || host;
  return (
    <Modal title={where ? `Open a folder on ${where}` : 'Open a folder'} width={520} onClose={onClose} footer={<>
      <button className="button" onClick={onClose}>Cancel</button>
      <button className="button primary" disabled={!listing} onClick={() => onPick(listing.path)}>Open this folder</button>
    </>}>
      <form className="folder-path" onSubmit={e => { e.preventDefault(); setPath(typed); }}>
        <input aria-label="Folder path" value={typed} onChange={e => setTyped(e.target.value)} spellCheck={false} />
        <button type="submit" className="button small">Go</button>
      </form>
      {error && <div className="form-error" role="alert">{error}</div>}
      <div className="folder-list" role="list" aria-label="Folders">
        {listing?.parent && <button type="button" role="listitem" className="menu-item" onClick={() => setPath(listing.parent)}><Icon name="chevronUp" size={15} /><span>Parent folder</span></button>}
        {listing?.dirs.map(name => <button type="button" role="listitem" key={name} className="menu-item" onClick={() => setPath(`${listing.path.replace(/\/$/, '')}/${name}`)}><Icon name="folder" size={15} /><span>{name}</span></button>)}
        {listing && !listing.dirs.length && <div className="grouped-empty">No folders inside.</div>}
        {!listing && !error && <Spinner size={16} />}
      </div>
    </Modal>
  );
}

/** Above the message box of a conversation whose host is not connected. */
export function HostBanner({ name }) {
  const host = useStore(s => s.ssh.hosts.find(h => h.name === name));
  if (host?.status === 'connected') return null;
  const busy = host?.status === 'connecting' || host?.status === 'reconnecting';
  return (
    <div className="conn-banner" role="status">
      {busy ? <Spinner size={13} /> : <Icon name="unplug" size={14} />}
      <span className="conn-text" title={host?.message}>{busy ? `Reconnecting to ${name}… Work there goes on.` : `Not connected to ${name}.`}</span>
      {!busy && <button type="button" className="button small" onClick={() => host ? hostAction('hosts.connect', { name }).catch(e => notify(e.message, 'error')) : openSettings(true, 'hosts')}>Connect</button>}
    </div>
  );
}
