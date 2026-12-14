import assert from 'node:assert/strict';
import original from '../test-support/bridges/githubAuthBridge.cjs';
import { startProviderFixture } from './check-provider-fixture.mjs';

const clientId = 'github-fixture +';
const deviceEndpoint = 'https://github.com/login/device/code';
const tokenEndpoint = 'https://github.com/login/oauth/access_token';
const api = 'https://api.github.com';
const rawUrl = 'https://gist.githubusercontent.com/fixture/42/raw/rev/vault.json';
const rawContent = '{"unicode":"测试同步","secret":"fixture"}\n';
const operations = {
  start: ['githubStartDeviceFlow', 'deviceFlow:start'],
  poll: ['githubPollDeviceFlowToken', 'deviceFlow:poll'],
  cancel: ['githubCancelDeviceFlowPoll', 'deviceFlow:cancelPoll'],
  raw: ['githubDownloadGistRawContent', 'gistRawContent'],
};

function provider() {
  let pollCount = 0;
  let delayedPoll;
  let release;
  const pollStarted = new Promise(resolve => { delayedPoll = resolve; });
  const requests = [];
  let gist = null;
  const respond = async (target, method, incomingHeaders, body = '') => {
    const headers = new Headers(incomingHeaders);
    requests.push({
      target, method, body, authorization: headers.get('authorization'),
      accept: headers.get('accept'), contentType: headers.get('content-type'),
    });
    const reply = (status, data) => ({ status, body: JSON.stringify(data) });
    if (target === deviceEndpoint && method === 'POST') {
      const form = new URLSearchParams(body);
      if (form.get('client_id') === 'invalid') return reply(403, { error: 'fixture invalid client' });
      return reply(200, { device_code: 'fixture-device', user_code: 'AAAA-1111',
        verification_uri: 'https://github.com/login/device', expires_in: 900 });
    }
    if (target === tokenEndpoint && method === 'POST') {
      const form = new URLSearchParams(body);
      if (form.get('device_code') === 'stall') {
        await new Promise(resolve => { release = resolve; delayedPoll(); });
      }
      if (pollCount++ === 0) return reply(200, { error: 'authorization_pending' });
      return reply(200, { access_token: 'fixture-private-gist', token_type: 'bearer', scope: 'gist,read:user' });
    }
    if (target === rawUrl && method === 'GET') {
      if (headers.get('authorization') !== 'Bearer fixture-private-gist') {
        return { status: 404, body: 'Fixture private gist missing' };
      }
      return { status: 200, body: rawContent };
    }
    if (target.startsWith(api + '/')) {
      if (headers.get('authorization') !== 'Bearer fixture-private-gist') return reply(401, { message: 'Bad credentials' });
      assert.equal(headers.get('user-agent'), 'Netcatty');
      assert.equal(headers.get('accept'), 'application/vnd.github.v3+json');
      if (target === api + '/user') return reply(200, { id: 123, name: '测试帐号' });
      if (target === api + '/gists?per_page=100' && method === 'GET') return reply(200, gist ? [gist] : []);
      if (target === api + '/gists' && method === 'POST') {
        gist = { id: '42', ...JSON.parse(body) };
        return reply(201, gist);
      }
      if ([api + '/gists/42', api + '/gists/42/revision'].includes(target)) {
        if (!gist) return reply(404, { message: 'Not Found' });
        if (method === 'PATCH') {
          gist = { ...gist, ...JSON.parse(body) };
          return reply(200, gist);
        }
        if (method === 'DELETE') {
          gist = null;
          return { status: 204, body: null };
        }
        if (method === 'GET') return reply(200, gist);
      }
    }
    return reply(500, { error: 'Unexpected fixture request' });
  };
  return { respond, requests, pollStarted, releasePoll: () => release?.() };
}

export function startGitHubFixture(profile) {
  return startProviderFixture(profile, 'github', ['github.com', 'gist.githubusercontent.com', 'api.github.com'], provider());
}

