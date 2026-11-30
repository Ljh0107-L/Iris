// Sidebar grouping is a presentation choice. Conversations without a folder keep
// separate workspaces but share one group per machine.
const baseName = path => String(path ?? '').split('/').filter(Boolean).pop() ?? String(path ?? '');

export function groupSessions(sessions) {
  const groups = new Map();
  for (const session of sessions) {
    const noFolder = session.no_folder === true;
    const host = session.host ?? 'local';
    const key = JSON.stringify(noFolder ? [host, 'no-folder'] : [host, 'folder', session.cwd]);
    if (!groups.has(key)) groups.set(key, {
      key, noFolder, cwd: noFolder ? undefined : session.cwd,
      project: noFolder ? 'No folder' : baseName(session.cwd),
      env: session.host ?? '', remote: host !== 'local', items: [],
    });
    groups.get(key).items.push(session);
  }
  // Groups keep the source order: the most recently used folder first.
  for (const group of groups.values()) group.items.sort((a, b) => (b.updated ?? 0) - (a.updated ?? 0));
  return [...groups.values()];
}
