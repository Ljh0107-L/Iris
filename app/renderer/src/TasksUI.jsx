// What runs in the background of a conversation. Commands are listed beside it (Background tasks, as in
// Claude); subagents have tabs of their own (AgentTabs.jsx). irisd pushes the list; the output of a
// command is read only while it is open.
import { useEffect, useState } from 'react';
import { Icon } from './Icons.jsx';
import { api, notify, set as setStore, useStore } from './store.js';

const NONE = { tasks: [], finished: 0, failed: 0 };
const OUTPUT_EVERY_MS = 2000;

export const useTasks = sessionId => useStore(s => s.transcripts[sessionId]?.tasks) ?? NONE;
const ofKind = (list, kind) => list.tasks.filter(task => task.kind === kind);
const isRunning = task => task.state === 'running';

export function spokenDuration(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  return `${Math.floor(s / 3600)}h ${Math.floor(s % 3600 / 60)}m`;
}

// Counted here, once a second, only while the task runs.
export function Elapsed({ task }) {
  const [, tick] = useState(0);
  useEffect(() => {
    if (!isRunning(task)) return;
    const timer = setInterval(() => tick(n => n + 1), 1000);
    return () => clearInterval(timer);
  }, [task.state]);
  return <span className="task-time">{spokenDuration((task.ended_at ?? Date.now()) - task.started_at)}</span>;
}

function useTaskDetail(sessionId, task) {
  const [detail, setDetail] = useState(null);
  const [error, setError] = useState('');
  useEffect(() => {
    let alive = true;
    const read = () => api('session.task', { id: sessionId, task: task.id })
      .then(value => { if (alive) { setDetail(value); setError(''); } }, e => { if (alive) setError(e.message); });
    read();
    // A command prints without telling anyone.
    const timer = task.kind === 'command' && isRunning(task) ? setInterval(read, OUTPUT_EVERY_MS) : null;
    return () => { alive = false; clearInterval(timer); };
  }, [sessionId, task.id, task.state]);
  return { detail, error };
}

export const stopTask = (sessionId, task) => api('session.stopTask', { id: sessionId, task: task.id }).catch(e => notify(e.message, 'error'));

function StopButton({ sessionId, task }) {
  return <button type="button" className="task-stop" aria-label={`Stop ${task.title}`} title="Stop" onClick={() => stopTask(sessionId, task)}><Icon name="stop" size={20} /></button>;
}

const MARKS = { done: 'check', failed: 'alert', stopped: 'x' };
const markOf = task => MARKS[task.state] ?? 'terminal';

function CommandDetail({ sessionId, task }) {
  const { detail, error } = useTaskDetail(sessionId, task);
  if (!detail) return <div className="task-detail">{error && <div className="task-error">{error}</div>}</div>;
  return (
    <div className="task-detail">
      <pre className="task-command">{detail.command}</pre>
      <pre className="task-output">{detail.output.trimEnd() || 'No output yet'}</pre>
      {task.status && <div className={`task-status ${task.state}`} title={detail.log}>{task.status}</div>}
    </div>
  );
}

function CommandRow({ sessionId, task }) {
  const [open, setOpen] = useState(false);
  return (
    <div className={`task-item ${task.state}`}>
      <div className="task-row">
        <button type="button" className="task-main" aria-expanded={open} title={task.title} onClick={() => setOpen(o => !o)}>
          <Icon name={markOf(task)} size={16} className="task-mark" />
          <span className="task-title">{task.title}</span>
          <Elapsed task={task} />
        </button>
        {isRunning(task) && <StopButton sessionId={sessionId} task={task} />}
      </div>
      {open && <CommandDetail sessionId={sessionId} task={task} />}
    </div>
  );
}

/** In the details panel: the commands running, and those that ended folded into one row. */
export function BackgroundTasks({ session }) {
  const list = useTasks(session.id);
  const [showEnded, setShowEnded] = useState(false);
  const commands = ofKind(list, 'command');
  if (!commands.length) return null;
  const ended = commands.filter(task => !isRunning(task)).reverse();
  return (
    <section className="panel-card bg-tasks" aria-label="Background tasks">
      <div className="bg-title">Background tasks</div>
      {commands.filter(isRunning).map(task => <CommandRow key={task.id} sessionId={session.id} task={task} />)}
      {list.finished > 0 && <button type="button" className="bg-finished" aria-expanded={showEnded} onClick={() => setShowEnded(o => !o)}>
        <Icon name={showEnded ? 'caretDown' : 'caretRight'} size={14} />
        <span>{list.finished} finished</span>
        {list.failed > 0 && <span className="bg-failed">{list.failed} failed</span>}
      </button>}
      {showEnded && ended.map(task => <CommandRow key={task.id} sessionId={session.id} task={task} />)}
    </section>
  );
}

/** In the title bar while the details panel is closed: commands are still running. */
export function RunningPill({ session }) {
  const list = useTasks(session.id);
  const shown = useStore(s => s.rightPanel && !s.filePaneOpen);
  const running = ofKind(list, 'command').filter(isRunning).length;
  if (shown || !running) return null;
  return <button type="button" className="header-pill running-pill" title="Show background tasks"
    onClick={() => setStore({ rightPanel: true, filePaneOpen: false, filePaneMax: false })}>{running} running</button>;
}

// A step as irisd reports it, "exec_command ls", in words.
const STEP = { read_file: 'Reading', write_file: 'Writing', edit_file: 'Editing', apply_patch: 'Patching', exec_command: 'Running', web_search: 'Searching the web for', web_fetch: 'Fetching', write_command: 'Reading command', write_stdin: 'Reading command', stop_command: 'Stopping command', grep_files: 'Searching', glob_files: 'Finding files', skill: 'Using skill' };
export function stepLabel(step) {
  const [name, ...rest] = String(step ?? '').split(' ');
  return STEP[name] ? `${STEP[name]} ${rest.join(' ')}` : step;
}