async function checkDeviceFlow(call) {
  const device = await call('start', { clientId });
  assert(Math.abs(device.expiresAt - Date.now() - 900_000) < 5000);
  delete device.expiresAt;
  assert.deepEqual(device, {
    deviceCode: 'fixture-device', userCode: 'AAAA-1111', verificationUri: 'https://github.com/login/device', interval: 5,
  });
  await assert.rejects(call('start', { clientId: 'invalid' }),
    { message: 'GitHub device flow failed: 403 - {"error":"fixture invalid client"}' });
  await assert.rejects(call('poll', { clientId }), { message: 'Missing deviceCode' });
  const poll = { clientId, deviceCode: device.deviceCode };
  assert.deepEqual(await call('poll', poll), { error: 'authorization_pending' });
  const tokens = await call('poll', { ...poll, pollId: 'fixture' });
  assert.equal(tokens.access_token, 'fixture-private-gist');
  assert.equal(await call('raw', { rawUrl, accessToken: tokens.access_token }), rawContent);
  await assert.rejects(call('raw', { rawUrl, accessToken: 'invalid' }),
    { message: 'Failed to download full gist content: 404 - Fixture private gist missing' });
  for (const url of ['https://github.com/gist', 'http://gist.githubusercontent.com/raw', 'https://gist.githubusercontent.com:444/raw']) {
    await assert.rejects(call('raw', { rawUrl: url, accessToken: tokens.access_token }),
      { message: 'GitHub Gist raw URL must use gist.githubusercontent.com' });
  }
  return tokens;
}

export async function checkGitHub(evaluate, native) {
  const reference = provider();
  const handlers = new Map();
  original.registerHandlers({ handle: (name, handler) => handlers.set(name, handler) }, { net: {
    async fetch(url, init) {
      const reply = await reference.respond(url, init?.method ?? 'GET', init?.headers, init?.body);
      return new Response(reply.body, { status: reply.status });
    },
  } });
  const baseline = await checkDeviceFlow((operation, payload) => handlers.get('netcatty:github:' + operations[operation][1])(null, payload));
  const invoke = async (operation, payload) => {
    const result = await evaluate(`window.netcatty.${operations[operation][0]}(${JSON.stringify(payload)}).then(value => ({ value }), error => ({ error: error.message }))`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  assert.deepEqual(await checkDeviceFlow(invoke), baseline);
  assert.deepEqual(native.requests, reference.requests);

  // evaluate() serializes WebDriver commands, so the page keeps the stalled call in flight.
  await evaluate(`(() => {
    window.githubPollResult = null;
    window.netcatty.githubPollDeviceFlowToken({ clientId: ${JSON.stringify(clientId)}, deviceCode: 'stall', pollId: 'cancel-fixture' })
      .then(value => { window.githubPollResult = { value }; }, error => { window.githubPollResult = { error: error.message }; });
    return true;
  })()`);
  try {
    const started = await Promise.race([
      native.pollStarted.then(() => true),
      new Promise(resolve => { const timer = setTimeout(() => resolve(false), 5000); timer.unref(); }),
    ]);
    assert(started, 'The GitHub HTTPS request did not reach the fixture');
    await invoke('cancel', 'cancel-fixture');
    const outcome = await evaluate(`new Promise(resolve => {
      const deadline = Date.now() + 4000;
      const timer = setInterval(() => {
        if (window.githubPollResult || Date.now() >= deadline) {
          clearInterval(timer); resolve(window.githubPollResult);
        }
      }, 20);
    })`);
    assert.deepEqual(outcome, { error: 'GitHub token polling aborted' });
  } finally {
    native.releasePoll();
  }
  assert.equal((await invoke('poll', { clientId, deviceCode: 'fixture-device', pollId: 'cancel-fixture' })).access_token, 'fixture-private-gist');
  const request = (path, method = 'GET', body) => evaluate(`window.netcatty.githubApiRequest(${JSON.stringify({
    url: api + path, method, body, accessToken: 'fixture-private-gist',
  })})`);
  assert.equal(JSON.parse((await request('/user')).body).name, '测试帐号');
  assert.deepEqual(JSON.parse((await request('/gists?per_page=100')).body), []);
  const input = { public: false, description: 'fixture vault', files: { 'netcatty-vault.json': { content: rawContent } } };
  const created = await request('/gists', 'POST', JSON.stringify(input));
  assert.equal(created.status, 201);
  assert.deepEqual(JSON.parse(created.body), { id: '42', ...input });
  const updated = { files: { 'netcatty-vault.json': { content: '更新后' } } };
  assert.equal((await request('/gists/42', 'PATCH', JSON.stringify(updated))).status, 200);
  for (const path of ['/gists/42', '/gists/42/revision']) {
    assert.deepEqual(JSON.parse((await request(path)).body).files, updated.files);
  }
  assert.equal((await request('/gists/42', 'DELETE')).status, 204);
  assert.equal((await request('/gists/42')).status, 404);
  const denied = await evaluate(`window.netcatty.githubApiRequest({url:'https://github.com/gists',method:'GET',accessToken:'fixture'})
    .catch(error => error.message)`);
  assert.equal(denied, 'GitHub API requests must use api.github.com');
  console.log('GitHub matched device flow and private Gist requests, released cancelled polls, and routed the Gist REST operations through the native client.');
}
