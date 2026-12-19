import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { MenuItem, MenuSection, Trigger, baseName, shortPath } from '../ui.jsx';
import { api, notify, openSettings, setAttachments, setDraft, setDraftText, stopSession, takeBack, useDraftText, useStore, getState } from '../store.js';
import { SPEED_NAMES, chosenModel, effectiveLevel, levelName, modelName } from '../settings/model-settings.js';
import { autoIndent, continueList, nestItem } from './composer-lists.js';
import { attachment } from './composer-attach.js';

const NONE = [];

/**
 * The message box. `draftKey` keeps its unsent text; an editor of an earlier
 * message (`onCancel`) keeps its own. `running` says a turn is under way:
 * Enter then steers it, Tab queues, Escape stops.
 */
export const Composer = memo(function Composer({ sessionId = null, draftKey, running = false, pending = 0, onSubmit, autoFocus, placeholder, initialText = '', onCancel, footer, disabled }) {
  const saved = useDraftText(draftKey);
  const [own, setOwn] = useState(initialText);
  const text = draftKey ? saved : own;
  const ref = useRef(null);
  const caret = useRef(null);
  const busy = useRef(false);
  const setText = (value, at = null) => {
    caret.current = at;
    if (draftKey) setDraftText(draftKey, value);
    else setOwn(value);
  };
  const focusBox = e => { if (e.target === e.currentTarget) ref.current?.focus(); };

  // Electron sizes the textarea via field-sizing: content. Only restore the caret here.
  useLayoutEffect(() => {
    if (caret.current == null) return;
    ref.current?.setSelectionRange(caret.current, caret.current);
    caret.current = null;
  }, [text]);
  useEffect(() => { if (autoFocus) ref.current?.focus(); }, [autoFocus, sessionId]);

  const attachments = useStore(s => draftKey ? s.attachments[draftKey] ?? NONE : NONE);
  const fileInput = useRef(null);
  const [dragging, setDragging] = useState(false);
  const add = async files => {
    for (const file of files) {
      try { const item = await attachment(file); setAttachments(draftKey, list => [...list, item]); }
      catch (error) { notify(error.message, 'error'); }
    }
    ref.current?.focus();
  };

  const message = text.trim();
  const canSend = !disabled && (!!message || attachments.length > 0);
  // Cleared at once so the next message can be typed; given back if sending fails.
  const submit = async ({ queue = false } = {}) => {
    if (!canSend || busy.current) return;
    if (!onCancel && attachments.some(a => a.kind === 'image')) {
      const state = getState();
      const target = sessionId ? state.sessions.find(s => s.id === sessionId) : state.draft;
      const { model } = chosenModel(state.providers, target?.provider, target?.model);
      if (model && !model.images) { notify(`${modelName(model, model.id)} does not take images. Remove them or switch models.`, 'error'); return; }
    }
    setText('');
    if (attachments.length) setAttachments(draftKey, []);
    busy.current = true;
    try {
      const sent = onSubmit(message, { queue, attachments });
      busy.current = false;
      await sent;
    } catch (error) {
      busy.current = false;
      notify(error.message, 'error');
      const current = draftKey ? getState().drafts[draftKey] ?? '' : ref.current?.value ?? '';
      setText(current ? `${message}\n${current}` : message);
      if (attachments.length) setAttachments(draftKey, list => [...attachments, ...list]);
    }
  };

  const retrieve = async () => {
    try {
      const back = await takeBack(sessionId);
      if (back == null) return;
      const current = ref.current?.value ?? '';
      const next = current ? `${back}\n${current}` : back;
      setText(next, next.length);
      ref.current?.focus();
    } catch (error) { notify(error.message, 'error'); }
  };

  const onKeyDown = e => {
    if (e.nativeEvent.isComposing) return;
    const { key, shiftKey, target } = e;
    const enter = key === 'Enter' && !shiftKey;
    const handle = (action, ...args) => { e.preventDefault(); action(...args); };
    // The window handles Stop after dismissing overlays, even with the caret here.
    if (key === 'Escape' && onCancel) return handle(onCancel);
    if (enter) return handle(submit);
    if (key === 'ArrowUp' && !text && pending > 0 && !onCancel) return handle(retrieve);
    if (key === 'Tab' && !shiftKey && running && message && !onCancel) return handle(submit, { queue: true });
    if (target.selectionStart !== target.selectionEnd) return;
    const list = key === 'Enter' ? continueList(text, target.selectionStart)
      : key === 'Tab' ? nestItem(text, target.selectionStart, shiftKey ? -1 : 1) : null;
    if (list) handle(setText, list.text, list.caret);
  };

  const action = running && !onCancel && !canSend
    ? <button type="button" className="send-button stop" onClick={() => stopSession(sessionId)} aria-label="Stop" title="Stop (Esc)"><Icon name="stop" size={16} /></button>
    : <button type="button" className={`send-button ${canSend ? 'ready' : ''}`} disabled={!canSend} onClick={() => submit()} aria-label="Send" title={running ? 'Send now (Enter) · Queue for after this turn (Tab)' : 'Send (Enter)'}><Icon name="arrowUp" size={15} stroke={2.4} /></button>;

  return (
    <div className={dragging ? 'composer dragging' : 'composer'}
      onClick={focusBox}
      onDragOver={e => { if (draftKey && e.dataTransfer.types.includes('Files')) { e.preventDefault(); setDragging(true); } }}
      onDragLeave={e => { if (!e.currentTarget.contains(e.relatedTarget)) setDragging(false); }}
      onDrop={e => { if (!draftKey) return; e.preventDefault(); setDragging(false); add([...e.dataTransfer.files]); }}>
      <div className="composer-box" onClick={focusBox}>
        {attachments.length > 0 && (
          <div className="attachments">
            {attachments.map(a => (
              <div key={a.key} className={`attachment ${a.kind}`} title={a.path ?? a.name}>
                {a.kind === 'image' ? <img src={a.preview} alt={a.name} /> : <><Icon name="fileAny" size={15} /><span>{a.name}</span></>}
                <button type="button" className="attachment-remove" aria-label={`Remove ${a.name}`} onClick={() => setAttachments(draftKey, list => list.filter(x => x.key !== a.key))}><Icon name="x" size={12} /></button>
              </div>
            ))}
          </div>
        )}
        <div className="composer-row" onClick={focusBox}>
          <textarea ref={ref} rows={1} value={text} placeholder={placeholder} aria-label="Message" disabled={disabled}
            onPaste={e => { const files = [...e.clipboardData.files]; if (files.length && draftKey) { e.preventDefault(); add(files); } }}
            onChange={e => {
              const { value, selectionStart } = e.target;
              const indented = autoIndent(text, value, selectionStart);
              setText(indented?.text ?? value, indented?.caret);
            }}
            onKeyDown={onKeyDown} />
        </div>
        <div className="composer-toolbar" onClick={focusBox}>
          {draftKey && <>
            <input ref={fileInput} type="file" multiple hidden aria-label="Attach files" onChange={e => { add([...e.target.files]); e.target.value = ''; }} />
            <button type="button" className="composer-plus" aria-label="Add attachment" title="Add files or images" disabled={disabled} onClick={() => fileInput.current?.click()}><Icon name="plus" size={18} stroke={1.7} /></button>
          </>}
          {footer}
          {onCancel && <button type="button" className="button ghost small" onClick={onCancel}>Cancel</button>}
          {action}
        </div>
      </div>
    </div>
  );
});

