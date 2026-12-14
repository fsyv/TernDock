import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer } from 'node:net';
import { setTimeout as delay } from 'node:timers/promises';
import original from '../test-support/bridges/oauthBridge.cjs';

function resultOf(promise) {
  return promise.then(value => ({ value }), error => ({ error: error.message }));
}

async function request(info, query, path = '/oauth/callback') {
  const url = new URL(path, info.redirectUri);
  url.search = new URLSearchParams(query).toString();
  const response = await fetch(url, { signal: AbortSignal.timeout(4000), headers: { Connection: 'close' } });
  const page = await response.text();
  return { status: response.status, page: page.replace(/\r\n/g, '\n').replace(/[\t ]+(?=\n)/g, '').trimEnd() };
}

async function finishCallback(info, query) {
  for (let attempt = 0; attempt < 30; attempt++) {
    const result = await request(info, query);
    if (!result.page.includes('<title>Authorization Not Ready</title>')) return result;
    await delay(40);
  }
  throw new Error('The authorization callback never armed');
}

async function checkBridge({ prepare, wait, cancel }) {
  const missing = await resultOf(wait());
  assert.match(missing.error, /not prepared/);
  const first = await prepare();
  assert.equal(first.redirectUri, `http://127.0.0.1:${first.port}/oauth/callback`);
  const noise = await request(first, { code: 'stale' });
  assert.match(noise.page, /Authorization Not Ready/);
  const unrelated = await request(first, {}, '/favicon.ico');
  assert.equal(unrelated.status, 404);
  const expectedState = 'fixture-state';
  const pending = resultOf(wait(expectedState, first.sessionId));
  const success = await finishCallback(first, { code: 'test +中文', state: expectedState });
  assert.match(success.page, /Authorization Complete/);
  assert.doesNotMatch(success.page, /fixture-state|test \+中文/);
  assert.deepEqual((await pending).value, { code: 'test +中文', state: expectedState });

  const next = await prepare();
  await cancel(first.sessionId);
  assert.match((await resultOf(wait(undefined, first.sessionId))).error, /cancelled/);
  const failed = resultOf(wait(expectedState, next.sessionId));
  const stateMismatch = await finishCallback(next, { code: 'discarded', state: 'not-the-expected-state' });
  assert.match(stateMismatch.page, /Security Check Failed/);
  const stateError = await failed;
  assert.match(stateError.error, /State mismatch/);

  const provider = await prepare();
  const providerWait = resultOf(wait(expectedState, provider.sessionId));
  const providerError = await finishCallback(provider, {
    error: 'access_denied', error_description: 'Provider detail <denied> & "quoted"',
  });
  assert.match(providerError.page, /&lt;denied&gt; &amp; &quot;quoted&quot;/);
  assert.doesNotMatch(providerError.page, /<denied>/);
  assert.deepEqual(await providerWait, { error: 'Provider detail <denied> & "quoted"' });

  const noCode = await prepare();
  const noCodeWait = resultOf(wait(expectedState, noCode.sessionId));
  const noCodePage = await finishCallback(noCode, { state: expectedState });
  assert.match(noCodePage.page, /Missing Authorization Code/);
  assert.deepEqual(await noCodeWait, { error: 'Missing authorization code' });

  const cancelled = await prepare();
  await cancel(cancelled.sessionId);
  assert.match((await resultOf(wait(undefined, cancelled.sessionId))).error, /cancelled/);
  const replaced = await prepare();
  const replacedWait = resultOf(wait(undefined, replaced.sessionId));
  const fresh = await prepare();
  assert.match((await replacedWait).error, /cancelled/);
  await cancel(fresh.sessionId);
  return { noise, unrelated, success, stateMismatch, stateError, providerError, noCodePage };
}

export async function checkOAuthCallback(evaluate) {
  const invoke = async (method, ...args) => {
    const argumentsSource = args.map(arg => JSON.stringify(arg) ?? 'undefined').join(',');
    const result = await evaluate(`window.netcatty.${method}(${argumentsSource}).then(
      value => ({ value }), error => ({ error: error.message }))`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const native = {
    prepare: () => invoke('prepareOAuthCallback'),
    wait: (...args) => invoke('awaitOAuthCallback', ...args),
    cancel: (...args) => invoke('cancelOAuthCallback', ...args),
  };
  const baseline = {
    prepare: original.prepareOAuthCallback,
    wait: original.awaitOAuthCallback,
    cancel: async (sessionId) => original.cancelOAuthCallback(sessionId),
  };
  const listener = createServer();
  let reserved = false;
  try {
    listener.listen(45678, '127.0.0.1');
    await once(listener, 'listening');
    reserved = true;
  } catch (error) {
    if (error.code !== 'EADDRINUSE' && error.code !== 'EACCES') throw error;
  }
  try {
    for (const bridge of [baseline, native]) {
      const fallback = await bridge.prepare();
      assert.notEqual(fallback.port, 45678);
      await bridge.cancel(fallback.sessionId);
      await resultOf(bridge.wait(undefined, fallback.sessionId));
    }
  } finally {
    if (reserved) await new Promise(resolve => listener.close(resolve));
    await native.cancel();
    await baseline.cancel();
  }
  try {
    const originalResult = await checkBridge(baseline);
    const nativeResult = await checkBridge(native);
    for (const page of ['noise', 'success', 'stateMismatch', 'providerError', 'noCodePage']) {
      const actual = nativeResult[page].page;
      const upstream = originalResult[page].page;
      assert.match(actual, /<div class="brand">TernDock<\/div>/);
      assert.match(actual, /<svg class="logo"[^>]*>[\s\S]*?<title>TernDock<\/title>/);
      const upstreamLogo = upstream.match(/<svg class="logo"[\s\S]*?<\/svg>/)[0];
      originalResult[page].page = upstream.replace(upstreamLogo, '<!-- project icon -->').replaceAll('Netcatty', 'TernDock');
      nativeResult[page].page = actual.replace(/<svg class="logo"[\s\S]*?<\/svg>/, '<!-- project icon -->');
    }
    assert.deepEqual(nativeResult, originalResult);
  } finally {
    await native.cancel();
    await baseline.cancel();
  }
  console.log('The OAuth bridge matched the original callback pages and results for authorization, errors, and retry.');
}
