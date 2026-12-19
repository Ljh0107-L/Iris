// Turns a conversation (irisd's history entries and the reply being written)
// into the blocks the conversation view draws.

import { callHunks, LIVE_ARGS_LIMIT } from './diffs.js';
export { emptyTranscript } from './live.js';

// A rough token count, used only to show progress while a reply streams.
const CJK = /[\u3000-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af\uf900-\ufaff\uff00-\uffef]/g;
export const estimateTokens = text => { const cjk = (text.match(CJK) ?? []).length; return cjk + (text.length - cjk) / 4; };
export function formatTokens(n) {
  if (n == null) return '—';
  if (n < 1000) return String(n);
  if (n < 999_500) return `${Number((n / 1e3).toFixed(n < 10_000 ? 1 : 0))}K`;
  if (n < 999_950_000) return `${Number((n / 1e6).toFixed(1))}M`;
  return `${Number((n / 1e9).toFixed(2))}B`;
}

const ABORT_TEXT = /^(?:error:\s*)?(?:this |the )?(?:operation|request)(?: was)? (?:aborted|cancelled|canceled)\b|^(?:aborted|cancelled|canceled|aborterror)\b/i;
export const isAbortText = text => ABORT_TEXT.test(String(text ?? '').trim());
const isStreamInterruption = text => /\bterminated\b|stream (?:ended|disconnected|was interrupted)|socket hang up|other side closed/i.test(String(text ?? ''));

// Provider failures arrive as "401: {json}", "401 {json}", "429 Too Many Requests", "Error: 404 …",
// "OpenAI API error (401): {json}" or "unexpected status 401 Unauthorized: …". Read the status and the provider's own sentence out of them and
// say what went wrong in a few words; `fix` names what helps: Settings (key, credit, model, address) or
// compacting (context too long). Unrecognised text gives null and is shown as it came.
const firstText = (...values) => values.find(v => typeof v === 'string' && v.trim())?.trim() ?? '';
export function providerFailure(raw) {
  const text = String(raw ?? '').trim();
  if (!text || isAbortText(text) || isStreamInterruption(text)) return null;
  const head = /^(?:[A-Za-z]*Error:\s*)?(\d{3})(?:\s+status code)?(?:\s*[:\-–]\s*|\s+|$)([\s\S]*)$/.exec(text)
    ?? /\b(?:status(?: code)?|HTTP(?:\/[\d.]+)?)\s*:?\s*(\d{3})\b(?:\s+[A-Z][A-Za-z ]*?)?\s*[:\-–]?\s*([\s\S]*)$/i.exec(text)
    ?? /\berror \((\d{3})\)\s*[:\-–]?\s*([\s\S]*)$/i.exec(text);
  const status = head ? Number(head[1]) : null;
  const rest = head ? head[2].trim() : text;
  let detail = rest, code = '', type = '';
  const json = rest.indexOf('{');
  if (json >= 0) {
    try {
      const body = JSON.parse(rest.slice(json));
      const error = body?.error && typeof body.error === 'object' ? body.error : body;
      detail = firstText(error?.message, typeof body?.error === 'string' ? body.error : null, body?.detail, body?.msg, body?.message, rest.slice(0, json).replace(/[:\s]+$/, ''));
      code = String(error?.code ?? body?.code ?? ''); type = String(error?.type ?? body?.type ?? '');
    } catch { /* not JSON after all: keep the text */ }
  }
  const words = `${code} ${type} ${detail}`.toLowerCase();
  const kind = /insufficient[_ ]quota|billing|credit balance|exceeded your current quota|payment required/.test(words) || status === 402 ? 'credit'
    : status === 401 || /invalid[_ ]api[_ ]key|incorrect api key|invalid x-api-key|authentication[_ ]error|unauthori[sz]ed/.test(words) ? 'auth'
    : /context[_ ]length|context window|maximum context|prompt is too long|too many tokens|input is too long/.test(words) ? 'context'
    : status === 403 || /permission[_ ]denied|permission_error|forbidden/.test(words) ? 'access'
    : status === 404 || /model[_ ]not[_ ]found|no such model|model .*does not exist|not_found_error/.test(words) ? 'model'
    : status === 429 || /rate[_ ]limit|too many requests/.test(words) ? 'rate'
    : status === 529 || /overloaded/.test(words) ? 'overloaded'
    : status >= 500 ? 'server'
    : !status && /\b(?:ECONNREFUSED|ENOTFOUND|EAI_AGAIN|ETIMEDOUT|ECONNRESET)\b|fetch failed|getaddrinfo|network error/i.test(text) ? 'network'
    : status ? 'other' : null;
  if (!kind) return null;
  const fix = ['auth', 'credit', 'access', 'model', 'network'].includes(kind) ? 'settings' : null;
  // A bare HTTP reason phrase ("Too Many Requests") only repeats the title.
  const phrase = /^(?:bad request|unauthori[sz]ed|payment required|forbidden|not found|too many requests|internal server error|bad gateway|service unavailable|gateway time-?out)\.?$/i.test(detail);
  return { kind, status, detail: phrase ? '' : detail, fix };
}
export function failureTitle(failure) {
  const title = {
    auth: 'The provider rejected the API key',
    credit: 'The provider account has run out of credit',
    access: 'The provider refused access to this model',
    model: 'The provider doesn’t offer this model',
    context: 'The conversation is too long for this model',
    rate: 'Too many requests: the provider asked to slow down',
    overloaded: 'The provider is overloaded',
    server: 'The provider had an internal error',
    network: 'Couldn’t reach the provider',
    other: 'The provider returned an error',
  }[failure.kind];
  return failure.status ? `${title} (${failure.status})` : title;
}

