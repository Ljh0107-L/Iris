import { memo, useCallback, useEffect, useMemo, useState } from 'react';
import { Icon } from '../Icons.jsx';
import { MenuItem, Popover, pointAnchor, useResizable } from '../ui.jsx';
import { RunningRim } from './RunningRim.jsx';
import { sidebarSections } from './session-groups.js';
import { buildTreeIndex } from './session-tree.js';
import {
  forkSession,
  newSession,
  notify,
  openSession,
  openSettings,
  renameSession,
  requestArchive,
  requestRemove,
  setAppearance,
  toggleMap,
  useStore,
} from '../store.js';

const PIN_KEY = 'iris.sidebar.pins';
function readPins() {
  try {
    const pins = JSON.parse(localStorage.getItem(PIN_KEY));
    if (Array.isArray(pins)) return pins.filter(key => typeof key === 'string');
  } catch { /* Keep pins in this window if storage is unavailable. */ }
  return [];
}

function PinItem({ pinned, onClick }) {
  return <MenuItem icon={pinned ? 'unpin' : 'pin'} label={pinned ? 'Unpin' : 'Pin'} onClick={onClick} />;
}

/** Shared by the row's context menu and the conversation title. */
export function SessionMenuItems({ id, close, onRename, children }) {
  return <>
    <MenuItem icon="edit" label="Rename" onClick={() => { close(); onRename(); }} />
    <MenuItem icon="fork" label="Fork" onClick={() => { close(); forkSession(id).catch(error => notify(error.message, 'error')); }} />
    {children}
    <div className="menu-rule" role="separator" />
    <MenuItem icon="trash" label="Remove" className="danger" onClick={() => { close(); requestRemove(id); }} />
  </>;
}

// A row takes only what it shows, as plain values: with many conversations at work the list changes several
// times a second, and rows whose title and state are unchanged are not drawn again.
const SessionRow = memo(function SessionRow({ id, title, waiting, running, failed, active, pinned, togglePin }) {
  const [menu, setMenu] = useState(null);
  const close = () => setMenu(null);
  const [draft, setDraft] = useState(null); // the new title while it is being typed
  const rename = () => setDraft(title);
  const save = () => {
    setDraft(null);
    if (draft.trim() && draft !== title) renameSession(id, draft.trim()).catch(error => notify(error.message, 'error'));
  };
  const indicator = waiting ? <span className="row-dot attention" title="Waiting for your answer" />
    : failed && !running ? <span className="row-dot failed" title="Error" />
    : null;
  const name = title || 'New conversation';
  return (
    <div className={`session-row ${active ? 'active' : ''} ${menu ? 'menu-open' : ''}`} onContextMenu={e => {
      if (draft !== null) return;
      e.preventDefault();
      setMenu(pointAnchor(e.clientX, e.clientY));
    }}>
      {running && <RunningRim />}
      {draft !== null
        ? <input className="rename-input" autoFocus value={draft} onChange={e => setDraft(e.target.value)} onBlur={save}
            onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); if (e.key === 'Escape') setDraft(null); }} />
        : <button className="session-row-main" aria-current={active ? 'page' : undefined} aria-busy={running} onClick={() => openSession(id)} onDoubleClick={rename} title={name}>
            <span className="session-title">{name}</span>
            {indicator && <span className="session-indicator">{indicator}</span>}
          </button>}
      {draft === null && <button className="row-archive" onClick={() => requestArchive(id)} aria-label="Archive" title="Archive"><Icon name="archive" size={15} /></button>}
      {menu && <Popover anchor={menu} open onClose={close}>
        <SessionMenuItems id={id} close={close} onRename={rename}>
          <PinItem pinned={pinned} onClick={() => { close(); togglePin(`chat:${id}`); }} />
        </SessionMenuItems>
      </Popover>}
    </div>
  );
});

function Group({ group, activeRootId, pinned, togglePin }) {
  const [open, setOpen] = useState(true);
  const [menu, setMenu] = useState(null);
  const close = () => setMenu(null);
  const rows = open && group.items.map(({ id, title, stats }) => (
    <SessionRow key={id} id={id} title={title} active={activeRootId === id}
      waiting={stats.waiting > 0} running={stats.running > 0} failed={stats.failed > 0}
      pinned={pinned && !group.cwd} togglePin={togglePin} />
  ));
  if (!group.cwd) return rows;
  return (
    <div className="session-group">
      <button className="group-head" onClick={() => setOpen(o => !o)} aria-expanded={open} title={group.cwd}
        onContextMenu={e => { e.preventDefault(); setMenu(pointAnchor(e.clientX, e.clientY)); }}>
        {!open && group.items.some(row => row.stats.running) && <RunningRim />}
        <Icon name={open ? 'folderOpen' : 'folder'} size={16} stroke={1.6} className="project-icon" />
        <Icon name={open ? 'caretDown' : 'caretRight'} size={16} className="project-caret" />
        <span className="group-name">{group.project}</span>
      </button>
      {open && <div className="group-items">{rows}</div>}
      {menu && <Popover anchor={menu} open onClose={close}>
        <PinItem pinned={pinned} onClick={() => { close(); togglePin(group.key); }} />
      </Popover>}
    </div>
  );
}

