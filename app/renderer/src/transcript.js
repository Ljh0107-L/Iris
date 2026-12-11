// Turns a conversation (irisd's history entries and the reply being written)
// into the blocks the conversation view draws.

export { emptyTranscript } from './live.js';

// A rough token count, used only to show progress while a reply streams.
const CJK = /[\u3000-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af\uf900-\ufaff\uff00-\uffef]/g;
export const estimateTokens = text => { const cjk = (text.match(CJK) ?? []).length; return cjk + (text.length - cjk) / 4; };
export const formatTokens = n => n == null ? '—' : n < 1000 ? String(n) : n < 100000 ? `${(n / 1000).toFixed(n < 10000 ? 1 : 0).replace(/\.0$/, '')}K` : n < 1e6 ? `${Math.round(n / 1000)}K` : `${(n / 1e6).toFixed(1).replace(/\.0$/, '')}M`;

const ABORT_TEXT = /^(?:error:\s*)?(?:this |the )?(?:operation|request)(?: was)? (?:aborted|cancelled|canceled)\b|^(?:aborted|cancelled|canceled|aborterror)\b/i;
export const isAbortText = text => ABORT_TEXT.test(String(text ?? '').trim());
const isStreamInterruption = text => /\bterminated\b|stream (?:ended|disconnected|was interrupted)|socket hang up|other side closed/i.test(String(text ?? ''));
const failureText = text => isStreamInterruption(text) ? `Model connection interrupted (${text}). Please retry if it does not recover.` : text;

// Provider failures arrive as "401: {json}", "401 {json}", "429 Too Many Requests", "Error: 404 …",
// "OpenAI API error (401): {json}" or "unexpected status 401 Unauthorized: …". Read the status and the provider's own sentence out of them and
// say what went wrong in a few words; `fix` names what helps: Settings (key, credit, model, address) or
// compacting (context too long). Unrecognised text gives null and is shown as it came.
const firstText = (...values) => values.find(v => typeof v === 'string' && v.trim())?.trim() ?? '';
export function providerFailure(raw) {
  const text = String(raw ?? '').trim();
  if (!text || isAbortText(text) || isStreamInterruption(text)) return null;
  // The ChatGPT plan says in its own codes what is wrong, and each has one thing that helps.
  if (/subscription_sharing_usage_limit_exceeded/.test(text)) return { kind: 'planLimit', status: null, detail: '', fix: 'usage' };
  if (/subscription_sharing_user_not_eligible/.test(text)) return { kind: 'planAccount', status: null, detail: '', fix: 'usage' };
  if (/signed out of ChatGPT|subscription_sharing_invalid_user/.test(text)) return { kind: 'planSignedOut', status: null, detail: '', fix: 'settings' };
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
  const fix = ['auth', 'credit', 'access', 'model', 'network'].includes(kind) ? 'settings' : kind === 'context' ? 'compact' : null;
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
    planLimit: 'ChatGPT plan usage limit reached',
    planAccount: 'This ChatGPT account can’t use its plan in Iris',
    planSignedOut: 'You are signed out of ChatGPT',
  }[failure.kind];
  return failure.status ? `${title} (${failure.status})` : title;
}

// Tool names as the conversation view speaks of them.
const SHOWN_NAMES = { read_file: 'read', write_file: 'write', edit_file: 'edit', exec_command: 'bash' };

// The one argument worth showing while the model is still writing a call:
// which file, or which command.
const PARTIAL = /"(path|file_path|command|query|url|pattern)"\s*:\s*"((?:[^"\\]|\\.)*)/;
export function partialArguments(text) {
  try { const value = JSON.parse(text || '{}'); return value && typeof value === 'object' ? value : {}; } catch { /* still being written */ }
  const found = PARTIAL.exec(text ?? '');
  if (!found) return {};
  let value = found[2];
  try { value = JSON.parse(`"${value}"`); } catch { /* cut inside an escape */ }
  return { [found[1]]: value };
}

const toCall = (id, name, args) => ({ id, name: SHOWN_NAMES[name] ?? name, tool: name, arguments: args });

const STOPPED = /^(Interrupted by the user|Not run:|Not completed:|Not asked:|No answer:)/;
const resultStatus = entry => !entry.is_error ? 'done' : STOPPED.test(entry.output) ? 'cancelled' : 'error';
const content = (text, images) => ({
  content: text ? [{ type: 'text', text }] : [],
  ...(images?.length ? { images: images.map(i => ({ data: i.data, mimeType: i.media_type, label: i.label ?? null })) } : {}),
});