// Tool names as the conversation view speaks of them.
const SHOWN_NAMES = { read_file: 'read', write_file: 'write', edit_file: 'edit', exec_command: 'bash' };
export const shownToolName = name => SHOWN_NAMES[name] ?? name;

// The one argument worth showing while the model is still writing a call:
// which file, or which command.
const PARTIAL = /"(path|file_path|command|cmd|query|url|pattern)"\s*:\s*"((?:[^"\\]|\\.)*)/;
export function partialArguments(text) {
  try { const value = JSON.parse(text || '{}'); return value && typeof value === 'object' ? value : {}; } catch { /* still being written */ }
  const found = PARTIAL.exec(text ?? '');
  if (!found) return {};
  let value = found[2];
  try { value = JSON.parse(`"${value}"`); } catch { /* cut inside an escape */ }
  return { [found[1]]: value };
}

// The Codex toolset names the command `cmd`; keep the original arguments for replay and Find.
export const commandOf = args => args.command ?? args.cmd;
// History, the live tail and the review share the same immutable call (and cached diff).
const calls = new WeakMap();
function toCall(block, turnKey, liveId) {
  const previous = calls.get(block);
  const id = liveId ?? block.id;
  if (previous?.turnKey === turnKey && previous.id === id) return previous;
  const name = shownToolName(block.name);
  const raw = block.arguments ?? '';
  const text = liveId && (name === 'write' || name === 'edit') ? raw.slice(0, LIVE_ARGS_LIMIT) : raw;
  const call = { id, name, tool: block.name, arguments: partialArguments(text), turnKey,
    ...(liveId ? { writing: true, rawArgs: raw } : {}) };
  calls.set(block, call);
  return call;
}

const STOPPED = /^(Interrupted by the user|Not run:|Not completed:|Not asked:|No answer:)/;
const resultStatus = entry => !entry.is_error ? 'done' : STOPPED.test(entry.output) ? 'cancelled' : 'error';
const content = (text, images) => ({
  content: text ? [{ type: 'text', text }] : [],
  ...(images?.length ? { images: images.map(i => ({ data: i.data, mimeType: i.media_type, label: i.label ?? null })) } : {}),
});

// A running command can print many times without changing a single historical result.
export function finishedTools(entries) {
  const tools = {};
  for (const { entry } of entries) {
    if (entry.role === 'tool_result') tools[entry.call_id] = {
      status: resultStatus(entry), result: content(entry.output, entry.images),
      ...(entry.original != null ? { original: entry.original } : {}),
    };
  }
  return tools;
}

/** What each call did, by call id: finished ones from history, the rest from what is running. */
export function toolStates(t, finished = finishedTools(t.entries)) {
  if (!Object.keys(t.tools).length) return finished;
  const tools = { ...finished };
  for (const [id, running] of Object.entries(t.tools)) {
    if (!tools[id]) tools[id] = { status: 'running', startedAt: running.started_at, result: content(running.output) };
  }
  return tools;
}

// A command you ran yourself: "$ command" and what it printed.
export function shellRun(text) {
  const found = /\n\$ (.*)\n([\s\S]*)$/.exec(`\n${text.slice(text.indexOf('$ '))}`);
  return found ? { command: found[1], output: found[2].trimEnd() } : { command: text, output: '' };
}

// Older sessions recorded the original text before an expanded command.
const COMMAND = /^<command>(.*)<\/command>\n[\s\S]*$/;

// Messages carry attached files as a trailing list of paths.
const ATTACHED = /(?:^|\n\n)Attached files:\n((?:- .+(?:\n|$))+)$/;