// ---------------------------------------------------------------- choices
// A search box earns its place only when there is something to search through.
const SEARCH_FROM = 9;

function SpeedIcon({ speed }) {
  return speed === 'standard' ? null : <Icon name={speed} size={16} className="speed-icon" />;
}

function ModelControls({ name, levels, thinking, speeds, speed, change, showModels }) {
  const track = useRef(null);
  const [preview, setPreview] = useState(null);
  const position = preview?.position ?? levels.indexOf(thinking);
  const index = Math.round(position);
  const last = levels.length - 1;
  const label = levelName(levels[index]);
  const commit = value => {
    const next = levels[Math.round(value)];
    setPreview(null);
    if (next && next !== thinking) change({ thinking: next });
  };
  const clamp = value => Math.max(0, Math.min(last, value));
  const begin = e => {
    if (e.button !== 0 || !e.isPrimary) return;
    e.preventDefault();
    e.currentTarget.focus({ preventScroll: true });
    e.currentTarget.setPointerCapture(e.pointerId);
    // Measure once. A press on the thumb keeps its grab offset; a track click picks a stop.
    const { left, width } = track.current.getBoundingClientRect();
    const step = width / last;
    const offset = e.clientX - left - step * position;
    const dragging = Math.abs(offset) <= (e.currentTarget.getBoundingClientRect().width - width) / 2;
    const start = dragging ? position : Math.round(clamp((e.clientX - left) / step));
    setPreview({ pointer: e.pointerId, x: e.clientX, step, start, position: start, dragging });
  };
  const move = e => {
    if (preview?.pointer !== e.pointerId) return;
    const dx = e.clientX - preview.x;
    if (!preview.dragging && Math.abs(dx) < 4) return;
    setPreview({ ...preview, dragging: true, position: clamp(preview.start + dx / preview.step) });
  };
  return <div className="model-controls" data-level={levels[index]} data-speed={speed}>
    <div className="model-controls-head">
      {speeds.length > 0 && <div className="speed-options" role="group" aria-label="Speed">
        {speeds.map(option => <button type="button" key={option} aria-label={SPEED_NAMES[option]}
          title={option === speed ? `${SPEED_NAMES[option]} · Click for Standard` : SPEED_NAMES[option]}
          aria-pressed={option === speed} onClick={() => change({ speed: option === speed ? '' : option })}>
          <SpeedIcon speed={option} />
        </button>)}
      </div>}
      <button type="button" className="model-choice" title={name} aria-label="Change model" onClick={showModels}>
        {label && <span className="effort-value">{label}</span>}
        <span className="model-choice-label">{name}</span>
        <Icon name="chevronDown" size={16} />
      </button>
    </div>
    {last > 0 && <div className="effort-slider" data-dragging={preview?.dragging || undefined} style={{ '--progress': `${100 * position / last}%` }}>
      <div ref={track} className="effort-track" aria-hidden="true">
        <span className="effort-fill" />
        {levels.map((level, i) => <i key={level} className={i <= position ? 'filled' : ''} />)}
        <span className="effort-thumb" />
      </div>
      <input type="range" min={0} max={last} step={preview === null ? 1 : .01} value={position} autoFocus
        aria-label="Thinking effort" aria-valuetext={label}
        onPointerDown={begin} onPointerMove={move}
        onChange={e => { if (!preview) commit(e.currentTarget.valueAsNumber); }}
        onPointerUp={e => { if (e.pointerId === preview?.pointer) commit(position); }}
        onLostPointerCapture={() => setPreview(null)} />
    </div>}
  </div>;
}

