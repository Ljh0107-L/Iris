import { Fragment, lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Icon, IrisMark } from './Icons.jsx';
import { Sidebar, SessionMenuItems } from './sessions/Sidebar.jsx';
import { Composer, ComposerBar, NewSessionTrayHead } from './composer/Composer.jsx';
import { ActivityPanel, Transcript, transcriptBlocks } from './conversation/Conversation.jsx';
import { ContextBar, RightPanel, Speed, useTelemetry } from './panels/RightPanel.jsx';
import { RunningPill } from './panels/TasksUI.jsx';
import { SessionMap } from './sessions/SessionMap.jsx';
import { SessionSheets } from './sessions/SessionSheets.jsx';
import { SettingsPage } from './settings/Settings.jsx';
import { FilePane } from './files/FilePane.jsx';
import { Modal, Popover, Spinner, Trigger, usePopover, useWindowKey } from './ui.jsx';
import { UpdateProgress } from './UpdateProgress.jsx';
import { committedBlocks, emptyTranscript, findBlocks, finishedTools } from './conversation/transcript.js';
import { buildTreeIndex } from './sessions/session-tree.js';
import { detailsShown } from './panes.js';
import {
  api,
  bootstrap,
  closeConfirm,
  dismissNotice,
  getState,
  loadChangeOriginals,
  loadProviders,
  notify,
  openFile,
  openSession,
  openSettings,
  renameSession,
  runCommand,
  sendMessage,
  set as setStore,
  setDetailsOpen,
  setFilePaneOpen,
  setSidebarAuto,
  sidebarShown,
  startSession,
  stopSession,
  toggleMap,
  toggleSidebar,
  useStore,
  useTranscript,
} from './store.js';

const TerminalPanel = lazy(() => import('./panels/TerminalPanel.jsx'));

function ConfirmHost() {
  const confirm = useStore(s => s.confirm);
  if (!confirm) return null;
  return (
    <Modal title={confirm.title} width={400} onClose={closeConfirm} footer={<>
      <button className="button" onClick={closeConfirm}>Cancel</button>
      <button className={`button ${confirm.tone === 'neutral' ? 'primary' : 'danger-solid'}`} autoFocus onClick={() => { closeConfirm(); confirm.run(); }}>{confirm.action}</button>
    </>}>{confirm.message && <div className="confirm-text">{confirm.message}</div>}</Modal>
  );
}

function useWindowLayout() {
  const sideOpen = useStore(s => s.view === 'session' && (s.rightPanel || s.filePaneOpen || !!s.activityKey));
  useEffect(() => {
    const update = () => {
      setSidebarAuto(window.innerWidth < (sideOpen ? 1180 : 860));
      // macOS traffic lights use window points, independent of page zoom and display density.
      document.documentElement.style.setProperty('--page-scale', 1 / window.iris.zoomFactor());
    };
    update();
    window.addEventListener('resize', update);
    return () => window.removeEventListener('resize', update);
  }, [sideOpen]);
}

const PROMPT = 'Ask anything';

function NewSessionView() {
  const providers = useStore(s => s.providers.providers);
  const configError = useStore(s => s.configError);
  const home = useStore(s => s.daemon?.home);
  const ready = providers.length > 0 && !configError;
  return (
    <div className="new-session">
      <div className="welcome-stage">
        <div className="code-empty" aria-label="Ready to code">
          <IrisMark />
          <h1 className="welcome-heading">What can we build today?</h1>
          {configError && <div className="config-error" role="alert">
            <div className="config-error-title"><Icon name="alert" size={15} /> Iris cannot read its settings file</div>
            <pre>{configError}</pre>
            <div className="config-error-actions">
              <button type="button" className="button small" onClick={() => api('shell.showInFolder', { path: `${home}/config.toml` })}>Show in Finder</button>
              <button type="button" className="button small primary" onClick={() => loadProviders()}>Read it again</button>
            </div>
          </div>}
          {!ready && !configError && <p className="welcome-start">To start, <button type="button" className="welcome-link" onClick={() => openSettings(true, 'providers')}>add a model</button>.</p>}
        </div>
        <div className="dock new-session-dock">
          <div className="composer-shell">
            <NewSessionTrayHead />
            <Composer draftKey="new" autoFocus disabled={!ready} placeholder={PROMPT} onSubmit={startSession} footer={<ComposerBar />} />
          </div>
        </div>
      </div>
    </div>
  );
}