// A cron fire injected by src/daemon/cron.rs: a structured block the timeline renders.
const CRON_EVENT = /^<cron_event\s+([^>]*)>\n([\s\S]*?)\n<\/cron_event>$/;
export function parseCronEvent(text) {
  const match = CRON_EVENT.exec(text);
  if (!match) return null;
  const attrs = {};
  for (const attr of match[1].matchAll(/(\w+)="([^"]*)"/g)) attrs[attr[1]] = attr[2];
  const task = /<task>\n([\s\S]*?)\n<\/task>/.exec(match[2])?.[1] ?? match[2];
  return { id: attrs.id ?? '', name: attrs.name ?? 'Scheduled task', schedule: attrs.schedule ?? '', firedAt: attrs.fired_at ?? '', task: task.trim() };
}

// An update-restart resume prompt injected by src/daemon/update_resume.rs.
const UPDATE_RESTART = /^<update_restart\s+version="([^"]*)">\n([\s\S]*?)\n<\/update_restart>$/;
function parseUpdateRestart(text) {
  const match = UPDATE_RESTART.exec(text);
  return match ? { version: match[1], text: match[2].trim() } : null;
}

function userBlock(id, at, entry) {
  let text = COMMAND.exec(entry.text)?.[1] ?? entry.text;
  let files = [];
  // An update restart resumes an interrupted session: its own quiet timeline row.
  const restart = parseUpdateRestart(text);
  if (restart) {
    return { kind: 'update_restart', key: `update:${id}`, restart, entryId: id, at };
  }
  // A cron fire is a scheduled wake-up, shown as its own quiet timeline row.
  const cron = parseCronEvent(text);
  if (cron) {
    return { kind: 'cron_fire', key: `cron:${id}`, cron, entryId: id, at };
  }
  // A fork's first message is its task in a wrapper meant for the model.
  const forked = /^\[You are now a fork[\s\S]*?<task>\n([\s\S]*)\n<\/task>$/.exec(text);
  if (forked) text = forked[1];
  const attached = ATTACHED.exec(text);
  if (attached) { files = attached[1].trim().split('\n').map(line => line.replace(/^- /, '')); text = text.slice(0, attached.index); }
  return {
    kind: 'user',
    key: `u${id}`,
    text,
    files,
    images: (entry.images ?? []).map(i => ({ data: i.data, mimeType: i.media_type })),
    entryId: id,
    at,
    ...(entry.kind === 'steer' ? { steer: true } : {}),
  };
}

// Calls with a card or timeline row of their own instead of a folded step.
const CARDS = { update_plan: 'todo', ask_user: 'ask', spawn_session: 'session_spawn', spawn_agent: 'session_spawn', send_message: 'session_send' };

// ask_user joins question/answer pairs with a blank line. Both fields can span lines.
export function questionAnswers(call, tool) {
  const pairs = [...resultText(tool).trimEnd().matchAll(/(?:^|\n\n)Q: ([\s\S]*?)\nA: ([\s\S]*?)(?=\n\nQ: |$)/g)];
  if (pairs.length) return pairs.map(([, question, answer]) => [question, answer]);
  const questions = call.arguments?.questions;
  const skipped = tool?.status === 'done' ? 'Not answered' : 'Cancelled';
  return Array.isArray(questions) ? questions.filter(q => typeof q?.question === 'string').map(q => [q.question, skipped]) : [];
}

// News that reaches a conversation between your messages: background commands that ended (src/tasks.rs) and
// messages other sessions sent with send_message (src/daemon/hub.rs). Conversations written by earlier versions
// also hold `<session_event>` blocks, the reports child sessions used to send by themselves, and news of the
// subagents that ran inside a conversation: both are still read.
const SESSION_MESSAGE = /^<session_message from="([^"]*)" title="([^"]*)">\n([\s\S]*?)\n?<\/session_message>$/gm;
const TASK_NEWS = /^<task id="([^"]*)" kind="(command|subagent)" state="(\w+)"(?: status="([^"]*)")? title="([^"]*)">\n([\s\S]*?)\n?<\/task>$/gm;
const SESSION_EVENT = /^<session_event id="([^"]*)" title="([^"]*)" kind="([^"]*)" by="([^"]*)" model="([^"]*)">\n([\s\S]*?)\n?<\/session_event>$/gm;

