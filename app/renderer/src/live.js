// The state of one conversation, updated from irisd's events. It mirrors
// src/daemon/live.rs, so a snapshot and the events after it agree.

const TOOL_OUTPUT_CHARS = 20000;

export const emptyLive = () => ({
  entries: [], reply: null, tools: {}, queue: { steers: [], followups: [] }, running: false,
  turn_started_at: null, retry: null, compacting: false, context: null, notes: [],
  asks: [], goal: null, tasks: { tasks: [], finished: 0, failed: 0 }, agents: {},
  spent: { input: 0, cached: 0, output: 0 },
});
const spend = (spent, event) => ({ input: spent.input + event.input, cached: spent.cached + event.cached, output: spent.output + event.output });

/** A conversation as the interface holds it: irisd's state plus where its events stand. */
export const emptyTranscript = () => ({ ...emptyLive(), seq: 0, loaded: false, error: null });
export const fromSnapshot = snapshot => ({ ...emptyLive(), ...snapshot.live, seq: snapshot.seq, loaded: true, error: null });

function appendProse(reply, type, text) {
  const last = reply.blocks.at(-1);
  const blocks = last?.type === type
    ? [...reply.blocks.slice(0, -1), { ...last, text: last.text + text }]
    : [...reply.blocks, { type, text }];
  return { ...reply, blocks };
}

function appendArguments(reply, { index, name, delta }) {
  const at = reply.blocks.findIndex(b => b.type === 'tool_call' && b.index === index);
  if (at < 0) return { ...reply, blocks: [...reply.blocks, { type: 'tool_call', index, name, arguments: delta }] };
  const blocks = reply.blocks.slice();
  blocks[at] = { ...blocks[at], name: blocks[at].name || name, arguments: blocks[at].arguments + delta };
  return { ...reply, blocks };
}

const without = (object, key) => {
  if (!(key in object)) return object;
  const { [key]: _, ...rest } = object;
  return rest;
};

const note = (state, kind, text, now) => ({
  ...state, notes: [...state.notes, { kind, text, after: state.entries.at(-1)?.id ?? 0, at: now }],
});

export function applyEvent(state, event, now = Date.now()) {
  const replyOf = () => state.reply ?? { started_at: now, blocks: [] };
  switch (event.type) {
    case 'turn_start': return { ...state, running: true, turn_started_at: now };
    case 'entry': {
      const { id, at, entry } = event.entry;
      const next = { ...state, entries: [...state.entries, { id, at, entry }] };
      if (entry.role === 'assistant') next.reply = null;
      if (entry.role === 'tool_result') next.tools = without(state.tools, entry.call_id);
      if (entry.role === 'user' && entry.kind === 'shell') next.tools = {};
      return next;
    }
    // What the server last reported no longer describes the replaced history.
    case 'history': return { ...state, entries: event.entries, reply: null, tools: {}, notes: [], context: null };
    case 'request': return { ...state, reply: null, retry: null };
    case 'text_delta': return { ...state, reply: appendProse(replyOf(), 'text', event.text) };
    case 'thinking_delta': return { ...state, reply: appendProse(replyOf(), 'thinking', event.text) };
    case 'tool_args_delta': return { ...state, reply: appendArguments(replyOf(), event) };
    case 'tool_start': return { ...state, tools: { ...state.tools, [event.id]: { name: event.name, summary: event.summary, output: '', started_at: now } } };
    case 'command_output': {
      const tool = state.tools[event.id];
      if (!tool) return state;
      return { ...state, tools: { ...state.tools, [event.id]: { ...tool, output: (tool.output + event.chunk).slice(-TOOL_OUTPUT_CHARS) } } };
    }
    case 'tool_end': {
      const tool = state.tools[event.id];
      return tool ? { ...state, tools: { ...state.tools, [event.id]: { ...tool, output: event.output } } } : state;
    }
    case 'usage': return { ...state, context: { input: event.input, output: event.output, window: event.context_window } };
    case 'retry': return { ...state, reply: null, retry: { reason: event.reason, attempt: event.attempt, max: event.max, delay_ms: event.delay_ms, at: now } };
    case 'compact_start': return { ...state, compacting: true };
    case 'compact_end': return { ...state, compacting: false, retry: null };
    case 'notice': return note(state, 'notice', event.text, now);
    case 'error': return note(state, 'error', event.text, now);
    case 'asks': return { ...state, asks: event.asks };
    case 'goal': return { ...state, goal: event.goal };
    case 'tasks': return {
      ...state, tasks: { tasks: event.tasks, finished: event.finished, failed: event.failed },
      // What is no longer listed is forgotten.
      agents: Object.fromEntries(Object.entries(state.agents).filter(([id]) => event.tasks.some(task => task.id === id))),
    };
    case 'spent': return { ...state, spent: spend(state.spent, event) };
    case 'agent': return {
      ...state, agents: { ...state.agents, [event.id]: applyEvent(state.agents[event.id] ?? emptyLive(), event.event, now) },
      // What a subagent uses is part of what the conversation uses.
      ...(event.event.type === 'spent' ? { spent: spend(state.spent, event.event) } : {}),
    };
    case 'queue': return { ...state, queue: { steers: event.steers, followups: event.followups } };
    case 'turn_end': return { ...state, running: false, turn_started_at: null, reply: null, tools: {}, retry: null, compacting: false };
    default: return state;
  }
}
