import { memo, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { MenuItem, MenuSection, Popover, Trigger, baseName, shortPath } from './ui.jsx';
import { api, notify, openSettings, reportTyping, setAttachments, setDraft, setDraftText, stopSession, takeBack, useDraftText, useStore, getState } from './store.js';
import { SPEED_NAMES, chosenModel, chosenOn, effectiveLevel, levelName, modelName, offeredOn, onPlan, openUsage } from './model-settings.js';
import { autoIndent, continueList, nestItem } from './composer-lists.js';
import { attachment } from './composer-attach.js';
import { RemoteFolderDialog } from './Hosts.jsx';
import { activeMentionAt, builtinCommands, matchingCommands } from './composer-menus.js';

const NONE = [];
const MAX_BOX_HEIGHT = 240;
const NATIVE_FIELD_SIZING = typeof CSS !== 'undefined' && Boolean(CSS.supports?.('field-sizing', 'content'));

/**
 * The message box. `draftKey` keeps its unsent text; an editor of an earlier
 * message (`onCancel`) keeps its own. `running` says a turn is under way:
 * Enter then steers it, Tab queues, Escape stops.
 */
export const Composer = memo(function Composer({ sessionId = null, cwd = null, host = null, draftKey, running = false, pending = 0, onSubmit, autoFocus, placeholder, initialText = '', onCancel, compact, footer, disabled }) {
  const saved = useDraftText(draftKey);
  const [own, setOwn] = useState(initialText);
  const text = draftKey ? saved : own;
  const setText = value => draftKey ? setDraftText(draftKey, value) : setOwn(value);
  const ref = useRef(null);
  const caret = useRef(null);
  const placeCaret = at => { caret.current = at; };
  const busy = useRef(false);
  const prevText = useRef(text);
  const boxHeight = useRef(0);

  // When CSS `field-sizing: content` is supported (Electron / modern Chromium),
  // the browser sizes the textarea natively with zero JS forced reflow per keystroke.
  // Otherwise fall back to incremental JS sizing without collapsing on append.
  useLayoutEffect(() => {
    const box = ref.current;
    if (!box) return;
    const before = prevText.current;
    prevText.current = text;
    if (!NATIVE_FIELD_SIZING) {
      if (!text) {
        if (boxHeight.current) {
          box.style.height = '';
          boxHeight.current = 0;
        }
      } else if (boxHeight.current === 0) {
        if (text.includes('\n') || text.length >= 32) {
          if (box.scrollHeight > box.clientHeight + 1) {
            const next = Math.min(box.scrollHeight, MAX_BOX_HEIGHT);
            box.style.height = `${next}px`;
            boxHeight.current = next;
          }
        }
      } else if (text.length >= before.length && text.startsWith(before)) {
        if (box.scrollHeight > box.clientHeight + 1) {
          const next = Math.min(box.scrollHeight, MAX_BOX_HEIGHT);
          if (next !== boxHeight.current) {
            box.style.height = `${next}px`;
            boxHeight.current = next;
          }
        }
      } else {
        const row = box.parentElement;
        const held = row ? row.offsetHeight : 0;
        if (row && held) row.style.minHeight = `${held}px`;
        box.style.height = 'auto';
        const measured = Math.min(box.scrollHeight, MAX_BOX_HEIGHT);
        if (measured <= 36 && !text.includes('\n')) {
          box.style.height = '';
          boxHeight.current = 0;
        } else {
          box.style.height = `${measured}px`;
          boxHeight.current = measured;
        }
        if (row && held) row.style.minHeight = '';
      }
    }
    if (caret.current != null) { box.setSelectionRange(caret.current, caret.current); caret.current = null; }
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

  // @ mentions a file of the conversation's folder; / at the start picks a command.
  const [caretAt, setCaretAt] = useState(0);
  const [dismissed, setDismissed] = useState(null);
  const mention = onCancel ? null : activeMentionAt(text, caretAt);
  const mentionKey = mention ? `${mention.start}:${mention.query}` : null;
  const target = sessionId ? { id: sessionId } : cwd ? { cwd, ...(host ? { host } : {}) } : null;
  const [mentionFiles, setMentionFiles] = useState(NONE);
  const mentionQuery = mention && mentionKey !== dismissed ? mention.query : null;
  useEffect(() => {
    if (mentionQuery == null || !target) { setMentionFiles(NONE); return; }
    let alive = true;
    const timer = setTimeout(() => api('files.search', { ...target, query: mentionQuery }).then(found => { if (alive) { setMentionFiles(found.slice(0, 12)); setMenuIndex(0); } }, () => {}), 80);
    return () => { alive = false; clearTimeout(timer); };
  }, [mentionQuery, sessionId, cwd, host]);
  const typingCommand = !onCancel && /^\/[^\s/]*$/.test(text) && dismissed !== 'command';
  const [custom, setCustom] = useState(NONE);
  useEffect(() => {
    if (!typingCommand) return;
    let alive = true;
    api('commands.list', target ?? {}).then(list => { if (alive) setCustom(list); }, () => {});
    return () => { alive = false; };
  }, [typingCommand, sessionId, cwd, host]);
  const commands = typingCommand ? matchingCommands([...builtinCommands(!!sessionId), ...custom], text.slice(1)) : NONE;
  const [menuIndex, setMenuIndex] = useState(0);
  useEffect(() => { setMenuIndex(0); }, [text.startsWith('/') ? text : '']);
  const pickMention = file => {
    const next = `${text.slice(0, mention.start)}@${file.path} ${text.slice(caretAt)}`;
    setText(next);
    setMentionFiles(NONE);
    placeCaret(mention.start + file.path.length + 2);
    setCaretAt(mention.start + file.path.length + 2);
  };
  const pickCommand = command => {
    if (command.run) { setText(''); command.run(sessionId); return; }
    const next = `/${command.name} `;
    setText(next);
    placeCaret(next.length);
    setDismissed('command');
  };

  const canSend = !disabled && (!!text.trim() || attachments.length > 0);
  // Cleared at once so the next message can be typed; given back if sending fails.
  const submit = async ({ queue = false } = {}) => {
    if (!canSend || busy.current) return;
    const message = text.trim();
    const builtin = !onCancel && builtinCommands(!!sessionId).find(c => c.run && message === `/${c.name}`);
    if (builtin) { setText(''); builtin.run(sessionId); return; }
    const sentAttachments = attachments;
    if (!onCancel && sentAttachments.some(a => a.kind === 'image')) {
      const state = getState();
      const target = sessionId ? state.sessions.find(s => s.id === sessionId) : state.draft;
      const { model } = chosenModel(state.providers, target?.provider, target?.model);
      if (model && !model.images) { notify(`${modelName(model, model.id)} does not take images. Remove them or switch models.`, 'error'); return; }
    }
    setText('');
    if (sessionId) reportTyping(sessionId, false);
    if (draftKey && sentAttachments.length) setAttachments(draftKey, []);
    busy.current = true;
    const release = () => { busy.current = false; };
    try {
      const sent = onSubmit(message, { queue, attachments: sentAttachments });
      release();
      await sent;
    } catch (error) {
      release();
      notify(error.message, 'error');
      const current = draftKey ? getState().drafts[draftKey] ?? '' : ref.current?.value ?? '';
      setText(current ? `${message}\n${current}` : message);
      if (draftKey && sentAttachments.length) setAttachments(draftKey, list => [...sentAttachments, ...list]);
    }
  };

  const retrieve = async () => {
    try {
      const back = await takeBack(sessionId);
      if (back == null) return;
      const current = ref.current?.value ?? '';
      const next = current ? `${back}\n${current}` : back;
      setText(next);
      placeCaret(next.length);
      ref.current?.focus();
    } catch (error) { notify(error.message, 'error'); }
  };

  const menu = commands.length ? commands : mentionFiles.length && mentionQuery != null ? mentionFiles : null;
  const onKeyDown = e => {
    if (e.nativeEvent.isComposing) return;
    if (menu) {
      if (e.key === 'ArrowDown') { e.preventDefault(); setMenuIndex(i => (i + 1) % menu.length); return; }
      if (e.key === 'ArrowUp') { e.preventDefault(); setMenuIndex(i => (i - 1 + menu.length) % menu.length); return; }
      if (e.key === 'Escape') { e.preventDefault(); setDismissed(commands.length ? 'command' : mentionKey); return; }
      if (e.key === 'Tab' || (e.key === 'Enter' && !e.shiftKey)) {
        const chosen = menu[menuIndex] ?? menu[0];
        if (!commands.length) { e.preventDefault(); pickMention(chosen); return; }
        // Enter on a command written out in full, and taking nothing, sends it.
        if (e.key === 'Tab' || chosen.argumentHint || text.slice(1) !== chosen.name) { e.preventDefault(); pickCommand(chosen); return; }
      }
    }
    if (e.key === 'Escape') {
      if (onCancel) { e.preventDefault(); onCancel(); }
      else if (running) { e.preventDefault(); stopSession(sessionId); }
      return;
    }
    if (e.key === 'ArrowUp' && !text && pending > 0 && !onCancel) { e.preventDefault(); void retrieve(); return; }
    if (e.key === 'Tab' && !e.shiftKey && running && text.trim() && !onCancel) { e.preventDefault(); void submit({ queue: true }); return; }
    const collapsed = e.target.selectionStart === e.target.selectionEnd;
    const list = collapsed && e.key === 'Enter' && e.shiftKey ? continueList(text, e.target.selectionStart)
      : collapsed && e.key === 'Tab' ? nestItem(text, e.target.selectionStart, e.shiftKey ? -1 : 1) : null;
    if (list) { e.preventDefault(); setText(list.text); placeCaret(list.caret); return; }
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); void submit(); }
  };

  const stopButton = running && !onCancel && !canSend
    ? <button type="button" className="send-button stop" onClick={() => stopSession(sessionId)} aria-label="Stop" title="Stop (Esc)"><Icon name="stop" size={16} /></button>
    : null;
  const sendButton = !running || canSend || onCancel
    ? <button type="button" className={`send-button ${canSend ? 'ready' : ''}`} disabled={!canSend} onClick={() => submit()} aria-label="Send" title={running ? 'Send now (Enter) · Queue for after this turn (Tab)' : 'Send (Enter)'}><Icon name="arrowUp" size={15} stroke={2.4} /></button>
    : null;

  return (
    <div className={`composer ${footer ? 'with-toolbar' : ''} ${compact ? 'compact' : ''} ${dragging ? 'dragging' : ''} ${attachments.length ? 'has-attachments' : ''}`}
      onClick={e => { if (e.target === e.currentTarget) ref.current?.focus(); }}
      onDragOver={e => { if (draftKey && e.dataTransfer.types.includes('Files')) { e.preventDefault(); setDragging(true); } }}
      onDragLeave={e => { if (!e.currentTarget.contains(e.relatedTarget)) setDragging(false); }}
      onDrop={e => { if (!draftKey) return; e.preventDefault(); setDragging(false); add([...e.dataTransfer.files]); }}>
      {commands.length > 0 && <SlashMenu items={commands} index={menuIndex} onPick={pickCommand} />}
      {!commands.length && mentionQuery != null && mentionFiles.length > 0 && <MentionMenu items={mentionFiles} index={menuIndex} onPick={pickMention} />}
      {text.startsWith('!') && <div className="composer-mode" role="status"><Icon name="terminal" size={12} />Runs on your machine, without asking. The output is shown to the model.</div>}
      <div className="composer-box" onClick={e => { if (e.target === e.currentTarget) ref.current?.focus(); }}>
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
        <div className="composer-row">
          {draftKey && <>
            <input ref={fileInput} type="file" multiple hidden aria-label="Attach files" onChange={e => { add([...e.target.files]); e.target.value = ''; }} />
            <button type="button" className="composer-plus" aria-label="Add attachment" title="Add files or images" disabled={disabled} onClick={() => fileInput.current?.click()}><Icon name="plus" size={22} stroke={1.45} /></button>
          </>}
          <textarea ref={ref} rows={1} value={text} placeholder={placeholder} aria-label="Message" disabled={disabled}
            onSelect={e => { if (e.currentTarget.value.includes('@') || mentionKey !== null) setCaretAt(e.currentTarget.selectionStart); }}
            onPaste={e => { const files = [...e.clipboardData.files]; if (files.length && draftKey) { e.preventDefault(); add(files); } }}
            onChange={e => {
              const nextValue = e.target.value;
              if (nextValue.includes('@') || mentionKey !== null) setCaretAt(e.target.selectionStart);
              if (dismissed === 'command' && !nextValue.startsWith('/')) setDismissed(null);
              const indented = autoIndent(text, nextValue, e.target.selectionStart);
              if (indented) { setText(indented.text); placeCaret(indented.caret); } else setText(nextValue);
              if (sessionId && !onCancel) reportTyping(sessionId, Boolean(nextValue.trim()));
            }}
            onBlur={() => { if (sessionId && !onCancel) reportTyping(sessionId, false); }}
            onKeyDown={onKeyDown} />
          {onCancel && <button type="button" className="button ghost small" onClick={onCancel}>Cancel</button>}
          <div className="composer-actions">{sendButton}{stopButton}</div>
        </div>
      </div>
      {footer && <div className="composer-toolbar">{footer}</div>}
    </div>
  );
});

function SlashMenu({ items, index, onPick }) {
  const list = useRef(null);
  useEffect(() => { list.current?.querySelector('.selected')?.scrollIntoView({ block: 'nearest' }); }, [index]);
  return (
    <div className="slash-menu" ref={list} role="listbox" aria-label="Commands">
      {items.map((c, i) => (
        <button key={c.name} type="button" role="option" aria-selected={i === index} className={`slash-item ${i === index ? 'selected' : ''}`} onMouseDown={e => { e.preventDefault(); onPick(c); }}>
          <span className="slash-name">/{c.name}{c.argumentHint ? <span className="slash-hint"> {c.argumentHint}</span> : null}</span>
          <span className="slash-description">{c.description}</span>
        </button>
      ))}
    </div>
  );
}

function MentionMenu({ items, index, onPick }) {
  const list = useRef(null);
  useEffect(() => { list.current?.querySelector('.selected')?.scrollIntoView({ block: 'nearest' }); }, [index]);
  return (
    <div className="slash-menu mention-menu" ref={list} role="listbox" aria-label="Files">
      {items.map((f, i) => (
        <button key={f.path} type="button" role="option" aria-selected={i === index} className={`slash-item ${i === index ? 'selected' : ''}`} onMouseDown={e => { e.preventDefault(); onPick(f); }}>
          <span className="slash-name"><Icon name={f.dir ? 'folder' : 'fileAny'} size={13} /> {f.name}</span>
          <span className="slash-description">{f.path}</span>
        </button>
      ))}
    </div>
  );
}

// ---------------------------------------------------------------- choices
// A search box earns its place only when there is something to search through.
const SEARCH_FROM = 9;

// A row that opens a list beside the menu, as Claude's Effort does: to the right, level with its row.
const SUBMENU_WIDTH = 220;
function SubmenuItem({ label, current, className = '', children }) {
  const anchor = useRef(null);
  const [open, setOpen] = useState(false);
  return <>
    <div ref={anchor}>
      <button type="button" className={`menu-item ${open ? 'sub-open' : ''}`} aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(o => !o)}>
        <span className="menu-text"><span className="menu-label">{label}</span></span>
        <span className="menu-note">{current}</span><Icon name="chevronRight" size={14} className="sub-mark" />
      </button>
    </div>
    <Popover anchor={anchor} open={open} onClose={() => setOpen(false)} placement="right-end" width={SUBMENU_WIDTH} className={`compact-menu submenu ${className}`}>
      {children}
    </Popover>
  </>;
}