function ConnectionBanner() {
  const connection = useStore(s => s.connection);
  if (connection.connected) return null;
  return <div className="conn-banner" role="status"><Spinner size={13} /> <span className="conn-text" title={connection.message}>Reconnecting to Iris… Conversations keep working meanwhile.</span></div>;
}

function clearFindHighlight() {
  document.querySelectorAll('.find-active-block').forEach(el => el.classList.remove('find-active-block'));
}

function SessionFindBar({ sessionId, onClose }) {
  const [query, setQuery] = useState('');
  const [{ index, count }, setMatch] = useState({ index: 0, count: 0 });
  const inputRef = useRef(null);
  useEffect(() => { inputRef.current?.focus(); return clearFindHighlight; }, []);
  const jump = (q, nextIdx) => {
    const shown = transcriptBlocks.get(sessionId);
    const hits = shown ? findBlocks(shown.blocks, shown.tools, q) : [];
    const wrapped = hits.length ? ((nextIdx % hits.length) + hits.length) % hits.length : 0;
    setMatch({ index: wrapped, count: hits.length });
    clearFindHighlight();
    if (!hits.length) return;
    const row = shown.findRow.current?.(hits[wrapped]);
    if (!row) return;
    row.classList.add('find-active-block');
    row.scrollIntoView({ block: 'center' });
    requestAnimationFrame(() => requestAnimationFrame(() => { if (row.isConnected && row.classList.contains('find-active-block')) row.scrollIntoView({ block: 'center' }); }));
  };
  return (
    <div className="session-find-bar" role="search" aria-label="Find in conversation">
      <Icon name="search" size={14} className="find-icon" />
      <input ref={inputRef} value={query} placeholder="Find in conversation…" aria-label="Find in conversation"
        onChange={e => { const v = e.target.value; setQuery(v); jump(v, 0); }}
        onKeyDown={e => {
          if (e.key === 'Escape') { e.preventDefault(); onClose(); }
          else if (e.key === 'Enter') { e.preventDefault(); jump(query, index + (e.shiftKey ? -1 : 1)); }
        }} />
      {query.trim() && <span className="find-count">{count ? `${index + 1} / ${count}` : '0 results'}</span>}
      <button type="button" className="icon-button" disabled={!count} onClick={() => jump(query, index - 1)} aria-label="Previous match" title="Previous (⇧↵)"><Icon name="chevronUp" size={14} /></button>
      <button type="button" className="icon-button" disabled={!count} onClick={() => jump(query, index + 1)} aria-label="Next match" title="Next (↵)"><Icon name="chevronDown" size={14} /></button>
      <button type="button" className="icon-button" onClick={onClose} aria-label="Close find" title="Close (Esc)"><Icon name="x" size={14} /></button>
    </div>
  );
}

const EMPTY_TRANSCRIPT = emptyTranscript();

