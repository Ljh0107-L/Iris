// Measures what many conversations working at once cost on this Mac: the CPU time and memory of irisd, of
// the app's main process and of its window, and how long the window's main thread was held up.
//
//   node tests/perf/many-sessions.mjs [--app <Iris.app>] [--roots 8] [--children 4] [--rounds 10]
//                                    [--view session|map|new] [--seconds 30] [--output-kb 16]
//                                    [--command-seconds 0.3] [--inactive] [--profile <dir>] [--trace]
//                                    [--code rust|text] [--out result.json]
// --code streams one long fence while moving the mouse over the sidebar.
//
// Every root conversation starts `children` child sessions and then, like each child, writes a reply and
// calls a tool, `rounds` times over, against a local stand-in for a model service; every other call is a
// command printing `output-kb` of text, so the conversations grow as real ones do. The app runs hidden, with
// a data directory of its own, as the interface tests do. `--profile` also writes where irisd and the
// window spent their time (`sample`, and the window's CPU profile by function). The result always says
// what the window drew: styles recalculated, layouts and script time (Chrome's own counters), and which
// animations were running. `--trace` adds, from five seconds of Chrome's trace after the measurement, how
// many frames were drawn and how often each step of drawing one ran.
import { _electron as electron } from 'playwright-core';
import { execFile, execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { connect } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const args = Object.fromEntries(process.argv.slice(2).reduce((pairs, word, i, all) => word.startsWith('--') ? [...pairs, [word.slice(2), all[i + 1]]] : pairs, []));
const bundle = resolve(args.app ?? join(root, 'target/ui-app/mac-arm64/Iris.app'));
const ROOTS = args.code ? 1 : Number(args.roots ?? 8);
const CHILDREN = args.code ? 0 : Number(args.children ?? 4);
const ROUNDS = args.code ? 0 : Number(args.rounds ?? 14);
const VIEW = args.view ?? 'session';
const SECONDS = Number(args.seconds ?? (args.code ? 6 : 30));
const OUTPUT_LINES = Math.round(Number(args['output-kb'] ?? 16) * 1024 / 64);
const DELTA_MS = Number(args.delta ?? 20);
const COMMAND_SECONDS = Number(args['command-seconds'] ?? 0.3);
const sleep = ms => new Promise(done => setTimeout(done, ms));

// ---------------------------------------------------------------- the model service
const PROSE = [
  'Looking at how the module is put together, the entry point reads its configuration first and then hands every request to a worker.',
  '\n\n- The parser keeps a small buffer per connection\n- `flush()` runs when the buffer is full or the turn ends\n- Errors are passed up with the line that caused them\n',
  '\n```rust\nfn apply(state: &mut State, event: &Event) {\n    state.seq += 1;\n    state.live.apply(event);\n}\n```\n',
  '\nThat matches what the tests expect, so the next step is to run the command below and read what it prints. ',
  'After that the remaining files can be changed the same way, one at a time, checking each before going on.',
].join('');

function pieces(value, size) {
  const out = [];
  for (let i = 0; i < value.length; i += size) out.push(value.slice(i, i + size));
  return out;
}

const seen = { requests: 0, streams: 0, deltas: 0 };

async function reply(request, response) {
  if (request.method === 'GET') {
    response.writeHead(200, { 'content-type': 'application/json' }).end(JSON.stringify({ data: [{ id: 'fake-model' }] }));
    return;
  }
  let raw = '';
  for await (const chunk of request) raw += chunk;
  const body = JSON.parse(raw);
  seen.requests += 1;
  const first = body.messages.find(m => m.role === 'user')?.content ?? [];
  const asked = (Array.isArray(first) ? first : [{ type: 'text', text: String(first) }]).filter(b => b.type === 'text').map(b => b.text).join('\n');
  const name = /PERF (ROOT|WORKER) ([\d.]+)/.exec(asked);
  const done = body.messages.reduce((n, m) => n + (Array.isArray(m.content) ? m.content.filter(b => b.type === 'tool_result').length : 0), 0);
  const isRoot = name?.[1] === 'ROOT';
  const spawned = isRoot ? CHILDREN : 0;
  const round = Math.max(0, done - spawned);
  const calls = [];
  if (name && isRoot && done === 0 && CHILDREN > 0) {
    for (let k = 1; k <= CHILDREN; k++) calls.push({ name: 'spawn_session', input: { title: `Worker ${name[2]}.${k}`, prompt: `PERF WORKER ${name[2]}.${k}: work through the checks and report.` } });
  } else if (name && round < ROUNDS) {
    calls.push(round % 2
      ? { name: 'write_file', input: { path: `perf-${name[2]}-${round}.txt`, content: `round ${round}\n${PROSE}` } }
      : { name: 'exec_command', input: { command: `sleep ${COMMAND_SECONDS}; yes 'src/daemon/host.rs:412: checked, nothing to change in this one' | head -n ${OUTPUT_LINES}; echo round ${round} of ${name[2]}`, description: `Round ${round}` } });
  }
  seen.streams += 1;
  response.writeHead(200, { 'content-type': 'text/event-stream' });
  const send = async (value, wait = DELTA_MS) => {
    if (response.destroyed) return;
    response.write(`event: ${value.type}\ndata: ${JSON.stringify(value)}\n\n`);
    seen.deltas += 1;
    if (wait) await sleep(wait);
  };
  await send({ type: 'message_start', message: { usage: { input_tokens: 1200 + done * 400, cache_read_input_tokens: done * 380, output_tokens: 1 } } });
  let index = 0;
  await send({ type: 'content_block_start', index, content_block: { type: 'thinking', thinking: '', signature: '' } }, 0);
  for (const chunk of pieces('Checking what is there before changing anything, then one step at a time. ', 12)) await send({ type: 'content_block_delta', index, delta: { type: 'thinking_delta', thinking: chunk } });
  await send({ type: 'content_block_delta', index, delta: { type: 'signature_delta', signature: `sig-${seen.streams}` } }, 0);
  await send({ type: 'content_block_stop', index }, 0);
  index += 1;
  await send({ type: 'content_block_start', index, content_block: { type: 'text', text: '' } }, 0);
  const line = '    let next = data.iter().filter(|item| item.id > 42).count();\n';
  const chunks = args.code
    ? ['```' + args.code + '\n' + line.repeat(150), ...pieces(line.repeat(75), 8), '\n```']
    : pieces(calls.length ? `Round ${round}. ${PROSE}` : 'Everything is checked. Done.', 8);
  for (const chunk of chunks) await send({ type: 'content_block_delta', index, delta: { type: 'text_delta', text: chunk } });
  await send({ type: 'content_block_stop', index }, 0);
  for (const call of calls) {
    index += 1;
    await send({ type: 'content_block_start', index, content_block: { type: 'tool_use', id: `toolu_${seen.streams}_${index}`, name: call.name, input: {} } }, 0);
    for (const chunk of pieces(JSON.stringify(call.input), 24)) await send({ type: 'content_block_delta', index, delta: { type: 'input_json_delta', partial_json: chunk } });
    await send({ type: 'content_block_stop', index }, 0);
  }
  await send({ type: 'message_delta', delta: { stop_reason: calls.length ? 'tool_use' : 'end_turn' }, usage: { output_tokens: 300 } }, 0);
  await send({ type: 'message_stop' }, 0);
  response.end();
}

// ---------------------------------------------------------------- the processes
const KINDS = [
  ['irisd', /\/irisd serve/],
  ['attach', /\/irisd attach/],
  ['window', /Helper \(Renderer\)/],
  ['gpu', /--type=gpu-process/],
  ['helper', /Helper/],
  ['main', /\/Contents\/MacOS\/Iris/],
];
const cpuSeconds = text => text.split(':').reduce((total, part) => total * 60 + Number(part), 0);

function sample(home) {
  const out = {};
  const lines = execFileSync('ps', ['-axo', 'pid=,time=,rss=,command='], { encoding: 'utf8', maxBuffer: 16 << 20 }).split('\n');
  for (const line of lines) {
    const found = /^\s*(\d+)\s+([\d:.]+)\s+(\d+)\s+(.*)$/.exec(line);
    if (!found || !found[4].startsWith(bundle)) continue;
    const kind = KINDS.find(([, pattern]) => pattern.test(found[4]))?.[0];
    if (!kind) continue;
    // irisd serve carries nothing of this run in its command line: its data directory tells whose it is.
    if (kind === 'irisd' && !ownsDaemon(Number(found[1]), home)) continue;
    out[kind] ??= { cpu: 0, rss: 0, pid: Number(found[1]) };
    out[kind].cpu += cpuSeconds(found[2]);
    out[kind].rss += Number(found[3]) / 1024;
  }
  return out;
}

const daemons = new Map();
function ownsDaemon(pid, home) {
  if (!daemons.has(pid)) {
    let owns = false;
    try { owns = execFileSync('lsof', ['-a', '-p', String(pid), '-Fn'], { encoding: 'utf8' }).includes(home); } catch { /* gone */ }
    daemons.set(pid, owns);
  }
  return daemons.get(pid);
}

const stopDaemon = home => new Promise(done => {
  const socket = connect(join(home, 'run/irisd.sock'));
  const end = () => { socket.destroy(); done(); };
  socket.on('error', end);
  socket.on('close', end);
  socket.on('connect', () => {
    for (const [id, method, params] of [[1, 'hello', { protocol: 1 }], [2, 'shutdown', {}]]) socket.write(`${JSON.stringify({ id, method, params })}\n`);
    setTimeout(end, 1500);
  });
});

const percentile = (values, p) => { const sorted = [...values].sort((a, b) => a - b); return sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))] : 0; };
const round1 = value => Math.round(value * 10) / 10;