function parseSessionEventBody(raw) {
  const userMessage = /<user_message>\n([\s\S]*?)\n<\/user_message>/.exec(raw)?.[1] ?? '';
  const message = /<message>\n([\s\S]*?)\n<\/message>/.exec(raw)?.[1] ?? '';
  const summary = raw
    .replace(/<user_message>\n[\s\S]*?\n<\/user_message>/g, '')
    .replace(/<message>\n[\s\S]*?\n<\/message>/g, '')
    .trim();
  return { summary, userMessage, message };
}

export function parseNews(text) {
  const source = String(text ?? '');
  const found = [];
  for (const m of source.matchAll(TASK_NEWS)) {
    const [, id, kind, state, status, title, body] = m;
    found.push({ index: m.index, id, kind, state, status: status ?? '', title, body });
  }
  for (const m of source.matchAll(SESSION_MESSAGE)) {
    const [, id, title, body] = m;
    found.push({ index: m.index, id, kind: 'session_message', state: 'done', status: '', title, body, message: body.trim() });
  }
  for (const m of source.matchAll(SESSION_EVENT)) {
    const [, id, title, eventKind, by, model, raw] = m;
    const { summary, userMessage, message } = parseSessionEventBody(raw);
    const state = eventKind === 'failed' ? 'failed'
      : eventKind === 'stopped' || eventKind === 'removed' ? 'stopped'
      : eventKind === 'intervened' || eventKind === 'spawned' ? 'running'
      : 'done';
    found.push({
      index: m.index,
      id,
      kind: 'session_event',
      eventKind,
      by,
      model,
      state,
      status: '',
      title,
      body: raw,
      summary,
      userMessage,
      message,
    });
  }
  found.sort((a, b) => a.index - b.index);
  return found.map(({ index: _, ...item }) => item);
}

export function newsLabel(news) {
  const { kind, state, body, eventKind } = news;
  if (kind === 'session_message') return 'Received a message from';
  if (kind === 'session_event') {
    return {
      report: 'From',
      failed: 'Failed',
      stopped: 'Stopped',
      removed: 'Removed',
      spawned: 'Started',
      intervened: 'Stepped into',
      reparented: 'Reassigned',
    }[eventKind] ?? 'From';
  }
  if (kind === 'subagent') return { running: 'Checking on child', done: 'From', failed: 'Failed', stopped: 'Stopped' }[state];
  if (state === 'running') return body.startsWith('The text you asked') ? 'Watched output appeared' : 'Checking on';
  return { done: 'Command finished', failed: 'Command failed', stopped: 'Command stopped' }[state];
}
/** A command's news without the lines that only help the model find the log. */
export const commandNews = news => news.body.replace(/^Full output: .*\n/m, '').replace(/^The end of its output:\n/m, '').trim();
/** What a child session reported, from the news that carried it. */
export const reportOf = news => news.message || /<report>\n([\s\S]*)\n<\/report>/.exec(news.body)?.[1] || news.body.trim();

// Both history and the live tail group adjacent calls until a visible block separates them.
function blockWriter(out, pending = null, baseOffset = 0) {
  let group = pending && { ...pending, calls: pending.calls.slice() };
  function flush() {
    if (group) out.push(group);
    group = null;
  }
  function push(block) {
    flush();
    out.push(block);
  }
  function addCall(key, call) {
    group ??= { kind: 'tools', key: `g${key}`, calls: [] };
    group.calls.push(call);
  }
  function note(n) {
    flush();
    const failure = n.kind === 'error' ? providerFailure(n.text) : null;
    out.push({ kind: n.kind === 'error' ? 'error' : 'notice', key: `n${n.at}-${baseOffset + out.length}`, text: n.text, ...(failure ? { failure } : {}) });
  }
  return { flush, push, addCall, note, get pending() { return group; } };
}

function appendFooter(blocks, turn, tools) {
  if (!turn.calls.length) return;
  const changes = changesOf([{ role: 'assistant', content: turn.calls }], tools);
  if (changes.length) blocks.push({ kind: 'changes', key: turn.key, changes });
}

// Task news opens its own turn only when it arrives at rest. Both the transcript and
// the file pane use these boundaries, including when an older turn is reviewed.
function* turnEntries(entries) {
  let over = false;
  for (const row of entries) {
    const { entry } = row;
    const user = entry.role === 'user';
    const opens = user && entry.kind === 'task' && over;
    const starts = opens || (user && ['input', 'delegated', 'cron', 'shell', 'summary'].includes(entry.kind));
    yield { ...row, starts, opens };
    if (entry.role === 'assistant') over = !entry.blocks.some(b => b.type === 'tool_call');
    else if (entry.role === 'tool_result' || (user && entry.kind === 'task')) over = false;
    else if (user && entry.kind === 'interrupted') over = true;
  }
}