function ModelMenu({ providers, value, onPick, close, ...controls }) {
  const [expanded, setExpanded] = useState(false);
  const [query, setQuery] = useState('');
  const adjustable = controls.levels.length > 1 || controls.speeds.length > 0;
  if (adjustable && !expanded) {
    return <ModelControls {...controls} showModels={() => setExpanded(true)} />;
  }
  const q = query.trim().toLowerCase();
  const searchable = providers.reduce((n, p) => n + p.models.length, 0) >= SEARCH_FROM;
  const groups = providers.map(p => [p, p.models.filter(m => !q || `${p.name} ${m.id} ${m.name ?? ''}`.toLowerCase().includes(q))]).filter(([, models]) => models.length);
  return (
    <div className="model-picker-list">
      {adjustable && <button type="button" className="model-back" onClick={() => { setExpanded(false); setQuery(''); }}>
        <Icon name="back" />Models
      </button>}
      {searchable && <input className="menu-search" autoFocus placeholder="Search models…" aria-label="Search models" value={query} onChange={e => setQuery(e.target.value)} />}
      <div className="menu-scroll">
        {!groups.length && <div className="menu-empty">No matching models</div>}
        {groups.map(([p, models]) => (
          // With one service its name says nothing.
          <MenuSection key={p.name} title={providers.length > 1 ? p.name : null}>
            {models.map(m => <MenuItem key={m.id} label={modelName(m, m.id)} title={`${p.name}/${m.id}`} checked={value.provider === p.name && value.id === m.id}
              onClick={() => { onPick(p.name, m.id); close(); }} />)}
          </MenuSection>
        ))}
      </div>
    </div>
  );
}

