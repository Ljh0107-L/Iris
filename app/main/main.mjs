// The desktop shell: the window, menus, dialogs and notifications. Everything
// else is irisd's, which this only passes messages to.
import { app, BrowserWindow, Menu, Notification, dialog, ipcMain, nativeTheme, net, screen, shell } from 'electron';
import { existsSync, mkdirSync } from 'node:fs';
import { rename, writeFile } from 'node:fs/promises';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { Daemon } from './daemon.mjs';
import { Updater } from './updater.mjs';
import { resolveShellEnv } from './shell-env.mjs';
import { MIN_SIZE, openingBounds, readWindowState, rememberWindow } from './window-state.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const irisHome = process.env.IRIS_HOME ? resolve(process.env.IRIS_HOME) : join(homedir(), '.iris');
// Tests drive the app with this set: no native dialog can be answered there.
const testing = process.env.IRIS_TEST === '1';
// Tests run behind the user's back: no window on screen, no Dock icon, no
// focus taken. A hidden window still draws, because it is not throttled.
// IRIS_TEST_SHOW=1 shows it, to watch a test run.
const hidden = testing && process.env.IRIS_TEST_SHOW !== '1';
if (hidden) app.setActivationPolicy?.('accessory');

// All of Electron's own data lives under the Iris data directory.
mkdirSync(join(irisHome, 'app'), { recursive: true, mode: 0o700 });
app.setName('Iris');
app.setPath('userData', join(irisHome, 'app'));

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
const seenByTests = { notifications: [], opened: [], quitQuestions: [], quitAnswer: process.env.IRIS_TEST_QUIT ?? 'quit' };
if (testing) globalThis.irisTest = seenByTests;

function notify(sessionId, title, body) {
  if (window?.isFocused()) return;
  if (testing) { seenByTests.notifications.push({ sessionId, title, body }); return; }
  if (!Notification.isSupported()) return;
  const notification = new Notification({ title, body });
  notification.on('click', () => { showWindow(); send('open-session', { id: sessionId }); });
  notification.show();
  if (!app.isInFocus?.()) app.dock?.setBadge('•');
}

const SESSION_BATCH_MS = 16;
const SESSION_BATCH_MAX = 64;
let sessionBatch = [];
let sessionBatchTimer = null;

function flushSessionBatch() {
  if (sessionBatchTimer) { clearTimeout(sessionBatchTimer); sessionBatchTimer = null; }
  if (!sessionBatch.length) return;
  const batch = sessionBatch;
  sessionBatch = [];
  send('daemon-batch', batch);
}

function onDaemonEvent(message) {
  if (message.event === 'session') {
    sessionBatch.push(message);
    if (sessionBatch.length >= SESSION_BATCH_MAX) flushSessionBatch();
    else if (!sessionBatchTimer) sessionBatchTimer = setTimeout(flushSessionBatch, SESSION_BATCH_MS);
    return;
  }
  flushSessionBatch();
  if (message.event === 'sessions') titles = new Map(message.data.map(s => [s.id, s.title]));
  if (message.event === 'finished') notify(message.session, titles.get(message.session) || 'Iris', 'The reply is ready.');
  if (message.event === 'attention') notify(message.session, titles.get(message.session) || 'Iris', message.text);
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
    // A test never opens the browser: it reads where the app wanted to go.
    if (testing) { seenByTests.opened.push(url); return null; }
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
  'shell.installUpdate': () => installUpdate(),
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
  const statePath = join(irisHome, 'app', 'window.json');
  const saved = readWindowState(statePath);
  const displays = screen.getAllDisplays();
  const main = screen.getPrimaryDisplay();
  window = new BrowserWindow({
    ...openingBounds(saved, [main, ...displays.filter(d => d.id !== main.id)].map(d => d.workArea)),
    minWidth: MIN_SIZE.width,
    minHeight: MIN_SIZE.height,
    ...(saved?.fullscreen === true ? { fullscreen: true } : {}),
    title: 'Iris',
    backgroundColor: nativeTheme.shouldUseDarkColors ? '#121214' : '#fdfdfd',
    titleBarStyle: 'hiddenInset',
    trafficLightPosition: { x: 18, y: 16 },
    icon: join(root, 'build/icon.png'),
    show: !testing,
    webPreferences: { preload: join(root, 'app/main/preload.cjs'), contextIsolation: true, nodeIntegration: false, sandbox: true, backgroundThrottling: !testing },
  });
  rememberWindow(window, statePath);
  if (testing && !hidden) window.showInactive();
  window.on('focus', () => app.dock?.setBadge(''));
  window.on('enter-full-screen', () => send('fullscreen', true));
  window.on('leave-full-screen', () => send('fullscreen', false));
  window.webContents.setWindowOpenHandler(({ url }) => { shellMethods['shell.openExternal']({ url }); return { action: 'deny' }; });
  window.webContents.on('will-navigate', (event, url) => {
    if (url !== window.webContents.getURL()) { event.preventDefault(); shellMethods['shell.openExternal']({ url }); }
  });
  window.on('closed', () => { flushSessionBatch(); window = null; });
  if (process.env.IRIS_DEV_URL) window.loadURL(process.env.IRIS_DEV_URL);
  else window.loadFile(join(root, 'dist/renderer/index.html'));
}

function showWindow() {
  if (!window) createWindow();
  else if (hidden) return;
  else { if (window.isMinimized()) window.restore(); window.show(); window.focus(); }
}

