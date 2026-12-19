// Sidebar grouping is a presentation choice. Conversations without a folder keep
// separate workspaces but share one group.
const baseName = path => String(path ?? '').split('/').filter(Boolean).pop() ?? String(path ?? '');

export function groupSessions(sessions) {
  const groups = new Map();
  for (const session of sessions) {
    const noFolder = session.no_folder === true;
    const key = noFolder ? 'no-folder' : `folder:${session.cwd}`;
    if (!groups.has(key)) groups.set(key, {
      key, noFolder, cwd: noFolder ? undefined : session.cwd,
      project: noFolder ? 'Recents' : baseName(session.cwd), items: [],
    });
    groups.get(key).items.push(session);
  }
  // Groups keep the source order: the most recently used folder first.
  for (const group of groups.values()) group.items.sort((a, b) => (b.updated ?? 0) - (a.updated ?? 0));
  return [...groups.values()];
}

// Pins refer to roots or full folder paths, never to a folder's display name.
// Each root has exactly one place, even if both it and its folder were pinned.
export function sidebarSections(roots, pins) {
  const pinned = [], projects = [], recents = [], rest = [];
  const order = new Map(pins.map((key, i) => [key, i]));
  for (const root of roots) {
    const key = `chat:${root.id}`;
    if (order.has(key)) pinned.push({ key, items: [root] });
    else rest.push(root);
  }
  for (const group of groupSessions(rest)) {
    if (group.noFolder) recents.push(group);
    else if (order.has(group.key)) pinned.push(group);
    else projects.push(group);
  }
  pinned.sort((a, b) => order.get(a.key) - order.get(b.key));
  projects.sort((a, b) => b.items[0].updated - a.items[0].updated);
  return [
    { label: 'Pinned', groups: pinned },
    { label: 'Projects', groups: projects },
    { label: 'Recents', groups: recents, empty: 'No chats' },
  ];
}