/**
 * Processes committed `entries` and `notes` once so streaming deltas (`reply`)
 * do not re-parse every historical tool call and note on every animation frame.
 */
export function committedBlocks(entries, rawNotes, tools) {
  const blocks = [];
  const writer = blockWriter(blocks);
  const { push, flush } = writer;
  const newTurn = key => ({ key: `changes:${key}`, calls: [] });
  let turn = newTurn('start');
  const startTurn = id => {
    flush();
    appendFooter(blocks, turn, tools);
    turn = newTurn(id);
  };
  let nextNote = 0;
  const notesThrough = id => {
    while (rawNotes[nextNote]?.after <= id) writer.note(rawNotes[nextNote++]);
  };
  const addCall = (key, call, at) => {
    turn.calls.push(call);
    const card = CARDS[call.tool];
    if (card === 'todo') return push({ kind: 'todos', key: `todo:${call.id}`, call: { ...call, arguments: { todos: todosOf(call.arguments) } } });
    if (card) return push({ kind: card, key: `${card}:${call.id}`, call, at });
    writer.addCall(key, call);
  };
  notesThrough(0);
  for (const { id, at, entry, starts, opens } of turnEntries(entries)) {
    if (entry.role === 'user') {
      const startsMessage = ['input', 'delegated', 'cron'].includes(entry.kind);
      if (starts) startTurn(id);
      if (entry.kind === 'task') {
        if (!opens) flush();
        parseNews(entry.text).forEach((news, i) => push({ kind: 'news', key: `news${id}-${i}`, entryId: id, at, news, ...(opens && !i ? { opens } : {}) }));
      } else if (startsMessage || entry.kind === 'steer') {
        push(userBlock(id, at, entry));
      } else if (entry.kind === 'shell') {
        push({ kind: 'shell', key: `s${id}`, entryId: id, ...shellRun(entry.text) });
      } else if (entry.kind === 'interrupted') {
        push({ kind: 'notice', key: `i${id}`, text: 'Interrupted' });
      } else if (entry.kind === 'summary') {
        push({ kind: 'compaction', key: `c${id}`, entryId: id, summary: entry.text });
      } else if (/instruction files (changed|were removed)/.test(entry.text)) push({ kind: 'notice', key: `m${id}`, text: 'Project instructions changed' });
    } else if (entry.role === 'assistant') {
      entry.blocks.forEach((block, i) => {
        if (block.type === 'text') {
          if (!block.text.trim()) return;
          push({ kind: 'text', key: `t${id}-${i}`, entryId: id, text: block.text });
        } else if (block.type === 'thinking') {
          if (block.text.trim()) push({ kind: 'thinking', key: `k${id}-${i}`, entryId: id, text: block.text.trim() });
        } else if (block.type === 'tool_call') {
          addCall(`${id}-${i}`, toCall(block, turn.key), at);
        }
      });
    }
    notesThrough(id);
  }
  // Keep any trailing contiguous STEP run uncollapsed so live reply steps merge identically,
  // while all earlier blocks keep stable object identities across streaming frames.
  let split = blocks.length;
  while (split > 0 && STEP.has(blocks[split - 1].kind)) split--;
  return {
    stable: collapseWork(blocks.slice(0, split)),
    tailSteps: blocks.slice(split),
    rawPrefixCount: split,
    pendingGroup: writer.pending,
    turn,
    remainingNotes: rawNotes.slice(nextNote),
  };
}

/** Appends live shell tools, streaming reply blocks, trailing notes and final turn footer. */
export function finishDisplayBlocks(base, reply, runningTools, running, tools) {
  const tail = base.tailSteps.slice();
  const { push, addCall, note, flush } = blockWriter(tail, base.pendingGroup, base.rawPrefixCount);
  // A command you are running now.
  for (const [callId, runningTool] of Object.entries(runningTools)) {
    if (runningTool.name === 'shell') push({ kind: 'shell', key: callId, command: runningTool.summary, output: runningTool.output, running: true });
  }
  // Calls of the reply being written have no id yet.
  reply?.blocks.forEach((block, i) => {
    const last = i === reply.blocks.length - 1;
    const key = `live-${reply.started_at}-${i}`;
    if (block.type === 'text') { if (block.text.trim()) push({ kind: 'text', key, text: block.text, streaming: true }); }
    else if (block.type === 'thinking') { if (block.text.trim()) push({ kind: 'thinking', key, text: block.text.trim(), streaming: last }); }
    else if (!CARDS[block.name]) {
      addCall(key, toCall(block, base.turn.key, key));
    }
  });
  base.remainingNotes.forEach(note);
  flush();
  if (!running) appendFooter(tail, base.turn, tools);
  const collapsedTail = collapseWork(tail);
  return collapsedTail.length ? [...base.stable, ...collapsedTail] : base.stable;
}

