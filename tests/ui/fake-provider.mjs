// A local stand-in for a model service (Anthropic Messages). Replies are
// scripted; a reply can pause part way until the test lets it go on.
import { createServer } from 'node:http';

export const text = value => ({ type: 'text', text: value });
export const thinking = value => ({ type: 'thinking', text: value });
export const call = (name, args) => ({ type: 'call', name, args });

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

function pieces(value, size) {
  const out = [];
  const characters = [...value];
  for (let i = 0; i < characters.length; i += size) out.push(characters.slice(i, i + size).join(''));
  return out.length ? out : [''];
}

// What the real service would refuse.
function violation(body) {
  let open = [];
  for (const message of body.messages) {
    if (!message.content?.length) return 'empty message';
    if (message.role === 'assistant') {
      if (open.length) return 'tool_use without tool_result';
      open = message.content.filter(b => b.type === 'tool_use').map(b => b.id);
    } else {
      for (const block of message.content) if (block.type === 'tool_result') open = open.filter(id => id !== block.tool_use_id);
      if (open.length) return 'tool_use ids were found without tool_result blocks immediately after';
    }
  }
  if (body.messages.at(-1).role !== 'user') return 'prefill is not supported';
  return null;
}

export class FakeProvider {
  constructor() {
    this.script = [];
    this.lanes = new Map();
    this.requests = [];
    this.violations = [];
    this.replies = 0;
    this.paused = [];     // resolvers of paused streams
    this.pauseCount = 0;
    this.waiters = [];
  }

  async start() {
    this.server = createServer((request, response) => this.handle(request, response).catch(() => response.destroy()));
    await new Promise(resolve => this.server.listen(0, '127.0.0.1', resolve));
    this.url = `http://127.0.0.1:${this.server.address().port}`;
    return this;
  }

  close() {
    for (const resume of this.paused.splice(0)) resume();
    this.server.closeAllConnections?.();
    this.server.close();
  }

  /** parts: text/thinking/call. pauseAt: 'start' | 'text' | 'args' | 'end'. */
  push(parts, options = {}) { this.script.push({ parts, ...options }); }
  /** A reply for the requests whose body contains `needle`, such as a subagent's: they come in no fixed order. */
  pushFor(needle, parts, options = {}) {
    if (!this.lanes.has(needle)) this.lanes.set(needle, []);
    this.lanes.get(needle).push({ parts, ...options });
  }

  pushStatus(status, body, headers = {}) { this.script.push({ status, body, headers }); }

  waitForPause(count) {
    if (this.pauseCount >= count) return Promise.resolve();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`no pause number ${count} (requests: ${this.requests.length})`)), 20000);
      this.waiters.push({ count, resolve: () => { clearTimeout(timer); resolve(); } });
    });
  }

  release() { this.paused.shift()?.(); }

  pause(response) {
    return new Promise(resolve => {
      const done = () => { this.paused = this.paused.filter(r => r !== done); resolve(); };
      this.paused.push(done);
      response.on('close', done);
      this.pauseCount += 1;
      this.waiters = this.waiters.filter(w => { if (this.pauseCount < w.count) return true; w.resolve(); return false; });
    });
  }

  async handle(request, response) {
    if (request.method === 'GET') {
      response.writeHead(200, { 'content-type': 'application/json' });
      response.end(JSON.stringify({ data: [{ id: 'fake-model' }, { id: 'fake-large' }] }));
      return;
    }
    let raw = '';
    for await (const chunk of request) raw += chunk;
    const body = JSON.parse(raw);
    this.requests.push({ path: request.url, headers: request.headers, body });
    const broken = violation(body);
    if (broken) {
      this.violations.push(broken);
      response.writeHead(400).end(`invalid_request_error: ${broken}`);
      return;
    }
    const lane = [...this.lanes].find(([needle]) => raw.includes(needle));
    const reply = (lane ? lane[1] : this.script).shift();
    if (!reply) {
      this.violations.push('a request beyond the script');
      response.writeHead(400).end('invalid_request_error: script exhausted');
      return;
    }
    if (reply.status) {
      if (reply.pauseAt === 'start') await this.pause(response);
      response.writeHead(reply.status, reply.headers).end(reply.body);
      return;
    }
    const number = ++this.replies;
    response.writeHead(200, { 'content-type': 'text/event-stream' });
    const send = async value => {
      if (response.destroyed) return;
      response.write(`event: ${value.type}\ndata: ${JSON.stringify(value)}\n\n`);
      await sleep(reply.delay ?? 4);
    };
    const pauseAt = async point => { if (reply.pauseAt === point && !reply.hasPaused) { reply.hasPaused = true; await this.pause(response); } };
    await send({ type: 'message_start', message: { usage: { input_tokens: reply.inputTokens ?? 1200, cache_read_input_tokens: reply.cachedTokens ?? 0, output_tokens: 1 } } });
    await pauseAt('start');
    for (const [index, part] of reply.parts.entries()) {
      const delta = value => send({ type: 'content_block_delta', index, delta: value });
      if (part.type === 'text') {
        await send({ type: 'content_block_start', index, content_block: { type: 'text', text: '' } });
        const chunks = pieces(part.text, reply.chunk ?? 6);
        for (const [i, chunk] of chunks.entries()) {
          await delta({ type: 'text_delta', text: chunk });
          if (i === Math.floor((chunks.length - 1) / 2)) await pauseAt('text');
        }
      } else if (part.type === 'thinking') {
        await send({ type: 'content_block_start', index, content_block: { type: 'thinking', thinking: '', signature: '' } });
        for (const chunk of pieces(part.text, 12)) await delta({ type: 'thinking_delta', thinking: chunk });
        await delta({ type: 'signature_delta', signature: `sig-${number}-${index}` });
      } else {
        await send({ type: 'content_block_start', index, content_block: { type: 'tool_use', id: `toolu_${number}_${index}`, name: part.name, input: {} } });
        const chunks = pieces(JSON.stringify(part.args), 16);
        for (const [i, chunk] of chunks.entries()) {
          await delta({ type: 'input_json_delta', partial_json: chunk });
          if (i === Math.floor((chunks.length - 1) / 2)) await pauseAt('args');
        }
      }
      await send({ type: 'content_block_stop', index });
    }
    await pauseAt('end');
    const called = reply.parts.some(p => p.type === 'call');
    await send({ type: 'message_delta', delta: { stop_reason: called ? 'tool_use' : 'end_turn' }, usage: { output_tokens: 40 } });
    await send({ type: 'message_stop' });
    response.end();
  }
}