function buildMenu() {
  const command = name => () => { showWindow(); send('menu', { command: name }); };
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
    cacheDir: join(irisHome, 'app', 'updates'),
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

const appIcon = () => ({ icon: join(root, 'build/icon.png') });

// Check for Updates… always ends with a sentence on where things stand, as other Mac apps do.
async function checkForUpdatesFromMenu() {
  if (!updater) return;
  if (updater.status.state === 'downloading') {
    await dialog.showMessageBox(window ?? undefined, { ...appIcon(), message: 'An update is downloading', detail: `Iris ${updater.status.version} will be ready to install in a moment.` });
    return;
  }
  const status = ['ready', 'installing'].includes(updater.status.state) ? updater.status : await updater.check({ manual: true });
  if (status.state === 'current') {
    await dialog.showMessageBox(window ?? undefined, { ...appIcon(), message: 'Iris is up to date', detail: `You have the latest version, ${app.getVersion()}.` });
  } else if (status.state === 'error') {
    await dialog.showMessageBox(window ?? undefined, { type: 'warning', message: 'Couldn’t check for updates', detail: `${status.message}\n\nCheck your connection and try again.` });
  } else if (status.state === 'ready') {
    announced.add(status.version);
    const { response } = await dialog.showMessageBox(window ?? undefined, { ...appIcon(), message: `Iris ${status.version} is ready to install`,
      detail: `You have ${app.getVersion()}. Iris restarts to update.`, buttons: ['Restart to Update', 'Later'], defaultId: 0, cancelId: 1 });
    if (response === 0) await installUpdate().catch(error => dialog.showErrorBox('Couldn’t install the update', error.message));
  }
}

// The same one question as quitting, then quit for good: the swap waits for Iris and its irisd to be gone.
async function installUpdate() {
  if (!updater || updater.status.state !== 'ready' || quitting) return false;
  if (!updater.writable()) throw new Error(`Iris can’t replace itself in ${dirname(updater.bundle)}. Move it to Applications and try again.`);
  quitting = true;
  if (!await confirmQuit({ message: 'Restart to update?', action: 'Restart to Update' })) { quitting = false; return false; }
  try { await updater.install(); }
  catch (error) { quitting = false; throw error; }
  window?.hide();
  await prepareUpdateResume();
  await daemon.shutdown(3000, { preserveTasks: true });
  app.exit(0);
  return true;
}

// ---------------------------------------------------------------- quitting
// Quit means gone: everything on this Mac stops at once, after at most one
// question. Conversations on SSH hosts keep running there.
async function confirmQuit({ message = 'Quit Iris?', action = 'Quit Anyway' } = {}) {
  let status;
  try { status = await Promise.race([daemon.request('daemon.status', {}), new Promise((_, reject) => setTimeout(() => reject(new Error('timeout')), 1000))]); }
  catch { return true; }
  const working = status.working?.length ?? 0;
  const commands = status.commands ?? 0;
  if (!working && !commands) return true;
  const parts = [];
  if (working) parts.push(working === 1 ? 'a conversation is still working' : `${working} conversations are still working`);
  if (commands) parts.push(commands === 1 ? 'a command is still running' : `${commands} commands are still running`);
  const detail = `On this Mac ${parts.join(' and ')}. ${action === 'Quit Anyway' ? 'Quitting' : 'Restarting'} stops them.`;
  if (testing) {
    seenByTests.quitQuestions.push(detail);
    return seenByTests.quitAnswer !== 'cancel';
  }
  const { response } = await dialog.showMessageBox(window ?? undefined, {
    type: 'warning', message, detail, buttons: [action, 'Cancel'], defaultId: 0, cancelId: 1,
  });
  return response === 0;
}

// Before an update swap quits the daemon, ask it to mark the sessions that are
// running so the new daemon resumes them with an update-restart prompt. A plain
// Cmd+Q never calls this, so ordinary quits stay idle.
async function prepareUpdateResume() {
  try {
    const version = updater?.status?.version ?? '';
    await Promise.race([
      daemon.request('update.prepareRestart', { version }),
      new Promise((_, reject) => setTimeout(() => reject(new Error('prepare restart timeout')), 2500)),
    ]);
  } catch (error) {
    // An older daemon or no running sessions: the swap and quit proceed anyway.
    console.warn('update resume marker was not written:', error?.message ?? error);
  }
}

app.on('before-quit', event => {
  if (quitting) return;
  event.preventDefault();
  quitting = true;
  void (async () => {
    if (!await confirmQuit()) { quitting = false; return; }
    window?.hide();
    await daemon.shutdown();
    app.exit(0);
  })();
});

if (!app.requestSingleInstanceLock()) app.exit(0);
else {
  app.on('second-instance', showWindow);
  app.on('activate', showWindow);
  app.on('window-all-closed', () => { /* stays in the Dock, as Mac apps do */ });
  app.whenReady().then(async () => {
    // An app opened from the Dock lacks the PATH the user's shell sets up.
    const environment = testing ? process.env : { ...process.env, ...await resolveShellEnv() };
    daemon = new Daemon({ command: irisdPath(), env: { ...environment, IRIS_HOME: irisHome, IRIS_WEB_DIR: join(root, 'dist/renderer') } });
    daemon.on('event', onDaemonEvent);
    daemon.on('disconnected', message => send('connection', { connected: false, message }));
    daemon.on('reconnected', () => send('connection', { connected: true }));
    startUpdater();
    buildMenu();
    createWindow();
    daemon.connect().catch(error => send('connection', { connected: false, message: error.message }));
  });
}
