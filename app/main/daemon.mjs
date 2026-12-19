// The connection to irisd: `irisd attach` bridges its stdin and stdout to the
// daemon, starting it if needed. If the connection drops it is made again.
import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { createInterface } from 'node:readline';

export const PROTOCOL = 1;
const RETRY_MS = [200, 500, 1000, 2000, 5000];

export async function withTimeout(request, ms) {
  let timer;
  const timeout = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error('timeout')), ms); });
  try { return await Promise.race([request, timeout]); }
  finally { clearTimeout(timer); }
}

export class Daemon extends EventEmitter {
  constructor({ command, args = ['attach'], env = process.env }) {
    super();
    Object.assign(this, { command, args, env });
    this.child = null;
    this.pending = new Map();
    this.nextId = 0;
    this.failures = 0;
    this.closed = false;
    this.ready = null;
  }

  /** Connects, if not connected, and returns what the daemon said hello with. */
  connect() {
    if (this.closed) return Promise.reject(new Error('Iris is quitting.'));
    if (this.ready) return this.ready;
    clearTimeout(this.timer);
    const child = spawn(this.command, this.args, { env: this.env });
    this.child = child;
    let errors = '';
    child.stderr.on('data', chunk => { errors = (errors + chunk).slice(-2000); });
    child.stdin.on('error', () => { /* reported by the exit */ });
    createInterface({ input: child.stdout, crlfDelay: Infinity }).on('line', line => this.receive(line));
    const gone = reason => {
      if (this.child !== child) return;
      this.child = null;
      this.ready = null;
      const error = new Error(reason || errors.trim() || 'The Iris background process stopped.');
      for (const { reject } of this.pending.values()) reject(error);
      this.pending.clear();
      if (!this.closed) {
        const wait = RETRY_MS[Math.min(this.failures++, RETRY_MS.length - 1)];
        this.timer = setTimeout(() => this.connect().catch(() => {}), wait);
        this.emit('disconnected', error.message);
      }
    };
    child.on('error', error => gone(`Could not start irisd: ${error.message}`));
    child.on('close', () => gone());
    this.ready = this.send('hello', { protocol: PROTOCOL }).then(hello => {
      // A request may have beaten the retry timer. Both paths need a fresh snapshot.
      const reconnecting = this.failures > 0;
      this.failures = 0;
      if (reconnecting && !this.closed) this.emit('reconnected');
      return hello;
    });
    return this.ready;
  }

  receive(line) {
    let message;
    try { message = JSON.parse(line); } catch { return; }
    if (message.event) { this.emit('event', message); return; }
    const waiting = this.pending.get(message.id);
    if (!waiting) return;
    this.pending.delete(message.id);
    if (message.error) waiting.reject(new Error(message.error.message));
    else waiting.resolve(message.result);
  }

  send(method, params = {}) {
    return new Promise((resolve, reject) => {
      if (!this.child) { reject(new Error('Not connected to the Iris background process.')); return; }
      const id = ++this.nextId;
      this.child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
      this.pending.set(id, { resolve, reject });
    });
  }

  async request(method, params) {
    await this.connect();
    return this.send(method, params);
  }

  /** Stops the daemon and (unless `preserveTasks` is set) everything it runs. */
  async shutdown(timeoutMs = 3000, { preserveTasks = false } = {}) {
    this.closed = true;
    clearTimeout(this.timer);
    const child = this.child;
    if (!child) return;
    const ended = new Promise(resolve => child.once('close', resolve));
    const asked = this.send('shutdown', preserveTasks ? { preserve_tasks: true } : {}).catch(() => {});
    await withTimeout(Promise.all([asked, ended]), timeoutMs).catch(() => {});
    child.kill();
  }

  /** Leaves the daemon running and only drops the connection. */
  disconnect() {
    this.closed = true;
    clearTimeout(this.timer);
    this.child?.kill();
  }
}
