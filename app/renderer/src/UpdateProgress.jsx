// The background update download's progress card. The main process pushes the
// updater status ({state, version, progress}) over the 'update' channel; the
// ready state is announced separately as a toast with "Restart to Update".
import { useStore } from './store.js';

export function UpdateProgress() {
  const update = useStore(s => s.update);
  if (!update || update.state !== 'downloading') return null;
  const percent = Math.round(Math.max(0, Math.min(1, update.progress ?? 0)) * 100);
  return (
    <div className="update-progress" role="status" aria-live="polite" aria-label={`Downloading Iris ${update.version ?? ''}: ${percent}%`}>
      <div className="update-progress-head">
        <span className="update-progress-title">Downloading Iris{update.version ? ` ${update.version}` : ''}</span>
        <span className="update-progress-pct">{percent}%</span>
      </div>
      <div className="update-progress-track">
        <div className="update-progress-bar" style={{ width: `${percent}%` }} />
      </div>
    </div>
  );
}