/** Blocks: your messages, the agent's text and thinking, and groups of consecutive tool calls. */
export function displayBlocks(t, tools = toolStates(t)) {
  return finishDisplayBlocks(committedBlocks(t.entries, t.notes, tools), t.reply, t.tools, t.running, tools);
}

// Live deltas cannot introduce a new turn or a plan. Resolve historical plans
// and group identities once per committed history, then reconcile just the tail.
export function streamBlocks(base, state, tools, previous) {
  const continuing = previous?.base === base;
  let prefix = previous?.prefix, plan = previous?.plan;
  if (!continuing) {
    prefix = listsAtTurnEnd(base.stable);
    plan = prefix.at(-1)?.kind === 'todos' ? prefix.at(-1) : null;
    if (plan) prefix = prefix.slice(0, -1);
  }
  const tail = finishDisplayBlocks({ ...base, stable: [] }, state.reply, state.tools, state.running, tools);
  if (plan) tail.splice(tail.at(-1)?.kind === 'changes' ? tail.length - 1 : tail.length, 0, plan);
  let blocks;
  if (continuing) {
    blocks = prefix.concat(retainWorkKeys(previous.blocks.slice(prefix.length), tail));
  } else {
    blocks = retainWorkKeys(previous?.blocks ?? [], prefix.concat(tail));
    prefix = blocks.slice(0, prefix.length);
  }
  return { base, blocks, prefix, plan };
}

function todosOf(args) {
  const plan = args.plan ?? args.todos;
  if (!Array.isArray(plan)) return [];
  return plan.filter(item => typeof (item?.step ?? item?.content) === 'string')
    .map(item => ({ content: item.step ?? item.content, status: item.status }));
}

// The text a block shows, opened or folded, for Find in conversation.
const resultText = tool => (tool?.result?.content ?? []).map(c => c?.text ?? '').join('\n');
const callText = (call, tools) => [call.name, ...Object.values(call.arguments ?? {}).map(v => typeof v === 'string' ? v : JSON.stringify(v) ?? ''), resultText(tools[call.id])].join('\n');

export function blockSearchText(block, tools = {}) {
  switch (block.kind) {
    case 'user': return [block.text, ...(block.files ?? [])].join('\n');
    case 'cron_fire': return `${block.cron.name} ${block.cron.schedule}\n${block.cron.task}`;
    case 'update_restart': return `Iris updated to ${block.restart.version}\n${block.restart.text}`;
    case 'text': case 'thinking': case 'notice': case 'error': return block.text ?? '';
    case 'news': return [newsLabel(block.news), block.news.title, block.news.userMessage, block.news.message, block.news.summary].filter(Boolean).join('\n');
    case 'shell': return `${block.command}\n${block.output}`;
    case 'compaction': return block.summary ?? '';
    case 'work': return block.items.map(item => blockSearchText(item, tools)).join('\n');
    case 'tools': return block.calls.map(call => callText(call, tools)).join('\n');
    default: return block.call ? callText(block.call, tools) : '';
  }
}
// Keys of the blocks that contain `query`, in reading order.
export function findBlocks(blocks, tools, query) {
  const clean = String(query ?? '').trim().toLowerCase();
  return clean ? blocks.filter(block => blockSearchText(block, tools).toLowerCase().includes(clean)).map(block => block.key) : [];
}

// Claude-style: consecutive steps (reasoning and tool calls) fold into one expandable line. Text written
// to you is never folded: it stays in the conversation between the groups. A lone reasoning block keeps
// its plain "Thought" row.
const STEP = new Set(['thinking', 'tools']);
export function collapseWork(blocks) {
  const out = [];
  for (let i = 0; i < blocks.length;) {
    if (!STEP.has(blocks[i].kind)) { out.push(blocks[i++]); continue; }
    let j = i;
    while (j < blocks.length && STEP.has(blocks[j].kind)) j++;
    const run = blocks.slice(i, j);
    // Keep the group identity when hidden reasoning is inserted before its first call when the reply ends.
    const firstCall = run.find(b => b.kind === 'tools')?.calls[0];
    if (run.length > 1 || run[0].kind === 'tools') out.push({ kind: 'work', key: firstCall?.id ? `work:${firstCall.id}` : run[0].key, items: run });
    else out.push(run[0]);
    i = j;
  }
  return out;
}

