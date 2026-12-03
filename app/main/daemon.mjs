// The connection to irisd: `irisd attach` bridges its stdin and stdout to the
// daemon, starting it if needed. If the connection drops it is made again.
import { spawn } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { createInterface } from 'node:readline';

export const PROTOCOL = 1;
const RETRY_MS = [200, 500, 1000, 2000, 5000];

export class Daemon extends EventEmitter {
  constructor({ command, args = ['attach'], env = process.env }) {
    super();
    this.command = command;
    this.args = args;
    this.env = env;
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
    const child = spawn(this.command, this.args, { env: this.env, stdio: ['pipe', 'pipe', 'pipe'] });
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
        this.emit('disconnected', error.message);
        this.retry();
      }
    };
    child.on('error', error => gone(`Could not start irisd: ${error.message}`));
    child.on('close', () => gone());
    this.ready = this.send('hello', { protocol: PROTOCOL }).then(hello => { this.failures = 0; return hello; });
    this.ready.catch(() => {});
    return this.ready;
  }

  retry() {
    const wait = RETRY_MS[Math.min(this.failures++, RETRY_MS.length - 1)];
    clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      if (this.closed || this.child) return;
      this.connect().then(() => this.emit('reconnected')).catch(() => {});
    }, wait);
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
      this.pending.set(id, { resolve, reject });
      this.child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
    });
  }

  async request(method, params) {
    await this.connect();
    return this.send(method, params);
  }

  /** Stops the daemon and (unless `preserveTasks` is set) everything it runs. */
  async shutdown(timeoutMs = 3000, { preserveTasks = false } = {}) {
    if (!this.child) { this.closed = true; return; }
    const child = this.child;
    const ended = new Promise(resolve => child.once('close', resolve));
    const asked = this.send('shutdown', preserveTasks ? { preserve_tasks: true } : {}).catch(() => {});
    this.closed = true;
    clearTimeout(this.timer);
    await Promise.race([Promise.all([asked, ended]), new Promise(resolve => setTimeout(resolve, timeoutMs))]);
    child.kill();
  }

  /** Leaves the daemon running and only drops the connection. */
  disconnect() {
    this.closed = true;
    clearTimeout(this.timer);
    this.child?.kill();
  }
}
