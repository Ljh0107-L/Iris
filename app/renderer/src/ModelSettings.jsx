// Settings → Models: the model services, each with the models chosen from it.
import { useEffect, useState } from 'react';
import { Icon } from './Icons.jsx';
import { Modal, Spinner } from './ui.jsx';
import { api, askConfirm, notify, set, useStore } from './store.js';
import { formatTokens } from './transcript.js';
import { LEVELS, fromRow, levelName, onPlan, openUsage, pickedRows, toRow } from './model-settings.js';

const SPEED_HINT = 'Offers it in the model menu. The service must sell it for this model; a request at another speed misses the prompt cache.';

const PROTOCOLS = [
  { id: 'openai-chat', label: 'OpenAI Chat Completions compatible', baseUrl: 'https://example.com/v1' },
  { id: 'openai-responses', label: 'OpenAI Responses compatible', baseUrl: 'https://example.com/v1' },
  { id: 'anthropic', label: 'Anthropic Messages compatible', baseUrl: 'https://example.com/v1' },
  { id: 'gemini', label: 'Google Gemini API compatible', baseUrl: 'https://example.com/v1beta', key: 'AIza…' },
];
const isLocal = url => /^https?:\/\/(localhost|127\.|\[::1\])/i.test(url.trim());

function Toggle({ on, onChange, label }) {
  return <button type="button" role="switch" aria-checked={on} aria-label={label} className={`switch ${on ? 'on' : ''}`} onClick={() => onChange(!on)}><span /></button>;
}

function ModelRow({ model, protocol, plan, onChange, onRemove }) {
  const change = patch => onChange({ ...model, ...patch });
  const line = (label, key, title) => <div className="setting-line" title={title}><span className="field-label">{label}</span><Toggle on={model[key]} label={label} onChange={value => change({ [key]: value })} /></div>;
  const toggleLevel = level => change({ removed: model.removed.includes(level) ? model.removed.filter(x => x !== level) : [...model.removed, level] });
  return (
    <div className={`model-entry ${model.open ? 'open' : ''}`}>
      <div className="model-row">
        <input value={model.id} onChange={e => change({ id: e.target.value })} placeholder="Model ID" aria-label="Model ID" title="Model ID, as the service names it" spellCheck={false} />
        <input value={model.name} onChange={e => change({ name: e.target.value })} placeholder="Name in menus (optional)" aria-label="Name shown in menus" title="Name shown in menus; the ID is used when this is empty" />
        <button type="button" className="icon-button" onClick={() => change({ open: !model.open })} aria-label="Parameters" aria-expanded={model.open}><Icon name="chevronDown" size={16} className={model.open ? 'flip' : ''} /></button>
        <button type="button" className="icon-button danger" onClick={onRemove} aria-label="Remove model"><Icon name="trash" size={15} /></button>
      </div>
      {model.open && <div className="model-advanced">
        <div className="field-pair">
          <label className="field"><span className="field-label">Context window</span><input value={model.contextWindow} onChange={e => change({ contextWindow: e.target.value })} placeholder="200000" /></label>
          {/* The plan decides how long a reply may be. */}
          {!plan && <label className="field"><span className="field-label">Max output tokens</span><input value={model.maxTokens} onChange={e => change({ maxTokens: e.target.value })} placeholder="32768" /></label>}
        </div>
        {line('Images', 'images')}
        {/* The Gemini API has no way to ask for another speed. */}
        {/* The ChatGPT plan has one speed, and its models always stay on this Mac. */}
        {protocol !== 'gemini' && !plan && line('Fast', 'fast', SPEED_HINT)}
        {protocol !== 'gemini' && !plan && line('Ultrafast', 'ultrafast', SPEED_HINT)}
        {!plan && line('Local only', 'localOnly', 'SSH hosts neither get this model nor use it.')}
        <div className="setting-line effort-line">
          <span className="field-label">Effort levels</span>
          <div className="level-chips" role="group" aria-label="Effort levels">
            {LEVELS.map(level => {
              const on = !model.removed.includes(level);
              return <button key={level} type="button" className={`level-chip ${on ? 'on' : ''}`} aria-pressed={on} title={on ? 'Offered. Click to remove it.' : 'Not offered. Click to offer it.'} onClick={() => toggleLevel(level)}>{levelName(level)}</button>;
            })}
          </div>
        </div>
      </div>}
    </div>
  );
}

