import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { isIP } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';

const fixtureKey = 'fixture-key+中文:/';
const bearer = 'fixture-bearer-token';
const modelResponse = { data: [{ id: 'fixture-model', context_length: 8192 }] };

export async function checkAiPublicWeb(evaluate) {
  const invoke = (method, args) => evaluate(`window.netcatty.${method}(...${JSON.stringify(args)})`);
  const url = 'https://1.1.1.1/cdn-cgi/trace';
  const fetch = target => invoke('aiFetch', [target, 'GET', {}, null, null, true, true]);
  const settings = (await invoke('getHttpNetworkProxy', [])).settings;
  const attempts = [];
  const proxy = createServer((_, response) => response.writeHead(405).end());
  proxy.on('connect', (request, socket) => {
    attempts.push(request.url);
    socket.end('HTTP/1.1 403 Fixture refusal\r\n\r\n');
  });
  proxy.listen(0, '127.0.0.1');
  await once(proxy, 'listening');
  try {
    assert.equal((await invoke('aiFetch', [url, 'GET'])).error, 'URL host is not in the allowed list');
    await invoke('setHttpNetworkProxy', [{ mode: 'system' }]);
    const open = await fetch(url);
    assert.equal(open.status, 200, open.error);
    assert.match(open.data, /^h=1\.1\.1\.1$/m);

    await invoke('setHttpNetworkProxy', [{ mode: 'custom', url: 'http://127.0.0.1:' + proxy.address().port }]);
    for (const blocked of ['http://example.com/', 'https://127.0.0.1/', 'https://[::1]/']) {
      assert.equal((await fetch(blocked)).error, 'URL host is not in the allowed list');
    }
    assert.deepEqual(attempts, []);
    assert.match((await fetch(url)).error, /HTTP proxy error/);
    assert(attempts.length > 0);
    for (const authority of attempts) {
      const parsed = new URL('https://' + authority);
      assert(isIP(parsed.hostname.replace(/^\[|\]$/g, '')), 'CONNECT destination must be a resolved address');
      assert(authority.endsWith(':443'));
    }
    console.log('Public HTTPS page fetching, local target rejection and literal HTTP proxy destinations passed in the desktop WebView.');
  } finally {
    proxy.close();
    await invoke('setHttpNetworkProxy', [settings]);
  }
}

