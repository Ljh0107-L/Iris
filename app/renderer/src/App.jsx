import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import { Icon, IrisMark } from './Icons.jsx';
import { Sidebar, SessionMenuItems } from './Sidebar.jsx';
import { Composer, ComposerBar, NewSessionTrayHead } from './Composer.jsx';
import { GoalBar } from './GoalBar.jsx';
import { HostBanner } from './Hosts.jsx';
import { Transcript, transcriptBlocks } from './Conversation.jsx';
import { RightPanel, Speed, contextOf } from './RightPanel.jsx';
import { RunningPill } from './TasksUI.jsx';
import { SessionMap } from './SessionMap.jsx';
import { RequestsView } from './RequestsView.jsx';
import { SideChatPane } from './SideChatPane.jsx';
import { SessionSheets } from './SessionSheets.jsx';
import { SettingsPage } from './Settings.jsx';
import { ShareModal } from './ShareModal.jsx';
import { FilePane } from './FilePane.jsx';
import { TerminalPanel } from './TerminalPanel.jsx';
import { Modal, Popover, Spinner, Trigger } from './ui.jsx';
import { UpdateProgress } from './UpdateProgress.jsx';
import { emptyTranscript, findBlocks } from './transcript.js';
import { buildTreeIndex } from './session-tree.js';
import {
  api,
  bootstrap,
  closeConfirm,
  currentUserName,
  dismissNotice,
  getState,
  isSelfPresence,
  loadProviders,
  notify,
  openEditSheet,
  openFile,
  openMap,
  openSession,
  openSettings,
  presenceEntriesForHost,
  presenceHostKey,
  renameSession,
  runCommand,
  sendMessage,
  set as setStore,
  setFilePaneOpen,
  setMineOnlyChat,
  setSideChatOpen,
  setSidebarAuto,
  sidebarShown,
  startSession,
  stopSession,
  syncPresence,
  teamHostKeyOf,
  toggleMap,
  toggleSidebar,
  totalTeamUnread,
  useStore,
} from './store.js';

function ConfirmHost() {
  const confirm = useStore(s => s.confirm);
  if (!confirm) return null;
  return (
    <Modal title={confirm.title} width={400} onClose={closeConfirm} footer={<>
      <button className="button" onClick={closeConfirm}>Cancel</button>
      <button className="button danger-solid" autoFocus onClick={() => { closeConfirm(); confirm.run(); }}>{confirm.action}</button>
    </>}>{confirm.message && <div className="confirm-text">{confirm.message}</div>}</Modal>
  );
}

function useWindowWidth() {
  const [width, setWidth] = useState(() => window.innerWidth);
  useEffect(() => {
    const update = () => setWidth(window.innerWidth);
    window.addEventListener('resize', update);
    return () => window.removeEventListener('resize', update);
  }, []);
  return width;
}

function NewSessionView() {
  const cwd = useStore(s => s.draft.cwd);
  const host = useStore(s => s.draft.host);
  const providers = useStore(s => s.providers.providers);
  const configError = useStore(s => s.configError);
  const home = useStore(s => s.daemon?.home);
  const webMode = useStore(s => s.webMode);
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
              {!webMode && <button type="button" className="button small" onClick={() => api('shell.showInFolder', { path: `${home}/config.toml` })}>Show in Finder</button>}
              <button type="button" className="button small primary" onClick={() => loadProviders()}>Read it again</button>
            </div>
          </div>}
          {!ready && !configError && (webMode
            ? <p className="welcome-start">No models configured on this host.</p>
            : <p className="welcome-start">To start, <button type="button" className="welcome-link" onClick={() => openSettings(true, 'providers')}>add a model</button>.</p>)}
        </div>
        <div className="dock new-session-dock">
          <div className="composer-shell">
            <NewSessionTrayHead />
            <Composer draftKey="new" cwd={cwd} host={host} autoFocus disabled={!ready} placeholder="Ask anything, @ to mention, / for actions" onSubmit={startSession} footer={<ComposerBar />} />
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

