// Both sidebars belong to the window. Session-local files and activity temporarily cover details.
export const detailsShown = s => s.rightPanel && !s.filePaneOpen && !s.activityKey;

/** The panels that are remembered, as they are when nothing was opened. */
export const CLOSED = { activityKey: null, filePaneOpen: false, filePaneMax: false, terminalOpen: false, terminalHeight: 280 };

/** Whose panels are on screen: the conversation shown, or '' for the views that show none (new conversation, map). */
export const paneOwner = state => state.view === 'session' && state.activeId ? state.activeId : '';

/** What changes in the store on going to `next` ({ view, activeId }): the panels open now are kept for the
    conversation left, and the one arrived at shows the ones it had. */
export function switchPanes(state, next) {
  const from = paneOwner(state);
  const to = paneOwner({ ...state, ...next });
  if (from === to) return {};
  const kept = Object.fromEntries(Object.keys(CLOSED).map(key => [key, state[key]]));
  return { panes: { ...state.panes, [from]: kept }, ...CLOSED, ...state.panes?.[to] };
}

/** `panes` without the conversations that are gone. */
export function prunePanes(panes, sessions) {
  // Usually only a few conversations have been opened, even when the list is long.
  const missing = new Set(Object.keys(panes ?? {}));
  missing.delete('');
  for (const session of sessions) {
    if (!missing.size) return panes;
    missing.delete(session.id);
  }
  if (!missing.size) return panes;
  const kept = { ...panes };
  for (const id of missing) delete kept[id];
  return kept;
}
