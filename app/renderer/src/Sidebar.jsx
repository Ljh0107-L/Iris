import { memo, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { MenuItem, Popover, useResizable } from './ui.jsx';
import { groupSessions } from './session-groups.js';
import { buildTreeIndex } from './session-tree.js';
import {
  archiveSession,
  askConfirm,
  currentUserName,
  deleteSession,
  forkSession,
  logoutWeb,
  newSession,
  notify,
  openEditSheet,
  openSession,
  openSettings,
  openShare,
  openSpawnSheet,
  renameSession,
  setAppearance,
  toggleMap,
  toggleRequests,
  toggleSidebar,
  useStore,
} from './store.js';

export function SessionMenuItems({ session, close, onRename }) {
  const failed = error => notify(error.message, 'error');
  return <>
    <MenuItem icon="edit" label="Edit details" onClick={() => { close(); openEditSheet(session.id); }} />
    {onRename && <MenuItem icon="edit" label="Rename" onClick={() => { close(); onRename(); }} />}
    <MenuItem icon="plus" label="Spawn child" onClick={() => { close(); openSpawnSheet(session.id, false); }} />
    <MenuItem icon="fork" label="Fork" onClick={() => { close(); forkSession(session.id).catch(failed); }} />
    <MenuItem icon="archive" label={session.archived ? 'Unarchive' : 'Archive'} onClick={() => { close(); archiveSession(session.id, !session.archived).catch(failed); }} />
    <MenuItem icon="trash" label="Delete" className="danger" onClick={() => { close(); askConfirm({ title: 'Delete conversation?', message: session.title || 'New conversation', action: 'Delete', run: () => deleteSession(session.id).catch(failed) }); }} />
  </>;
}

// A menu opened at the pointer (right-click).
const pointAnchor = (x, y) => ({ current: { getBoundingClientRect: () => ({ left: x, right: x, top: y, bottom: y, width: 0, height: 0 }), contains: () => false } });

// A row is drawn again only when its own root conversation or its subtree summary changes.
const SessionRow = memo(function SessionRow({ session, stats, active }) {
  const anchor = useRef(null);
  const [menu, setMenu] = useState(false);
  const [pointMenu, setPointMenu] = useState(null);
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(session.title);
  const rename = () => { setTitle(session.title); setEditing(true); };
  const waiting = stats ? stats.waiting > 0 : session.waiting;
  const running = stats ? stats.running > 0 : session.running;
  const failed = stats ? stats.failed > 0 : session.failed;
  const count = stats ? stats.count : 1;
  const indicator = waiting ? <span className="row-dot attention" title="Waiting for your answer" />
    : running ? <span className="row-dot working" title="Working" />
    : failed ? <span className="row-dot failed" title="Error" />
    : null;
  const name = session.title || 'New conversation';
  return (
    <div className={`session-row ${active ? 'active' : ''} ${session.offline ? 'offline' : ''} ${menu || pointMenu ? 'menu-open' : ''}`} onContextMenu={e => { e.preventDefault(); setMenu(false); setPointMenu(pointAnchor(e.clientX, e.clientY)); }}>
      {editing
        ? <input className="rename-input" autoFocus value={title} onChange={e => setTitle(e.target.value)}
            onBlur={() => { setEditing(false); if (title.trim() && title !== session.title) renameSession(session.id, title.trim()).catch(error => notify(error.message, 'error')); }}
            onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); if (e.key === 'Escape') { setTitle(session.title); setEditing(false); } }} />
        : <button className="session-row-main" onClick={() => openSession(session.id)} onDoubleClick={rename} title={name}>
            <span className="session-title">{name}</span>
            {count > 1 && <span className="branch-count" title={`${count} sessions in tree`}>{count}</span>}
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

function Group({ group, activeRootId, view, statsByRoot, closed = false }) {
  const [open, setOpen] = useState(!closed);
  return (
    <section className="session-group">
      <button className="group-head" onClick={() => setOpen(o => !o)} aria-expanded={open} title={group.noFolder ? 'Conversations without a project folder' : group.cwd}>
        <span className="group-name">{group.project}</span>
        {group.remote && <span className="group-env" title={group.env}>{group.env}</span>}
        <Icon name={open ? 'caretDown' : 'caretRight'} size={12} className="group-caret" />
      </button>
      {open && <div className="group-items">{group.items.map(s => (
        <SessionRow
          key={s.id}
          session={s}
          stats={statsByRoot?.get(s.id)}
          active={view === 'session' && activeRootId === s.id}
        />
      ))}</div>}
    </section>
  );
}

export const Sidebar = memo(function Sidebar({ peek = false }) {
  const appearance = useStore(s => s.appearance);
  const allSessions = useStore(s => s.sessions);
  const activeId = useStore(s => s.activeId);
  const view = useStore(s => s.view);
  const webMode = useStore(s => s.webMode);
  const webHost = useStore(s => s.webHost);
  const webVisitor = useStore(s => s.webVisitor);
  const shareOpen = useStore(s => s.shareOpen);
  const hosts = useStore(s => s.ssh.hosts);
  const shares = useStore(s => s.shares);
  const requests = useStore(s => s.requests);

  const { reqUnread, reqOpen } = useMemo(() => {
    const me = currentUserName({ webMode, webVisitor });
    let unread = 0;
    let open = 0;
    for (const r of requests) {
      if (r.status === 'done' && r.unread && (r.requester || 'Owner') === me) unread += 1;
      if (r.status === 'running' || r.status === 'paused') open += 1;
    }
    return { reqUnread: unread, reqOpen: open };
  }, [requests, webMode, webVisitor]);

  const { shareActive, shareOnline } = useMemo(() => {
    if (webMode) return { shareActive: false, shareOnline: 0 };
    let active = false;
    let online = 0;
    for (const h of hosts) {
      const st = shares[h.name];
      if (st?.active ?? h.share_active) {
        active = true;
        online += st?.online_visitors ?? h.share_online ?? 0;
      }
    }
    return { shareActive: active, shareOnline: online };
  }, [webMode, hosts, shares]);

  const { groups, archived, statsByRoot, activeRootId, runningTotal } = useMemo(() => {
    const active = allSessions.filter(x => !x.archived);
    const archivedList = allSessions.filter(x => x.archived && !x.parent_id);
    const index = buildTreeIndex(active);
    const stats = new Map();
    for (const root of index.roots) {
      stats.set(root.id, index.subtreeStats(root.id));
    }
    // Sort roots by their subtree's most recent activity so child updates bubble their tree up.
    const rootsWithUpdated = index.roots.map(r => ({
      ...r,
      updated: Math.max(r.updated ?? 0, stats.get(r.id)?.latestUpdated ?? 0),
    }));
    const grouped = groupSessions(rootsWithUpdated);
    const currentRoot = activeId ? (index.rootOf(activeId)?.id ?? activeId) : null;
    const running = active.filter(s => s.running).length;
    return {
      groups: grouped,
      archived: archivedList,
      statsByRoot: stats,
      activeRootId: currentRoot,
      runningTotal: running,
    };
  }, [allSessions, activeId]);

  const [sidebarWidth, sidebarHandle] = useResizable('sidebar', 288, 260, 400, 'right');
  return (
    <aside className={`sidebar ${peek ? 'peek' : ''}`} style={{ width: sidebarWidth }}>
      {sidebarHandle}
      <div className="sidebar-top drag">
        {webMode && (
          <div className="web-identity no-drag" title={webVisitor?.name ? `${webHost} · ${webVisitor.name}` : webHost}>
            <span className="presence-dot" />
            <span className="web-identity-host">{webHost || 'Host'}</span>
            {webVisitor?.name && <span className="web-identity-user">{webVisitor.name}</span>}
          </div>
        )}
        <div className="window-tools no-drag">
          <button className="tool-button" onClick={toggleSidebar} aria-label="Hide sidebar" title="Hide sidebar (⌘\)"><Icon name="sidebarToggle" size={18} /></button>
        </div>
      </div>
      <nav className="sidebar-nav">
        <button className={`nav-item new ${view === 'new' ? 'active' : ''}`} onClick={newSession} aria-label="New" title="New conversation (⌘N)">
          <span className="nav-icon"><Icon name="plus" size={22} stroke={1.45} /></span><span>New</span><span className="nav-shortcut">⌘N</span>
        </button>
        <button className={`nav-item map ${view === 'map' ? 'active' : ''}`} onClick={toggleMap} aria-label="Map" aria-pressed={view === 'map'} title="Session Map (⌘⇧M)">
          <span className="nav-icon"><Icon name="map" size={17} stroke={1.7} /></span>
          <span>Map</span>
          {runningTotal > 0 ? (
            <span className="nav-pill" title={`${runningTotal} running`}>
              <span className="tree-dot running" />
              <span>{runningTotal}</span>
            </span>
          ) : (
            <span className="nav-shortcut">⌘⇧M</span>
          )}
        </button>
        <button className={`nav-item requests ${view === 'requests' ? 'active' : ''}`} onClick={toggleRequests} aria-label="Requests" aria-pressed={view === 'requests'} title="Async Requests">
          <span className="nav-icon"><Icon name="requests" size={17} stroke={1.7} /></span>
          <span>Requests</span>
          {reqUnread > 0 ? (
            <span className="nav-pill live" title={`${reqUnread} ready`}>
              <span className="presence-dot" />
              <span>{reqUnread}</span>
            </span>
          ) : reqOpen > 0 ? (
            <span className="nav-pill" title={`${reqOpen} open`}>
              <span className="tree-dot running" />
              <span>{reqOpen}</span>
            </span>
          ) : null}
        </button>
        {!webMode && (
          <button className={`nav-item share ${shareOpen ? 'active' : ''}`} onClick={() => openShare(true)} aria-label="Share" aria-pressed={shareOpen} title="Share remote host">
            <span className="nav-icon"><Icon name="share" size={17} stroke={1.7} /></span>
            <span>Share</span>
            {shareActive && (
              <span className={`nav-pill ${shareOnline > 0 ? 'live' : ''}`} title={shareOnline > 0 ? `${shareOnline} online` : 'Sharing live'}>
                <span className="presence-dot" />
                <span>{shareOnline > 0 ? shareOnline : 'Live'}</span>
              </span>
            )}
          </button>
        )}
      </nav>
      <div className="sidebar-sessions">
        {groups.map(group => <Group key={group.key} group={group} activeRootId={activeRootId} view={view} statsByRoot={statsByRoot} />)}
        {archived.length > 0 && <Group group={{ key: 'archived', project: 'Archived', cwd: 'Archived conversations', items: archived }} activeRootId={activeRootId} view={view} closed />}
      </div>
      <div className="sidebar-foot">
        {webMode ? (
          <button className="nav-item settings-button" onClick={logoutWeb} aria-label="Sign out" title="Sign out">
            <span className="nav-icon"><Icon name="unplug" size={18} stroke={1.6} /></span><span>Sign out</span>
          </button>
        ) : (
          <button className="nav-item settings-button" onClick={() => openSettings(true)} aria-label="Settings" title="Settings (⌘,)"><span className="nav-icon"><Icon name="settings" size={20} stroke={1.6} /></span><span>Settings</span></button>
        )}
        <button className="tool-button appearance-toggle" onClick={() => setAppearance(appearance === 'dark' ? 'light' : 'dark')} aria-label={`Switch to ${appearance === 'dark' ? 'light' : 'dark'} theme`} title={`${appearance === 'dark' ? 'Light' : 'Dark'} appearance`}><Icon name={appearance === 'dark' ? 'sun' : 'moon'} size={15} /></button>
      </div>
    </aside>
  );
});