function SessionFindBar({ sessionId, onClose }) {
  const [query, setQuery] = useState('');
  const [index, setIndex] = useState(0);
  const [count, setCount] = useState(0);
  const inputRef = useRef(null);
  useEffect(() => { inputRef.current?.focus(); }, []);
  const collect = q => {
    const shown = transcriptBlocks.get(sessionId);
    return shown ? findBlocks(shown.blocks, shown.tools, q) : [];
  };
  const jump = (q, nextIdx) => {
    const hits = collect(q);
    setCount(hits.length);
    document.querySelectorAll('.find-active-block').forEach(el => el.classList.remove('find-active-block'));
    if (!hits.length) { setIndex(0); return; }
    const wrapped = ((nextIdx % hits.length) + hits.length) % hits.length;
    setIndex(wrapped);
    const row = [...document.querySelectorAll('.session-main .transcript-inner > .history-virtual-row')].find(el => el.dataset.historyKey === hits[wrapped]);
    if (!row) return;
    row.classList.add('find-active-block');
    row.scrollIntoView({ block: 'center' });
    requestAnimationFrame(() => requestAnimationFrame(() => { if (row.isConnected && row.classList.contains('find-active-block')) row.scrollIntoView({ block: 'center' }); }));
  };
  useEffect(() => () => { document.querySelectorAll('.find-active-block').forEach(el => el.classList.remove('find-active-block')); }, []);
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

// Escape stops the running turn wherever focus is, unless something on top takes it first.
function useEscapeStops(sessionId, running) {
  useEffect(() => {
    if (!running) return;
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      if (document.querySelector('.modal, .sheet-backdrop, .popover, .session-find-bar, .settings-page')) return;
      if (e.target.closest?.('input, .terminal-panel, .file-pane')) return;
      e.preventDefault();
      stopSession(sessionId);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [sessionId, running]);
}

function TypingBar({ session }) {
  const webMode = useStore(s => s.webMode);
  const webVisitor = useStore(s => s.webVisitor);
  const presence = useStore(s => s.presence);
  const hostKey = webMode ? '__local__' : (session?.host ?? null);
  const entries = presenceEntriesForHost({ presence }, hostKey);
  const typers = entries.filter(e => e.typing_session === session.id && !isSelfPresence(e, { webMode, webVisitor }));
  if (!typers.length) return null;
  const names = typers.length === 1
    ? typers[0].name
    : typers.length === 2
      ? `${typers[0].name} and ${typers[1].name}`
      : `${typers[0].name} and ${typers.length - 1} others`;
  return (
    <div className="typing-bar" role="status">
      <span className="presence-dot" />
      <span>{names} {typers.length === 1 ? 'is' : 'are'} typing…</span>
    </div>
  );
}

function PresencePill({ session }) {
  const webMode = useStore(s => s.webMode);
  const webVisitor = useStore(s => s.webVisitor);
  const presence = useStore(s => s.presence);
  const sessions = useStore(s => s.sessions);
  const hostKey = presenceHostKey({ webMode }, session);
  const entries = presenceEntriesForHost({ presence }, hostKey);
  const selfCtx = { webMode, webVisitor };
  const others = entries.filter(e => !isSelfPresence(e, selfCtx));
  if (!entries.length || (!webMode && !others.length)) return null;
  const hereCount = session ? entries.filter(e => e.session_id === session.id).length : 0;
  const label = session && hereCount > 1 && hereCount < entries.length
    ? `${hereCount} here · ${entries.length} online`
    : `${entries.length} online`;
  const titleOf = sid => sessions.find(s => s.id === sid)?.title || 'Session';
  return (
    <Trigger
      width={280}
      placement="bottom-end"
      label="People online"
      className="header-pill presence-pill"
      title={label}
      menu={close => (
        <div className="presence-popover">
          <div className="presence-popover-head">
            <span>Online</span>
            <span className="presence-popover-count">{entries.length}</span>
          </div>
          <div className="presence-list">
            {entries.map(e => {
              const self = isSelfPresence(e, selfCtx);
              const typing = Boolean(e.typing_session);
              return (
                <div key={e.client_id} className="presence-row">
                  <span className="presence-dot" />
                  <div className="presence-row-main">
                    <div className="presence-name">
                      <span>{e.name}</span>
                      {self && <span className="presence-tag">you</span>}
                      {!self && e.role === 'owner' && <span className="presence-tag">host</span>}
                    </div>
                    {e.session_id ? (
                      <button
                        type="button"
                        className="presence-where link"
                        onClick={() => { close(); openSession(e.session_id); }}
                      >
                        {e.session_id === session?.id ? 'Here' : titleOf(e.session_id)}{typing ? ' · typing…' : ''}
                      </button>
                    ) : (
                      <div className="presence-where">{e.view === 'map' ? 'Map' : 'New session'}</div>
                    )}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}
    >
      <span className="presence-dot" />
      <span>{label}</span>
    </Trigger>
  );
}

function SessionView({ session }) {
  const transcript = useStore(s => s.transcripts[session.id]) ?? emptyTranscript();
  const rightPanel = useStore(s => s.rightPanel);
  const filePaneOpen = useStore(s => s.filePaneOpen);
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const terminalOpen = useStore(s => s.terminalOpen);
  const filePaneMax = useStore(s => s.filePaneMax) && filePaneOpen;
  useEffect(() => {
    const onOpen = e => openFile(session.id, e.detail);
    window.addEventListener('iris:open-file', onOpen);
    return () => window.removeEventListener('iris:open-file', onOpen);
  }, [session.id]);
  useEffect(() => {
    const onKey = e => { if (e.ctrlKey && e.key === '`') { e.preventDefault(); setStore(s => ({ terminalOpen: !s.terminalOpen })); } };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  const [findOpen, setFindOpen] = useState(false);
  const findRequest = useStore(s => s.findRequest?.id === session.id ? s.findRequest : null);
  useEffect(() => { if (findRequest) { setFindOpen(true); setStore({ findRequest: null }); } }, [findRequest]);
  useEscapeStops(session.id, transcript.running || transcript.compacting);
  const pending = transcript.queue.steers.length + transcript.queue.followups.length;
  const placeholder = session.offline ? `Waiting for ${session.host}`
    : transcript.asks.length ? 'Answer above, or type what to do instead'
    : transcript.running ? '↵ to send now · ⇥ to queue · esc to stop' : 'Ask anything, @ to mention, / for actions';
  const empty = transcript.loaded && !transcript.entries.length && !transcript.reply && !transcript.running && !transcript.error && !transcript.notes.length;
  return (
    <div className={`session-view ${filePaneMax ? 'files-max' : ''}`}>
      <div className="session-main">
        {findOpen && <SessionFindBar sessionId={session.id} onClose={() => setFindOpen(false)} />}
        {empty ? <div className="code-empty" aria-label="Ready to code"><IrisMark /></div>
          : <Transcript session={session} transcript={transcript} />}
        <div className="dock">
          <div className="composer-shell">
            <ConnectionBanner />
            {session.host && <HostBanner name={session.host} />}
            <GoalBar sessionId={session.id} goal={transcript.goal} />
            <TypingBar session={session} />
            <Composer sessionId={session.id} draftKey={session.id} key={session.id} running={transcript.running && !session.offline} pending={pending} autoFocus placeholder={placeholder}
              disabled={!!session.offline} onSubmit={(text, options) => sendMessage(session.id, text, options)} footer={<ComposerBar session={session} />} />
          </div>
        </div>
        {terminalOpen && <TerminalPanel session={session} />}
      </div>
      {filePaneOpen ? <FilePane key={session.id} session={session} />
        : sideChatOpen ? <SideChatPane key={`side-${session.id}`} session={session} />
        : rightPanel && <RightPanel session={session} />}
    </div>
  );
}

function ContextPill({ session }) {
  const reported = useStore(s => s.transcripts[session.id]?.context);
  const entries = useStore(s => s.transcripts[session.id]?.entries);
  const spent = useStore(s => s.transcripts[session.id]?.spent);
  const rightPanel = useStore(s => s.rightPanel);
  const filePaneOpen = useStore(s => s.filePaneOpen);
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const context = contextOf(reported);
  if ((rightPanel && !filePaneOpen && !sideChatOpen) || !context) return null;
  const percent = Math.round(context.percent);
  return (
    <Trigger width={290} placement="bottom-end" label="Context and token usage" className="header-pill context-pill" title={`Context: ${context.label}`}
      menu={() => <div className="telemetry-popover">
        <div className="telemetry-context"><span>Context</span><span className="telemetry-context-val">{context.label} · {percent}%</span></div>
        <div className={`context-bar ${percent > 100 ? 'over' : percent >= 80 ? 'high' : ''}`} role="meter" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, percent)} aria-label="Context window used"><span style={{ width: `${Math.max(1, Math.min(100, percent))}%` }} /></div>
        <Speed entries={entries ?? []} spent={spent} />
      </div>}>
      <span className={`context-ring ${percent > 85 ? 'high' : ''}`} style={{ '--pct': `${Math.max(4, Math.min(100, percent))}%` }} />
      <span>{percent}%</span>
    </Trigger>
  );
}

function Header({ session, view }) {
  const sessions = useStore(s => s.sessions);
  const rightPanel = useStore(s => s.rightPanel);
  const filePaneOpen = useStore(s => s.filePaneOpen);
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const terminalOpen = useStore(s => s.terminalOpen);
  const webMode = useStore(s => s.webMode);
  const webVisitor = useStore(s => s.webVisitor);
  const mineOnlyChat = useStore(s => s.mineOnlyChat);
  const presence = useStore(s => s.presence);
  const requests = useStore(s => s.requests);
  const entries = useStore(s => (session ? s.transcripts[session.id]?.entries : null));
  const teamUnread = useStore(s => (session ? (s.teamUnread[teamHostKeyOf(s, session)] ?? 0) : totalTeamUnread(s)));
  const hasRemoteHost = useStore(s => s.ssh.hosts.some(h => h.status === 'connected'));
  const showWelcomeTeam = webMode || hasRemoteHost || teamUnread > 0 || sideChatOpen;
  const detailsShown = rightPanel && !filePaneOpen && !sideChatOpen;
  const sidebar = useStore(sidebarShown);
  const anchor = useRef(null);
  const [menu, setMenu] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [title, setTitle] = useState('');

  const showMineSwitch = useMemo(() => {
    if (!session) return false;
    if (webMode || mineOnlyChat) return true;
    const me = currentUserName({ webMode, webVisitor });
    const hostKey = presenceHostKey({ webMode }, session);
    if (presenceEntriesForHost({ presence }, hostKey).length > 1) return true;
    if (entries?.some(e => e.entry?.role === 'user' && ((e.entry.sender && e.entry.sender !== me) || (e.entry.for_users ?? []).some(u => u && u !== me)))) {
      return true;
    }
    return requests.some(r => r.session_id === session.id && (r.requester || 'Owner') !== me);
  }, [session, webMode, webVisitor, mineOnlyChat, presence, entries, requests]);

  const chain = useMemo(() => {
    if (!session) return [];
    const index = buildTreeIndex(sessions);
    return index.pathTo(session.id);
  }, [sessions, session?.id]);

  if (view === 'map' || view === 'requests') {
    if (sidebar) return null;
    return (
      <div className="map-floating-sidebar-btn no-drag">
        <button className="tool-button" onClick={toggleSidebar} aria-label="Show sidebar" title="Show sidebar (⌘\)">
          <Icon name="sidebarToggle" size={18} />
        </button>
      </div>
    );
  }

  const name = session?.title || 'New conversation';
  const rootId = chain[0]?.id ?? session?.id ?? null;
  const renameBox = session && (
    <input
      className="title-input no-drag"
      autoFocus
      value={title}
      onChange={e => setTitle(e.target.value)}
      onBlur={() => {
        setRenaming(false);
        if (title.trim() && title !== session.title) {
          renameSession(session.id, title.trim()).catch(e => notify(e.message, 'error'));
        }
      }}
      onKeyDown={e => {
        if (e.key === 'Enter') e.currentTarget.blur();
        if (e.key === 'Escape') setRenaming(false);
      }}
    />
  );

  return (
    <header className={`main-head drag ${session ? '' : 'welcome-head'} ${sidebar ? '' : 'no-sidebar'}`}>
      {!sidebar && <div className="window-tools no-drag"><button className="tool-button" onClick={toggleSidebar} aria-label="Show sidebar"><Icon name="sidebarToggle" size={18} /></button></div>}
      {session ? <>
        {renaming ? renameBox : (
          <nav className="header-context breadcrumb" aria-label="Session path">
            {chain.length > 1 && chain.slice(0, -1).map(ancestor => (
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
              ref={anchor}
              className="title-button no-drag"
              onClick={() => setMenu(m => !m)}
              aria-expanded={menu}
              title={name}
            >
              <span>{name}</span>
              <Icon name="chevronDown" size={12} />
            </button>
          </nav>
        )}
        <Popover anchor={anchor} open={menu} onClose={() => setMenu(false)} width={220} placement="bottom-start">
          <SessionMenuItems session={session} close={() => setMenu(false)} onRename={() => { setTitle(session.title); setRenaming(true); }} />
        </Popover>
        <div className="main-tools no-drag">
          <PresencePill session={session} />
          {showMineSwitch && (
            <div className="head-seg" role="tablist" aria-label="Message filter">
              <button
                type="button"
                role="tab"
                aria-selected={!mineOnlyChat}
                className={!mineOnlyChat ? 'on' : ''}
                onClick={() => setMineOnlyChat(false)}
              >
                All
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={mineOnlyChat}
                className={mineOnlyChat ? 'on' : ''}
                onClick={() => setMineOnlyChat(true)}
              >
                Mine
              </button>
            </div>
          )}
          <RunningPill session={session} />
          <ContextPill session={session} />
          <button
            type="button"
            className="header-pill head-action-pill hide-mobile"
            onClick={() => openEditSheet(session.id)}
            aria-label="Edit session"
            title="Edit title"
          >
            <Icon name="edit" size={13} />
            <span>Edit</span>
          </button>
          <button
            type="button"
            className="header-pill head-action-pill hide-mobile"
            onClick={() => openMap({ focusId: rootId })}
            aria-label="Open in Map"
            title="Open in Session Map (⌘⇧M)"
          >
            <Icon name="map" size={14} />
            <span>Map</span>
          </button>
          <button
            type="button"
            className={`header-pill head-action-pill side-chat-pill ${sideChatOpen ? 'on' : teamUnread > 0 ? 'unread' : ''}`}
            onClick={() => setSideChatOpen(!sideChatOpen)}
            aria-label="Side Chat"
            aria-pressed={sideChatOpen}
            title="Side Chat (Ask aside & Team chat)"
          >
            <Icon name="sideChat" size={14} />
            <span>Side Chat</span>
            {!sideChatOpen && teamUnread > 0 && <span className="side-chat-badge">{teamUnread}</span>}
          </button>
          <button className={`tool-button hide-mobile ${terminalOpen ? 'on' : ''}`} onClick={() => setStore({ terminalOpen: !terminalOpen })} aria-label="Terminal" aria-pressed={terminalOpen} title="Terminal (⌃`)"><Icon name="terminalPanel" size={16} /></button>
          <button className={`tool-button hide-mobile ${filePaneOpen ? 'on' : ''}`} onClick={() => setFilePaneOpen(!filePaneOpen)} aria-label="Files" aria-pressed={filePaneOpen} title="Files"><Icon name="folder" size={16} /></button>
          <button className={`tool-button ${detailsShown ? 'on' : ''}`} onClick={() => setStore({ rightPanel: !detailsShown, filePaneOpen: false, filePaneMax: false, sideChatOpen: false })} aria-label="Conversation details" aria-pressed={detailsShown} title="Conversation details"><Icon name="panel" size={16} /></button>
        </div>
      </> : (webMode || showWelcomeTeam) ? (
        <div className="main-tools no-drag">
          {webMode && <PresencePill session={null} />}
          {showWelcomeTeam && (
            <button
              type="button"
              className={`header-pill head-action-pill side-chat-pill ${sideChatOpen ? 'on' : teamUnread > 0 ? 'unread' : ''}`}
              onClick={() => setSideChatOpen(!sideChatOpen, 'team')}
              aria-label="Team Chat"
              aria-pressed={sideChatOpen}
              title="Team Chat"
            >
              <Icon name="sideChat" size={14} />
              <span>Team</span>
              {!sideChatOpen && teamUnread > 0 && <span className="side-chat-badge">{teamUnread}</span>}
            </button>
          )}
        </div>
      ) : null}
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
  const width = useWindowWidth();
  const sideChatOpen = useStore(s => s.sideChatOpen);
  const sideOpen = useStore(s => s.sideChatOpen || (s.view === 'session' && (s.rightPanel || s.filePaneOpen)));
  const peek = useStore(s => s.sidebarAuto && s.sidebarPeek);
  useEffect(() => setSidebarAuto(width < (sideOpen ? 1180 : 860)), [width, sideOpen]);
  useEffect(() => {
    const sync = () => setTimeout(() => document.body.classList.toggle('window-inactive', !document.hasFocus()), 0);
    const activate = () => document.body.classList.remove('window-inactive');
    window.addEventListener('blur', sync); window.addEventListener('focus', activate);
    return () => { window.removeEventListener('blur', sync); window.removeEventListener('focus', activate); };
  }, []);
  useEffect(() => {
    const onKey = e => {
      if (e.metaKey && e.key.toLowerCase() === 'n') { e.preventDefault(); runCommand('new'); }
      else if (e.metaKey && e.shiftKey && e.key.toLowerCase() === 'm') { e.preventDefault(); toggleMap(); }
      else if (e.metaKey && e.key === '\\') { e.preventDefault(); runCommand('sidebar'); }
      else if (e.metaKey && e.key === ',') { e.preventDefault(); runCommand('settings'); }
      else if (e.metaKey && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') { e.preventDefault(); runCommand('find'); }
      else if (e.key === 'Escape' && !e.defaultPrevented && getState().settingsOpen && !document.querySelector('.modal')) { e.preventDefault(); openSettings(false); }
      else if (e.key === 'Escape' && getState().sidebarAuto && getState().sidebarPeek) { e.preventDefault(); toggleSidebar(); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);
  const session = view === 'session' ? sessions.find(s => s.id === activeId) : null;
  const webMode = useStore(s => s.webMode);
  const webHost = useStore(s => s.webHost);
  const hostsShareKey = useStore(s => s.ssh.hosts.map(h => `${h.name}:${h.status}:${h.share_active ? 1 : 0}`).join('|'));
  const sharesActiveKey = useStore(s => Object.entries(s.shares).map(([k, v]) => `${k}:${v?.active ? 1 : 0}`).join('|'));
  useEffect(() => {
    if (ready) syncPresence();
  }, [ready, view, activeId, webMode, hostsShareKey, sharesActiveKey]);
  useEffect(() => {
    const base = webMode && webHost ? `Iris · ${webHost}` : 'Iris';
    document.title = view === 'map' ? `${base} — Map`
      : view === 'requests' ? `${base} — Requests`
      : (session?.title || base);
  }, [view, session?.title, webMode, webHost]);
  const connection = useStore(s => s.connection);
  if (!ready) return <div className="app loading">{!connection.connected && <div className="block-error">{connection.message}</div>}</div>;
  return (
    <div className="app workspace-app">
      {sidebar && <Sidebar peek={peek} />}
      {peek && <div className="sidebar-scrim" onClick={toggleSidebar} />}
      <main className="main">
        <Header session={session} view={view} />
        {view === 'map' ? <SessionMap />
          : view === 'requests' ? <RequestsView />
          : session ? <SessionView key={session.id} session={session} />
          : <NewSessionView />}
      </main>
      {view !== 'session' && sideChatOpen && <SideChatPane session={null} />}
      {settingsOpen && <SettingsPage />}
      <ShareModal />
      <SessionSheets />
      <ConfirmHost />
      <UpdateProgress />
      <div className="toasts">{notices.map(n => <div key={n.id} className={`toast ${n.level}`}><Icon name={n.level === 'error' ? 'alert' : 'check'} size={15} /> <span className="toast-text">{n.message}</span>
        {n.action && <button className="toast-action" onClick={() => { dismissNotice(n.id); n.action.run(); }}>{n.action.label}</button>}</div>)}</div>
    </div>
  );
}