function SessionTranscript({ session, finished, baseBlocks, activityKey }) {
  const transcript = useTranscript(session.id) ?? EMPTY_TRANSCRIPT;
  // Escape stops the running turn wherever focus is, unless something on top takes it first.
  useWindowKey(e => {
    if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
    if (document.querySelector('[aria-modal="true"], .popover, .session-find-bar, .sidebar-scrim')) return;
    if (getState().filePaneMax || e.target.closest?.('.file-pane')) {
      e.preventDefault();
      setFilePaneOpen(false);
      return;
    }
    if (e.target.closest?.('input, .terminal-panel') || !(transcript.running || transcript.compacting || activityKey)) return;
    e.preventDefault();
    if (activityKey) setStore({ activityKey: null });
    else stopSession(session.id);
  });
  const empty = transcript.loaded && !transcript.entries.length && !transcript.reply && !transcript.running && !transcript.error && !transcript.notes.length;
  return empty
    ? <div className="code-empty" aria-label="Ready to code"><IrisMark /></div>
    : <Transcript session={session} transcript={transcript} finished={finished} baseBlocks={baseBlocks} />;
}

const SessionDock = memo(function SessionDock({ session }) {
  // Subscribe only to coarse turn/queue fields so streaming deltas never re-render the composer.
  const dock = useTranscript(session.id, t => ({
    running: Boolean(t?.running || t?.compacting),
    pending: (t?.queue?.steers?.length ?? 0) + (t?.queue?.followups?.length ?? 0),
  }));
  const onSubmit = useCallback((text, options) => sendMessage(session.id, text, options), [session.id]);
  const footer = useMemo(() => <ComposerBar session={session} />, [session]);
  return (
    <div className="dock">
      <div className="composer-shell">
        <ConnectionBanner />
        <Composer sessionId={session.id} draftKey={session.id} key={session.id} running={dock.running} pending={dock.pending} autoFocus placeholder={PROMPT}
          onSubmit={onSubmit} footer={footer} />
      </div>
    </div>
  );
});

const toggleTerminal = () => setStore(s => ({ terminalOpen: !s.terminalOpen }));
const selectPanels = s => ({ detailsShown: detailsShown(s), filePaneOpen: s.filePaneOpen, terminalOpen: s.terminalOpen });

function SessionView({ session }) {
  const { detailsShown, filePaneOpen, terminalOpen } = useStore(selectPanels);
  const filePaneMax = useStore(s => s.filePaneMax) && filePaneOpen;
  // Share committed history with the panel, independent of virtual rows and streaming deltas.
  const { entries, notes, loaded } = useTranscript(session.id, t => {
    const { entries, notes, loaded } = t ?? EMPTY_TRANSCRIPT;
    return { entries, notes, loaded };
  });
  useEffect(() => { void loadChangeOriginals(session.id, entries); }, [session.id, entries]);
  const finished = useMemo(() => finishedTools(entries), [entries]);
  const baseBlocks = useMemo(() => committedBlocks(entries, notes, finished), [entries, notes, finished]);
  const activityKey = useStore(s => s.activityKey);
  const activity = activityKey && baseBlocks.stable.find(b => b.key === activityKey);
  useEffect(() => {
    if (loaded && activityKey && !activity) setStore({ activityKey: null });
  }, [loaded, activityKey, activity]);
  useEffect(() => {
    const onOpen = e => openFile(session.id, e.detail);
    window.addEventListener('iris:open-file', onOpen);
    return () => window.removeEventListener('iris:open-file', onOpen);
  }, [session.id]);
  useWindowKey(e => {
    if (e.ctrlKey && e.key === '`') { e.preventDefault(); toggleTerminal(); }
  });
  const [findOpen, setFindOpen] = useState(false);
  const findRequest = useStore(s => s.findRequest?.id === session.id ? s.findRequest : null);
  useEffect(() => { if (findRequest) { setFindOpen(true); setStore({ findRequest: null }); } }, [findRequest]);
  return (
    <div className={`session-view ${filePaneMax ? 'files-max' : ''}`}>
      <div className="session-main">
        {findOpen && <SessionFindBar sessionId={session.id} onClose={() => setFindOpen(false)} />}
        <SessionTranscript session={session} finished={finished} baseBlocks={baseBlocks} activityKey={activityKey} />
        <SessionDock session={session} />
        {terminalOpen && <Suspense fallback={null}><TerminalPanel session={session} /></Suspense>}
      </div>
      {filePaneOpen ? <FilePane key={session.id} session={session} /> : detailsShown && <RightPanel session={session} />}
      {activity && <ActivityPanel key={activityKey} block={activity} session={session} tool={finished[activity.call?.id]} />}
    </div>
  );
}