// Effort: the levels only. Picking one applies it and closes the whole model menu.
function EffortItem({ levels, value, onPick }) {
  return <SubmenuItem label="Effort" current={levelName(value)} className="effort-menu">
    <div>{levels.map(level => <MenuItem key={level} label={levelName(level)} checked={level === value} onClick={() => onPick(level)} />)}</div>
  </SubmenuItem>;
}

function SpeedItem({ speeds, value, onPick }) {
  return <SubmenuItem label="Speed" current={SPEED_NAMES[value]}>
    <div>{['standard', ...speeds].map(speed => <MenuItem key={speed} label={SPEED_NAMES[speed]} checked={speed === value} onClick={() => onPick(speed)} />)}</div>
  </SubmenuItem>;
}

export function ModelMenu({ providers, value, onPick, close, effort, speed }) {
  const webMode = useStore(s => s.webMode);
  const [query, setQuery] = useState('');
  const q = query.trim().toLowerCase();
  const groups = providers.map(p => [p, p.models.filter(m => !q || `${p.name} ${m.id} ${m.name ?? ''}`.toLowerCase().includes(q))]).filter(([, models]) => models.length);
  return (
    <div className="model-menu">
      {providers.reduce((n, p) => n + p.models.length, 0) >= SEARCH_FROM && <input className="menu-search" autoFocus placeholder="Search models…" aria-label="Search models" value={query} onChange={e => setQuery(e.target.value)} />}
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
      {effort && (effort.levels.length > 0 || speed.speeds.length > 0) && <>
        <div className="menu-rule" />
        {effort.levels.length > 0 && <EffortItem {...effort} />}
        {speed.speeds.length > 0 && <SpeedItem {...speed} />}
      </>}
      {!webMode && onPlan(providers.find(p => p.name === value.provider)) && <>
        <div className="menu-rule" />
        <MenuSection title="Using ChatGPT plan">
          <MenuItem label="Manage usage…" onClick={() => { close(); openUsage(); }} />
        </MenuSection>
      </>}
      {!webMode && <>
        <div className="menu-rule" />
        <MenuItem label="Manage models…" onClick={() => { close(); openSettings(true, 'providers'); }} />
      </>}
    </div>
  );
}

