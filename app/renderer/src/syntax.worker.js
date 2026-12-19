import hljs from 'highlight.js/lib/common';
import { codePages } from './code-pages.js';

self.onmessage = ({ data: { id, language, text } }) => {
  let pages = [];
  try {
    if (hljs.getLanguage(language)) {
      const result = hljs.highlight(text, { language, ignoreIllegals: true });
      if (result.value.includes('<span ')) pages = codePages(result.value);
    }
  } catch { /* The plain source is already visible. */ }
  self.postMessage({ id, pages });
};
