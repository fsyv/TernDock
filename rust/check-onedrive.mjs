import assert from 'node:assert/strict';
import original from '../test-support/bridges/onedriveAuthBridge.cjs';
import { startProviderFixture } from './check-provider-fixture.mjs';

const graph = 'https://graph.microsoft.com/v1.0/me';
const tokenEndpoint = 'https://login.microsoftonline.com/consumers/oauth2/v2.0/token';
const signedDownload = 'https://onedrive-download.example.test/vault?sig=fixture%2Bvalue';
const fileId = 'fixture!01';
const fileName = 'vault 中文 + (1).json';
const avatar = Buffer.from([0xff, 0xd8, 0x00, 0x7f, 0x80, 0xff, 0xd9]);
const user = { id: 'fixture-id', email: 'fixture@example.test', name: '测试帐号' };
const folder = graph + '/drive/special/approot:/';
const items = graph + '/drive/items/';

function provider() {
  let saved = null;
  const requests = [];
  const respond = (target, method, incomingHeaders, body = '') => {
    const headers = new Headers(incomingHeaders);
    const authorization = headers.get('authorization');
    requests.push({
      target, method, authorization, accept: headers.get('accept') ?? '*/*',
      contentType: headers.get('content-type'), body,
    });
    const reply = (status, data) => ({ status, body: data === undefined ? null : JSON.stringify(data) });
    if (target === tokenEndpoint && method === 'POST') {
      const form = new URLSearchParams(body);
      const refresh = form.get('refresh_token');
      if (form.get('code') === 'invalid' || refresh === 'revoked') {
        return reply(400, { error: 'invalid_grant', error_description: 'fixture credential expired' });
      }
      if (refresh === 'retry') return reply(503, { error: 'temporarily_unavailable' });
      return reply(200, {
        access_token: refresh ? 'fixture-refreshed' : 'fixture-access',
        refresh_token: refresh === 'keep' ? undefined : 'fixture-rotated',
        token_type: 'Bearer', expires_in: 3600, scope: 'fixture-drive',
      });
    }
    if (target === signedDownload && method === 'GET') {
      assert.equal(authorization, null);
      return saved ? reply(200, saved.file) : reply(404);
    }
    if (!['Bearer fixture-access', 'Bearer no-photo'].includes(authorization)) {
      return reply(401, { error: 'fixture invalid token' });
    }
    if (target === graph && method === 'GET') {
      return reply(200, { id: user.id, mail: '', userPrincipalName: user.email, displayName: user.name });
    }
    if (target === graph + '/photo/$value' && method === 'GET') {
      return authorization === 'Bearer no-photo'
        ? reply(404)
        : { status: 200, body: avatar, headers: { 'Content-Type': 'image/jpeg' } };
    }
    const metadata = { id: fileId, '@microsoft.graph.downloadUrl': signedDownload };
    if (target.startsWith(folder)) {
      const path = target.slice(folder.length);
      if (method === 'PUT' && path.endsWith(':/content')) {
        saved = { name: decodeURIComponent(path.slice(0, -':/content'.length)), file: JSON.parse(body) };
        return reply(201, { id: fileId });
      }
      if (method === 'GET') return saved?.name === decodeURIComponent(path) ? reply(200, metadata) : reply(404);
    }
    if (target === items + fileId && method === 'GET') return saved ? reply(200, metadata) : reply(404);
    if (target === items + fileId && method === 'DELETE') {
      if (!saved) return reply(404);
      saved = null;
      return reply(204);
    }
    if (target === items + 'missing-url' && method === 'GET') return reply(200, { id: 'missing-url' });
    if (target === items + 'invalid-json' && method === 'GET') return { status: 200, body: '<not json>' };
    return reply(500, { error: 'Unexpected fixture request' });
  };
  return { respond, requests, get storedFile() { return saved?.file; } };
}

export function startOneDriveFixture(profile) {
  return startProviderFixture(profile, 'onedrive', [
    'login.microsoftonline.com', 'graph.microsoft.com', 'onedrive-download.example.test',
  ], provider());
}

const operations = {
  exchange: ['onedriveExchangeCodeForTokens', 'oauth:exchange'],
  refresh: ['onedriveRefreshAccessToken', 'oauth:refresh'],
  userInfo: ['onedriveGetUserInfo', 'oauth:userinfo'],
  find: ['onedriveFindSyncFile', 'drive:findSyncFile'],
  upload: ['onedriveUploadSyncFile', 'drive:uploadSyncFile'],
  download: ['onedriveDownloadSyncFile', 'drive:downloadSyncFile'],
  delete: ['onedriveDeleteSyncFile', 'drive:deleteSyncFile'],
};