function SidebarSection({ section: { label, groups, empty }, activeRootId, togglePin }) {
  const [open, setOpen] = useState(true);
  if (!groups.length && !empty) return null;
  return <section className="sidebar-section" aria-label={label}>
    <button className="section-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
      {!open && groups.some(group => group.items.some(row => row.stats.running)) && <RunningRim />}
      {label}<Icon name={open ? 'caretDown' : 'caretRight'} size={13} />
    </button>
    {open && (groups.length ? groups.map(group => (
      <Group key={group.key} group={group} activeRootId={activeRootId} pinned={label === 'Pinned'} togglePin={togglePin} />
    )) : <div className="sidebar-empty">{empty}</div>)}
  </section>;
}

export const Sidebar = memo(function Sidebar({ peek = false }) {
  const appearance = useStore(s => s.appearance);
  const allSessions = useStore(s => s.sessions);
  const activeId = useStore(s => s.activeId);
  const view = useStore(s => s.view);
  const [pins, setPins] = useState(readPins);
  const togglePin = useCallback(key => {
    setPins(prev => prev.includes(key) ? prev.filter(p => p !== key) : [key, ...prev]);
  }, []);
  useEffect(() => {
    try { localStorage.setItem(PIN_KEY, JSON.stringify(pins)); } catch { /* in-memory only */ }
  }, [pins]);

  // Archived conversations are not listed here: Settings has them, under Archived chats.
  const { sections, index } = useMemo(() => {
    const shown = allSessions.filter(x => !x.archived);
    const index = buildTreeIndex(shown);
    // Sort roots by their subtree's most recent activity so child updates bubble their tree up.
    const roots = index.roots.map(root => {
      const stats = index.subtreeStats(root.id);
      return { ...root, stats, updated: stats.latestUpdated };
    });
    return { sections: sidebarSections(roots, pins), index };
  }, [allSessions, pins]);
  const activeRootId = view === 'session' ? index.rootOf(activeId)?.id : null;

  const [sidebarWidth, sidebarHandle] = useResizable('sidebar', 275, 240, 520, 'right');
  return (
    <aside className={`sidebar ${peek ? 'peek' : ''}`} style={{ width: sidebarWidth }}>
      {sidebarHandle}
      <div className="sidebar-top drag" />
      <nav className="sidebar-nav" aria-label="Iris">
        <button className={`nav-item new ${view === 'new' ? 'active' : ''}`} onClick={newSession} aria-label="New chat" title="New chat (⌘N)">
          <span className="nav-icon"><Icon name="compose" size={16} /></span><span>New chat</span><span className="nav-shortcut">⌘N</span>
        </button>
        <button className={`nav-item map ${view === 'map' ? 'active' : ''}`} onClick={toggleMap} aria-label="Map" aria-pressed={view === 'map'} title="Session Map (⌘⇧M)">
          <span className="nav-icon"><Icon name="map" size={16} /></span>
          <span>Map</span>
          <span className="nav-shortcut">⌘⇧M</span>
        </button>
      </nav>
      <div className="sidebar-sessions">
        {sections.map(section => <SidebarSection key={section.label} section={section} activeRootId={activeRootId} togglePin={togglePin} />)}
      </div>
      <div className="sidebar-foot">
        <button className="nav-item settings-button" onClick={() => openSettings(true)} aria-label="Settings" title="Settings (⌘,)"><span className="nav-icon"><Icon name="settings" size={16} stroke={1.6} /></span><span>Settings</span></button>
        <button className="tool-button appearance-toggle" onClick={() => setAppearance(appearance === 'dark' ? 'light' : 'dark')} aria-label={`Switch to ${appearance === 'dark' ? 'light' : 'dark'} theme`} title={`${appearance === 'dark' ? 'Light' : 'Dark'} appearance`}><Icon name={appearance === 'dark' ? 'sun' : 'moon'} size={15} /></button>
      </div>
    </aside>
  );
});