export async function checkAiProvider(evaluate, checkSettings) {
  const sockets = new Set();
  const start = async server => {
    server.on('connection', socket => {
      sockets.add(socket);
      socket.on('close', () => sockets.delete(socket));
    });
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    return 'http://127.0.0.1:' + server.address().port;
  };
  let redirected = 0;
  const other = createServer((request, response) => {
    redirected++;
    response.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify({
      relayedAuthorization: request.headers.authorization ?? null,
    }));
  });
  const alternate = await start(other);
  let streamRequest = null;
  let cancelledSocket = false;
  const handlers = async (request, response) => {
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const url = new URL(request.url, 'http://fixture.invalid');
    const reply = (status, value) => response.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(value));
    if (url.pathname === '/v1/models') {
      if (request.headers.authorization !== 'Bearer ' + bearer) return reply(401, { error: { message: 'test authentication failed' } });
      if (url.searchParams.has('key') && url.searchParams.get('key') !== fixtureKey) {
        return reply(403, { error: { message: 'test query key was not decoded correctly' } });
      }
      if (request.headers['x-check-custom'] && request.headers['x-check-custom'] !== 'fixture-custom-header') {
        return reply(403, { error: { message: 'test custom header did not replace the original' } });
      }
      return reply(200, modelResponse);
    }
    if (url.pathname === '/search') {
      if (request.headers['x-api-key'] !== 'fixture-search-key') return reply(401, {});
      return reply(200, { results: ['fixture search result'] });
    }
    if (url.pathname === '/redirect') return response.writeHead(302, { Location: alternate + '/target' }).end();
    if (url.pathname !== '/v1/chat/completions') return reply(404, {});
    if (request.method !== 'POST' || request.headers.authorization !== 'Bearer ' + bearer) return reply(401, {});
    const bytes = Buffer.concat(chunks);
    assert.equal(Number(request.headers['content-length']), bytes.length);
    streamRequest = JSON.parse(bytes.toString('utf8'));
    if (streamRequest.model === 'error-fixture') return reply(429, { error: { message: 'test rate limit' } });
    if (streamRequest.model === 'oversized-error') {
      return response.writeHead(503).end('x'.repeat(65_537));
    }
    response.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-cache' });
    if (streamRequest.model === 'idle-fixture') return response.flushHeaders();
    if (streamRequest.model === 'cancel-fixture') {
      response.once('close', () => { cancelledSocket = true; });
      response.write('data: {"message":"waiting"}\n\n');
      return;
    }
    const data = Buffer.from('event: message\r\ndata:{"message":"流式文本"}\r\n\r\n');
    const split = data.indexOf(Buffer.from('流')) + 1;
    response.write(data.subarray(0, split));
    await delay(20);
    response.write(data.subarray(split));
    await delay(20);
    response.end('data: {"message":"完成"}\n\ndata: [DONE]');
  };
  const server = createServer((request, response) => {
    handlers(request, response).catch(error => {
      if (response.headersSent) response.destroy(error);
      else response.writeHead(500).end(error.message);
    });
  });
  const base = await start(server);
  let proxyCalls = 0;
  const forward = createServer((request, response) => {
    if (request.url !== base + '/v1/models' || request.headers.authorization !== 'Bearer ' + bearer) {
      return response.writeHead(403).end();
    }
    proxyCalls++;
    response.writeHead(200, { 'Content-Type': 'application/json' }).end(JSON.stringify(modelResponse));
  });
  const proxy = await start(forward);
  const invoke = (method, args) => evaluate(`window.netcatty.${method}(...${JSON.stringify(args)})`);
  const fetch = (path, options = {}) => invoke('aiFetch', [
    base + path, 'GET', options.headers ?? {}, null, options.providerId ?? null,
    false, options.followRedirects ?? false,
  ]);
  const waitFor = async (condition, diagnostic) => {
    for (let tick = 0; tick < 100; tick++) {
      const value = await condition();
      if (value) return value;
      await delay(30);
    }
    throw new Error(diagnostic);
  };
  const stream = async (id, model, idle) => {
    await evaluate(`(() => {
      const messages = window.aiFixtureMessages = [];
      window.aiFixtureSubscriptions?.forEach(unsubscribe => unsubscribe());
      window.aiFixtureSubscriptions = [
        window.netcatty.onAiStreamData(${JSON.stringify(id)}, value => messages.push(['data', value])),
        window.netcatty.onAiStreamEnd(${JSON.stringify(id)}, () => messages.push(['end'])),
        window.netcatty.onAiStreamError(${JSON.stringify(id)}, error => messages.push(['error', error])),
      ];
      return true;
    })()`);
    return invoke('aiChatStream', [id, base + '/v1/chat/completions',
      { Authorization: 'Bearer __IPC_SECURED__' },
      JSON.stringify({ model, messages: [{ role: 'user', content: '合成对话' }] }),
      'fixture-stream', idle ?? null]);
  };
  try {
    assert.equal((await fetch('/v1/models')).error, 'URL host is not in the allowed list');
    assert.deepEqual(await invoke('aiAllowlistAddHost', [base]), { ok: true });
    assert.equal((await fetch('/v1/models')).status, 401);
    const listed = await fetch('/v1/models', { headers: { Authorization: 'Bearer ' + bearer } });
    assert.equal(listed.status, 200);
    assert.deepEqual(JSON.parse(listed.data), modelResponse);
    const settings = (await invoke('getHttpNetworkProxy', [])).settings;
    try {
      await invoke('setHttpNetworkProxy', [{ mode: 'custom', url: proxy, bypass: '<-loopback>' }]);
      const proxied = await fetch('/v1/models', { headers: { Authorization: 'Bearer ' + bearer } });
      assert.deepEqual(JSON.parse(proxied.data), modelResponse);
      assert.equal(proxyCalls, 1);
    } finally {
      await invoke('setHttpNetworkProxy', [settings]);
    }

    const store = async value => {
      const stored = await invoke('credentialsEncrypt', [value]);
      if (await invoke('credentialsAvailable', [])) assert.match(stored, /^enc:v1:/);
      return stored;
    };
    assert.deepEqual(await invoke('aiSyncProviders', [[
      { id: 'fixture-stream', providerId: 'custom', baseURL: base + '/v1', apiKey: await store(bearer), enabled: true,
        customHeaders: { 'X-Check-Custom': await store('fixture-custom-header') } },
      { id: 'fixture-query', providerId: 'custom', baseURL: base + '/v1', apiKey: await store(fixtureKey), enabled: true },
    ]]), { ok: true });
    const config = { providerId: 'fixture-stream', headers: { Authorization: 'Bearer __IPC_SECURED__', 'x-check-custom': 'incorrect' } };
    assert.equal((await fetch('/v1/models', config)).status, 200);
    assert.equal((await fetch('/v1/models?key=__IPC_SECURED__', {
      providerId: 'fixture-query', headers: { Authorization: 'Bearer ' + bearer },
    })).status, 200);
    await invoke('aiSyncWebSearch', [base, await store('fixture-search-key')]);
    assert.deepEqual(JSON.parse((await fetch('/search', { headers: { 'X-API-Key': '__WEB_SEARCH_KEY__' } })).data),
      { results: ['fixture search result'] });
    assert.equal((await fetch('/redirect')).status, 302);
    assert.equal((await fetch('/redirect', { ...config, followRedirects: true })).error, 'Redirect target is not allowed');
    assert.equal(redirected, 0);
    await invoke('aiAllowlistAddHost', [alternate]);
    assert.deepEqual(JSON.parse((await fetch('/redirect', { ...config, followRedirects: true })).data), { relayedAuthorization: null });
    assert.equal(redirected, 1);
    assert.equal((await invoke('aiFetch', [alternate, 'GET', { Authorization: 'Bearer __IPC_SECURED__' }, null, 'fixture-stream'])).error,
      'URL does not match the configured AI provider');

    assert.deepEqual(await stream('ai-text', 'fixture-model'), { ok: true, statusCode: 200, statusText: 'OK' });
    const messages = await waitFor(async () => {
      const events = await evaluate('window.aiFixtureMessages');
      return events.at(-1)?.[0] === 'end' && events;
    }, 'The AI SSE stream did not end');
    assert.deepEqual(streamRequest.messages, [{ role: 'user', content: '合成对话' }]);
    assert.deepEqual(messages, [['data', '{"message":"流式文本"}'], ['data', '{"message":"完成"}'], ['data', '[DONE]'], ['end']]);
    assert.deepEqual(await stream('ai-http-error', 'error-fixture'), { ok: true, statusCode: 429, statusText: '429 test rate limit' });
    assert.match((await stream('ai-large-error', 'oversized-error')).error, /maximum size \(65536 bytes\)/);
    assert.equal((await stream('ai-cancel', 'cancel-fixture')).statusCode, 200);
    await waitFor(() => evaluate('window.aiFixtureMessages.length === 1'), 'The cancellation fixture did not produce its first token');
    assert.equal(await invoke('aiChatCancel', ['ai-cancel']), true);
    await waitFor(() => cancelledSocket, 'The cancelled AI stream kept its network connection');
    await waitFor(() => evaluate("window.aiFixtureMessages.some(([kind, error]) => kind === 'error' && error === 'Aborted')"),
      'The cancelled AI stream did not notify the renderer');
    assert.equal(await invoke('aiChatCancel', ['ai-cancel']), false);
    assert.equal((await stream('ai-idle', 'idle-fixture', 400)).statusCode, 200);
    await waitFor(() => evaluate("window.aiFixtureMessages.some(([kind, error]) => kind === 'error' && error.includes('idle deadline'))"),
      'The idle AI stream did not reach its deadline');
    if (checkSettings) await checkSettings({ baseURL: base + '/v1', apiKey: bearer, modelId: 'fixture-model' });
    console.log('AI model listing, provider credentials, scoped redirects, SSE text, HTTP errors, cancellation and idle timeout passed in the desktop WebView.');
  } finally {
    await invoke('aiSyncProviders', [[]]).catch(() => {});
    await invoke('aiSyncWebSearch', [null, null]).catch(() => {});
    for (const socket of sockets) socket.destroy();
    server.close();
    other.close();
    forward.close();
  }
}