async function checkDrive(call) {
  await assert.rejects(call('exchange', {}), { message: 'Missing OneDrive clientId' });
  const oauth = { clientId: 'fixture-client', codeVerifier: 'fixture-verifier', redirectUri: 'http://127.0.0.1:45678/oauth/callback' };
  const exchanged = await call('exchange', { ...oauth, code: 'fixture code+中文&' });
  const refreshed = await call('refresh', { ...oauth, refreshToken: 'old +&', scope: 'custom scope' });
  const reused = await call('refresh', { ...oauth, refreshToken: 'keep' });
  assert.equal(refreshed.refreshToken, 'fixture-rotated');
  assert.equal(reused.refreshToken, 'keep');
  for (const result of [exchanged, refreshed, reused]) {
    assert(Math.abs(result.expiresAt - Date.now() - 3_600_000) < 5000);
    delete result.expiresAt;
  }
  await assert.rejects(call('exchange', { ...oauth, code: 'invalid' }),
    { message: 'OneDrive token exchange failed: fixture credential expired' });
  await assert.rejects(call('refresh', { ...oauth, refreshToken: 'revoked' }),
    { message: 'ONEDRIVE_REAUTH_REQUIRED: OneDrive session expired, please reconnect. (fixture credential expired)' });
  await assert.rejects(call('refresh', { ...oauth, refreshToken: 'retry' }),
    { message: 'OneDrive token refresh failed: temporarily_unavailable' });
  const accessToken = exchanged.accessToken;
  const fetchedUser = await call('userInfo', { accessToken });
  assert.deepEqual(fetchedUser, { ...user, avatarDataUrl: 'data:image/jpeg;base64,' + avatar.toString('base64') });
  const noPhoto = await call('userInfo', { accessToken: 'no-photo' });
  assert.deepEqual(Object.fromEntries(Object.entries(noPhoto).filter(([, value]) => value !== undefined)), user);
  assert.deepEqual(await call('find', { accessToken }), { fileId: null });
  const file = { zVersion: 2, note: 'vault fixture 中文', aBlob: [1, 'encrypted fixture'] };
  assert.deepEqual(await call('upload', { accessToken, fileName, syncedFile: file }), { fileId });
  assert.deepEqual(await call('find', { accessToken, fileName }), { fileId });
  assert.deepEqual(await call('download', { accessToken, fileName }), { syncedFile: file });
  const next = { ...file, note: 'fixture update 中文' };
  assert.deepEqual(await call('upload', { accessToken, fileName, syncedFile: next }), { fileId });
  assert.deepEqual(await call('download', { accessToken, fileId }), { syncedFile: next });
  await assert.rejects(call('download', { accessToken, fileId: 'missing-url' }),
    { message: 'OneDrive download item missing @microsoft.graph.downloadUrl' });
  await assert.rejects(call('download', { accessToken, fileId: 'invalid-json' }),
    { message: 'OneDrive download item invalid JSON: <not json>' });
  await assert.rejects(call('find', { accessToken: 'expired', fileName }),
    { message: 'OneDrive find sync file failed: 401 - {"error":"fixture invalid token"}' });
  assert.deepEqual(await call('delete', { accessToken, fileId }), { ok: true });
  assert.deepEqual(await call('delete', { accessToken, fileId }), { ok: true });
  assert.deepEqual(await call('download', { accessToken, fileId }), { syncedFile: null });
  return { exchanged, refreshed, reused, fetchedUser };
}

export async function checkOneDrive(evaluate, native) {
  const reference = provider();
  const handlers = new Map();
  original.registerHandlers({ handle: (name, handler) => handlers.set(name, handler) }, { net: {
    async fetch(url, init) {
      const reply = reference.respond(url, init?.method ?? 'GET', init?.headers, init?.body);
      return new Response(reply.body, { status: reply.status, headers: reply.headers });
    },
  } });
  const baseline = await checkDrive((operation, payload) => handlers.get('netcatty:onedrive:' + operations[operation][1])(null, payload));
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
  console.log('OneDrive matched the original OAuth forms, refresh behavior, avatar, upload bytes, signed download, and Graph errors.');
}
