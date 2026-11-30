// Updates from GitHub Releases. The app is signed ad hoc (no Apple Developer ID),
// which rules out Squirrel.Mac: this downloads the release zip, checks its size and SHA-512 against
// latest-mac.yml, unpacks it, and once Iris has quit swaps the .app in place and opens it again.
// GitHub's download edge fails now and then (504s, dropped transfers): those are retried before anyone
// sees an error.
import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, constants, existsSync, mkdirSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { readdir } from 'node:fs/promises';
import { dirname, join } from 'node:path';

import { MANIFEST_URL, MAX_MANIFEST_BYTES, newer, parseManifest } from './update-manifest.mjs';

const CHECK_EVERY_MS = 6 * 60 * 60 * 1000;
const FIRST_CHECK_MS = 15000;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

// Dropped connections, lookups and timeouts pass; a 4xx, a wrong size or checksum will not.
const transient = error => error?.name === 'TimeoutError'
  || ['ECONNRESET', 'ECONNREFUSED', 'EAI_AGAIN', 'ETIMEDOUT', 'ENOTFOUND', 'UND_ERR_SOCKET', 'UND_ERR_CONNECT_TIMEOUT', 'UND_ERR_HEADERS_TIMEOUT', 'UND_ERR_BODY_TIMEOUT'].includes(error?.cause?.code)
  || /fetch failed|timed? ?out|HTTP 5\d\d/i.test(String(error?.message));

const run = (command, args) => new Promise((resolve, reject) =>
  execFile(command, args, { timeout: 300000 }, (error, stdout, stderr) => error ? reject(new Error(stderr || error.message)) : resolve(stdout)));

// Waits for Iris and its irisd to be gone, swaps the bundle (putting the old one back if that fails), and
// opens the new one.
const SWAP = `
  while kill -0 "$PID" 2>/dev/null; do sleep 0.2; done
  i=0; while [ -S "$SOCK" ] && [ $i -lt 50 ]; do sleep 0.2; i=$((i+1)); done
  rm -rf "$T.old"
  mv "$T" "$T.old" && mv "$N" "$T" && rm -rf "$T.old" || { [ -d "$T.old" ] && [ ! -d "$T" ] && mv "$T.old" "$T"; }
  xattr -dr com.apple.quarantine "$T" 2>/dev/null
  $OPEN "$T"`;

export class Updater {
  /** idle | checking | current | downloading | ready | installing | error */
  status = { state: 'idle' };
  #timer = null;

  /**
   * `fetch` reads the web (Electron's net.fetch); `version` is the running app's; `bundle` the .app to
   * replace; `send` is told of every change. The rest is for tests.
   */
  constructor({ fetch, version, bundle, cacheDir, send = () => {}, manifestUrl = MANIFEST_URL, arch = process.arch, socket = '', open = 'open', retryMs = 1000 }) {
    Object.assign(this, { fetch, version, bundle, cacheDir, send, manifestUrl, arch, socket, open, retryMs });
  }

  #set(status) { this.status = status; this.send(status); }

  /** Checks a little after launch, then every six hours. */
  start() {
    // Downloads of this version or older are not needed any more.
    try { for (const v of readdirSync(this.cacheDir)) if (!newer(v, this.version)) rmSync(join(this.cacheDir, v), { recursive: true, force: true }); } catch { /* none yet */ }
    const check = () => this.check().catch(() => {});
    const first = setTimeout(check, FIRST_CHECK_MS);
    this.#timer = setInterval(check, CHECK_EVERY_MS);
    first.unref?.(); this.#timer.unref?.();
  }

