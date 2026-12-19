// Settings → Archived chats: the conversations taken out of the sidebar, to bring back or delete.
import { useMemo } from 'react';
import { groupSessions } from '../sessions/session-groups.js';
import { archivedRoots, dayLabel } from '../sessions/session-tree.js';
import { archiveSession, askConfirm, deleteSession, notify, useStore } from '../store.js';

const failed = error => notify(error.message, 'error');

function ArchivedRow({ session }) {
  const name = session.title || 'New conversation';
  const under = session.sessions - 1;
  const remove = () => askConfirm({
    title: 'Delete conversation?',
    message: under > 0 ? `"${name}" and the ${under === 1 ? 'session' : `${under} sessions`} under it will be deleted.` : name,
    action: 'Delete',
    run: () => deleteSession(session.id).catch(failed),
  });
  return (
    <li className="row-card archived-chat" aria-label={name}>
      <div className="row-head">
        <div className="row-identity">
          <span className="row-name" title={name}>{name}</span>
          {session.sessions > 1 && <span className="branch-count" title={`${session.sessions} sessions in tree`}>{session.sessions}</span>}
        </div>
        <div className="row-actions">
          <span className="archived-when" title={new Date(session.updated).toLocaleString()}>{dayLabel(session.updated)}</span>
          <button type="button" className="button small" onClick={() => archiveSession(session.id, false).catch(failed)}>Unarchive</button>
          <button type="button" className="button small danger" onClick={remove}>Delete</button>
        </div>
      </div>
    </li>
  );
}

export function ArchivedChatsPage() {
  const sessions = useStore(s => s.sessions);
  // By folder, as the sidebar lists conversations: the folder is a heading, not a caption on every row.
  const groups = useMemo(
    () => groupSessions(archivedRoots(sessions).map(({ session, count, updated }) => ({ ...session, updated, sessions: count }))),
    [sessions],
  );
  if (!groups.length) return <section className="section" aria-label="Archived chats"><div className="archived-empty">No archived chats</div></section>;
  return groups.map(group => (
    <section key={group.key} className="section" aria-label={group.project}>
      <h2 className="archived-folder" title={group.noFolder ? 'Conversations without a project folder' : group.cwd}>{group.project}</h2>
      <ul className="rows">{group.items.map(session => <ArchivedRow key={session.id} session={session} />)}</ul>
    </section>
  ));
}
