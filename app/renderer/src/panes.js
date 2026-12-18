// Which panels are open belongs to the conversation on screen: the file pane, the details, the side chat and
// the terminal opened in one conversation stay closed in the others, and are there again on coming back.
// What belongs to the window stays as it is everywhere: the list of conversations, and how tall the terminal is.

/** The panels that are remembered, as they are when nothing was opened. */
export const CLOSED = { rightPanel: false, filePaneOpen: false, filePaneMax: false, sideChatOpen: false, sideChatTab: 'ask', terminalOpen: false };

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
  const ids = new Set(sessions.map(session => session.id));
  const kept = Object.entries(panes ?? {}).filter(([owner]) => owner === '' || ids.has(owner));
  return kept.length === Object.keys(panes ?? {}).length ? panes : Object.fromEntries(kept);
}
