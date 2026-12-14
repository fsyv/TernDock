import assert from 'node:assert/strict';
import original from '../test-support/bridges/googleAuthBridge.cjs';
import { startProviderFixture } from './check-provider-fixture.mjs';
const drive = 'https://www.googleapis.com/drive/v3/files';
const upload = 'https://www.googleapis.com/upload/drive/v3/files';
const tokenEndpoint = 'https://oauth2.googleapis.com/token';
const userEndpoint = 'https://www.googleapis.com/oauth2/v2/userinfo';
const fileId = 'fixture /+中文%';
const user = { id: 'fixture-id', email: 'fixture@example.test', name: '测试帐号', picture: 'fixture.png' };

function provider() {
  let saved = null;
  const requests = [];
  const respond = (target, method, incomingHeaders, body = '') => {
    const headers = new Headers(incomingHeaders);
    const contentType = headers.get('content-type');
    const boundary = contentType?.startsWith('multipart/related; boundary=') ? contentType.split('boundary=')[1] : null;
    requests.push({
      target, method,
      authorization: headers.get('authorization'), accept: headers.get('accept') ?? '*/*',
      contentType: boundary ? 'multipart/related; boundary=BOUNDARY' : contentType,
      body: boundary ? body.replaceAll(boundary, 'BOUNDARY') : body,
    });
    const response = (status, data) => ({ status, body: data === undefined ? null : JSON.stringify(data) });
    if (target === tokenEndpoint && method === 'POST') {
      const form = new URLSearchParams(body);
      if (form.get('code') === 'invalid') return response(400, { error: 'invalid_grant', error_description: 'fixture code expired' });
      return response(200, {
        access_token: form.has('refresh_token') ? 'fixture-refreshed' : 'fixture-access',
        refresh_token: form.has('refresh_token') ? 'fixture-replacement' : 'fixture-refresh',
        expires_in: 3600, token_type: 'Bearer', scope: 'fixture-drive',
      });
    }
    if (headers.get('authorization') !== 'Bearer fixture-access') {
      return response(401, { error: { message: 'fixture invalid token' } });
    }
    if (target === userEndpoint && method === 'GET') return response(200, user);
    const url = new URL(target);
    const resource = target.split('?')[0];
    if (resource === drive && method === 'GET') {
      return response(200, { files: saved === null ? [] : [{ id: fileId, name: saved.name }] });
    }
    if (resource === upload && method === 'POST' && boundary) {
      const parts = body.split('--' + boundary).slice(1, 3).map(part => JSON.parse(part.split('\r\n\r\n')[1]));
      assert.deepEqual(parts[0].parents, ['appDataFolder']);
      saved = { name: parts[0].name, file: parts[1] };
      return response(200, { id: fileId });
    }
    if (resource === `${upload}/${encodeURIComponent(fileId)}` && method === 'PATCH' && url.searchParams.get('uploadType') === 'media') {
      saved.file = JSON.parse(body);
      return response(200, { id: fileId });
    }
    if (resource === `${drive}/${encodeURIComponent(fileId)}` && method === 'GET' && url.searchParams.get('alt') === 'media') {
      return saved === null ? response(404, { error: 'missing' }) : response(200, saved.file);
    }
    if (resource === `${drive}/${encodeURIComponent(fileId)}` && method === 'DELETE') {
      if (!saved) return response(404, { error: 'missing' });
      saved = null;
      return response(204);
    }
    if (resource === `${drive}/invalid-json` && method === 'GET') return { status: 200, body: '<not json>' };
    if (resource === `${drive}/rate-limited` && method === 'GET') return response(429, { error: { message: 'fixture quota' } });
    return response(500, { error: 'Unexpected fixture request' });
  };
  return { respond, requests, get storedFile() { return saved?.file; } };
}

export function startGoogleDriveFixture(profile) {
  return startProviderFixture(profile, 'google-drive', ['www.googleapis.com', 'oauth2.googleapis.com'], provider());
}

const operations = {
  exchange: ['googleExchangeCodeForTokens', 'oauth:exchange'],
  refresh: ['googleRefreshAccessToken', 'oauth:refresh'],
  userInfo: ['googleGetUserInfo', 'oauth:userinfo'],
  find: ['googleDriveFindSyncFile', 'drive:findSyncFile'],
  create: ['googleDriveCreateSyncFile', 'drive:createSyncFile'],
  update: ['googleDriveUpdateSyncFile', 'drive:updateSyncFile'],
  download: ['googleDriveDownloadSyncFile', 'drive:downloadSyncFile'],
  delete: ['googleDriveDeleteSyncFile', 'drive:deleteSyncFile'],
};

