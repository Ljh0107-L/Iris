import assert from 'node:assert/strict';
import test from 'node:test';
import { text } from './fake-provider.mjs';
import { send, settled, transcript, world } from './harness.mjs';

test('selections in the first table row and list item survive growth and commit', async t => {
  const w = await world();
  t.after(() => w.close());
  const page = await w.launch();
  let pause = 0;
  for (const [kind, selector, header, row] of [
    ['table', 'tbody > tr', '| Name | Value |\n| :--- | ---: |\n', i => `| Entry ${i} | ${i} units |`],
    ['list', 'ol > li', '', i => `${i + 1}. Entry ${i} costs ${i} units`],
  ]) {
    const source = header + Array.from({ length: 65 }, (_, i) => row(i)).join('\n');
    w.provider.push([text(source)], { pauseAt: 'text', chunk: 24, delay: 12 });
    await send(page, `Write a ${kind}`);
    await w.provider.waitForPause(++pause);
    const rows = transcript(page).locator(`.markdown ${selector}`);
    await rows.nth(25).waitFor();
    const selected = await rows.first().evaluateHandle(el => {
      const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode;
        if (!node.data.startsWith('Entry 0')) continue;
        getSelection().setBaseAndExtent(node, 7, node, 0);
        return node;
      }
      throw new Error('Missing first row text');
    });
    const check = async () => assert.equal(await selected.evaluate(node => {
      const selection = getSelection();
      return node.isConnected && selection.anchorNode === node && selection.anchorOffset === 7 && selection.toString();
    }), 'Entry 0');
    await check();
    w.provider.release();
    await rows.nth(46).filter({ hasText: 'Entry 46' }).waitFor();
    await check();
    await rows.nth(64).filter({ hasText: 'Entry 64' }).waitFor();
    await settled(page);
    assert.equal(await rows.count(), 65);
    await check();
    const body = await rows.first().evaluate(el => el.parentElement.textContent);
    const entries = Array.from({ length: 65 }, (_, i) => kind === 'table' ? `\nEntry ${i}\n${i} units\n\n` : `Entry ${i} costs ${i} units\n`);
    assert.equal(body, (kind === 'list' ? '\n' : '') + entries.join(''));
    await selected.dispose();
  }
  w.check();
});
