// Right-pane Side Chat:
// - `Ask` (per-session): read-only private side query inheriting main session context (no Send to main).
// - `Team` (host-wide): shared human-only chat room across the entire host (0 tokens, persisted & real-time broadcast).
import { Fragment, useEffect, useMemo, useRef, useState } from 'react';
import { Icon } from './Icons.jsx';
import { Markdown, Spinner } from './ui.jsx';
import {
  clearSideAsk,
  clearSideQuote,
  currentUserName,
  loadTeamChat,
  notify,
  openSession,
  sendSideAsk,
  sendTeamMessage,
  setSideChatOpen,
  setSideChatTab,
  setTeamHost,
  sideAskKey,
  teamHostKeyOf,
  useStore,
} from './store.js';

const NONE = [];
const MENTION_RE = /(@[\p{L}\p{N}_-]+)/gu;

function formatClock(ms) {
  if (!ms) return '';
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

function TeamText({ text }) {
  const parts = String(text ?? '').split(MENTION_RE);
  return parts.map((part, i) => (
    part.startsWith('@') && part.length > 1
      ? <span key={i} className="side-mention">{part}</span>
      : <Fragment key={i}>{part}</Fragment>
  ));
}

export function SideChatPane({ session = null }) {
  const rawTab = useStore(s => s.sideChatTab);
  const webMode = useStore(s => s.webMode);
  const webHost = useStore(s => s.webHost);
  const webVisitor = useStore(s => s.webVisitor);
  const sshHosts = useStore(s => s.ssh.hosts);
  const sessions = useStore(s => s.sessions);
  const selectedTeamHost = useStore(s => s.teamHost);

  const hasSession = Boolean(session);
  const isAsk = hasSession && rawTab === 'ask';

  const user = currentUserName({ webMode, webVisitor });
  const hostKey = useStore(s => teamHostKeyOf(s, session));
  const askKey = session ? sideAskKey(session.id, user) : '';
  const askList = useStore(s => (askKey ? s.sideAsks[askKey] ?? NONE : NONE));
  const teamList = useStore(s => s.teamMessages[hostKey] ?? NONE);
  const teamUnread = useStore(s => s.teamUnread[hostKey] ?? 0);
  const quote = useStore(s => (session && s.sideQuote?.sessionId === session.id ? s.sideQuote : null));

  const connectedHosts = useMemo(
    () => (webMode ? [] : sshHosts.filter(h => h.status === 'connected').map(h => h.name)),
    [webMode, sshHosts],
  );
  const hostChoices = useMemo(
    () => (connectedHosts.length ? [...connectedHosts, '__local__'] : []),
    [connectedHosts],
  );
  const hostDisplay = hostKey === '__local__' ? (webMode ? (webHost || 'Host') : 'This Mac') : hostKey;
  const offline = Boolean(
    (session?.offline)
    || (!webMode && hostKey !== '__local__' && !connectedHosts.includes(hostKey)),
  );

  const [input, setInput] = useState('');
  const [sending, setSending] = useState(false);
  const feedRef = useRef(null);
  const inputRef = useRef(null);

  useEffect(() => {
    if (!isAsk) void loadTeamChat(hostKey);
  }, [isAsk, hostKey, selectedTeamHost]);

  useEffect(() => {
    inputRef.current?.focus();
  }, [isAsk, hostKey, quote?.text]);

  useEffect(() => {
    const el = feedRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [isAsk, askList.length, askList.at(-1)?.text, teamList.length, hostKey]);

  const sessionTitleOf = (sid, fallback) => {
    const found = sessions.find(s => s.id === sid);
    return found?.title || fallback || 'Session';
  };

  const submit = async () => {
    const text = input.trim();
    if (!text || sending || offline) return;
    setInput('');
    setSending(true);
    try {
      if (isAsk && session) {
        await sendSideAsk(session.id, text);
      } else {
        await sendTeamMessage(hostKey, text, session?.id ?? null);
      }
    } catch (error) {
      setInput(text);
      notify(error.message, 'error');
    } finally {
      setSending(false);
      inputRef.current?.focus();
    }
  };

  const teamPlaceholder = hostKey === '__local__' && !webMode
    ? 'Message team (does not wake agent)…'
    : `Message ${hostDisplay} team…`;

  return (
    <aside className="side-pane" aria-label={hasSession ? 'Side Chat' : 'Team Chat'}>
      <div className="side-pane-head">
        {hasSession ? (
          <div className="req-seg flat" role="tablist" aria-label="Side Chat mode">
            <button
              type="button"
              role="tab"
              aria-selected={isAsk}
              className={isAsk ? 'on' : ''}
              onClick={() => setSideChatTab('ask')}
            >
              Ask
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={!isAsk}
              className={!isAsk ? 'on' : ''}
              onClick={() => setSideChatTab('team')}
            >
              <span>Team</span>
              {isAsk && teamUnread > 0 && <span className="req-seg-badge">{teamUnread}</span>}
            </button>
          </div>
        ) : (
          <div className="side-pane-title">
            <Icon name="sideChat" size={16} />
            <span>Team</span>
            {hostChoices.length === 0 && <span className="side-host-tag">{hostDisplay}</span>}
          </div>
        )}
        <span className="spacer" />
        {isAsk && session && askList.length > 0 && (
          <button
            type="button"
            className="button ghost small"
            onClick={() => clearSideAsk(session.id)}
          >
            Clear
          </button>
        )}
        <button
          type="button"
          className="tool-button"
          onClick={() => setSideChatOpen(false)}
          aria-label="Close Side Chat"
          title="Close"
        >
          <Icon name="x" size={16} />
        </button>
      </div>

      {!hasSession && hostChoices.length > 0 && (
        <div className="side-host-bar">
          <div className="req-seg flat" role="tablist" aria-label="Team chat host">
            {hostChoices.map(key => (
              <button
                key={key}
                type="button"
                role="tab"
                aria-selected={hostKey === key}
                className={hostKey === key ? 'on' : ''}
                onClick={() => setTeamHost(key)}
              >
                {key === '__local__' ? 'This Mac' : key}
              </button>
            ))}
          </div>
        </div>
      )}

      {isAsk && quote && (
        <div className="side-quote">
          <div className="side-quote-text" title={quote.text}>{quote.text}</div>
          <button
            type="button"
            className="icon-button"
            onClick={clearSideQuote}
            aria-label="Clear quote"
          >
            <Icon name="x" size={13} />
          </button>
        </div>
      )}

      <div className="side-feed" ref={feedRef}>
        {isAsk && session ? (
          askList.length === 0 ? (
            <div className="side-empty">
              Ask Iris about this session without modifying or interrupting the main timeline.
            </div>
          ) : (
            askList.map(m => (
              m.role === 'user' ? (
                <div key={m.id} className="side-msg me">
                  {m.quote && <div className="side-msg-quote">{m.quote}</div>}
                  <div className="side-bubble">{m.text}</div>
                </div>
              ) : (
                <div key={m.id} className="side-msg agent">
                  {m.error ? (
                    <div className="side-error"><Icon name="alert" size={14} /> {m.error}</div>
                  ) : m.text ? (
                    <div className="side-bubble">
                      <Markdown text={m.text} streaming={m.streaming} sessionId={session.id} documentPath="" />
                    </div>
                  ) : (
                    <div className="side-thinking"><Spinner size={13} /> Thinking…</div>
                  )}
                </div>
              )
            ))
          )
        ) : teamList.length === 0 ? (
          <div className="side-empty">
            Shared team chat for {hostDisplay}. Messages here never wake the agent.
          </div>
        ) : (
          teamList.map(m => {
            const canJump = Boolean(m.session_id && m.session_id !== session?.id && sessions.some(s => s.id === m.session_id));
            return (
              <div key={m.id} className={`side-msg ${m.sender === user ? 'me' : ''}`}>
                <div className="side-msg-head">
                  <strong>{m.sender}</strong>
                  <span>{formatClock(m.at)}</span>
                  {canJump && (
                    <button
                      type="button"
                      className="side-msg-from"
                      onClick={() => openSession(m.session_id)}
                      title={`Open ${sessionTitleOf(m.session_id, m.session_title)}`}
                    >
                      {sessionTitleOf(m.session_id, m.session_title)} ↗
                    </button>
                  )}
                </div>
                <div className="side-bubble"><TeamText text={m.text} /></div>
              </div>
            );
          })
        )}
      </div>

      <div className="side-foot">
        <div className="side-input-box">
          <input
            ref={inputRef}
            value={input}
            aria-label={isAsk ? 'Ask aside' : 'Message team'}
            placeholder={isAsk ? 'Ask aside (keeps main clean)…' : teamPlaceholder}
            disabled={offline}
            onChange={e => setInput(e.target.value)}
            onKeyDown={e => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                void submit();
              }
            }}
          />
          <button
            type="button"
            className={`send-button ${input.trim() ? 'ready' : ''}`}
            disabled={!input.trim() || sending || offline}
            onClick={() => void submit()}
            aria-label="Send side message"
          >
            <Icon name="arrowUp" size={15} stroke={2.4} />
          </button>
        </div>
      </div>
    </aside>
  );
}