// A turn's task list stands at the end of the turn.
// A turn's task list stands at the end of the turn, under what was done and said (as the latest state of the
// work, it reads last), and once: a list updated again in the same turn is shown as it stands now. Once all
// its steps are done, it is not shown at all. A message sent into the turn under way (steered) is part of the turn.
// The latest list, while steps of it are left and its run was stopped (or failed, or goes on), is the plan as it
// stands: it is carried to the end of the latest turn (it is shown again), not left behind where it
// was written, until a later run finishes (`completedAfter`: when the latest run that finished began). A list of a
// run that finished stays where it was left, done or not: the agent ended there.
export function listsAtTurnEnd(blocks, { completedAfter = null } = {}) {
  const latest = blocks.findLastIndex(b => b.kind === 'todos');
  if (latest < 0) return blocks;
  const opens = block => (block.kind === 'user' && !block.steer) || block.kind === 'continued' || block.opens === true;
  const todosOf = list => list?.call?.arguments?.todos;
  const done = list => { const todos = todosOf(list); return Array.isArray(todos) && todos.length > 0 && todos.every(todo => todo?.status === 'completed'); };
  const lastTurn = blocks.findLastIndex(opens) + 1;
  // (A list not read yet, of an earlier page, is left where it is: whether steps of it are left is not known.)
  const open = list => !['stop', 'length'].includes(list.ended) && !(completedAfter != null && list.at != null && completedAfter > list.at);
  const carried = latest < lastTurn && Array.isArray(todosOf(blocks[latest])) && !done(blocks[latest]) && open(blocks[latest]) ? blocks[latest] : null;
  const out = [];
  let list = null, footer = null;
  const flush = () => {
    // A list whose every step is done has served its purpose: it goes (as the agent's plan does once carried out).
    if (list && !done(list)) out.splice(footer ?? out.length, 0, list);
    list = footer = null;
  };
  for (const block of blocks) {
    if (opens(block)) flush();
    if (block.kind === 'todos') list = block === carried ? null : block;
    else {
      if (block.kind === 'changes') footer ??= out.length;
      out.push(block);
    }
  }
  list ??= carried;
  flush();
  return out;
}

export function retainWorkKeys(previous, next) {
  const members = block => block.kind === 'work' ? block.items.flatMap(members) : block.kind === 'tools' ? block.calls.map(call => call.id) : [];
  const owners = new Map(previous.flatMap(block => members(block).map(id => [id, block.key])));
  const used = new Set();
  return next.map(block => {
    const retained = members(block).map(id => owners.get(id)).find(key => key && !used.has(key));
    const key = retained ?? block.key;
    used.add(key);
    return key === block.key ? block : { ...block, key };
  });
}

export const readIsImage = (path, tool) => tool?.status === 'done'
  ? !!tool.result?.images?.length : /\.(?:png|jpe?g|gif|webp)$/i.test(path);

export function viewImagePaths(args) {
  const paths = Array.isArray(args?.paths) ? [args.path, ...args.paths] : [args?.path];
  return paths.filter(path => typeof path === 'string' && path.trim()).map(path => path.trim());
}

const plural = (n, one) => `${n} ${one}${n === 1 ? '' : 's'}`;
const named = (paths, count) => paths.size === 1 ? paths.values().next().value.split('/').pop() : plural(count, 'file');