// Choose models from what the service offers.
function ModelPicker({ available, selected, onDone, onClose }) {
  const [picked, setPicked] = useState(() => new Set(selected));
  const [query, setQuery] = useState('');
  const q = query.trim().toLowerCase();
  const shown = available.filter(m => !q || `${m.id} ${m.name ?? ''}`.toLowerCase().includes(q));
  const allShown = shown.length > 0 && shown.every(m => picked.has(m.id));
  const toggleAll = () => setPicked(before => { const n = new Set(before); for (const m of shown) allShown ? n.delete(m.id) : n.add(m.id); return n; });
  const toggle = id => setPicked(before => { const n = new Set(before); n.has(id) ? n.delete(id) : n.add(id); return n; });
  return (
    <Modal title="Choose models" onClose={onClose} width={560} footer={<>
      <button type="button" className="link-button" onClick={toggleAll}>{allShown ? 'Deselect all' : 'Select all'}</button>
      <span className="spacer" />
      <span className="picker-count">{picked.size} chosen</span>
      <button type="button" className="button primary" onClick={() => onDone(picked)}>Done</button>
    </>}>
      <div className="search-field"><Icon name="search" size={15} /><input autoFocus placeholder="Search models" aria-label="Search models" value={query} onChange={e => setQuery(e.target.value)} /></div>
      <div className="pick-list">
        {shown.map(m => (
          <label key={m.id} className={`pick-row ${picked.has(m.id) ? 'on' : ''}`}>
            <span className="pick-text" title={m.id}><span className="pick-name">{m.name || m.id}</span></span>
            {m.context_window && <span className="pick-meta">{formatTokens(m.context_window)}</span>}
            <input type="checkbox" checked={picked.has(m.id)} onChange={() => toggle(m.id)} />
          </label>
        ))}
        {!shown.length && <div className="grouped-empty">No matching models</div>}
      </div>
    </Modal>
  );
}

function ModelCatalog({ models, setModels, protocol, plan, choose, fetching }) {
  const add = () => setModels(list => [...list.map(m => ({ ...m, open: false })), { ...toRow({ id: '' }), open: true, rowKey: `new:${Date.now()}:${Math.random().toString(36).slice(2)}` }]);
  return <div className="model-catalog">
    <div className="model-catalog-head">
      <span className="model-catalog-title">Models{models.length ? ` · ${models.length}` : ''}</span>
      <div className="model-catalog-actions">
        {models.some(m => m.open) && <button type="button" className="link-button" onClick={() => setModels(list => list.map(m => ({ ...m, open: false })))}>Collapse all</button>}
        {models.length > 0 && <button type="button" className="link-button" onClick={choose} disabled={fetching}>{fetching ? <Spinner size={12} /> : <Icon name="list" size={14} />} Choose models</button>}
      </div>
    </div>
    <div className="model-list">
      {models.map((m, i) => <ModelRow key={m.rowKey ?? m.base.id} model={m} protocol={protocol} plan={plan}
        onChange={next => setModels(list => list.map((x, j) => j === i ? next : x))} onRemove={() => setModels(list => list.filter((_, j) => j !== i))} />)}
      {!models.length && <button type="button" className="add-button slim" onClick={choose} disabled={fetching}>{fetching ? <Spinner size={13} /> : <Icon name="list" size={15} />} Fetch available models</button>}
      <button type="button" className="button small add-model" onClick={add}><Icon name="plus" size={14} /> Add model</button>
    </div>
  </div>;
}

