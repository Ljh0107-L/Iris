// The desktop shell: the window, menus, dialogs and notifications. Everything
// else is irisd's, which this only passes messages to.
import { app, BrowserWindow, Menu, Notification, dialog, ipcMain, nativeTheme, net, screen, shell } from 'electron';
import { existsSync, mkdirSync } from 'node:fs';
import { rename, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { Daemon, withTimeout } from './daemon.mjs';
import { Updater } from './updater.mjs';
import { resolveShellEnv } from './shell-env.mjs';
import { MIN_SIZE, openingBounds, readWindowState, rememberWindow } from './window-state.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const irisHome = process.env.IRIS_HOME ? resolve(process.env.IRIS_HOME) : join(homedir(), '.iris');
const appData = join(irisHome, 'app');
const icon = join(root, 'build/icon.png');
// Tests drive the app with this set: no native dialog can be answered there.
const testing = process.env.IRIS_TEST === '1';
// Tests run behind the user's back: no window on screen, no Dock icon, no
// focus taken. A hidden window still draws, because it is not throttled.
// IRIS_TEST_SHOW=1 shows it, to watch a test run.
const hidden = testing && process.env.IRIS_TEST_SHOW !== '1';
if (hidden) app.setActivationPolicy?.('accessory');

// All of Electron's own data lives under the Iris data directory.
mkdirSync(appData, { recursive: true, mode: 0o700 });
app.setName('Iris');
app.setPath('userData', appData);

function irisdPath() {
  if (process.env.IRIS_IRISD) return process.env.IRIS_IRISD;
  if (app.isPackaged) return join(process.resourcesPath, 'irisd');
  const built = ['release', 'debug'].map(kind => join(root, 'target', kind, 'irisd'));
  return built.find(existsSync) ?? built[0];
}

let window = null;
let daemon = null;
let quitting = false;
let titles = new Map();
let updater = null;

const send = (channel, payload) => { if (window && !window.isDestroyed()) window.webContents.send('iris:event', { channel, payload }); };

// What tests can see in place of native notifications and dialogs.
const seenByTests = { notifications: [], quitQuestions: [], quitAnswer: process.env.IRIS_TEST_QUIT ?? 'quit' };
if (testing) globalThis.irisTest = seenByTests;

function notify(sessionId, title, body) {
  if (window?.isFocused()) return;
  if (testing) { seenByTests.notifications.push({ sessionId, title, body }); return; }
  if (!Notification.isSupported()) return;
  const notification = new Notification({ title, body });
  notification.on('click', () => sendToWindow('open-session', { id: sessionId }));
  notification.show();
}

// First output after a pause goes straight through. Pace sustained bursts
// against the previous flush, without delaying questions or completion.
const SESSION_BATCH_MS = 32;
const SESSION_BATCH_MAX = 64;
let sessionBatch = [];
let sessionBatchTimer = null;
let lastFlush = -Infinity;

function flushSessionBatch() {
  if (sessionBatchTimer) { clearTimeout(sessionBatchTimer); sessionBatchTimer = null; }
  if (!sessionBatch.length) return;
  const batch = sessionBatch;
  sessionBatch = [];
  lastFlush = performance.now();
  send('daemon-batch', batch);
}

function onDaemonEvent(message) {
  if (message.event === 'session') {
    sessionBatch.push(message);
    const remaining = lastFlush + SESSION_BATCH_MS - performance.now();
    if (remaining <= 0 || sessionBatch.length >= SESSION_BATCH_MAX ||
        ['asks', 'turn_start', 'turn_end', 'error'].includes(message.data.type)) flushSessionBatch();
    else if (!sessionBatchTimer) sessionBatchTimer = setTimeout(flushSessionBatch, remaining);
    return;
  }
  flushSessionBatch();
  if (message.event === 'sessions') titles = new Map(message.data.map(s => [s.id, s.title]));
  if (message.event === 'finished' || message.event === 'attention') {
    notify(message.session, titles.get(message.session) || 'Iris', message.event === 'finished' ? 'The reply is ready.' : message.text);
  }
  send('daemon', message);
}

// ---------------------------------------------------------------- shell methods
const shellMethods = {
  'shell.pickFolder': async (_params) => {
    if (testing && process.env.IRIS_TEST_FOLDER) return process.env.IRIS_TEST_FOLDER;
    const result = await dialog.showOpenDialog(window, { properties: ['openDirectory', 'createDirectory'] });
    return result.canceled ? null : result.filePaths[0];
  },
  'shell.pickFiles': async () => {
    const result = await dialog.showOpenDialog(window, { properties: ['openFile', 'multiSelections'] });
    return result.canceled ? [] : result.filePaths;
  },
  'shell.openExternal': ({ url }) => {
    if (/^(https?|mailto):/i.test(url)) return shell.openExternal(url);
    return null;
  },
  'shell.showInFolder': ({ path }) => { shell.showItemInFolder(path); },
  // Saves bytes where the person chooses, never leaving a half-written file there.
  'shell.saveFile': async ({ name, data }) => {
    const safe = String(name || 'download').replace(/[/\\\0]/g, '_');
    let target;
    if (testing && process.env.IRIS_TEST_DOWNLOADS) target = join(process.env.IRIS_TEST_DOWNLOADS, safe);
    else {
      const result = await dialog.showSaveDialog(window, { defaultPath: join(app.getPath('downloads'), safe) });
      if (result.canceled || !result.filePath) return null;
      target = result.filePath;
    }
    const draft = `${target}.iris-download`;
    await writeFile(draft, Buffer.from(data, 'base64'));
    await rename(draft, target);
    return target;
  },
  'shell.installUpdate': () => quit(true),
  'shell.appearance': ({ theme }) => { nativeTheme.themeSource = ['light', 'dark'].includes(theme) ? theme : 'system'; },
  'shell.info': () => ({ version: app.getVersion(), irisHome, userHome: homedir(), fullscreen: window?.isFullScreen() ?? false }),
};

ipcMain.handle('iris:invoke', async (_event, method, params = {}) => {
  if (method.startsWith('shell.')) {
    const handler = shellMethods[method];
    if (!handler) throw new Error(`Unknown method ${method}`);
    return handler(params);
  }
  if (method === 'shutdown') throw new Error('Quit the app to shut down.');
  return daemon.request(method, params);
});

// ---------------------------------------------------------------- window & menu
function createWindow() {
  const statePath = join(appData, 'window.json');
  const saved = readWindowState(statePath);
  const displays = screen.getAllDisplays();
  const main = screen.getPrimaryDisplay();
  const win = new BrowserWindow({
    ...openingBounds(saved, [main, ...displays.filter(d => d.id !== main.id)].map(d => d.workArea)),
    minWidth: MIN_SIZE.width,
    minHeight: MIN_SIZE.height,
    ...(saved?.fullscreen === true ? { fullscreen: true } : {}),
    title: 'Iris',
    // The renderer paints the canvas opaquely; only the docked sidebar lets the material through.
    backgroundColor: '#00000000',
    vibrancy: 'sidebar',
    visualEffectState: 'followWindow',
    titleBarStyle: 'hiddenInset',
    trafficLightPosition: { x: 16, y: 14 },
    icon,
    show: !testing,
    webPreferences: { preload: join(root, 'app/main/preload.cjs'), contextIsolation: true, nodeIntegration: false, sandbox: true, backgroundThrottling: !testing },
  });
  window = win;
  rememberWindow(win, statePath);
  if (testing && !hidden) win.showInactive();
  win.on('enter-full-screen', () => send('fullscreen', true));
  win.on('leave-full-screen', () => send('fullscreen', false));
  win.webContents.setWindowOpenHandler(({ url }) => { shellMethods['shell.openExternal']({ url }); return { action: 'deny' }; });
  win.webContents.on('will-navigate', (event, url) => {
    if (url !== win.webContents.getURL()) { event.preventDefault(); shellMethods['shell.openExternal']({ url }); }
  });
  win.on('closed', () => {
    if (window !== win) return;
    window = null;
    flushSessionBatch();
  });
  if (process.env.IRIS_DEV_URL) win.loadURL(process.env.IRIS_DEV_URL);
  else win.loadFile(join(root, 'dist/renderer/index.html'));
}

function showWindow() {
  if (!window || window.isDestroyed()) createWindow();
  else if (hidden) return;
  else { if (window.isMinimized()) window.restore(); window.show(); window.focus(); }
}

// A notification or menu command can reopen a closed window. Wait for its IPC listener.
function sendToWindow(channel, payload) {
  showWindow();
  const contents = window.webContents;
  if (!contents.getURL() || contents.isLoadingMainFrame()) contents.once('did-finish-load', () => send(channel, payload));
  else send(channel, payload);
}

function buildMenu() {
  const command = name => () => sendToWindow('menu', { command: name });
  Menu.setApplicationMenu(Menu.buildFromTemplate([
    { label: 'Iris', submenu: [{ role: 'about' }, ...(updater ? [{ label: 'Check for Updates…', click: () => void checkForUpdatesFromMenu() }] : []), { type: 'separator' }, { label: 'Settings…', accelerator: 'Cmd+,', click: command('settings') }, { type: 'separator' }, { role: 'services' }, { type: 'separator' }, { role: 'hide' }, { role: 'hideOthers' }, { role: 'unhide' }, { type: 'separator' }, { role: 'quit' }] },
    { label: 'File', submenu: [{ label: 'New Conversation', accelerator: 'Cmd+N', click: command('new') }, { type: 'separator' }, { role: 'close' }] },
    { role: 'editMenu' },
    { label: 'View', submenu: [{ label: 'Toggle Sidebar', accelerator: 'Cmd+\\', click: command('sidebar') }, { label: 'Find in Conversation', accelerator: 'Cmd+F', click: command('find') }, { type: 'separator' }, { role: 'resetZoom' }, { role: 'zoomIn' }, { role: 'zoomOut' }, { type: 'separator' }, { role: 'togglefullscreen' }, { role: 'toggleDevTools' }] },
    { role: 'windowMenu' },
  ]));
}

// ---------------------------------------------------------------- updates
// Only the installed app updates itself: not a test, not a copy run from the source.
function startUpdater() {
  const exe = app.getPath('exe');
  const at = exe.indexOf('.app/');
  if (!app.isPackaged || testing || process.platform !== 'darwin' || at < 0) return;
  updater = new Updater({
    fetch: (url, options) => net.fetch(url, options),
    version: app.getVersion(),
    bundle: exe.slice(0, at + 4),
    cacheDir: join(appData, 'updates'),
    socket: join(irisHome, 'run', 'irisd.sock'),
    send: status => {
      send('update', status);
      // Found by a check nobody asked for: the app says so once, and the menu has it from then on.
      if (status.state === 'ready' && !announced.has(status.version)) { announced.add(status.version); send('update-ready', status); }
    },
  });
  updater.start();
}
const announced = new Set();

// Check for Updates… always ends with a sentence on where things stand, as other Mac apps do.
async function checkForUpdatesFromMenu() {
  if (!updater) return;
  const show = (message, detail, options) => dialog.showMessageBox(window ?? undefined, { icon, message, detail, ...options });
  if (updater.status.state === 'downloading') {
    return show('An update is downloading', `Iris ${updater.status.version} will be ready to install in a moment.`);
  }
  const status = await updater.check({ manual: true });
  if (status.state === 'current') {
    return show('Iris is up to date', `You have the latest version, ${app.getVersion()}.`);
  } else if (status.state === 'error') {
    return show('Couldn’t check for updates', `${status.message}\n\nCheck your connection and try again.`, { type: 'warning' });
  } else if (status.state === 'ready') {
    const { response } = await show(`Iris ${status.version} is ready to install`, `You have ${app.getVersion()}. Iris restarts to update.`,
      { buttons: ['Restart to Update', 'Later'], defaultId: 0, cancelId: 1 });
    if (response === 0) await quit(true).catch(error => dialog.showErrorBox('Couldn’t install the update', error.message));
  }
}

// ---------------------------------------------------------------- quitting
async function confirmQuit(restart) {
  let status;
  try { status = await withTimeout(daemon.request('daemon.status', {}), 1000); }
  catch { return true; }
  const working = status.working?.length ?? 0;
  const commands = status.commands ?? 0;
  if (!working && !commands) return true;
  const parts = [];
  if (working) parts.push(working === 1 ? 'a conversation is still working' : `${working} conversations are still working`);
  if (commands) parts.push(commands === 1 ? 'a command is still running' : `${commands} commands are still running`);
  const detail = `On this Mac ${parts.join(' and ')}. ${restart ? 'Restarting' : 'Quitting'} stops them.`;
  if (testing) {
    seenByTests.quitQuestions.push(detail);
    return seenByTests.quitAnswer !== 'cancel';
  }
  const { response } = await dialog.showMessageBox(window ?? undefined, {
    type: 'warning', message: restart ? 'Restart to update?' : 'Quit Iris?', detail,
    buttons: [restart ? 'Restart to Update' : 'Quit Anyway', 'Cancel'], defaultId: 0, cancelId: 1,
  });
  return response === 0;
}

// Only an update marks sessions for resumption and preserves background tasks.
async function quit(restart) {
  if (quitting || (restart && updater?.status.state !== 'ready')) return false;
  quitting = true;
  try {
    if (!await confirmQuit(restart)) return false;
    if (restart) await updater.install();
    window?.hide();
    if (restart) {
      const { version } = updater.status;
      await withTimeout(daemon.request('update.prepareRestart', { version }), 2500)
        .catch(error => console.warn('update resume marker was not written:', error.message));
    }
    await daemon.shutdown(3000, { preserveTasks: restart });
    app.exit(0);
    return true;
  } finally { quitting = false; }
}

app.on('before-quit', event => {
  if (!daemon) return;
  event.preventDefault();
  void quit(false);
});

if (!app.requestSingleInstanceLock()) app.exit(0);
else {
  app.on('second-instance', showWindow);
  app.on('activate', showWindow);
  app.on('window-all-closed', () => { /* stays in the Dock, as Mac apps do */ });
  app.whenReady().then(async () => {
    // An app opened from the Dock lacks the PATH the user's shell sets up.
    const environment = testing ? process.env : { ...process.env, ...await resolveShellEnv() };
    daemon = new Daemon({ command: irisdPath(), env: { ...environment, IRIS_HOME: irisHome } });
    daemon.on('event', onDaemonEvent);
    daemon.on('disconnected', message => {
      flushSessionBatch();
      send('connection', { connected: false, message });
    });
    daemon.on('reconnected', () => send('connection', { connected: true }));
    startUpdater();
    buildMenu();
    createWindow();
    daemon.connect().catch(error => send('connection', { connected: false, message: error.message }));
  });
}