/** The model and effort controls beside Send. */
export const ComposerBar = memo(function ComposerBar({ session }) {
  const settings = useStore(s => s.providers);
  const current = useStore(s => session ?? s.draft);
  const { service, id, model } = chosenModel(settings, current.provider, current.model);
  const levels = model?.levels ?? NONE;
  // The daemon batches session broadcasts. Hold the snapped position until it echoes back.
  const [pending, setPending] = useState(null);
  useEffect(() => {
    if (pending && (pending.thinking === current.thinking || pending.model !== model)) setPending(null);
  }, [pending, current.thinking, model]);
  const thinking = effectiveLevel(levels, pending?.thinking ?? current.thinking ?? '');
  const speeds = model?.speeds ?? NONE;
  const speed = speeds.includes(current.speed) ? current.speed : 'standard';
  const name = id ? modelName(model, id) : 'Choose a model';
  const change = patch => {
    if (!session) { setDraft(patch); return; }
    const choice = patch.thinking && { thinking: patch.thinking, model };
    if (choice) setPending(choice);
    api('session.update', { id: session.id, ...patch }).catch(error => {
      if (choice) setPending(latest => latest === choice ? null : latest);
      notify(error.message, 'error');
    });
  };
  const pick = (provider, next) => {
    change({ provider, model: next });
    // The next conversation starts with the model chosen last.
    api('providers.default', { name: provider, model: next }).catch(() => {});
  };
  const configError = useStore(s => s.configError);
  // The settings file cannot be read: the notice above says so.
  if (configError) return <div className="composer-bar" />;
  if (!settings.providers.length) {
    return <div className="composer-bar"><button type="button" className="bar-status error" onClick={() => openSettings(true, 'providers')}><Icon name="alert" size={13} /><span>Add a model to start</span></button></div>;
  }
  return (
    <div className="composer-bar">
      <Trigger label="Model" width="var(--model-picker-width)" placement="top-end" menuClassName="model-menu" title={service ? `${service.name}/${id}${speed === 'standard' ? '' : ` · ${SPEED_NAMES[speed]}`}` : undefined}
        className="model-trigger"
        menu={close => <ModelMenu providers={settings.providers} value={{ provider: service?.name, id }} onPick={pick} close={close}
          name={name} levels={levels} thinking={thinking} speeds={speeds} speed={speed} change={change} />}>
        <SpeedIcon speed={speed} />
        <span className="bar-model">{name}</span>
        {thinking && <span className="bar-effort">{levelName(thinking)}</span>}
      </Trigger>
    </div>
  );
});

/** Project selection is optional. Without a project the conversation goes to Recents. */
export function NewSessionTrayHead() {
  const cwd = useStore(s => s.draft.cwd);
  const home = useStore(s => s.userHome);
  const sessions = useStore(s => s.sessions);
  const recent = [...new Set(sessions.filter(s => !s.no_folder && s.cwd).map(s => s.cwd))].slice(0, 8);
  const choose = async () => {
    const folder = await api('shell.pickFolder');
    if (folder) setDraft({ cwd: folder });
  };
  const shown = path => shortPath(path, home);
  const label = 'Choose Project';
  const content = <><Icon name="folder" size={14} /><span>{cwd ? baseName(cwd) : label}</span></>;
  return (
    <div className="composer-tray-head">
        {!cwd && !recent.length
          ? <button className="trigger folder-trigger" onClick={choose}>{content}</button>
          : <Trigger className="folder-trigger" width={300} placement="top-start" label={cwd ? baseName(cwd) : label} title={cwd ? shown(cwd) : undefined}
              menu={close => <>
                {recent.map(path => <MenuItem key={path} icon="folder" label={baseName(path)} title={shown(path)} checked={cwd === path} onClick={() => { setDraft({ cwd: path }); close(); }} />)}
                {!!recent.length && <div className="menu-rule" role="separator" />}
                <MenuItem icon="folderOpen" label="Open folder…" onClick={() => { close(); choose(); }} />
                {cwd && <MenuItem icon="x" label="Clear selection" onClick={() => { setDraft({ cwd: null }); close(); }} />}
              </>}>
              {content}
            </Trigger>}
    </div>
  );
}
