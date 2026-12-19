// A question a running turn is waiting for you to answer.
import { useState } from 'react';
import { notify, replyAsk } from '../store.js';
import { Icon } from '../Icons.jsx';

/** The oldest waiting question. The rest are counted and shown one at a time. */
export function AskCard({ sessionId, ask, waiting }) {
  const [busy, setBusy] = useState(false);
  const [drafts, setDrafts] = useState(() => ask.questions.map(() => ({ chosen: [], typed: '' })));
  const reply = async answer => {
    setBusy(true);
    try { await replyAsk(sessionId, ask.id, answer); }
    catch (error) { setBusy(false); notify(error.message, 'error'); }
  };
  // One question with one answer: choosing it is the answer.
  const direct = ask.questions.length === 1 && !ask.questions[0].multi_select;
  const answers = drafts.map(({ chosen, typed }) => typed.trim() ? [...chosen, typed.trim()] : chosen);
  const complete = answers.every(a => a.length);
  const update = (index, change) => setDrafts(all => all.map((draft, i) => i === index ? change(draft) : draft));
  const pick = (index, question, label) => {
    if (direct) return reply({ type: 'answers', answers: [[label]] });
    update(index, ({ chosen, typed }) => {
      if (!question.multi_select) return { chosen: [label], typed: '' };
      return { chosen: chosen.includes(label) ? chosen.filter(x => x !== label) : [...chosen, label], typed };
    });
  };
  const type = (index, question, typed) => update(index, ({ chosen }) => ({
    typed, chosen: !question.multi_select && typed ? [] : chosen,
  }));
  return (
    <form className="question-card ask-card" role="group" aria-label="Question from Iris" aria-busy={busy}
      onSubmit={e => { e.preventDefault(); if (complete) reply({ type: 'answers', answers }); }}>
      {waiting > 1 && <span className="ask-from">1 of {waiting}</span>}
      {ask.questions.map((question, index) => (
        <div key={index} className="question-block">
          {question.header && <div className="question-header-chip">{question.header}</div>}
          <div className="question-title">{question.question}</div>
          {question.options.length > 0 && <div className="question-options">
            {question.options.map((option, n) => {
              const checked = drafts[index].chosen.includes(option.label);
              return (
                <button key={option.label} type="button" className={`question-option ${checked ? 'checked' : ''}`} disabled={busy}
                  aria-pressed={direct ? undefined : checked} onClick={() => pick(index, question, option.label)}>
                  <span className={`question-key ${question.multi_select ? 'checkbox' : ''}`}>{question.multi_select ? (checked ? <Icon name="check" size={12} /> : '') : n + 1}</span>
                  <span className="question-option-body">
                    <span className="question-option-label">{option.label}</span>
                    {option.description && <span className="question-option-desc">{option.description}</span>}
                  </span>
                </button>
              );
            })}
          </div>}
          <div className="question-input">
            <input value={drafts[index].typed} aria-label={`Your answer to: ${question.question}`} disabled={busy} autoFocus={!question.options.length}
              onChange={e => type(index, question, e.target.value)} placeholder={question.options.length ? 'Something else…' : 'Type your answer…'} />
            {direct && <button type="submit" className="button primary small" disabled={busy || !complete}>Send</button>}
          </div>
        </div>
      ))}
      <div className="question-actions">
        <button type="button" className="button ghost small" disabled={busy} onClick={() => reply({ type: 'skip' })}>Skip</button>
        {!direct && <button type="submit" className="button primary small" disabled={busy || !complete}>Send answers</button>}
      </div>
    </form>
  );
}
