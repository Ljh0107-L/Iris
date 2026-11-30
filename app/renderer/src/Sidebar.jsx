import { memo, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { MenuItem, Popover, useResizable } from './ui.jsx';
import { groupSessions } from './session-groups.js';
import { archiveSession, askConfirm, deleteSession, forkSession, newSession, notify, openSession, openSettings, renameSession, setAppearance, toggleSidebar, useStore } from './store.js';

export function SessionMenuItems({ session, close, onRename }) {
  const failed = error => notify(error.message, 'error');
  return <>
    <MenuItem icon="edit" label="Rename" onClick={() => { close(); onRename(); }} />
    <MenuItem icon="fork" label="Fork" onClick={() => { close(); forkSession(session.id).catch(failed); }} />
    <MenuItem icon="archive" label={session.archived ? 'Unarchive' : 'Archive'} onClick={() => { close(); archiveSession(session.id, !session.archived).catch(failed); }} />
    <MenuItem icon="trash" label="Delete" className="danger" onClick={() => { close(); askConfirm({ title: 'Delete conversation?', message: session.title || 'New conversation', action: 'Delete', run: () => deleteSession(session.id).catch(failed) }); }} />
  </>;
}

// A menu opened at the pointer (right-click).
const pointAnchor = (x, y) => ({ current: { getBoundingClientRect: () => ({ left: x, right: x, top: y, bottom: y, width: 0, height: 0 }), contains: () => false } });

// A row is drawn again only when its own conversation changes: a status change in one conversation arrives
// as a new list, and there can be hundreds of rows.
const SessionRow = memo(function SessionRow({ session, active }) {
  const anchor = useRef(null);
  const [menu, setMenu] = useState(false);
  const [pointMenu, setPointMenu] = useState(null);
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(session.title);
  const rename = () => { setTitle(session.title); setEditing(true); };
  const indicator = session.waiting ? <span className="row-dot attention" title="Waiting for your answer" />
    : session.running ? <span className="row-dot working" title="Working" /> : null;
  const name = session.title || 'New conversation';
  return (
    <div className={`session-row ${active ? 'active' : ''} ${session.offline ? 'offline' : ''} ${menu || pointMenu ? 'menu-open' : ''}`} onContextMenu={e => { e.preventDefault(); setMenu(false); setPointMenu(pointAnchor(e.clientX, e.clientY)); }}>
      {editing
        ? <input className="rename-input" autoFocus value={title} onChange={e => setTitle(e.target.value)}
            onBlur={() => { setEditing(false); if (title.trim() && title !== session.title) renameSession(session.id, title.trim()).catch(error => notify(error.message, 'error')); }}
            onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); if (e.key === 'Escape') { setTitle(session.title); setEditing(false); } }} />
        : <button className="session-row-main" onClick={() => openSession(session.id)} onDoubleClick={rename} title={name}>
            <span className="session-title">{name}</span>
            {indicator && <span className="session-indicator">{indicator}</span>}
          </button>}
      <button ref={anchor} className="row-more" onClick={() => setMenu(m => !m)} aria-label="Conversation actions"><Icon name="more" size={16} /></button>
      <Popover anchor={anchor} open={menu} onClose={() => setMenu(false)} width={200} placement="bottom-end">
        <SessionMenuItems session={session} close={() => setMenu(false)} onRename={rename} />
      </Popover>
      {pointMenu && <Popover anchor={pointMenu} open onClose={() => setPointMenu(null)} width={200} placement="bottom-start">
        <SessionMenuItems session={session} close={() => setPointMenu(null)} onRename={rename} />
      </Popover>}
    </div>
  );
});

function Group({ group, activeId, view, closed = false }) {
  const [open, setOpen] = useState(!closed);
  return (
    <section className="session-group">
      <button className="group-head" onClick={() => setOpen(o => !o)} aria-expanded={open} title={group.noFolder ? 'Conversations without a project folder' : group.cwd}>
        <span className="group-name">{group.project}</span>
        {group.remote && <span className="group-env" title={group.env}>{group.env}</span>}
        <Icon name={open ? 'caretDown' : 'caretRight'} size={12} className="group-caret" />
      </button>
      {open && <div className="group-items">{group.items.map(s => <SessionRow key={s.id} session={s} active={view === 'session' && activeId === s.id} />)}</div>}
    </section>
  );
}

export const Sidebar = memo(function Sidebar({ peek = false }) {
  const appearance = useStore(s => s.appearance);
  const sessions = useStore(s => s.sessions.filter(x => !x.archived));
  const archived = useStore(s => s.sessions.filter(x => x.archived));
  const activeId = useStore(s => s.activeId);
  const view = useStore(s => s.view);
  const groups = useMemo(() => groupSessions(sessions), [sessions]);
  const [sidebarWidth, sidebarHandle] = useResizable('sidebar', 288, 260, 400, 'right');
  return (
    <aside className={`sidebar ${peek ? 'peek' : ''}`} style={{ width: sidebarWidth }}>
      {sidebarHandle}
      <div className="sidebar-top drag">
        <div className="window-tools">
          <button className="tool-button" onClick={toggleSidebar} aria-label="Hide sidebar" title="Hide sidebar (⌘\)"><Icon name="sidebarToggle" size={18} /></button>
        </div>
      </div>
      <nav className="sidebar-nav">
        <button className={`nav-item new ${view === 'new' ? 'active' : ''}`} onClick={newSession} aria-label="New" title="New conversation (⌘N)">
          <span className="nav-icon"><Icon name="plus" size={22} stroke={1.45} /></span><span>New</span><span className="nav-shortcut">⌘N</span>
        </button>
      </nav>
      <div className="sidebar-sessions">
        {groups.map(group => <Group key={group.key} group={group} activeId={activeId} view={view} />)}
        {archived.length > 0 && <Group group={{ key: 'archived', project: 'Archived', cwd: 'Archived conversations', items: archived }} activeId={activeId} view={view} closed />}
      </div>
      <div className="sidebar-foot">
        <button className="nav-item settings-button" onClick={() => openSettings(true)} aria-label="Settings" title="Settings (⌘,)"><span className="nav-icon"><Icon name="settings" size={20} stroke={1.6} /></span><span>Settings</span></button>
        <button className="tool-button appearance-toggle" onClick={() => setAppearance(appearance === 'dark' ? 'light' : 'dark')} aria-label={`Switch to ${appearance === 'dark' ? 'light' : 'dark'} theme`} title={`${appearance === 'dark' ? 'Light' : 'Dark'} appearance`}><Icon name={appearance === 'dark' ? 'sun' : 'moon'} size={15} /></button>
      </div>
    </aside>
  );
});