function ServiceEditor({ initial, onDone }) {
  const [name, setName] = useState(initial?.name ?? '');
  const [protocol, setProtocol] = useState(initial?.protocol ?? 'openai-chat');
  const [baseUrl, setBaseUrl] = useState(initial?.base_url ?? '');
  const [models, setModels] = useState(() => (initial?.models ?? []).map(toRow));
  const [key, setKey] = useState('');
  const [available, setAvailable] = useState(null);
  const [picking, setPicking] = useState(false);
  const [fetching, setFetching] = useState(false);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const shape = PROTOCOLS.find(p => p.id === protocol);
  // The ChatGPT plan has no name, address or key to set: only which of its models to offer.
  const plan = onPlan(initial);
  const address = () => ({ name: name.trim(), ...(initial ? { previous_name: initial.name } : {}), protocol, base_url: baseUrl.trim(), api_key: key.trim() });

  const choose = async () => {
    if (!/^https?:\/\//.test(baseUrl.trim())) return setError({ field: 'baseUrl', message: 'Enter a URL starting with https://' });
    setFetching(true); setError(null);
    try {
      const { models: found } = await api('providers.discover', address());
      setAvailable(found);
      if (!found.length) setError({ message: 'The service returned no models.' });
      else setPicking(true);
    } catch (e) { setError({ message: e.message }); }
    finally { setFetching(false); }
  };

  const save = async e => {
    e.preventDefault();
    setError(null);
    const rows = models.filter(m => m.id.trim());
    const twice = rows.map(m => m.id.trim()).find((id, i, ids) => ids.indexOf(id) !== i);
    if (twice) return setError({ message: `${twice} is listed twice. Remove one of them.` });
    if (!name.trim()) return setError({ field: 'name', message: 'Give this service a name.' });
    if (!/^https?:\/\//.test(baseUrl.trim())) return setError({ field: 'baseUrl', message: 'Enter a URL starting with https://' });
    if (!rows.length) return setError({ message: 'Add at least one model.' });
    if (!initial && !key.trim() && !isLocal(baseUrl)) return setError({ field: 'key', message: 'Paste the API key for this service.' });
    setBusy(true);
    try {
      set({ providers: await api('providers.save', { ...address(), models: rows.map(fromRow) }) });
      onDone();
    } catch (e) { setError({ message: e.message }); }
    finally { setBusy(false); }
  };
  const fieldError = field => error?.field === field && <span className="field-error">{error.message}</span>;
  return (
    <form className="editor" aria-label={initial ? `Edit ${initial.name}` : 'Add a model service'} onSubmit={save} noValidate>
      {!plan && <><div className="field-pair">
        <label className={`field ${error?.field === 'name' ? 'invalid' : ''}`}><span className="field-label">Name</span><input value={name} onChange={e => setName(e.target.value)} placeholder="Company relay" autoFocus={!initial} />{fieldError('name')}</label>
        <label className="field"><span className="field-label">API protocol</span>
          <select value={protocol} onChange={e => { setProtocol(e.target.value); setAvailable(null); }} disabled={fetching}>{PROTOCOLS.map(p => <option key={p.id} value={p.id}>{p.label}</option>)}</select>
        </label>
      </div>
      <div className="field-pair">
        <label className={`field ${error?.field === 'baseUrl' ? 'invalid' : ''}`}><span className="field-label">Base URL</span><input value={baseUrl} onChange={e => { setBaseUrl(e.target.value); setAvailable(null); }} disabled={fetching} placeholder={shape.baseUrl} spellCheck={false} />{fieldError('baseUrl')}</label>
        <label className={`field ${error?.field === 'key' ? 'invalid' : ''}`}><span className="field-label">API key</span>
          <input type="password" value={key} onChange={e => setKey(e.target.value)} disabled={fetching} placeholder={initial?.has_key ? '•••••••• saved' : shape.key ?? 'sk-…'} autoComplete="off" spellCheck={false} />{fieldError('key')}</label>
      </div></>}
      <ModelCatalog models={models} setModels={setModels} protocol={protocol} plan={plan} choose={choose} fetching={fetching} />
      {picking && available && <ModelPicker available={available} selected={models.map(m => m.id)} onDone={picked => { setModels(pickedRows(models, available, picked)); setPicking(false); }} onClose={() => setPicking(false)} />}
      {error && !error.field && <div className="form-error" role="alert"><Icon name="alert" size={14} /> {error.message}</div>}
      <div className="editor-actions">
        <button type="button" className="button ghost" onClick={onDone}>Cancel</button>
        <button type="submit" className="button primary" disabled={busy || fetching}>{busy ? <Spinner size={13} /> : initial ? 'Save' : 'Add service'}</button>
      </div>
    </form>
  );
}

// The ChatGPT plan: signed in to from here, in the browser. Its models stay on this Mac.
function PlanCard({ plan, service, editing, setEditing }) {
  const [starting, setStarting] = useState(false);
  const failed = e => notify(e.message, 'error');
  const signIn = async () => {
    setStarting(true);
    try {
      const { url } = await api('chatgpt.signIn');
      if (url) await api('shell.openExternal', { url });
    } catch (e) { failed(e); }
    finally { setStarting(false); }
  };
  const signedIn = plan.signed_in && service;
  const leave = () => askConfirm({ title: signedIn ? 'Sign out of ChatGPT?' : 'Remove ChatGPT?', message: 'Its models leave the model menu. Conversations stay.', action: signedIn ? 'Sign out' : 'Remove',
    run: async () => {
      try {
        const { revoked } = await api('chatgpt.signOut');
        if (!revoked) notify('Signed out on this Mac, but ChatGPT could not be told.', 'error');
      } catch (e) { failed(e); }
    } });
  const name = service?.name ?? 'ChatGPT';
  const title = signedIn ? [name, plan.email].filter(Boolean).join(' · ') : service ? `${name} · Signed out` : 'Use your ChatGPT plan';
  return (
    <li className="row-card plan" aria-label="ChatGPT plan">
      <div className="row-head">
        {service && <span className={`credential-dot ${plan.signed_in ? 'ok' : 'missing'}`} title={plan.signed_in ? 'Signed in' : 'Signed out'} />}
        <div className="row-identity" title={service ? service.models.map(m => m.name || m.id).join('\n') : 'Requests are paid for by the usage included in your ChatGPT plan.'}>
          <span className="row-name">{title}</span>
        </div>
        {!editing && <div className="row-actions">
          {plan.signing_in ? <>
            <span className="plan-waiting" role="status"><Spinner size={13} /> Waiting for your browser</span>
            <button type="button" className="button small" onClick={() => api('chatgpt.cancel').catch(failed)}>Cancel</button>
          </> : signedIn ? <>
            <button type="button" className="button small" onClick={openUsage}>Manage usage</button>
            <button type="button" className="button small" onClick={() => setEditing(service.name)}>Edit</button>
            <button type="button" className="button small danger" onClick={leave}>Sign out</button>
          </> : <>
            <button type="button" className="chatgpt-button" onClick={signIn} disabled={starting}>Continue with ChatGPT</button>
            {service && <button type="button" className="button small danger" onClick={leave}>Remove</button>}
          </>}
        </div>}
      </div>
      {plan.error && !plan.signing_in && !editing && <div className="form-error" role="alert"><Icon name="alert" size={14} /> {plan.error}</div>}
      {editing && <ServiceEditor initial={service} onDone={() => setEditing(null)} />}
    </li>
  );
}

const WELCOMED = 'iris.chatgpt.welcomed';

// Said once, the first time the plan is in use.
function PlanWelcome({ onClose }) {
  return (
    <Modal title="You're using your ChatGPT plan" onClose={onClose} width={460} footer={<>
      <button type="button" className="link-button" onClick={openUsage}>Manage usage</button>
      <span className="spacer" />
      <button type="button" className="button primary" onClick={onClose} autoFocus>Got it</button>
    </>}>
      <ul className="plan-facts">
        <li>Requests to its models use what your plan includes.</li>
        <li>They stay on this Mac: SSH hosts can't use them.</li>
      </ul>
    </Modal>
  );
}

export function ModelsPage() {
  const all = useStore(s => s.providers.providers);
  const plan = useStore(s => s.providers.chatgpt);
  const providers = all.filter(p => !onPlan(p));
  const planService = all.find(onPlan);
  const [editing, setEditing] = useState(null); // a service name, or '' for a new one
  const [welcome, setWelcome] = useState(false);
  const inUse = Boolean(plan?.signed_in && planService);
  useEffect(() => { if (inUse && !localStorage.getItem(WELCOMED)) setWelcome(true); }, [inUse]);
  const welcomed = () => { localStorage.setItem(WELCOMED, '1'); setWelcome(false); };
  const remove = name => askConfirm({ title: `Remove ${name}?`, message: 'Its saved API key is deleted too, and its models leave the model menu. Conversations stay.', action: 'Remove',
    run: async () => { try { set({ providers: await api('providers.delete', { name }) }); } catch (e) { notify(e.message, 'error'); } } });
  return (
    <section className="section" aria-label="Model services">
      <ul className="rows">
        {plan && <PlanCard plan={plan} service={planService} editing={planService != null && editing === planService.name} setEditing={setEditing} />}
        {providers.map(p => (
          <li key={p.name} className="row-card" aria-label={p.name}>
            {/* While it is edited the form is the card: its heading would only say the name twice. */}
            {editing !== p.name && <div className="row-head">
              <span className={`credential-dot ${p.has_key ? 'ok' : 'missing'}`} title={p.has_key ? 'Key saved' : p.key_source === 'environment' ? `${p.key_env} is not set` : 'No key'} />
              <div className="row-identity" title={p.models.map(m => m.name || m.id).join('\n')}>
                <span className="row-name">{p.name}</span>
              </div>
              <div className="row-actions">
                <button type="button" className="button small" onClick={() => setEditing(p.name)}>Edit</button>
                <button type="button" className="button small danger" onClick={() => remove(p.name)}>Remove</button>
              </div>
            </div>}
            {editing === p.name && <ServiceEditor initial={p} onDone={() => setEditing(null)} />}
          </li>
        ))}
        {editing === ''
          ? <li className="row-card adding"><div className="row-head"><span className="row-name">New service</span></div><ServiceEditor onDone={() => setEditing(null)} /></li>
          : <li><button type="button" className="add-button" onClick={() => setEditing('')}><Icon name="plus" size={16} /> Add model service</button></li>}
      </ul>
      {welcome && <PlanWelcome onClose={welcomed} />}
    </section>
  );
}