/** What each call did, by call id: finished ones from history, the rest from what is running. */
export function toolStates(t) {
  const tools = {};
  for (const { entry } of t.entries) {
    if (entry.role === 'tool_result') tools[entry.call_id] = { status: resultStatus(entry), result: content(entry.output, entry.images) };
  }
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

// A custom command goes to the model expanded; what you typed is what is shown.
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
    ...(entry.sender ? { sender: entry.sender } : {}),
  };
}

// Calls with a card or timeline row of their own instead of a folded step.
const CARDS = { update_plan: 'todo', ask_user: 'ask', spawn_session: 'session_spawn', spawn_agent: 'session_spawn' };

// News of background tasks (src/tasks.rs) and child session events (src/daemon/hub.rs).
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
  if (kind === 'session_event') {
    return {
      report: 'From',
      failed: 'Failed',
      stopped: 'Stopped',
      removed: 'Removed',
      spawned: 'Spawned',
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

function pushNoteBlocks(out, notes, upTo, baseOffset, flush) {
  while (notes.length && notes[0].after <= upTo) {
    const n = notes.shift();
    flush();
    const failure = n.kind === 'error' ? providerFailure(n.text) : null;
    out.push({ kind: n.kind === 'error' ? 'error' : 'notice', key: `n${n.at}-${baseOffset + out.length}`, text: n.text, ...(failure ? { failure } : {}) });
  }
}

/**
 * Processes committed `entries` and `notes` once so streaming deltas (`reply`)
 * do not re-parse every historical tool call and note on every animation frame.
 */
export function committedBlocks(entries, rawNotes, tools) {
  const blocks = [];
  let group = null;
  const flush = () => { if (group) { blocks.push(group); group = null; } };
  const push = block => { flush(); blocks.push(block); };
  let turn = { key: 'start', texts: [], calls: [], entryId: null };
  const closeTurn = () => {
    const changes = changesOf([{ role: 'assistant', content: turn.calls }], tools);
    const text = turn.texts.join('\n\n').trim();
    if (text || changes.length) {
      blocks.push({
        kind: 'usage',
        key: `usage:${turn.key}`,
        text,
        changes,
        ...(turn.entryId ? { entryId: turn.entryId } : {}),
      });
    }
  };
  const notes = [...rawNotes];
  const addCall = (key, call) => {
    turn.calls.push({ type: 'toolCall', ...call });
    const card = CARDS[call.tool];
    if (card === 'todo') return push({ kind: 'todos', key: `todo:${call.id}`, call: { ...call, arguments: { todos: todosOf(call.arguments) } } });
    if (card) return push({ kind: card, key: `${card}:${call.id}`, call });
    if (!group) group = { kind: 'tools', key: `g${key}`, calls: [] };
    group.calls.push(call);
  };
  pushNoteBlocks(blocks, notes, 0, 0, flush);
  // Whether the model's turn was over, so what comes next begins another.
  let over = false;
  for (const { id, at, entry } of entries) {
    const wasOver = over;
    if (entry.role === 'assistant') over = !entry.blocks.some(block => block.type === 'tool_call');
    else if (entry.role === 'tool_result' || entry.kind === 'interrupted') over = entry.kind === 'interrupted';
    if (entry.role === 'user') {
      if (entry.kind === 'task') {
        flush();
        // News that arrived at rest starts a turn of its own.
        const opens = wasOver;
        if (opens) { closeTurn(); turn = { key: id, texts: [], calls: [], entryId: null }; }
        over = false;
        parseNews(entry.text).forEach((news, i) => push({ kind: 'news', key: `news${id}-${i}`, entryId: id, news, ...(opens && !i ? { opens } : {}) }));
      } else if (entry.kind === 'input' || entry.kind === 'steer') {
        flush();
        if (entry.kind === 'input') { closeTurn(); turn = { key: id, texts: [], calls: [], entryId: null }; }
        push(userBlock(id, at, entry));
      } else if (entry.kind === 'shell') {
        flush(); closeTurn(); turn = { key: id, texts: [], calls: [], entryId: null };
        push({ kind: 'shell', key: `s${id}`, entryId: id, ...shellRun(entry.text) });
      } else if (entry.kind === 'interrupted') push({ kind: 'notice', key: `i${id}`, text: 'Interrupted' });
      else if (entry.kind === 'summary') {
        flush(); closeTurn(); turn = { key: id, texts: [], calls: [], entryId: null };
        push({ kind: 'compaction', key: `c${id}`, entryId: id, summary: entry.text });
      } else if (entry.kind === 'goal') {
        flush(); closeTurn(); turn = { key: id, texts: [], calls: [], entryId: null };
        const label = entry.text.startsWith('The goal is not marked reached') ? 'Goal, next round' : entry.text.startsWith('Resume working') ? 'Goal resumed' : 'Goal';
        push({ kind: 'goal', key: `goal${id}`, entryId: id, label, objective: /<goal>\n([\s\S]*?)\n<\/goal>/.exec(entry.text)?.[1] ?? entry.text });
      } else if (/instruction files (changed|were removed)/.test(entry.text)) push({ kind: 'notice', key: `m${id}`, text: 'Project instructions changed' });
    } else if (entry.role === 'assistant') {
      entry.blocks.forEach((block, i) => {
        if (block.type === 'text') {
          if (!block.text.trim()) return;
          turn.texts.push(block.text);
          turn.entryId = id;
          push({ kind: 'text', key: `t${id}-${i}`, entryId: id, text: block.text });
        } else if (block.type === 'thinking') {
          if (block.text.trim()) push({ kind: 'thinking', key: `k${id}-${i}`, entryId: id, text: block.text.trim() });
        } else if (block.type === 'tool_call') addCall(`${id}-${i}`, toCall(block.id, block.name, partialArguments(block.arguments)));
      });
    }
    pushNoteBlocks(blocks, notes, id, 0, flush);
  }
  // Keep any trailing contiguous STEP run uncollapsed so live reply steps merge identically,
  // while all earlier blocks keep stable object identities across streaming frames.
  let split = blocks.length;
  while (split > 0 && STEP.has(blocks[split - 1].kind)) split--;
  return {
    stable: collapseWork(blocks.slice(0, split)),
    tailSteps: blocks.slice(split),
    rawPrefixCount: split,
    pendingGroup: group,
    turn,
    remainingNotes: notes,
  };
}

/** Appends live shell tools, streaming reply blocks, trailing notes and final turn footer. */
export function finishDisplayBlocks(base, reply, runningTools, running, tools) {
  const tail = base.tailSteps.slice();
  let group = base.pendingGroup ? { ...base.pendingGroup, calls: base.pendingGroup.calls.slice() } : null;
  const flush = () => { if (group) { tail.push(group); group = null; } };
  const push = block => { flush(); tail.push(block); };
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
      if (!group) group = { kind: 'tools', key: `g${key}`, calls: [] };
      group.calls.push({ ...toCall(key, block.name, partialArguments(block.arguments)), writing: true, rawArgs: block.arguments });
    }
  });
  const notes = [...base.remainingNotes];
  pushNoteBlocks(tail, notes, Infinity, base.rawPrefixCount, flush);
  flush();
  if (!running) {
    const changes = changesOf([{ role: 'assistant', content: base.turn.calls }], tools);
    const text = base.turn.texts.join('\n\n').trim();
    if (text || changes.length) {
      tail.push({
        kind: 'usage',
        key: `usage:${base.turn.key}`,
        text,
        changes,
        ...(base.turn.entryId ? { entryId: base.turn.entryId } : {}),
      });
    }
  }
  const collapsedTail = collapseWork(tail);
  return collapsedTail.length ? [...base.stable, ...collapsedTail] : base.stable;
}