async function checkDrive(call) {
  assert.match(await call('exchange', {}).catch(error => error.message), /Missing Google clientId/);
  const oauth = { clientId: 'fixture-client', clientSecret: 'fixture-secret', codeVerifier: 'fixture-verifier', redirectUri: 'http://127.0.0.1:45678/oauth/callback' };
  const exchanged = await call('exchange', { ...oauth, code: 'fixture code+中文&' });
  const refreshed = await call('refresh', { ...oauth, refreshToken: 'fixture-refresh +&' });
  assert.equal(refreshed.refreshToken, 'fixture-refresh +&');
  for (const result of [exchanged, refreshed]) {
    assert(Math.abs(result.expiresAt - Date.now() - 3_600_000) < 5000);
    delete result.expiresAt;
  }
  const badCode = await call('exchange', { ...oauth, code: 'invalid' }).catch(error => error.message);
  assert.equal(badCode, 'Google token exchange failed: fixture code expired');
  const accessToken = exchanged.accessToken;
  const fileName = 'vault fixture 中文.json';
  const fetchedUser = await call('userInfo', { accessToken });
  assert.deepEqual(fetchedUser, user);
  assert.deepEqual(await call('find', { accessToken }), { fileId: null });
  const first = { zVersion: 2, note: 'fixture vault 中文', aBlob: [1, 'encrypted fixture'] };
  assert.deepEqual(await call('create', { accessToken, fileName, syncedFile: first }), { fileId });
  assert.deepEqual(await call('find', { accessToken, fileName }), { fileId });
  const next = { ...first, note: 'fixture update 中文' };
  assert.deepEqual(await call('update', { accessToken, fileId, syncedFile: next }), { ok: true });
  assert.deepEqual(await call('download', { accessToken, fileId }), { syncedFile: next });
  const expired = await call('download', { accessToken: 'expired', fileId }).catch(error => error.message);
  assert.equal(expired, 'Token expired or invalid. Please reconnect Google Drive.');
  const invalid = await call('download', { accessToken, fileId: 'invalid-json' }).catch(error => error.message);
  assert.equal(invalid, 'Google Drive download invalid JSON: <not json>');
  const quota = await call('download', { accessToken, fileId: 'rate-limited' }).catch(error => error.message);
  assert.equal(quota, 'Google Drive download error: 429 - fixture quota');
  assert.deepEqual(await call('delete', { accessToken, fileId }), { ok: true });
  assert.deepEqual(await call('delete', { accessToken, fileId }), { ok: true });
  assert.deepEqual(await call('download', { accessToken, fileId }), { syncedFile: null });
  return { exchanged, refreshed, fetchedUser };
}

export async function checkGoogleDrive(evaluate, native) {
  const reference = provider();
  const handlers = new Map();
  original.registerHandlers({ handle: (name, handler) => handlers.set(name, handler) }, { net: {
    async fetch(url, init) {
      const reply = reference.respond(url, init.method ?? 'GET', init.headers, init.body);
      return new Response(reply.body, { status: reply.status });
    },
  } });
  const baseline = await checkDrive((operation, payload) => handlers.get('netcatty:google:' + operations[operation][1])(null, payload));
  const invoke = async (operation, payload) => {
    const result = await evaluate(`window.netcatty.${operations[operation][0]}(${JSON.stringify(payload)}).then(value => ({ value }), error => ({ error: error.message }))`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  assert.deepEqual(await checkDrive(invoke), baseline);
  assert.equal(native.requests.length, reference.requests.length);
  reference.requests.forEach((request, index) => {
    assert.deepEqual(native.requests[index], request, `Request ${index + 1}: ${request.method} ${request.target}`);
  });
  await invoke('find', { accessToken: 'fixture-access', fileName: "vault 'quoted'\\名.json" });
  assert.equal(new URL(native.requests.at(-1).target).searchParams.get('q'), "name = 'vault \\'quoted\\'\\\\名.json'");
  console.log('Google Drive matched the original OAuth forms, upload bytes, file operations, and errors through the native HTTPS client.');
}