function ContextPill({ session }) {
  const { context, entries, spent } = useTelemetry(session.id);
  if (!context) return null;
  const percent = Math.round(context.percent);
  return (
    <Trigger width={290} placement="bottom-end" label="Context and token usage" className="header-pill context-pill" title={`Context: ${context.label}`}
      menu={() => <div className="telemetry-popover">
        <div className="telemetry-context"><span>Context</span><span className="telemetry-context-val">{context.label} · {percent}%</span></div>
        <ContextBar percent={percent} />
        <Speed entries={entries} spent={spent} />
      </div>}>
      <span className={`context-ring ${percent > 85 ? 'high' : ''}`} style={{ '--pct': `${Math.max(4, Math.min(100, percent))}%` }} />
      <span>{percent}%</span>
    </Trigger>
  );
}

function Header({ session, sessions, sidebar, view }) {
  const { detailsShown, filePaneOpen, terminalOpen } = useStore(selectPanels);
  const menu = usePopover();
  const [title, setTitle] = useState(null);
  const ancestors = useMemo(() => session ? buildTreeIndex(sessions).pathTo(session.id).slice(0, -1) : [], [sessions, session?.id]);

  if (view === 'map') return null;

  const name = session?.title || 'New conversation';
  const renameBox = session && title !== null && (
    <input
      className="title-input no-drag"
      autoFocus
      value={title}
      onChange={e => setTitle(e.target.value)}
      onBlur={() => {
        setTitle(null);
        if (title.trim() && title !== session.title) {
          renameSession(session.id, title.trim()).catch(e => notify(e.message, 'error'));
        }
      }}
      onKeyDown={e => {
        if (e.key === 'Enter') e.currentTarget.blur();
        if (e.key === 'Escape') setTitle(null);
      }}
    />
  );

  return (
    <header className={`main-head drag ${session ? '' : 'welcome-head'} ${sidebar ? '' : 'no-sidebar'}`}>
      {session ? <>
        {renameBox || (
          <nav className="header-context breadcrumb" aria-label="Session path">
            {ancestors.map(ancestor => (
              <Fragment key={ancestor.id}>
                <button
                  type="button"
                  className="crumb no-drag"
                  title={ancestor.title || 'New conversation'}
                  onClick={() => openSession(ancestor.id)}
                >
                  {ancestor.title || 'New conversation'}
                </button>
                <span className="crumb-sep" aria-hidden="true">›</span>
              </Fragment>
            ))}
            <button
              ref={menu.anchor}
              className="title-button no-drag"
              onClick={menu.toggle}
              aria-expanded={menu.open}
              title={name}
            >
              <span>{name}</span>
              <Icon name="chevronDown" size={12} />
            </button>
          </nav>
        )}
        <Popover anchor={menu.anchor} open={menu.open} onClose={menu.close} placement="bottom-start">
          <SessionMenuItems id={session.id} close={menu.close} onRename={() => setTitle(session.title ?? '')} />
        </Popover>
        <div className="main-tools no-drag">
          <RunningPill session={session} />
          {!detailsShown && <ContextPill session={session} />}
          <button className={`tool-button ${terminalOpen ? 'on' : ''}`} onClick={toggleTerminal} aria-label="Terminal" aria-pressed={terminalOpen} title="Terminal (⌃`)"><Icon name="terminalPanel" size={16} /></button>
          <button className={`tool-button ${filePaneOpen ? 'on' : ''}`} onClick={() => setFilePaneOpen(!filePaneOpen)} aria-label="Files" aria-pressed={filePaneOpen} title="Files"><Icon name="folder" size={16} /></button>
          <button className={`tool-button ${detailsShown ? 'on' : ''}`} onClick={() => setDetailsOpen(!detailsShown)} aria-label="Conversation details" aria-pressed={detailsShown} title="Conversation details"><Icon name="panel" size={16} /></button>
        </div>
      </> : null}
    </header>
  );
}

