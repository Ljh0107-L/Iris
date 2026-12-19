import { normalizeFilePath } from './file-paths.js';

// Only skip tools known not to change workspace files. Even a failed shell
// command or an unfamiliar MCP tool can have side effects.
const READ_ONLY = new Set([
  'read_file', 'read', 'view_image', 'grep_files', 'glob_files', 'web_search', 'web_fetch',
  'list_tasks', 'list_sessions', 'view_chat', 'cron_list', 'skill', 'update_plan', 'ask_user',
]);
const FILE_TOOLS = new Set(['write_file', 'edit_file', 'write', 'edit', 'apply_patch']);

function targets(call) {
  let args;
  try { args = JSON.parse(call.arguments); } catch { return []; }
  if (call.name !== 'apply_patch') return [args?.path ?? args?.file_path];
  const patch = args?.input ?? args?.patch;
  if (typeof patch !== 'string') return [];
  return Array.from(patch.matchAll(/^\*\*\* (?:(?:Add|Update|Delete) File|Move to): (.+)$/gm), m => m[1].trim());
}

const resolve = (cwd, path) => normalizeFilePath(path.startsWith('/') ? path : `${cwd}/${path}`);

// null means refresh everything; an empty set means nothing changed. Stamped
// entries append in order; loading change originals can replace rows in place.
export function changedFiles(previous, entries, cwd) {
  const paths = new Set();
  if (!previous || !entries) return paths;
  if (entries.length < previous.length || entries[previous.length - 1]?.id !== previous.at(-1)?.id) return null;
  let calls;
  for (let i = previous.length; i < entries.length; i++) {
    const { entry } = entries[i];
    if (entry.role === 'user' && (entry.kind === 'shell' || entry.kind === 'task' ||
        (entry.kind === 'notice' && entry.text?.startsWith('[The user put these files back')))) return null;
    if (entry.role === 'assistant') calls = undefined;
    if (entry.role !== 'tool_result' || READ_ONLY.has(entry.name)) continue;
    if (entry.name && !FILE_TOOLS.has(entry.name)) return null;
    // Results of one assistant reply are contiguous, even across event batches.
    if (!calls) {
      let j = i - 1;
      while (j >= 0 && entries[j].entry.role === 'tool_result') j--;
      const blocks = entries[j]?.entry.blocks ?? [];
      calls = new Map(blocks.filter(b => b.type === 'tool_call').map(b => [b.id, b]));
    }
    const call = calls.get(entry.call_id);
    if (!call || (entry.name && entry.name !== call.name)) return null;
    if (READ_ONLY.has(call.name)) continue;
    if (!FILE_TOOLS.has(call.name)) return null;
    if (entry.is_error) continue;
    const files = targets(call);
    if (!files.length) return null;
    for (const path of files) {
      if (typeof path !== 'string' || !path) return null;
      paths.add(resolve(cwd, path));
    }
  }
  return paths;
}

export function fileRefresh(paths, cwd, home, manual = false) {
  const absolute = path => resolve(cwd, home && path.startsWith('~/') ? home + path.slice(1) : path);
  return {
    manual,
    file: path => !paths || paths.has(absolute(path)),
    directory(path, listing) {
      if (!paths) return true;
      const prefix = absolute(path).replace(/\/$/, '') + '/';
      for (const file of paths) {
        if (!file.startsWith(prefix)) continue;
        const slash = file.indexOf('/', prefix.length);
        if (slash < 0) return true;
        // A write can create missing parents, but an existing subtree needs
        // only its own listing refreshed.
        const child = file.slice(prefix.length, slash);
        if (!listing?.entries?.some(e => e.dir && e.name === child)) return true;
      }
      return false;
    },
    images(root) {
      if (!paths) return true;
      for (const img of root.querySelectorAll('img[data-preview-path]')) {
        if (paths.has(absolute(img.dataset.previewPath))) return true;
      }
      return false;
    },
  };
}
