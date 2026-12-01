// A conversation with subagents has a tab for each along the top, as a terminal does for its shells: the
// main conversation first. A subagent's tab shows its own conversation, drawn like any other.
import { useEffect, useMemo, useRef } from 'react';
import { Icon } from './Icons.jsx';
import { Transcript } from './Conversation.jsx';
import { Elapsed, stopTask, useTasks } from './TasksUI.jsx';
import { emptyLive, emptyTranscript } from './live.js';
import { closeAgentTab, showAgentTab, useStore } from './store.js';

const NONE = [];
const STATE = { running: 'Working', done: 'Reported', failed: 'Failed', stopped: 'Stopped' };

/** The subagents that have a tab, oldest first, and the one shown (`null` is the main conversation). */
export function useAgentTabs(sessionId) {
  const list = useTasks(sessionId);
  const closed = useStore(s => s.closedTabs[sessionId]) ?? NONE;
  const chosen = useStore(s => s.agentTab[sessionId]);
  const agents = list.tasks.filter(task => task.kind === 'agent' && !closed.includes(task.id));
  return { agents, shown: agents.find(task => task.id === chosen) ?? null };
}

export function TabStrip({ sessionId, agents, shown, main }) {
  const strip = useRef(null);
  // With more tabs than fit, the one shown is never out of sight.
  useEffect(() => { strip.current?.querySelector('.tab.active')?.scrollIntoView({ inline: 'nearest', block: 'nearest' }); }, [shown?.id]);
  return (
    <div ref={strip} className="tab-strip" role="tablist" aria-label="Conversation and subagents">
      <div className={`tab main-tab ${shown ? '' : 'active'}`} role="presentation">{main(!shown, () => showAgentTab(sessionId, null))}</div>
      {agents.map(task => (
        <div key={task.id} className={`tab agent-tab ${task.state} ${shown?.id === task.id ? 'active' : ''}`} role="presentation">
          <button type="button" role="tab" aria-selected={shown?.id === task.id} className="tab-name no-drag" title={`${task.title}\nSubagent ${task.id} · ${task.agent_type} · ${STATE[task.state]}`}
            onClick={() => showAgentTab(sessionId, task.id)}>
            <span className="tab-title">{task.title}</span>
            {task.state === 'running' && <Elapsed task={task} />}
          </button>
          {task.state === 'running'
            ? <button type="button" className="tab-stop no-drag" aria-label={`Stop subagent ${task.title}`} title="Stop subagent" onClick={() => stopTask(sessionId, task)}><Icon name="stop" size={11} /></button>
            : <button type="button" className="tab-close no-drag" aria-label={`Close tab ${task.title}`} title="Close tab" onClick={() => closeAgentTab(sessionId, task.id)}><Icon name="x" size={14} /></button>}
        </div>
      ))}
    </div>
  );
}

/** A subagent's conversation in the main one's place. */
export function AgentView({ session, task }) {
  const live = useStore(s => s.transcripts[session.id]?.agents[task.id]);
  const transcript = useMemo(() => ({ ...emptyTranscript(), ...(live ?? emptyLive()), loaded: true }), [live]);
  // Escape goes back, and stops nothing.
  useEffect(() => {
    const onKey = e => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      if (document.querySelector('.modal, .popover, .settings-page') || e.target.closest?.('input, textarea, .terminal-panel, .file-pane')) return;
      e.preventDefault();
      showAgentTab(session.id, null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [session.id]);
  return <>
    <Transcript key={task.id} session={session} transcript={transcript} readOnly />
    <div className="dock">
      <div className="composer-shell">
        <div className="agent-foot" role="status">
          <span>{task.agent_type} subagent · {STATE[task.state]}</span>
          <Elapsed task={task} />
          <span className="spacer" />
          {task.state === 'running' && <button type="button" className="button small" onClick={() => stopTask(session.id, task)}>Stop</button>}
        </div>
      </div>
    </div>
  </>;
}
