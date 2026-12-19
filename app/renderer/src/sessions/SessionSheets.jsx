// The Rename sheet: one field for a conversation's title, opened from a Map node.
import { useRef, useState } from 'react';
import { closeRenameSheet, notify, renameSession, useStore } from '../store.js';
import { Modal } from '../ui.jsx';

function RenameSheet({ id }) {
  const session = useStore(s => s.sessions.find(x => x.id === id));
  const [title, setTitle] = useState(session?.title ?? '');
  const [saving, setSaving] = useState(false);
  const titleRef = useRef(null);

  if (!session) return null;

  const save = async () => {
    if (saving) return;
    const wanted = title.trim();
    if (!wanted) { titleRef.current?.focus(); return; }
    if (wanted === session.title) { closeRenameSheet(); return; }
    setSaving(true);
    try {
      await renameSession(session.id, wanted);
      closeRenameSheet();
    } catch (error) {
      notify(error.message, 'error');
      setSaving(false);
    }
  };

  return (
    <Modal title="Rename" width={560} onClose={closeRenameSheet} footer={<>
      <button type="button" className="button ghost" onClick={closeRenameSheet}>Cancel</button>
      <button type="button" className="button primary" disabled={saving || !title.trim()} onClick={save}>
        {saving ? 'Saving…' : <>Rename <span aria-hidden="true">↵</span></>}
      </button>
    </>}>
      <label className="field">
        <input ref={titleRef} autoFocus onFocus={e => e.target.select()} value={title}
          onChange={e => setTitle(e.target.value)} placeholder="Title" aria-label="Title" maxLength={120}
          onKeyDown={e => { if (e.key === 'Enter' && !e.nativeEvent.isComposing) { e.preventDefault(); void save(); } }} />
      </label>
    </Modal>
  );
}

export function SessionSheets() {
  const id = useStore(s => s.renaming);
  return id ? <RenameSheet key={id} id={id} /> : null;
}