// ---------------------------------------------------------------- the run
const temp = realpathSync(mkdtempSync('/tmp/iris-perf-'));
const home = join(temp, 'data');
mkdirSync(home, { recursive: true });
mkdirSync(join(temp, 'user-home'), { recursive: true });
const projects = [0, 1, 2, 3].map(i => join(temp, `project-${i}`));
for (const dir of projects) mkdirSync(dir, { recursive: true });
const server = createServer((request, response) => reply(request, response).catch(() => response.destroy()));
await new Promise(done => server.listen(0, '127.0.0.1', done));
writeFileSync(join(home, 'config.toml'), `default = "fake"
[providers.fake]
protocol = "anthropic"
base_url = "http://127.0.0.1:${server.address().port}/v1"
model = "fake-model"
api_key = "test-key"

[limits]
retry_base_ms = 20
`);

const { ELECTRON_RUN_AS_NODE, ...parent } = process.env;
const app = await electron.launch({
  executablePath: join(bundle, 'Contents/MacOS/Iris'),
  args: [],
  env: { ...parent, IRIS_HOME: home, IRIS_TEST: '1', IRIS_KEYCHAIN: join(temp, 'test.keychain'), IRIS_TEST_FOLDER: projects[0], SHELL: '/bin/sh' },
});
let result;
try {
  const page = await app.firstWindow();
  await app.evaluate(({ BrowserWindow }) => { const w = BrowserWindow.getAllWindows()[0]; w.setSize(1440, 900); });
  await page.waitForSelector('.app:not(.loading)', { timeout: 20000 });
  const call = (method, params) => page.evaluate(([m, p]) => window.iris.invoke(m, p), [method, params]);

  const ids = [];
  for (let i = 1; i <= ROOTS; i++) ids.push((await call('sessions.create', { cwd: projects[i % projects.length] })).id);
  await page.locator('.session-row-main').first().waitFor({ timeout: 10000 });

  // How long the window's main thread was held (long tasks, and how late a timer fires), and what reached
  // the window: lists of conversations, events of conversations, and changes to what is on screen.
  await page.evaluate(() => {
    const perf = window.__perf = { long: [], late: [], lists: 0, events: 0, changes: 0, where: {} };
    try { new PerformanceObserver(list => { for (const entry of list.getEntries()) perf.long.push(entry.duration); }).observe({ entryTypes: ['longtask'] }); } catch { /* not offered */ }
    let last = performance.now();
    setInterval(() => { const now = performance.now(); perf.late.push(Math.max(0, now - last - 100)); last = now; }, 100);
    window.iris.subscribe(({ channel, payload }) => {
      if (channel === 'daemon-batch') perf.events += payload.length;
      else if (channel === 'daemon' && payload.event === 'sessions') perf.lists += 1;
      else if (channel === 'daemon' && payload.event === 'session') perf.events += 1;
    });
    new MutationObserver(records => {
      perf.changes += records.length;
      for (const record of records) {
        const element = record.target.nodeType === 1 ? record.target : record.target.parentElement;
        const key = `${record.type}${record.attributeName ? ` ${record.attributeName}` : ''} in .${String(element?.className?.baseVal ?? element?.className ?? '').trim().split(/\s+/).slice(0, 2).join('.')}`;
        perf.where[key] = (perf.where[key] ?? 0) + 1;
      }
    }).observe(document.body, { subtree: true, childList: true, attributes: true, characterData: true });
  });

  const started = Date.now();
  for (const [i, id] of ids.entries()) await call('session.send', { id, text: `PERF ROOT ${i + 1}: start the workers, then work through the checks.`, images: [], mode: 'send' });
  if (VIEW === 'session') await page.locator('.session-row-main').first().click();
  else if (VIEW === 'map') await page.locator('.nav-item.map').click();
  // As when Iris is on screen while another app is the front one. The hidden window never takes focus itself.
  await page.evaluate(inactive => document.body.classList.toggle('window-inactive', inactive), 'inactive' in args);
  await sleep(args.code ? 2100 : 4000);
  const list = await call('sessions.list', {});
  const working = list.filter(s => s.running).length;
  await page.evaluate(() => Object.assign(window.__perf, { long: [], late: [], lists: 0, events: 0, changes: 0, where: {} }));

  let profiling = null;
  if (args.profile) {
    mkdirSync(resolve(args.profile), { recursive: true });
    const daemon = sample(home).irisd?.pid;
    const stacks = join(resolve(args.profile), `irisd-${VIEW}.sample.txt`);
    const sampling = daemon ? new Promise(done => execFile('sample', [String(daemon), '10', '-file', stacks], () => done())) : Promise.resolve();
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Profiler.enable');
    await cdp.send('Profiler.setSamplingInterval', { interval: 500 });
    await cdp.send('Profiler.start');
    profiling = { cdp, sampling };
  }
  const metrics = await page.context().newCDPSession(page);
  await metrics.send('Performance.enable');
  const counters = async () => Object.fromEntries((await metrics.send('Performance.getMetrics')).metrics.map(m => [m.name, m.value]));
  await page.evaluate(() => {
    const p = window.__perf;
    p.frames = []; p.pointer = [];
    let last;
    requestAnimationFrame(function tick(t) {
      if (last) p.frames.push(t - last);
      last = t;
      requestAnimationFrame(tick);
    });
    document.addEventListener('mousemove', e => p.pointer.push(performance.now() - e.timeStamp), true);
  });
  let moves = 0;
  const mouse = args.code && setInterval(() => page.mouse.move(95, 150 + Math.round(85 * Math.sin(++moves / 7))).catch(() => {}), 16);
  const before = await counters();
  const samples = [];
  for (let i = 0; i <= SECONDS; i++) {
    samples.push({ at: Date.now(), processes: sample(home) });
    if (i < SECONDS) await sleep(1000);
  }
  clearInterval(mouse);
  const after = await counters();
  const stillWorking = (await call('sessions.list', {})).filter(s => s.running).length;
  const thread = await page.evaluate(() => window.__perf);
  const perSecond = name => round1((after[name] - before[name]) / SECONDS);
  const share = name => round1(100 * (after[name] - before[name]) / SECONDS);
  // What is animating right now, by animation and the kind of element.
  const animations = await page.evaluate(() => {
    const found = {};
    for (const animation of document.getAnimations()) {
      if (animation.playState !== 'running') continue;
      const target = animation.effect?.target;
      const key = `${animation.animationName ?? animation.transitionProperty ?? 'script'} on .${String(target?.className?.baseVal ?? target?.className ?? '').trim().split(/\s+/).join('.')}`;
      found[key] = (found[key] ?? 0) + 1;
    }
    return found;
  });
  let trace = null;
  if ('trace' in args) {
    const names = ['BeginFrame', 'DrawFrame', 'BeginMainThreadFrame', 'UpdateLayoutTree', 'Layout', 'PrePaint', 'Paint', 'Layerize', 'Commit', 'RasterTask', 'CompositeLayers', 'FunctionCall', 'TimerFire', 'FireAnimationFrame'];
    const steps = Object.fromEntries(names.map(name => [name, { count: 0, ms: 0 }]));
    metrics.on('Tracing.dataCollected', ({ value }) => {
      for (const event of value) if (steps[event.name] && ['X', 'I', 'B', 'R'].includes(event.ph)) { steps[event.name].count += 1; steps[event.name].ms += (event.dur ?? 0) / 1000; }
    });
    const ended = new Promise(done => metrics.once('Tracing.tracingComplete', done));
    await metrics.send('Tracing.start', { transferMode: 'ReportEvents', traceConfig: { includedCategories: ['devtools.timeline', 'disabled-by-default-devtools.timeline', 'disabled-by-default-devtools.timeline.frame', 'cc', 'viz', 'benchmark'] } });
    await sleep(5000);
    await metrics.send('Tracing.end');
    await ended;
    trace = Object.fromEntries(Object.entries(steps).filter(([, v]) => v.count).map(([name, v]) => [name, { per_second: round1(v.count / 5), ms_per_second: round1(v.ms / 5) }]));
  }
  let hot = null;
  if (profiling) {
    const { profile } = await profiling.cdp.send('Profiler.stop');
    await profiling.sampling;
    // Time by function, itself only: where the window's main thread was.
    const self = new Map();
    const step = profile.timeDeltas ?? [];
    const byId = new Map(profile.nodes.map(node => [node.id, node]));
    profile.samples.forEach((id, i) => {
      const frame = byId.get(id).callFrame;
      const key = `${frame.functionName || '(anonymous)'} ${frame.url.split('/').pop()}:${frame.lineNumber}`;
      self.set(key, (self.get(key) ?? 0) + (step[i] ?? 0) / 1000);
    });
    hot = [...self].sort((a, b) => b[1] - a[1]).slice(0, 25).map(([name, ms]) => `${Math.round(ms)} ms  ${name}`);
    writeFileSync(join(resolve(args.profile), `window-${VIEW}.cpuprofile`), JSON.stringify(profile));
  }

  const processes = {};
  for (const kind of new Set(samples.flatMap(s => Object.keys(s.processes)))) {
    const cpu = [];
    for (let i = 1; i < samples.length; i++) {
      const before = samples[i - 1].processes[kind], after = samples[i].processes[kind];
      if (before && after) cpu.push(100 * (after.cpu - before.cpu) / ((samples[i].at - samples[i - 1].at) / 1000));
    }
    const rss = samples.map(s => s.processes[kind]?.rss ?? 0);
    processes[kind] = {
      cpu_avg: round1(cpu.reduce((a, b) => a + b, 0) / Math.max(1, cpu.length)),
      cpu_peak: round1(Math.max(0, ...cpu)),
      rss_avg_mb: round1(rss.reduce((a, b) => a + b, 0) / rss.length),
      rss_peak_mb: round1(Math.max(...rss)),
    };
  }
  const total = Object.values(processes).reduce((sum, p) => sum + p.cpu_avg, 0);

  // Everything finishes, so that what was measured is known to be whole turns and not a stall.
  let finished = null;
  for (let i = 0; i < 240; i++) {
    const now = await call('sessions.list', {});
    if (!now.some(s => s.running)) { finished = { sessions: now.length, seconds: round1((Date.now() - started) / 1000) }; break; }
    await sleep(500);
  }
  const opened = await call('session.open', { id: ids[0] });
  const entries = opened.live?.entries ?? [];
  await call('session.close', { id: ids[0] });

  result = {
    app: bundle,
    version: (await call('hello', { protocol: 1 })).version,
    view: VIEW,
    sessions: ROOTS * (1 + CHILDREN),
    rounds: ROUNDS,
    working_at_start: working,
    working_at_end: stillWorking,
    measured_seconds: SECONDS,
    cpu_total_avg: round1(total),
    processes,
    window_thread: {
      raf_interval_ms_p95: round1(percentile(thread.frames, 0.95)),
      ...(args.code ? { code: args.code, moves: thread.pointer.length, mouse_delay_ms_p95: round1(percentile(thread.pointer, 0.95)) } : {}),
      long_tasks: thread.long.length,
      long_task_ms_total: Math.round(thread.long.reduce((a, b) => a + b, 0)),
      long_task_ms_max: Math.round(Math.max(0, ...thread.long)),
      timer_late_ms_p95: round1(percentile(thread.late, 0.95)),
      timer_late_ms_max: round1(Math.max(0, ...thread.late)),
    },
    window_drawing: {
      style_recalcs_per_second: perSecond('RecalcStyleCount'),
      layouts_per_second: perSecond('LayoutCount'),
      style_percent: share('RecalcStyleDuration'),
      layout_percent: share('LayoutDuration'),
      script_percent: share('ScriptDuration'),
      main_thread_percent: share('TaskDuration'),
      dom_nodes: after.Nodes,
      dom_changes_per_second: round1(thread.changes / SECONDS),
      dom_changes_where: Object.fromEntries(Object.entries(thread.where).sort((a, b) => b[1] - a[1]).slice(0, 8).map(([where, count]) => [where, round1(count / SECONDS)])),
      session_lists_per_second: round1(thread.lists / SECONDS),
      session_events_per_second: round1(thread.events / SECONDS),
      animations,
    },
    ...(trace ? { trace } : {}),
    model_service: { ...seen },
    finished,
    ...(hot ? { window_hot: hot } : {}),
    sample_session: { entries: entries.length, tool_results: entries.filter(e => e.entry?.role === 'tool_result').length },
  };
} finally {
  const child = app.process();
  await app.evaluate(({ app }) => { setTimeout(() => app.exit(0), 10); }).catch(() => {});
  await sleep(500);
  if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
  await stopDaemon(home);
  server.closeAllConnections?.();
  server.close();
  try { execFileSync('pkill', ['-9', '-f', temp]); } catch { /* nothing left */ }
  rmSync(temp, { recursive: true, force: true });
}
if (args.out) writeFileSync(resolve(args.out), `${JSON.stringify(result, null, 2)}\n`);
console.log(JSON.stringify(result, null, 2));