export function App() {
  const ready = useStore(s => s.ready);
  const view = useStore(s => s.view);
  const activeId = useStore(s => s.activeId);
  const sessions = useStore(s => s.sessions);
  const settingsOpen = useStore(s => s.settingsOpen);
  const notices = useStore(s => s.notices);
  const sidebar = useStore(sidebarShown);
  useEffect(() => { bootstrap().catch(e => notify(e.message, 'error')); }, []);
  useWindowLayout();
  const peek = useStore(s => s.sidebarAuto && s.sidebarPeek);
  useEffect(() => {
    const sync = () => setTimeout(() => document.body.classList.toggle('window-inactive', !document.hasFocus()), 0);
    const activate = () => document.body.classList.remove('window-inactive');
    window.addEventListener('blur', sync); window.addEventListener('focus', activate);
    return () => { window.removeEventListener('blur', sync); window.removeEventListener('focus', activate); };
  }, []);
  useWindowKey(e => {
    if (e.defaultPrevented || e.isComposing) return;
    if (e.key === 'Escape') {
      const { settingsOpen, sidebarAuto, sidebarPeek } = getState();
      if (settingsOpen) { e.preventDefault(); openSettings(false); }
      else if (sidebarAuto && sidebarPeek) { e.preventDefault(); toggleSidebar(); }
      return;
    }
    if (!e.metaKey) return;
    const key = e.key.toLowerCase();
    if (key === 'n') { e.preventDefault(); runCommand('new'); }
    else if (e.shiftKey && key === 'm') { e.preventDefault(); toggleMap({ focusCurrent: true }); }
    else if (key === '\\') { e.preventDefault(); runCommand('sidebar'); }
    else if (key === ',') { e.preventDefault(); runCommand('settings'); }
    else if (!e.shiftKey && !e.altKey && key === 'f') { e.preventDefault(); runCommand('find'); }
  });
  const session = view === 'session' ? sessions.find(s => s.id === activeId) : null;
  useEffect(() => {
    document.title = view === 'map' ? 'Iris — Map' : (session?.title || 'Iris');
  }, [view, session?.title]);
  const connection = useStore(s => s.connection);
  if (!ready) return <div className="app loading">{!connection.connected && <div className="block-error">{connection.message}</div>}</div>;
  const sidebarLabel = sidebar ? 'Hide sidebar' : 'Show sidebar';
  return (
    <div className="app workspace-app">
      <button className="tool-button sidebar-toggle no-drag" onClick={toggleSidebar} aria-expanded={sidebar}
        aria-label={sidebarLabel} title={`${sidebarLabel} (⌘\\)`}>
        <Icon name="sidebarToggle" size={16} />
      </button>
      {sidebar && <Sidebar peek={peek} />}
      {peek && <div className="sidebar-scrim" onClick={toggleSidebar} />}
      <main className="main">
        <Header session={session} sessions={sessions} sidebar={sidebar && !peek} view={view} />
        {view === 'map' ? <SessionMap />
          : session ? <SessionView key={session.id} session={session} />
          : <NewSessionView />}
      </main>
      {settingsOpen && <SettingsPage />}
      <SessionSheets />
      <ConfirmHost />
      <UpdateProgress />
      <div className="toasts">{notices.map(n => <div key={n.id} className={`toast ${n.level}`}><Icon name={n.level === 'error' ? 'alert' : 'check'} size={15} /> <span className="toast-text">{n.message}</span>
        {n.action && <button className="toast-action" onClick={() => { dismissNotice(n.id); n.action.run(); }}>{n.action.label}</button>}</div>)}</div>
    </div>
  );
}