/** Under the message box: the model and how hard it thinks. */
export const ComposerBar = memo(function ComposerBar({ session }) {
  const settings = useStore(s => s.providers);
  const draft = useStore(s => s.draft);
  const host = session ? session.host : draft.host;
  // A conversation shows the model it has, offered there or not; a new one only what it could start with.
  const { service, id, model } = session
    ? chosenModel(settings, session.provider, session.model)
    : chosenOn(settings, host, draft.provider, draft.model);
  const chosen = session ? session.thinking ?? '' : draft.thinking;
  const levels = model ? model.levels : [];
  const thinking = effectiveLevel(levels, chosen);
  const speeds = model?.speeds ?? [];
  const wantedSpeed = session ? session.speed : draft.speed;
  const speed = speeds.includes(wantedSpeed) ? wantedSpeed : 'standard';
  const change = patch => {
    if (!session) { setDraft(patch); return; }
    api('session.update', { id: session.id, ...patch }).catch(error => notify(error.message, 'error'));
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
    return <div className="composer-bar">{getState().webMode ? <span className="bar-status error"><Icon name="alert" size={13} /><span>No models configured</span></span> : <button type="button" className="bar-status error" onClick={() => openSettings(true, 'providers')}><Icon name="alert" size={13} /><span>Add a model to start</span></button>}</div>;
  }
  return (
    <div className="composer-bar model-bar">
      <Trigger label="Model" width={250} placement="top-end" menuClassName="compact-menu" title={service ? `${service.name}/${id}` : undefined}
        className="model-trigger" reserveRight={SUBMENU_WIDTH}
        menu={close => <ModelMenu providers={offeredOn(settings, host).providers} value={{ provider: service?.name, id }} onPick={pick} close={close}
          effort={{ levels, value: thinking, onPick: level => { change({ thinking: level }); close(); } }}
          speed={{ speeds, value: speed, onPick: next => { change({ speed: next === 'standard' ? '' : next }); close(); } }} />}>
        <span className="bar-model">{id ? modelName(model, id) : 'Choose a model'}</span>
        {(thinking || speed !== 'standard') && <span className="bar-effort">{[thinking && levelName(thinking), speed !== 'standard' && SPEED_NAMES[speed]].filter(Boolean).join(' · ')}</span>}
      </Trigger>
    </div>
  );
});

