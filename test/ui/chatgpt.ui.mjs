// The ChatGPT plan through the packaged app. The test plays OpenAI (its sign-in service and the
// Responses API) and the browser: Iris never opens a real page here.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash, createSign, generateKeyPairSync } from 'node:crypto';
import { readFileSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { join } from 'node:path';

import { seen, send, settled, shots, transcript, world } from './harness.mjs';

const CLIENT = 'oaiapp_ui';
const GRANTED = 'chatgpt.tokens.use.direct email offline_access openid profile resource.invoke';
const USAGE_PAGE = 'https://chatgpt.com/settings/usage';
const b64 = value => Buffer.from(value).toString('base64url');
const main = (w, expression) => w.app.evaluate(expression);

class FakeOpenAI {
  constructor() {
    this.keys = generateKeyPairSync('rsa', { modulusLength: 2048 });
    this.script = [];
    this.requests = [];
    this.revoked = [];
    this.exchanges = [];
    this.sign_in = { challenge: '', nonce: '', registering: false };
  }

  async start() {
    this.server = createServer((request, response) => this.handle(request, response).catch(() => response.destroy()));
    await new Promise(resolve => this.server.listen(0, '127.0.0.1', resolve));
    this.url = `http://127.0.0.1:${this.server.address().port}`;
    return this;
  }

  close() { this.server.closeAllConnections?.(); this.server.close(); }

  idToken() {
    const signed = `${b64(JSON.stringify({ alg: 'RS256', kid: 'ui' }))}.${b64(JSON.stringify({
      iss: this.url, aud: CLIENT, sub: 'user-1', email: 'me@example.com', nonce: this.sign_in.nonce, exp: Math.floor(Date.now() / 1000) + 600,
    }))}`;
    return `${signed}.${createSign('RSA-SHA256').update(signed).sign(this.keys.privateKey).toString('base64url')}`;
  }

  async handle(request, response) {
    let raw = '';
    for await (const chunk of request) raw += chunk;
    const json = (status, body) => response.writeHead(status, { 'content-type': 'application/json' }).end(JSON.stringify(body));
    const path = request.url.split('?')[0];
    if (path === '/.well-known/jwks.json') {
      const { n, e } = this.keys.publicKey.export({ format: 'jwk' });
      return json(200, { keys: [{ kty: 'RSA', use: 'sig', alg: 'RS256', kid: 'ui', n, e }] });
    }
    if (path === '/api/accounts/oauth/token') {
      const form = new URLSearchParams(raw);
      const proved = createHash('sha256').update(form.get('code_verifier') ?? '').digest('base64url');
      this.exchanges.push(form.get('code'));
      // As at OpenAI: the code that comes with a registration is not taken.
      if (this.sign_in.registering || form.get('grant_type') !== 'authorization_code' || form.get('client_id') !== CLIENT || proved !== this.sign_in.challenge) return json(400, { error: 'invalid_grant' });
      return json(200, { access_token: 'plan-token', refresh_token: 'plan-refresh', id_token: this.idToken(), token_type: 'Bearer', expires_in: 3600, scope: GRANTED });
    }
    if (path === '/api/accounts/oauth/revoke') {
      this.revoked.push(new URLSearchParams(raw).get('token'));
      return response.writeHead(200).end();
    }
    if (path === '/v1/models') {
      // As ChatGPT lists a plan's models: best first, with some that are not for choosing.
      return json(200, { models: [
        { slug: 'gpt-plan', display_name: 'GPT Plan', visibility: 'list', context_window: 400000 },
        { slug: 'gpt-plan-mini', display_name: 'GPT Plan Mini', visibility: 'list', context_window: 400000 },
        { slug: 'gpt-internal', display_name: 'Internal', visibility: 'hide' },
      ] });
    }
    if (path !== '/v1/responses') return response.writeHead(404).end();
    this.requests.push({ headers: request.headers, body: JSON.parse(raw) });
    const reply = this.script.shift();
    if (!reply) return json(400, { error: { code: 'invalid_request', message: 'a request beyond the script' } });
    if (reply.status) return response.writeHead(reply.status, { 'content-type': 'application/json' }).end(reply.body);
    response.writeHead(200, { 'content-type': 'text/event-stream' });
    const item = { type: 'message', id: 'msg_1', role: 'assistant', content: [{ type: 'output_text', text: reply.text }] };
    for (const event of [
      { type: 'response.created', response: { id: 'resp_1' } },
      { type: 'response.output_item.added', output_index: 0, item: { ...item, content: [] } },
      { type: 'response.output_text.delta', output_index: 0, delta: reply.text },
      { type: 'response.output_item.done', output_index: 0, item },
      { type: 'response.completed', response: { id: 'resp_1', usage: { input_tokens: 1200, output_tokens: 12 } } },
    ]) response.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
    response.end();
  }
}

test('the ChatGPT plan: sign in, a conversation, its limit, sign out', async t => {
  const openai = await new FakeOpenAI().start();
  const w = await world({ config: () => '', env: { IRIS_CHATGPT_ISSUER: openai.url, IRIS_CHATGPT_API: `${openai.url}/v1` } });
  t.after(async () => { await w.close(); openai.close(); });
  const page = await w.launch();
  await page.getByRole('button', { name: 'add a model', exact: true }).click();
  const settings = page.getByRole('dialog', { name: 'Settings' });
  const card = settings.getByRole('listitem', { name: 'ChatGPT plan' });
  await card.getByText('Use your ChatGPT plan').waitFor();
  await shots(page, 'chatgpt-start');

  // The button sends the browser to OpenAI and waits for it to come back.
  await card.getByRole('button', { name: 'Continue with ChatGPT' }).click();
  await card.getByText('Waiting for your browser').waitFor();
  await shots(page, 'chatgpt-waiting');
  const [opened] = await main(w, () => globalThis.irisTest.opened);
  const asked = new URL(opened).searchParams;
  assert.ok(opened.startsWith(`${openai.url}/api/accounts/authorize?`), opened);
  assert.equal(asked.get('client_id'), 'dynamic_agent_client');
  assert.equal(asked.get('agent_name_hint'), 'Iris');

  // Giving up, then trying again.
  await card.getByRole('button', { name: 'Cancel' }).click();
  await card.getByRole('button', { name: 'Continue with ChatGPT' }).click();
  await card.getByText('Waiting for your browser').waitFor();
  // What the browser does: it comes back with the user's answer, and goes where it is sent on to.
  const comeBack = async (page, answer) => {
    const asked = new URL(page).searchParams;
    openai.sign_in = { challenge: asked.get('code_challenge'), nonce: asked.get('nonce'), registering: asked.get('client_id') === 'dynamic_agent_client' };
    const back = new URL(asked.get('redirect_uri'));
    for (const [name, value] of Object.entries({ scope: GRANTED, state: asked.get('state'), ...answer })) back.searchParams.set(name, value);
    return fetch(back, { redirect: 'manual' });
  };
  // OpenAI registers Iris but refuses the code that comes with the registration. Iris keeps the client it was
  // issued and sends the browser straight back to ask as that client; the card goes on waiting meanwhile.
  const registered = await comeBack((await main(w, () => globalThis.irisTest.opened)).at(-1), { code: 'registration-code', client_id: CLIENT });
  assert.equal(registered.status, 302);
  const onward = registered.headers.get('location');
  assert.equal(new URL(onward).searchParams.get('client_id'), CLIENT);
  assert.equal(new URL(onward).searchParams.get('agent_name_hint'), null);
  await card.getByText('Waiting for your browser').waitFor();
  const answer = await comeBack(onward, { code: 'the-code' });
  assert.equal(answer.status, 200);
  assert.match(await answer.text(), /signed in/);
  assert.deepEqual(openai.exchanges, ['registration-code', 'the-code']);

  // Said once, the first time.
  const welcome = page.getByRole('dialog', { name: "You're using your ChatGPT plan" });
  await welcome.waitFor();
  await shots(page, 'chatgpt-welcome');
  await welcome.getByRole('button', { name: 'Got it' }).click();
  await card.getByText('ChatGPT · me@example.com').waitFor();
  await shots(page, 'chatgpt-signed-in');
  await card.getByRole('button', { name: 'Manage usage' }).click();
  assert.equal((await main(w, () => globalThis.irisTest.opened)).at(-1), USAGE_PAGE);

  // The sign-in is in a file for the user alone; config.toml only says the plan pays.
  assert.equal(statSync(join(w.home, 'chatgpt.json')).mode & 0o777, 0o600);
  const config = readFileSync(join(w.home, 'config.toml'), 'utf8');
  assert.ok(config.includes('auth = "chatgpt"') && !config.includes('plan-token'), config);

  // Its models can be chosen and renamed; nothing else about it is there to set.
  await card.getByRole('button', { name: 'Edit' }).click();
  const form = page.getByRole('form', { name: 'Edit ChatGPT' });
  assert.deepEqual(await form.getByLabel('Model ID').evaluateAll(all => all.map(input => input.value)), ['gpt-plan', 'gpt-plan-mini']);
  assert.equal(await form.getByLabel('Base URL').count() + await form.getByLabel('API key').count(), 0);
  await form.locator('.model-entry').first().getByRole('button', { name: 'Parameters' }).click();
  assert.equal(await form.getByRole('switch', { name: 'Images' }).count(), 1);
  assert.equal(await form.getByRole('switch', { name: 'Local only' }).count() + await form.getByRole('switch', { name: 'Fast', exact: true }).count(), 0);
  await shots(page, 'chatgpt-edit');
  await form.getByRole('button', { name: 'Cancel' }).click();
  await page.keyboard.press('Escape');

  // The model menu says who pays.
  await page.getByRole('button', { name: 'Model', exact: true }).click();
  const menu = page.locator('.model-menu');
  await menu.getByText('Using ChatGPT plan').waitFor();
  await shots(page, 'chatgpt-model-menu');
  await menu.getByText('Manage usage…').click();
  assert.equal((await main(w, () => globalThis.irisTest.opened)).at(-1), USAGE_PAGE);

  openai.script.push({ text: 'Paid for by the plan.' });
  await send(page, 'hello');
  await seen(page, 'Paid for by the plan.');
  await settled(page);
  const request = openai.requests.at(-1);
  assert.equal(request.headers.authorization, 'Bearer plan-token');
  assert.equal(request.body.model, 'gpt-plan');
  assert.deepEqual([request.body.store, request.body.stream, 'max_output_tokens' in request.body], [false, true, false]);

  // The plan's limit is said once, with the one thing that helps.
  openai.script.push({ status: 429, body: '{"error":{"code":"subscription_sharing_usage_limit_exceeded","message":"limit"}}' });
  await send(page, 'more');
  await transcript(page).getByText('ChatGPT plan usage limit reached').waitFor();
  await settled(page);
  assert.equal(openai.requests.length, 2);
  await shots(page, 'chatgpt-limit');
  await transcript(page).getByRole('button', { name: 'Manage usage' }).click();
  assert.equal((await main(w, () => globalThis.irisTest.opened)).at(-1), USAGE_PAGE);

  // Signing out tells OpenAI and takes the models away.
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await card.getByRole('button', { name: 'Sign out' }).click();
  const confirm = page.getByRole('dialog', { name: 'Sign out of ChatGPT?' });
  await shots(page, 'chatgpt-sign-out');
  await confirm.getByRole('button', { name: 'Sign out' }).click();
  await card.getByText('Use your ChatGPT plan').waitFor();
  assert.deepEqual(openai.revoked, ['plan-refresh']);
  assert.ok(!readFileSync(join(w.home, 'config.toml'), 'utf8').includes('chatgpt'));
  assert.deepEqual(w.errors, []);
});
