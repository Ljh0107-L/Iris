// Settings → Models: the model services, each with the models chosen from it.
import { useLayoutEffect, useRef, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { Modal, Popover, Spinner, usePopover } from '../ui.jsx';
import { api, askConfirm, notify, set, useStore } from '../store.js';
import { formatTokens } from '../conversation/transcript.js';
import { LEVELS, PROTOCOLS, fromRow, levelName, pickedRows, toRow } from './model-settings.js';

const SPEED_HINT = 'Offers it in the model menu. The service must sell it for this model; a request at another speed misses the prompt cache.';

const isLocal = url => /^https?:\/\/(localhost|127\.|\[::1\])/i.test(url);

// Both discovery and per-model routing use the same keyboard-aware desktop menu.
function ProtocolMenu({ value, onPick, disabled, children }) {
  const { anchor, open, toggle, close } = usePopover();
  const options = useRef(null);
  const discovery = !!children;
  const label = discovery ? 'Fetch models using' : 'Model protocol';
  useLayoutEffect(() => {
    if (!open) return;
    options.current.querySelector('[aria-checked="true"]')?.focus({ preventScroll: true });
    const scroller = anchor.current.closest('.settings-content');
    scroller.addEventListener('scroll', close);
    return () => scroller.removeEventListener('scroll', close);
  }, [open, anchor, close]);
  return <>
    <button ref={anchor} type="button" className={discovery ? 'link-button' : 'protocol-field'}
      aria-label={discovery ? undefined : label} aria-haspopup="menu" aria-expanded={open}
      disabled={disabled} onClick={toggle} onKeyDown={e => {
        if (!open && ['ArrowDown', 'ArrowUp'].includes(e.key)) { e.preventDefault(); toggle(); }
      }}>
      {children || <span>{PROTOCOLS[value]}</span>}<Icon name="chevronDown" size={15} />
    </button>
    <Popover anchor={anchor} open={open} onClose={close} placement="bottom-end" width={244} className="protocol-popover">
      <div role="menu" aria-label={label} ref={options} onKeyDown={e => {
        if (e.key === 'Tab') { anchor.current.focus({ preventScroll: true }); close(); }
      }}>
        {discovery && <div className="menu-section-title">{label}</div>}
        {Object.entries(PROTOCOLS).map(([id, name]) => (
          <button key={id} type="button" role="menuitemradio" aria-checked={id === value} tabIndex={-1}
            className="menu-item" onClick={() => {
              close();
              anchor.current.focus({ preventScroll: true });
              onPick(id);
            }}>
            <span className="menu-text">{name}</span>
            {value === id && <Icon name="check" size={16} />}
          </button>
        ))}
      </div>
    </Popover>
  </>;
}

function ModelRow({ model, fallback, onChange, onRemove }) {
  const protocol = model.protocol || fallback;
  const change = patch => onChange({ ...model, ...patch });
  const input = key => ({ value: model[key], onChange: e => change({ [key]: e.target.value }) });
  const line = (label, key, title) => <div className="setting-line" title={title}>
    <span className="field-label">{label}</span>
    <button type="button" role="switch" aria-checked={model[key]} aria-label={label} className={`switch ${model[key] ? 'on' : ''}`} onClick={() => change({ [key]: !model[key] })}><span /></button>
  </div>;
  const toggleLevel = level => change({ removed: model.removed.includes(level) ? model.removed.filter(x => x !== level) : [...model.removed, level] });
  return (
    <div className={`model-entry ${model.open ? 'open' : ''}`}>
      <div className="model-row">
        <input {...input('id')} autoFocus={!!model.rowKey && !model.id} placeholder="Model ID" aria-label="Model ID" title="Model ID, as the service names it" spellCheck={false} />
        <ProtocolMenu value={protocol} onPick={protocol => change({ protocol })} />
        <button type="button" className="icon-button" onClick={() => change({ open: !model.open })} title="Parameters" aria-label="Parameters" aria-expanded={model.open}><Icon name="parameters" size={16} /></button>
        <button type="button" className="icon-button danger" onClick={onRemove} aria-label="Remove model"><Icon name="trash" size={15} /></button>
      </div>
      {model.open && <div className="model-advanced">
        <label className="field"><span className="field-label">Name shown in menus</span>
          <input {...input('name')} placeholder={model.id || 'Use model ID'} />
        </label>
        <div className="field-pair">
          <label className="field"><span className="field-label">Context window</span><input {...input('contextWindow')} placeholder="200000" /></label>
          <label className="field"><span className="field-label">Max output tokens</span><input {...input('maxTokens')} placeholder="32768" /></label>
        </div>
        <div className="model-options">
          {line('Images', 'images')}
          {protocol !== 'gemini' && line('Fast', 'fast', SPEED_HINT)}
          {protocol !== 'gemini' && line('Ultrafast', 'ultrafast', SPEED_HINT)}
        </div>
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
  const ids = new Set(shown.map(m => m.id));
  const allShown = ids.size > 0 && ids.isSubsetOf(picked);
  const select = (items, checked) => setPicked(before => checked ? before.union(items) : before.difference(items));
  return (
    <Modal title="Choose models" onClose={onClose} width={560} footer={<>
      <button type="button" className="link-button" onClick={() => select(ids, !allShown)}>{allShown ? 'Deselect all' : 'Select all'}</button>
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
            <input type="checkbox" checked={picked.has(m.id)} onChange={e => select(new Set([m.id]), e.target.checked)} />
          </label>
        ))}
        {!shown.length && <div className="grouped-empty">No matching models</div>}
      </div>
    </Modal>
  );
}

const collapse = list => list.map(m => m.open ? { ...m, open: false } : m);

function ModelCatalog({ models, setModels, protocol, choose, fetching }) {
  const add = () => {
    const row = { ...toRow({ id: '', protocol }), open: true, rowKey: `new:${crypto.randomUUID()}` };
    setModels(list => [...collapse(list), row]);
  };
  return <div className="model-catalog">
    <div className="model-catalog-head">
      <span className="model-catalog-title">Models</span>
      <div className="model-catalog-actions">
        {models.some(m => m.open) && <button type="button" className="link-button" onClick={() => setModels(collapse)}>Collapse all</button>}
        <ProtocolMenu value={protocol} onPick={choose} disabled={fetching}>
          {fetching && <Spinner size={12} />}{models.length ? 'Choose models' : 'Fetch available models'}
        </ProtocolMenu>
      </div>
    </div>
    <div className="model-list">
      {models.map((m, i) => <ModelRow key={m.rowKey ?? m.base.id} model={m} fallback={protocol}
        onChange={next => setModels(list => list.with(i, next))} onRemove={() => setModels(list => list.toSpliced(i, 1))} />)}
      <button type="button" className="link-button add-model" onClick={add}><Icon name="plus" size={14} /> Add model</button>
    </div>
  </div>;
}

function ServiceEditor({ initial, onDone, remove }) {
  const [form, setForm] = useState({
    name: initial?.name ?? '', baseUrl: initial?.base_url ?? '', key: '',
  });
  const { name, baseUrl, key } = form;
  const [models, setModels] = useState(() => (initial?.models ?? []).map(toRow));
  const protocol = initial?.protocol || models[0]?.protocol || 'openai-chat';
  const [available, setAvailable] = useState(null);
  const [fetching, setFetching] = useState(false);
  const [error, setError] = useState(null);
  const [busy, setBusy] = useState(false);
  const address = { name: name.trim(), ...(initial ? { previous_name: initial.name } : {}), base_url: baseUrl.trim(), api_key: key.trim() };
  const urlError = !/^https?:\/\//.test(address.base_url) && { field: 'baseUrl', message: 'Enter a URL starting with https://' };

  const choose = async protocol => {
    if (urlError) return setError(urlError);
    setFetching(true); setError(null);
    try {
      const { models: found } = await api('providers.discover', { ...address, protocol });
      if (found.length) setAvailable(found.map(m => ({ ...m, protocol })));
      else setError({ message: 'The service returned no models.' });
    } catch (e) { setError({ message: e.message }); }
    finally { setFetching(false); }
  };

  const save = async e => {
    e.preventDefault();
    setError(null);
    const rows = new Map();
    for (const model of models) {
      const id = model.id.trim();
      if (rows.has(id)) return setError({ message: `${id} is listed twice. Remove one of them.` });
      if (id) rows.set(id, model);
    }
    if (!address.name) return setError({ field: 'name', message: 'Give this service a name.' });
    if (urlError) return setError(urlError);
    if (!rows.size) return setError({ message: 'Add at least one model.' });
    if (!initial && !address.api_key && !isLocal(address.base_url)) return setError({ field: 'key', message: 'Paste the API key for this service.' });
    setBusy(true);
    try {
      const saved = Array.from(rows.values(), fromRow);
      set({ providers: await api('providers.save', { ...address, protocol: initial?.protocol || saved[0].protocol, models: saved }) });
      onDone();
    } catch (e) { setError({ message: e.message }); }
    finally { setBusy(false); }
  };
  const field = (id, label, props) => {
    const invalid = error?.field === id;
    const onChange = e => {
      setForm({ ...form, [id]: e.target.value });
      if (id === 'baseUrl') setAvailable(null);
    };
    const control = { value: form[id], onChange, disabled: fetching && id !== 'name' };
    return <label className={`field ${invalid ? 'invalid' : ''}`}>
      <span className="field-label">{label}</span>
      <input {...control} {...props} />
      {invalid && <span className="field-error">{error.message}</span>}
    </label>;
  };
  return (
    <form className="editor" aria-label={initial ? `Edit ${initial.name}` : 'Add a model service'} onSubmit={save} noValidate>
      <header className="models-heading">
        <h1 className="settings-title">{initial ? 'Edit service' : 'New service'}</h1>
        <button type="button" className="button ghost" onClick={onDone}>Cancel</button>
        <button type="submit" className="button primary" disabled={busy || fetching}>{busy ? <Spinner size={13} /> : initial ? 'Save' : 'Add service'}</button>
      </header>
      {error && !error.field && <div className="form-error" role="alert"><Icon name="alert" size={14} /> {error.message}</div>}
      <div className="service-fields">
        {field('name', 'Name', { placeholder: 'Company relay', autoFocus: !initial })}
        {field('baseUrl', 'Base URL', { placeholder: 'https://example.com/v1', spellCheck: false })}
        {field('key', 'API key', { type: 'password', placeholder: initial?.has_key ? '•••••••• saved' : 'API key', autoComplete: 'off', spellCheck: false })}
      </div>
      <ModelCatalog models={models} setModels={setModels} protocol={protocol} choose={choose} fetching={fetching} />
      {available && <ModelPicker available={available} selected={models.map(m => m.id)} onDone={picked => { setModels(pickedRows(models, available, picked)); setAvailable(null); }} onClose={() => setAvailable(null)} />}
      {initial && <button type="button" className="button ghost danger remove-service" disabled={busy || fetching} onClick={() => remove(initial.name)}>
        <Icon name="trash" size={14} /> Remove service
      </button>}
    </form>
  );
}

function ServiceSummary({ service, edit }) {
  const { name, base_url, models, protocol, has_key, key_source, key_env } = service;
  const [expanded, setExpanded] = useState(false);
  const limit = 5;
  const status = has_key ? 'Key saved' : key_source === 'environment' ? `${key_env} is not set` : 'No key';
  return <>
    <div className="row-head">
      <span className="service-icon" title={status}>
        <Icon name="server" size={19} />
        {has_key && <span className="credential-dot" aria-label={status} />}
      </span>
      <div className="row-identity" title={models.map(m => m.name || m.id).join('\n')}>
        <span className="row-name">{name}</span>
        <span className="service-url">{base_url}</span>
      </div>
      <button type="button" className="button small edit-service" onClick={edit}>Edit</button>
    </div>
    <table className="service-models" aria-label={`Models on ${name}`}>
      <thead><tr><th>Model</th><th>Protocol</th><th>Context</th></tr></thead>
      <tbody>{(expanded ? models : models.slice(0, limit)).map(m => <tr key={m.id}>
        <td title={m.id}>{m.name || m.id}</td>
        <td><span>{PROTOCOLS[m.protocol || protocol]}</span></td>
        <td title="Context window">{formatTokens(m.context_window)}</td>
      </tr>)}</tbody>
    </table>
    {models.length > limit && <button className="link-button" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
      {expanded ? 'Show fewer' : `Show all ${models.length} models`} <Icon name={expanded ? 'chevronUp' : 'chevronDown'} size={14} />
    </button>}
  </>;
}

export function ModelsPage() {
  const providers = useStore(s => s.providers.providers);
  const [editing, setEditing] = useState(null); // a service name, or '' for a new one
  const list = useRef(null);
  const scroll = useRef(0);
  const edit = name => {
    const pane = list.current.parentElement;
    scroll.current = pane.scrollTop;
    pane.scrollTop = 0;
    setEditing(name);
  };
  useLayoutEffect(() => {
    if (list.current) list.current.parentElement.scrollTop = scroll.current;
  }, [editing]);
  const remove = name => askConfirm({ title: `Remove ${name}?`, message: 'Its saved API key is deleted too, and its models leave the model menu. Conversations stay.', action: 'Remove',
    run: async () => { try { set({ providers: await api('providers.delete', { name }) }); setEditing(null); } catch (e) { notify(e.message, 'error'); } } });
  if (editing !== null) return <ServiceEditor initial={providers.find(p => p.name === editing)} onDone={() => setEditing(null)} remove={remove} />;
  return (
    <section ref={list} className="section model-services" aria-label="Model services">
      <header className="models-heading">
        <h1 className="settings-title">Models</h1>
        <button type="button" className="button primary" aria-label="Add model service" onClick={() => edit('')}><Icon name="plus" size={15} /> Add service</button>
      </header>
      {!providers.length && <div className="models-empty">
        <Icon name="server" size={24} />
        <strong>No model services</strong>
        <span>Add a service to connect your first model.</span>
      </div>}
      <ul className="rows">
        {providers.map(p => (
          <li key={p.name} className="row-card" aria-label={p.name}>
            <ServiceSummary service={p} edit={() => edit(p.name)} />
          </li>
        ))}
      </ul>
    </section>
  );
}