  stop() { clearInterval(this.#timer); }

  /** Looks for a newer version and downloads it. A check nobody asked for fails quietly. */
  async check({ manual = false } = {}) {
    if (['checking', 'downloading', 'ready', 'installing'].includes(this.status.state)) return this.status;
    this.#set({ state: 'checking', manual });
    try {
      const response = await this.#fetch(this.manifestUrl, { cache: 'no-store', headers: { 'Cache-Control': 'no-cache' }, timeoutMs: 30000 });
      if (!response.ok) throw new Error(`Could not read the update manifest (HTTP ${response.status}).`);
      const text = Buffer.from(await this.#read(response, MAX_MANIFEST_BYTES, 'The update manifest is too large')).toString('utf8');
      const latest = parseManifest(text, this.arch);
      if (!newer(latest.version, this.version)) { this.#set({ state: 'current', version: this.version }); return this.status; }
      await this.#download(latest);
    } catch (error) {
      this.#set({ state: manual ? 'error' : 'idle', message: error.message });
    }
    return this.status;
  }

  async #fetch(url, { timeoutMs, ...options }) {
    for (let attempt = 1; ; attempt++) {
      try {
        const response = await this.fetch(url, { ...options, signal: AbortSignal.timeout(timeoutMs) });
        if (response.status >= 500 && attempt < 3) { await response.body?.cancel?.().catch(() => {}); await sleep(this.retryMs * 2 ** (attempt - 1)); continue; }
        return response;
      } catch (error) {
        if (!transient(error) || attempt >= 3) throw error;
        await sleep(this.retryMs * 2 ** (attempt - 1));
      }
    }
  }

  async #read(response, limit, tooLarge, onChunk = () => {}) {
    const chunks = [];
    let bytes = 0;
    for await (const chunk of response.body) {
      bytes += chunk.length;
      if (bytes > limit) throw new Error(tooLarge);
      chunks.push(chunk);
      onChunk(bytes);
    }
    return Buffer.concat(chunks);
  }

  async #download(latest) {
    for (let attempt = 1; ; attempt++) {
      try { return await this.#downloadOnce(latest); }
      catch (error) {
        if (!transient(error) || attempt >= 3) throw error;
        await sleep(this.retryMs * 2 * attempt);
      }
    }
  }

  async #downloadOnce({ version, url, sha512, size }) {
    this.#set({ state: 'downloading', version, progress: 0 });
    const dir = join(this.cacheDir, version);
    rmSync(dir, { recursive: true, force: true });
    mkdirSync(dir, { recursive: true });
    const response = await this.fetch(url, { signal: AbortSignal.timeout(10 * 60 * 1000) });
    if (!response.ok) throw new Error(`The download failed (HTTP ${response.status})`);
    let shown = 0;
    const data = await this.#read(response, size, 'The download is larger than the release says', bytes => {
      if (bytes / size - shown > 0.01) { shown = bytes / size; this.#set({ state: 'downloading', version, progress: shown }); }
    });
    if (data.length !== size) throw new Error('The download is not the size the release says');
    if (createHash('sha512').update(data).digest('base64') !== sha512) throw new Error('The download does not match its checksum');
    const zip = join(dir, 'update.zip');
    writeFileSync(zip, data);
    await run('/usr/bin/ditto', ['-x', '-k', zip, join(dir, 'app')]);
    rmSync(zip, { force: true });
    const app = (await readdir(join(dir, 'app'))).find(name => name.endsWith('.app'));
    if (!app) throw new Error('The update holds no app');
    this.#set({ state: 'ready', version, path: join(dir, 'app', app) });
  }

  /** Whether the app can be replaced where it is. */
  writable() {
    try { accessSync(dirname(this.bundle), constants.W_OK); return true; } catch { return false; }
  }

  /**
   * Leaves a process behind that swaps the app once process `pid` (this one) and its irisd are gone. The
   * caller then quits.
   */
  async install({ pid = process.pid } = {}) {
    const ready = this.status;
    if (ready.state !== 'ready' || !this.bundle || !existsSync(ready.path)) throw new Error('There is no update ready to install');
    if (!this.writable()) throw new Error(`Iris can’t replace itself in ${dirname(this.bundle)}. Move it to Applications and try again.`);
    this.#set({ state: 'installing', version: ready.version });
    try {
      const child = spawn('/bin/sh', ['-c', SWAP], { detached: true, stdio: 'ignore',
        env: { ...process.env, PID: String(pid), SOCK: this.socket, T: this.bundle, N: ready.path, OPEN: this.open } });
      await new Promise((resolve, reject) => { child.once('spawn', resolve); child.once('error', reject); });
      child.unref();
    } catch (error) { this.#set(ready); throw error; }
  }
}