/** Blocks: your messages, the agent's text and thinking, and groups of consecutive tool calls. */
export function displayBlocks(t, tools = toolStates(t)) {
  return finishDisplayBlocks(committedBlocks(t.entries, t.notes, tools), t.reply, t.tools, t.running, tools);
}

const todosOf = args => (args.plan ?? args.todos ?? []).map(item => ({ content: item.step ?? item.content, status: item.status }));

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
    case 'goal': return block.objective ?? '';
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
  const opens = block => (block.kind === 'user' && !block.steer) || block.kind === 'goal' || block.kind === 'continued' || block.opens === true;
  const todosOf = list => list?.call?.arguments?.todos;
  const done = list => { const todos = todosOf(list); return Array.isArray(todos) && todos.length > 0 && todos.every(todo => todo?.status === 'completed'); };
  const lastTurn = blocks.findLastIndex(opens) + 1;
  const latest = blocks.findLastIndex(b => b.kind === 'todos');
  // (A list not read yet, of an earlier page, is left where it is: whether steps of it are left is not known.)
  const open = list => !['stop', 'length'].includes(list.ended) && !(completedAfter != null && list.at != null && completedAfter > list.at);
  const carried = latest >= 0 && latest < lastTurn && Array.isArray(todosOf(blocks[latest])) && !done(blocks[latest]) && open(blocks[latest]) ? blocks[latest] : null;
  const out = [];
  let start = 0;
  const flush = end => {
    const turn = blocks.slice(start, end), rest = turn.filter(b => b.kind !== 'todos');
    const own = turn.findLast(b => b.kind === 'todos');
    const list = start === lastTurn && carried ? carried : own === carried ? null : own;
    // A list whose every step is done has served its purpose: it goes (as the agent's plan does once carried out).
    if (!list || done(list)) { out.push(...rest); return; }
    const footer = rest.findIndex(b => b.kind === 'usage');
    if (footer < 0) out.push(...rest, list); else out.push(...rest.slice(0, footer), list, ...rest.slice(footer));
  };
  blocks.forEach((block, i) => {
    if (opens(block)) { flush(i); out.push(block); start = i + 1; }
  });
  flush(blocks.length);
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