/** Above the first message: where the conversation runs and in which folder. */
export function NewSessionTrayHead() {
  const draft = useStore(s => s.draft);
  const home = useStore(s => s.userHome);
  const sessions = useStore(s => s.sessions);
  const hosts = useStore(s => s.ssh.hosts);
  const webMode = useStore(s => s.webMode);
  const webHost = useStore(s => s.webHost);
  const [browsing, setBrowsing] = useState(false);
  const here = sessions.filter(s => !s.no_folder && (s.host ?? null) === draft.host);
  const recent = [...new Set(here.map(s => s.cwd))].slice(0, 8);
  const choose = async close => {
    close();
    if (draft.host || webMode) { setBrowsing(true); return; }
    const folder = await api('shell.pickFolder');
    if (folder) setDraft({ cwd: folder });
  };
  const shown = path => (draft.host || webMode) ? path : shortPath(path, home);
  return (
    <div className="composer-tray-head">
      <div className="composer-tray-left">
        {!webMode && hosts.length > 0 && <Trigger className="folder-trigger host-trigger" width={260} placement="top-start" label="Machine"
          menu={close => <MenuSection title="Run on">
            <MenuItem icon="laptop" label="This Mac" checked={!draft.host} onClick={() => { setDraft({ host: null, cwd: null }); close(); }} />
            {hosts.map(h => <MenuItem key={h.name} icon="server" label={h.name} disabled={h.status !== 'connected'} trailing={h.status === 'connected' ? null : <span className="menu-note">not connected</span>}
              checked={draft.host === h.name} onClick={() => { setDraft({ host: h.name, cwd: null }); close(); }} />)}
            <MenuItem icon="settings" label="SSH hosts…" onClick={() => { close(); openSettings(true, 'hosts'); }} />
          </MenuSection>}>
          <Icon name={draft.host ? 'server' : 'laptop'} size={13.5} /><span>{draft.host ?? 'This Mac'}</span><Icon name="chevronDown" size={11} className="tray-caret" />
        </Trigger>}
        <Trigger className="folder-trigger" width={300} placement="top-start" label="Folder" title={draft.cwd ? shown(draft.cwd) : 'No folder'}
          menu={close => <>
            <MenuSection title="Folder">
              <MenuItem icon="chat" label="No folder" checked={!draft.cwd} onClick={() => { setDraft({ cwd: null }); close(); }} />
              {recent.map(path => <MenuItem key={path} icon="folder" label={baseName(path)} title={shown(path)} checked={draft.cwd === path} onClick={() => { setDraft({ cwd: path }); close(); }} />)}
              <MenuItem icon="folderOpen" label="Open folder…" onClick={() => choose(close)} />
            </MenuSection>
          </>}>
          <Icon name={draft.cwd ? 'folder' : 'chat'} size={13.5} /><span>{draft.cwd ? baseName(draft.cwd) : 'No folder'}</span><Icon name="chevronDown" size={11} className="tray-caret" />
        </Trigger>
      </div>
      {browsing && (draft.host || webMode) && <RemoteFolderDialog host={draft.host} label={draft.host || webHost} onClose={() => setBrowsing(false)} onPick={path => { setDraft({ cwd: path }); setBrowsing(false); }} />}
    </div>
  );
}
