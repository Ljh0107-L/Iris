// A question a running turn is waiting for you to answer.
import { useState } from 'react';
import { notify, replyAsk } from './store.js';
import { Icon } from './Icons.jsx';

/** The oldest waiting question. The rest are counted and shown one at a time. */
export function AskCard({ sessionId, ask, waiting }) {
  const [busy, setBusy] = useState(false);
  const reply = async answer => {
    setBusy(true);
    try { await replyAsk(sessionId, ask.id, answer); }
    catch (error) { setBusy(false); notify(error.message, 'error'); }
  };
  return <QuestionCard ask={ask} busy={busy} reply={reply} waiting={waiting} />;
}

const From = ({ ask, waiting }) => (ask.from || waiting > 1) && (
  <span className="ask-from">{[ask.from && `Subagent: ${ask.from}`, waiting > 1 && `1 of ${waiting}`].filter(Boolean).join(' · ')}</span>
);

function QuestionCard({ ask, busy, reply, waiting }) {
  const [chosen, setChosen] = useState(() => ask.questions.map(() => []));
  const [typed, setTyped] = useState(() => ask.questions.map(() => ''));
  // One question with one answer: choosing it is the answer.
  const direct = ask.questions.length === 1 && !ask.questions[0].multi_select;
  const answers = ask.questions.map((_, i) => [...chosen[i], ...(typed[i].trim() ? [typed[i].trim()] : [])]);
  const complete = answers.every(a => a.length);
  const pick = (index, question, label) => {
    if (direct) return reply({ type: 'answers', answers: [[label]] });
    setChosen(all => all.map((list, i) => i !== index ? list
      : !question.multi_select ? [label] : list.includes(label) ? list.filter(x => x !== label) : [...list, label]));
    if (!question.multi_select) setTyped(all => all.map((value, i) => i === index ? '' : value));
  };
  const type = (index, question, value) => {
    setTyped(all => all.map((old, i) => i === index ? value : old));
    if (!question.multi_select && value) setChosen(all => all.map((list, i) => i === index ? [] : list));
  };
  return (
    <form className="question-card ask-card" role="group" aria-label="Question from Iris" aria-busy={busy}
      onSubmit={e => { e.preventDefault(); if (complete) reply({ type: 'answers', answers }); }}>
      <From ask={ask} waiting={waiting} />
      {ask.questions.map((question, index) => (
        <div key={index} className="question-block">
          {question.header && <div className="question-header-chip">{question.header}</div>}
          <div className="question-title">{question.question}</div>
          {question.options.length > 0 && <div className="question-options">
            {question.options.map((option, n) => {
              const checked = chosen[index].includes(option.label);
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
            <input value={typed[index]} aria-label={`Your answer to: ${question.question}`} disabled={busy} autoFocus={!question.options.length}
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
