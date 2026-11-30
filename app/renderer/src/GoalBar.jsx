// The goal Iris is working toward, above the message box.
import { Icon } from './Icons.jsx';
import { goalAction } from './store.js';

export function goalState(goal) {
  if (goal.status === 'active') return goal.rounds ? `Working · round ${goal.rounds + 1}` : 'Working';
  if (goal.status === 'complete') return 'Reached';
  return goal.status === 'blocked' ? 'Blocked' : 'Paused';
}

export function GoalBar({ sessionId, goal }) {
  if (!goal) return null;
  const note = goal.status === 'active' ? '' : goal.note;
  return (
    <div className="goal-banner" role="status" aria-label="Goal">
      <Icon name="target" size={15} className="goal-icon" />
      <span className="goal-objective" title={note ? `${goal.text}\n\n${note}` : goal.text}>{goal.text}</span>
      <span className={`goal-state ${goal.status}`} title={note || undefined}>{goal.status === 'active' && <span className="goal-pulse" />}{goalState(goal)}</span>
      {goal.status === 'active' && <button type="button" className="goal-action" onClick={() => goalAction(sessionId, 'pause')}>Pause</button>}
      {(goal.status === 'paused' || goal.status === 'blocked') && <button type="button" className="goal-action" onClick={() => goalAction(sessionId, 'resume')}>Resume</button>}
      <button type="button" className="goal-close" aria-label="Clear goal" title="Clear goal" onClick={() => goalAction(sessionId, 'clear')}><Icon name="x" size={13} /></button>
    </div>
  );
}