export function toolSummary(calls, tools = {}) {
  const skipped = calls.filter(call => call.__trace?.status === 'skipped').length;
  calls = calls.filter(call => call.__trace?.status !== 'skipped');
  const counts = {};
  let mcpCount = 0;
  for (const call of calls) {
    if (call.name?.startsWith('mcp__')) mcpCount += 1;
    else counts[call.name] = (counts[call.name] ?? 0) + 1;
  }
  const parts = [];
  const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
  if (counts.bash) parts.push(`Ran ${plural(counts.bash, 'command', 'commands')}`);
  // Files written new and files changed, by name when there is one: a file written and then changed in the same
  // steps is "created and edited".
  const pathOf = c => c.arguments?.path ?? c.arguments?.file_path ?? c.arguments?.notebook_path;
  const created = [...new Set(calls.filter(c => c.name === 'write').map(pathOf).filter(Boolean))];
  const changed = [...new Set(calls.filter(c => c.name === 'edit' || c.name === 'NotebookEdit').map(pathOf).filter(Boolean))];
  const both = created.filter(path => changed.includes(path));
  const named = (paths, n) => paths.length === 1 ? paths[0].split('/').pop() : plural(n ?? paths.length, 'file', 'files');
  const verb = (word, text) => `${parts.length ? word : word[0].toUpperCase() + word.slice(1)} ${text}`;
  if (both.length && created.length === both.length && changed.length === both.length) parts.push(verb('created and edited', named(both)));
  else {
    if (created.length || counts.write) parts.push(verb('created', named(created, Math.max(created.length, counts.write ?? 0))));
    if (changed.length || counts.edit || counts.NotebookEdit) parts.push(verb('edited', named(changed, Math.max(changed.length, (counts.edit ?? 0) + (counts.NotebookEdit ?? 0)))));
  }
  const isImagePath = p => /\.(?:png|jpe?g|gif|webp)$/i.test(String(p ?? ''));
  const imagePathsOf = c => {
    const a = c.arguments ?? {};
    const list = [];
    if (typeof a.path === 'string' && a.path.trim()) list.push(a.path);
    if (Array.isArray(a.paths)) for (const p of a.paths) if (typeof p === 'string' && p.trim()) list.push(p);
    return list;
  };
  const readIsImage = c => {
    const t = tools[c.id];
    if (t?.status === 'done') return (t.result?.images?.length ?? 0) > 0;
    return isImagePath(pathOf(c));
  };
  const readCalls = calls.filter(c => c.name === 'read');
  const imageReadCalls = readCalls.filter(readIsImage);
  const textReadCalls = readCalls.filter(c => !readIsImage(c));
  const readPaths = [...new Set(textReadCalls.map(pathOf).filter(Boolean))];
  if (textReadCalls.length) parts.push(`${parts.length ? 'read' : 'Read'} ${readPaths.length === 1 ? readPaths[0].split('/').pop() : plural(textReadCalls.length, 'file', 'files')}`);
  const viewCalls = calls.filter(c => c.name === 'view_image');
  const viewedPaths = [...new Set([
    ...imageReadCalls.map(c => tools[c.id]?.result?.images?.[0]?.label ?? pathOf(c)).filter(Boolean),
    ...viewCalls.flatMap(c => {
      const t = tools[c.id];
      if (t?.status === 'done' && t.result?.images?.length) return t.result.images.map(i => i.label).filter(Boolean);
      return imagePathsOf(c);
    }),
  ])];
  const viewedCount = imageReadCalls.length + viewCalls.reduce((n, c) => {
    const t = tools[c.id];
    if (t?.status === 'done' && t.result?.images?.length) return n + t.result.images.length;
    return n + Math.max(1, imagePathsOf(c).length);
  }, 0);
  if (viewedCount) parts.push(`${parts.length ? 'viewed' : 'Viewed'} ${viewedCount === 1 && viewedPaths.length === 1 ? viewedPaths[0].split('/').pop() : plural(viewedCount, 'image', 'images')}`);
  const searched = (counts.grep ?? 0) + (counts.find ?? 0) + (counts.ls ?? 0);
  if (searched) parts.push(`${parts.length ? 'searched' : 'Searched'} ${plural(searched, 'time', 'times')}`);
  if (counts.WebSearch) parts.push(`${parts.length ? 'searched' : 'Searched'} the web${counts.WebSearch > 1 ? ` (${counts.WebSearch})` : ''}`);
  if (counts.WebFetch) parts.push(`${parts.length ? 'fetched' : 'Fetched'} ${plural(counts.WebFetch, 'page', 'pages')}`);
  if (counts.Skill) parts.push(`${parts.length ? 'used' : 'Used'} ${plural(counts.Skill, 'skill', 'skills')}`);
  if (mcpCount) parts.push(`${parts.length ? 'called' : 'Called'} ${plural(mcpCount, 'MCP tool', 'MCP tools')}`);
  if (counts.AskUserQuestion) parts.push(`${parts.length ? 'asked' : 'Asked'} ${counts.AskUserQuestion === 1 ? 'a question' : `${counts.AskUserQuestion} questions`}`);
  if (counts.subagent) parts.push(`Delegated ${plural(calls.filter(c => c.name === 'subagent').reduce((n, c) => n + (c.arguments?.tasks?.length ?? 0), 0), 'subtask', 'subtasks')}`);
  const tasks = (counts.manage_task ?? 0) + (counts['Run manage_task'] ?? 0);
  if (tasks) parts.push(`${parts.length ? 'checked' : 'Checked'} background tasks`);
  const accounted = tasks + (counts.bash ?? 0) + (counts.edit ?? 0) + (counts.write ?? 0) + (counts.NotebookEdit ?? 0) + (counts.read ?? 0) + (counts.view_image ?? 0) + searched + (counts.WebSearch ?? 0) + (counts.WebFetch ?? 0) + (counts.Skill ?? 0) + mcpCount + (counts.subagent ?? 0) + (counts.AskUserQuestion ?? 0);
  const other = calls.length - accounted;
  if (other) parts.push(`${parts.length ? 'used' : 'Used'} ${plural(other, 'tool', 'tools')}`);
  if (skipped) parts.push(`${plural(skipped, 'tool call', 'tool calls')} not executed`);
  return parts.join(', ');
}

// Files changed by one turn's successful edit/write calls, merged per path in order.
export function changesOf(messages, tools = {}) {
  const byPath = new Map();
  for (const m of messages) {
    if (m.role !== 'assistant') continue;
    for (const c of m.content ?? []) {
      if ((c?.type && c.type !== 'toolCall') || !['edit', 'write'].includes(c?.name)) continue;
      if (tools[c.id]?.status !== 'done') continue;
      const a = c.arguments ?? {};
      const path = a.path ?? a.file_path;
      if (!path) continue;
      const entry = byPath.get(path) ?? { path, hunks: [] };
      if (c.name === 'write') entry.hunks = [{ oldText: null, newText: String(a.content ?? '') }];
      else for (const e of a.edits ?? [{ oldText: a.oldText ?? a.old_string, newText: a.newText ?? a.new_string }]) entry.hunks.push({ oldText: String(e.oldText ?? ''), newText: String(e.newText ?? '') });
      byPath.set(path, entry);
    }
  }
  return [...byPath.values()];
}

// Keep only the block that owns a user-facing turn boundary.
