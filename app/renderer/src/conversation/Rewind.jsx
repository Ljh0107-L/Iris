// Going back to before one of your messages: the conversation, the files Iris changed, or both.
import { useEffect, useState } from 'react';
import { Modal, Spinner, baseName } from '../ui.jsx';
import { api, notify, rewindTo } from '../store.js';

const ACTIONS = { restore: 'Restore', delete: 'Delete', recreate: 'Bring back' };

export function RewindDialog({ sessionId, block, onClose }) {
  const [files, setFiles] = useState(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api('session.rewindPreview', { id: sessionId, entry: block.entryId })
      .then(result => setFiles(result.files), error => { notify(error.message, 'error'); onClose(); });
  }, [sessionId, block.entryId]);
  const run = async what => {
    setBusy(true);
    try { await rewindTo(sessionId, block, what); onClose(); }
    catch (error) { setBusy(false); notify(error.message, 'error'); }
  };
  const changed = !!files?.length;
  return (
    <Modal title="Go back to before this message" width={580} onClose={onClose} footer={!files ? null : <>
      <button className="button" onClick={onClose}>Cancel</button>
      <span className="spacer" />
      {changed && <button className="button" disabled={busy} onClick={() => run({ conversation: false, files: true })}>Files only</button>}
      <button className={`button ${changed ? '' : 'primary'}`} disabled={busy} onClick={() => run({ conversation: true, files: false })}>Conversation only</button>
      {changed && <button className="button primary" autoFocus disabled={busy} onClick={() => run({ conversation: true, files: true })}>Conversation and files</button>}
    </>}>
      {!files ? <Spinner size={18} /> : <>
        <div className="rewind-message">{block.text}</div>
        {changed ? <ul className="rewind-files" aria-label="Files that would change">
          {files.map(file => <li key={file.path} title={file.path}>
            <span className={`rewind-action ${file.action}`}>{ACTIONS[file.action]}</span>
            <span className="rewind-path">{baseName(file.path)}</span>
            {file.changed_since && <span className="rewind-warning">Changed since by someone else</span>}
          </li>)}
        </ul> : <p className="rewind-note">Iris has not edited any files since then.</p>}
        <p className="rewind-note">Changes made by shell commands are not undone.</p>
      </>}
    </Modal>
  );
}
