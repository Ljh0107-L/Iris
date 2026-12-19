import { memo, useLayoutEffect, useRef, useState } from 'react';
import { onVisible } from '../viewport.js';
import { hunkLabel, hunkLines } from './diffs.js';

const PAGE = 48;

function rows(lines, inline) {
  return lines.map(({ type, text }, i) => type === 'gap'
    ? <div key={i} className={inline ? 'diff-line gap' : 'diff-gap'}>{text || '⋯'}</div>
    : <div key={i} className={`${inline ? 'diff-line' : 'diff-row'} ${type}`}>
        <span className="diff-sign">{type === 'add' ? '+' : type === 'del' ? '−' : ' '}</span>
        <span className="diff-text">{text || ' '}</span>
      </div>);
}

// Offscreen pages keep a single text node with the same wrapping width.
// No estimated heights: resizing the review pane or jumping to the last
// file still lands on the correct line, and the text remains copyable.
const DiffPage = memo(function DiffPage({ lines, inline, first }) {
  const ref = useRef(null);
  const [visible, setVisible] = useState(first);
  useLayoutEffect(() => {
    const node = ref.current;
    let near;
    const update = () => {
      const selection = window.getSelection();
      if (!selection.isCollapsed && (node.contains(selection.anchorNode) || node.contains(selection.focusNode))) {
        document.addEventListener('selectionchange', update);
        return;
      }
      document.removeEventListener('selectionchange', update);
      setVisible(near);
    };
    const stop = onVisible(node, active => { near = active; update(); });
    return () => { stop(); document.removeEventListener('selectionchange', update); };
  }, []);
  const gapPadding = !visible && !inline && lines.filter(l => l.type === 'gap').length * 4;
  return <div ref={ref} className={visible ? 'diff-page' : 'diff-page plain'}
    style={gapPadding ? { paddingBottom: gapPadding } : undefined}>
    {visible ? rows(lines, inline) : lines.map(l => l.text || (l.type === 'gap' ? '⋯' : ' ')).join('\n')}
  </div>;
}, (a, b) => a.inline === b.inline && a.lines.length === b.lines.length &&
  a.lines.every((line, i) => line.type === b.lines[i].type && line.text === b.lines[i].text));

export const DiffHunk = memo(function DiffHunk({ hunk, inline = false, first = false }) {
  const label = hunkLabel(hunk);
  const lines = hunkLines(hunk);
  const pages = [];
  for (let i = 0; i < lines.length; i += PAGE) {
    pages.push(<DiffPage key={i} lines={lines.slice(i, i + PAGE)} inline={inline} first={first && i === 0} />);
  }
  return <div className={inline ? 'diff-hunk' : 'change-hunk'}>
    {label && <div className={inline ? 'diff-line gap' : 'diff-gap'}>{label}</div>}
    {pages}
  </div>;
});