export function toolSummary(calls, tools = {}) {
  const created = new Set(), changed = new Set(), read = new Set();
  const counts = { bash: 0, write: 0, edit: 0, read: 0, WebSearch: 0, WebFetch: 0, Skill: 0, AskUserQuestion: 0 };
  let skipped = 0, other = 0, searched = 0, mcp = 0, attempted = 0;
  let viewed = 0, image, subtasks = null, tasks = false;
  for (const call of calls) {
    if (call.__trace?.status === 'skipped') { skipped++; continue; }
    const { name, arguments: args } = call;
    const path = args?.path ?? args?.file_path ?? args?.notebook_path;
    const tool = tools[call.id];
    if ((name === 'edit' || name === 'write') && ['error', 'cancelled'].includes(tool?.status)) {
      attempted++;
      continue;
    }
    if (name === 'read' && readIsImage(path, tool)) {
      viewed++;
      image = tool?.result?.images?.[0]?.label ?? path;
    } else if (name === 'view_image') {
      const loaded = tool?.status === 'done' && tool.result?.images;
      const paths = loaded?.length ? loaded.map(i => i.label) : viewImagePaths(args);
      viewed += Math.max(1, paths.length);
      image = paths[0];
    } else if (name === 'edit' || name === 'NotebookEdit') {
      counts.edit++;
      if (typeof path === 'string' && path) changed.add(path);
    } else if (Object.hasOwn(counts, name)) {
      counts[name]++;
      if (typeof path === 'string' && path && name === 'write') created.add(path);
      if (typeof path === 'string' && path && name === 'read') read.add(path);
    } else if (name === 'grep' || name === 'find' || name === 'ls') searched++;
    else if (name?.startsWith('mcp__')) mcp++;
    else if (name === 'subagent') subtasks = (subtasks ?? 0) + (args?.tasks?.length ?? 0);
    else if (name === 'manage_task' || name === 'Run manage_task') tasks = true;
    else other++;
  }
  const parts = [];
  const say = (verb, text) => parts.push(`${parts.length ? verb : verb[0].toUpperCase() + verb.slice(1)} ${text}`);
  if (counts.bash) say('ran', plural(counts.bash, 'command'));
  // A write can overwrite an existing file.
  if (created.size && created.size === changed.size && [...created].every(path => changed.has(path))) {
    say('wrote and edited', named(created, created.size));
  } else {
    if (counts.write) say('wrote', named(created, counts.write));
    if (counts.edit) say('edited', named(changed, counts.edit));
  }
  if (attempted) say('attempted', plural(attempted, 'file change'));
  if (counts.read) say('read', named(read, counts.read));
  if (viewed) say('viewed', viewed === 1 && image ? String(image).split('/').pop() : plural(viewed, 'image'));
  if (searched) say('searched', plural(searched, 'time'));
  if (counts.WebSearch) say('searched', `the web${counts.WebSearch > 1 ? ` (${counts.WebSearch})` : ''}`);
  if (counts.WebFetch) say('fetched', plural(counts.WebFetch, 'page'));
  if (counts.Skill) say('used', plural(counts.Skill, 'skill'));
  if (mcp) say('called', plural(mcp, 'MCP tool'));
  if (counts.AskUserQuestion) say('asked', counts.AskUserQuestion === 1 ? 'a question' : `${counts.AskUserQuestion} questions`);
  if (subtasks != null) parts.push(`Delegated ${plural(subtasks, 'subtask')}`);
  if (tasks) say('checked', 'background tasks');
  if (other) say('used', plural(other, 'tool'));
  if (skipped) parts.push(`${plural(skipped, 'tool call')} not executed`);
  return parts.join(', ');
}

const isFileChange = b => b.type === 'tool_call' && ['edit', 'write'].includes(shownToolName(b.name));

export function reviewTurn(entries, turnKey) {
  const content = [], results = [];
  let current = 'changes:start';
  for (const { id, entry, starts } of turnEntries(entries ?? [])) {
    if (starts) {
      const done = current === turnKey;
      current = `changes:${id}`;
      if (done) break;
    }
    if (current !== turnKey) continue;
    if (entry.role === 'assistant') {
      for (const block of entry.blocks) {
        if (isFileChange(block)) content.push(toCall(block, current));
      }
    } else if (entry.role === 'tool_result') results.push({ entry });
  }
  return { key: turnKey, content, tools: finishedTools(results), latest: current === turnKey };
}

// Return stable calls so the pane's shallow selector ignores prose and command output.
// null means completed; [] means the tools may still be awaiting a result.
export function liveReview(t, turn) {
  if (!turn.latest || !t?.running) return null;
  const live = [];
  t.reply?.blocks.forEach((block, i) => {
    if (isFileChange(block)) live.push(toCall(block, turn.key, `live-${t.reply.started_at}-${i}`));
  });
  return live;
}

export function reviewChanges(turn, live) {
  const content = live ? turn.content.concat(live) : turn.content;
  return changesOf([{ role: 'assistant', content }], turn.tools, live !== null);
}

// A pending call is a preview only. Never let one replace an already successful write.
export function changesOf(messages, tools = {}, preview = false) {
  const byPath = new Map();
  for (const m of messages) {
    if (m.role !== 'assistant') continue;
    for (const c of m.content ?? []) {
      if ((c?.type && c.type !== 'toolCall') || !['edit', 'write'].includes(c?.name)) continue;
      const tool = tools[c.id];
      if (!preview && tool?.status !== 'done') continue;
      const a = c.arguments ?? {};
      const path = a.path ?? a.file_path;
      if (typeof path !== 'string' || !path) continue;
      const hunks = callHunks(c, tool);
      if (!hunks.length) continue;
      const entry = byPath.get(path) ?? { path, hunks: [] };
      if (c.name === 'write' && tool?.status === 'done') entry.hunks = [];
      entry.hunks.push(...hunks);
      byPath.set(path, entry);
    }
  }
  return [...byPath.values()];
}

// Keep only the block that owns a user-facing turn boundary.
