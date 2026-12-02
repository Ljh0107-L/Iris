// Rainbow-accented command sheets for spawning/forking child sessions and editing session metadata.
import { useEffect, useMemo, useRef, useState } from 'react';
import { chosenModel, effectiveLevel, levelName, modelName } from './model-settings.js';
import {
  closeSessionSheet,
  notify,
  spawnSession,
  updateSessionMeta,
  useStore,
} from './store.js';

function SpawnSheet({ parentId, initialFork }) {
  const sessions = useStore(s => s.sessions);
  const settings = useStore(s => s.providers);
  const parent = sessions.find(s => s.id === parentId);

  const [fork, setFork] = useState(!!initialFork);
  const [title, setTitle] = useState('');
  const [description, setDescription] = useState('');
  const [prompt, setPrompt] = useState('');
  const [submitting, setSubmitting] = useState(false);

  const initial = useMemo(
    () => chosenModel(settings, parent?.provider, parent?.model),
    [settings, parent?.provider, parent?.model],
  );
  const [providerName, setProviderName] = useState(initial.service?.name ?? settings.providers[0]?.name ?? '');
  const [modelId, setModelId] = useState(initial.id ?? settings.providers[0]?.model ?? '');

  const selectedService = settings.providers.find(p => p.name === providerName) ?? settings.providers[0] ?? null;
  const selectedModel = selectedService?.models.find(m => m.id === modelId) ?? selectedService?.models[0] ?? null;
  const levels = selectedModel?.levels ?? [];

  const [effort, setEffort] = useState(() => {
    const base = parent?.thinking ?? '';
    return effectiveLevel(levels, base) ?? '';
  });

  useEffect(() => {
    setEffort(prev => effectiveLevel(levels, prev) ?? '');
  }, [providerName, modelId, levels.join(',')]);

  const promptRef = useRef(null);
  useEffect(() => { promptRef.current?.focus(); }, []);

  useEffect(() => {
    const onKey = e => {
      if (e.key === 'Escape') { e.preventDefault(); closeSessionSheet(); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  if (!parent) return null;

  const modelChoices = settings.providers.flatMap(p =>
    (p.models?.length ? p.models : [{ id: p.model, name: p.model }]).map(m => ({
      key: `${p.name}::${m.id}`,
      provider: p.name,
      id: m.id,
      label: settings.providers.length > 1 ? `${p.name} / ${modelName(m, m.id)}` : modelName(m, m.id),
    })),
  );
  const selectedKey = selectedService && selectedModel ? `${selectedService.name}::${selectedModel.id}` : '';

  const submit = async () => {
    if (submitting) return;
    const trimmedPrompt = prompt.trim();
    const trimmedTitle = title.trim();
    if (!trimmedPrompt && !trimmedTitle && !fork) {
      promptRef.current?.focus();
      return;
    }
    setSubmitting(true);
    try {
      const info = await spawnSession({
        parent_id: parent.id,
        title: trimmedTitle,
        description: description.trim(),
        prompt: trimmedPrompt,
        fork,
        ...(selectedService ? { provider: selectedService.name } : {}),
        ...(selectedModel ? { model: selectedModel.id } : {}),
        ...(effort ? { effort } : {}),
      });
      closeSessionSheet();
      notify(`${fork ? 'Forked' : 'Spawned'} "${info.title || 'Child session'}"`);
    } catch (error) {
      notify(error.message, 'error');
      setSubmitting(false);
    }
  };

  return (
    <div className="sheet-backdrop" role="dialog" aria-modal="true" aria-label={fork ? 'Fork child session' : 'Spawn child session'}
      onMouseDown={e => { if (e.target === e.currentTarget) closeSessionSheet(); }}>
      <div className="command-sheet">
        <div className="sheet-head">
          <div className="sheet-lineage">
            <span className={`tree-dot ${parent.running ? 'running' : parent.failed ? 'failed' : 'idle'}`} />
            <span className="sheet-parent" title={parent.title || 'New conversation'}>{parent.title || 'New conversation'}</span>
            <span className="sheet-sep">›</span>
            <span className="sheet-action">{fork ? 'Fork child' : 'Spawn child'}</span>
          </div>
          <div className="sheet-mode-pills" role="tablist" aria-label="Context mode">
            <button type="button" role="tab" aria-selected={!fork} className={!fork ? 'on' : ''} onClick={() => setFork(false)}>Fresh</button>
            <button type="button" role="tab" aria-selected={fork} className={fork ? 'on' : ''} onClick={() => setFork(true)}>Fork</button>
          </div>
        </div>
        <div className="sheet-body">
          <input
            className="sheet-title-input"
            value={title}
            onChange={e => setTitle(e.target.value)}
            placeholder="Title (optional)"
            aria-label="Child session title"
            maxLength={120}
          />
          <input
            className="sheet-desc-input"
            value={description}
            onChange={e => setDescription(e.target.value)}
            placeholder="Short description (optional)"
            aria-label="Child session description"
            maxLength={240}
          />
          <textarea
            ref={promptRef}
            className="sheet-textarea"
            value={prompt}
            onChange={e => setPrompt(e.target.value)}
            placeholder={fork ? 'Task for the forked session…' : 'Task prompt for the child session…'}
            aria-label="Task prompt"
            onKeyDown={e => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submit();
              }
            }}
          />
        </div>
        <div className="sheet-foot">
          {modelChoices.length > 0 && (
            <select
              className="sheet-picker"
              aria-label="Model"
              value={selectedKey}
              onChange={e => {
                const idx = e.target.value.indexOf('::');
                if (idx >= 0) {
                  setProviderName(e.target.value.slice(0, idx));
                  setModelId(e.target.value.slice(idx + 2));
                }
              }}
            >
              {modelChoices.map(c => <option key={c.key} value={c.key}>{c.label}</option>)}
            </select>
          )}
          {levels.length > 0 && (
            <select
              className="sheet-picker"
              aria-label="Effort"
              value={effort}
              onChange={e => setEffort(e.target.value)}
            >
              {levels.map(lv => <option key={lv} value={lv}>{levelName(lv)}</option>)}
            </select>
          )}
          <span className="spacer" />
          <button type="button" className="sheet-cancel" onClick={closeSessionSheet}>Cancel</button>
          <button type="button" className="sheet-go" disabled={submitting} onClick={() => void submit()}>
            <span>{submitting ? 'Starting…' : 'Launch'}</span>
            {!submitting && <span aria-hidden="true">↵</span>}
          </button>
        </div>
      </div>
    </div>
  );
}

function EditSheet({ id }) {
  const session = useStore(s => s.sessions.find(x => x.id === id));
  const [title, setTitle] = useState(session?.title ?? '');
  const [description, setDescription] = useState(session?.description ?? '');
  const [saving, setSaving] = useState(false);
  const titleRef = useRef(null);

  useEffect(() => { titleRef.current?.focus(); titleRef.current?.select(); }, []);
  useEffect(() => {
    const onKey = e => {
      if (e.key === 'Escape') { e.preventDefault(); closeSessionSheet(); }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  if (!session) return null;

  const save = async () => {
    if (saving) return;
    const trimmedTitle = title.trim();
    if (!trimmedTitle) { titleRef.current?.focus(); return; }
    setSaving(true);
    try {
      await updateSessionMeta(session.id, { title: trimmedTitle, description: description.trim() });
      closeSessionSheet();
    } catch (error) {
      notify(error.message, 'error');
      setSaving(false);
    }
  };

  return (
    <div className="sheet-backdrop" role="dialog" aria-modal="true" aria-label="Edit session"
      onMouseDown={e => { if (e.target === e.currentTarget) closeSessionSheet(); }}>
      <div className="command-sheet">
        <div className="sheet-head">
          <div className="sheet-lineage">
            <span className="sheet-parent">Edit session</span>
          </div>
        </div>
        <div className="sheet-body">
          <input
            ref={titleRef}
            className="sheet-title-input"
            value={title}
            onChange={e => setTitle(e.target.value)}
            placeholder="Title"
            aria-label="Session title"
            maxLength={120}
            onKeyDown={e => {
              if (e.key === 'Enter' && !e.nativeEvent.isComposing) { e.preventDefault(); void save(); }
            }}
          />
          <textarea
            className="sheet-textarea compact"
            value={description}
            onChange={e => setDescription(e.target.value)}
            placeholder="Short description…"
            aria-label="Session description"
            maxLength={240}
            onKeyDown={e => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); void save(); }
            }}
          />
        </div>
        <div className="sheet-foot">
          <span className="spacer" />
          <button type="button" className="sheet-cancel" onClick={closeSessionSheet}>Cancel</button>
          <button type="button" className="sheet-go" disabled={saving || !title.trim()} onClick={() => void save()}>
            <span>{saving ? 'Saving…' : 'Save'}</span>
            {!saving && <span aria-hidden="true">↵</span>}
          </button>
        </div>
      </div>
    </div>
  );
}

export function SessionSheets() {
  const sheet = useStore(s => s.sessionSheet);
  if (!sheet) return null;
  if (sheet.kind === 'spawn') return <SpawnSheet key={`spawn:${sheet.parentId}:${sheet.fork}`} parentId={sheet.parentId} initialFork={sheet.fork} />;
  if (sheet.kind === 'edit') return <EditSheet key={`edit:${sheet.id}`} id={sheet.id} />;
  return null;
}
