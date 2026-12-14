import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { createServer as createHttpServer } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import { setTimeout as delay } from 'node:timers/promises';
import original from '../test-support/bridges/cloudSyncBridge.cjs';
import { selfSignedLoopbackCertificate } from './check-provider-fixture.mjs';

const resourceId = '/netcatty-vault.json';
const basicUsername = '测试-username';
const basicPassword = 'fixture:öä中文+';
const digestUsername = 'fixture-digest-user';
const digestPassword = 'fixture-digest-password';
const realm = 'fixture-realm';
const nonce = 'fixture-server-nonce';
const canonical = '/sync%20vault' + resourceId;
const temporary = canonical + '.tmp';
const longVault = { meta: { version: 1 }, payload: '加密旧文件'.repeat(40) };
const shortVault = { meta: { version: 2 }, payload: '中文加密数据' };
const legacyVault = JSON.stringify(shortVault) + 'old-file-garbage';

function digestValid(value, request) {
  if (!value?.startsWith('Digest ')) return false;
  const fields = Object.fromEntries(Array.from(value.matchAll(/([a-z]+)=(?:"([^"]*)"|([^, ]+))/gi),
    ([, key, quoted, raw]) => [key, quoted ?? raw]));
  const md5 = text => createHash('md5').update(text).digest('hex');
  const ha1 = md5([digestUsername, realm, digestPassword].join(':'));
  const ha2 = md5(request.method + ':' + request.url);
  const expected = md5([ha1, nonce, fields.nc, fields.cnonce, 'auth', ha2].join(':'));
  return fields.username === digestUsername && fields.uri === request.url && fields.nonce === nonce
    && fields.realm === realm && fields.qop === 'auth' && fields.response === expected;
}

function backend() {
  const requests = [];
  let files = new Map();
  let mode = {};
  let version = 0;
  return {
    requests,
    get files() { return files; },
    reset(options = {}) {
      requests.length = 0;
      files = new Map((options.files ?? []).map(([path, text]) => [path, Buffer.from(text)]));
      mode = { ...options };
      version = 0;
    },
    respond: async (request, response) => {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      const body = Buffer.concat(chunks);
      const { url: path, method, headers } = request;
      const reply = (status, bytes, headers = {}) => response.writeHead(status, headers).end(bytes);
      let authenticated;
      if (mode.digest) {
        authenticated = digestValid(headers.authorization, request);
        if (!authenticated) {
          return reply(401, '', { 'WWW-Authenticate': `Digest realm="${realm}", qop="auth", algorithm=MD5, nonce="${nonce}"` });
        }
      } else if (mode.token) {
        authenticated = headers.authorization === 'Bearer ' + mode.token;
      } else {
        authenticated = headers.authorization === 'Basic ' + Buffer.from(basicUsername + ':' + basicPassword).toString('base64');
      }
      if (!authenticated) return reply(401);
      requests.push({
        path, method, body: body.toString('utf8'),
        condition: headers['if-none-match'], depth: headers.depth,
        destination: headers.destination && new URL(headers.destination).pathname,
        overwrite: headers.overwrite, contentType: headers['content-type'],
      });
      if (path !== canonical && path !== temporary) return reply(404);
      const current = files.get(path);
      const etag = `"v${version}"`;
      if (method === 'PROPFIND') {
        if (!current) return reply(404);
        return reply(207, `<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"><d:response>
          <d:href>${path}</d:href><d:propstat><d:prop><d:getcontentlength>${current.length}</d:getcontentlength>
          <d:resourcetype/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
          </d:response></d:multistatus>`, { 'Content-Type': 'application/xml' });
      }
      if (method === 'GET') {
        if (!current) return reply(404);
        if (mode.noRead) return reply(403);
        if (!mode.noEtag && headers['if-none-match'] === etag) return reply(304, '', { ETag: etag });
        return reply(200, current, mode.noEtag ? {} : { ETag: etag });
      }
      if (method === 'PUT') {
        if (mode.noTemp && path === temporary) return reply(507);
        if (mode.delayTempPut && path === temporary) await delay(50);
        if (mode.growBeforePut && path === canonical) {
          const grown = Buffer.concat([current, Buffer.from('intervening payload'.repeat(30))]);
          files.set(path, grown);
          mode.growBeforePut = false;
        }
        const existing = files.get(path);
        const merged = existing?.length > body.length
          ? Buffer.concat([body, existing.subarray(body.length)]) : body;
        files.set(path, merged);
        if (path === canonical) version++;
        return reply(201);
      }
      if (method === 'MOVE') {
        if (mode.noMove) return reply(405);
        if (!current) return reply(404);
        if (new URL(headers.destination).pathname !== canonical || headers.overwrite !== 'T') return reply(400);
        files.set(canonical, current);
        files.delete(path);
        version++;
        return reply(201);
      }
      if (method === 'DELETE') {
        if (mode.noTempDelete && path === temporary) return reply(403);
        files.delete(path);
        return reply(204);
      }
      return reply(405);
    },
  };
}

async function listen(server, scheme) {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return scheme + '://127.0.0.1:' + server.address().port + '/sync%20vault/';
}

export async function startWebDavUiFixture() {
  const fixture = backend();
  const server = createHttpServer((request, response) => {
    fixture.respond(request, response).catch(error => response.writeHead(500).end(error.message));
  });
  const endpoint = await listen(server, 'http');
  return {
    config: { endpoint, username: basicUsername, password: basicPassword },
    get storedFile() {
      const file = fixture.files.get(canonical);
      return file && JSON.parse(file.toString('utf8'));
    },
    close: () => server.close(),
  };
}

const operations = {
  initialize: 'cloudSyncWebdavInitialize',
  upload: 'cloudSyncWebdavUpload',
  download: 'cloudSyncWebdavDownload',
  delete: 'cloudSyncWebdavDelete',
};

export async function checkWebDav(evaluate, profile) {
  const fixture = backend();
  const handler = (request, response) => {
    fixture.respond(request, response).catch(error => response.writeHead(500).end(error.message));
  };
  const https = createHttpsServer(await selfSignedLoopbackCertificate(profile, 'webdav'), handler);
  const tlsEndpoint = await listen(https, 'https');
  const server = createHttpServer(handler);
  const endpoint = await listen(server, 'http');
  const config = { endpoint, authType: 'basic', username: basicUsername, password: basicPassword };
  const methods = new Map();
  original.registerHandlers({ handle: (event, handler) => methods.set(event, handler) });
  const baseline = (action, config, input) => {
    const payload = { config, syncedFile: action === 'upload' ? input : undefined,
      etag: action === 'download' ? input : undefined };
    return methods.get('netcatty:cloudSync:webdav:' + action)(null, payload);
  };
  const native = async (action, config, input) => {
    const result = await evaluate(`window.netcatty.${operations[action]}(...${JSON.stringify([config, input])})
      .then(value => ({ value }), error => ({ error: error.message }))`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const compare = async (setup, exercise) => {
    fixture.reset(setup);
    await exercise(baseline);
    const requests = [...fixture.requests];
    const files = [...fixture.files].map(([path, bytes]) => [path, bytes.toString('utf8')]);
    fixture.reset(setup);
    await exercise(native);
    assert.deepEqual(fixture.requests, requests);
    assert.deepEqual([...fixture.files].map(([path, bytes]) => [path, bytes.toString('utf8')]), files);
  };
  try {
    await compare({}, async call => {
      assert.deepEqual(await call('initialize', config), { resourceId });
      assert.deepEqual(await call('download', config), { syncedFile: null });
      const first = await call('upload', config, longVault);
      assert.deepEqual(first, { resourceId, etag: '"v1"' });
      assert.deepEqual(await call('download', config, first.etag), { syncedFile: null, notModified: true });
      const next = await call('upload', config, shortVault);
      assert.deepEqual(await call('download', config, first.etag), { syncedFile: shortVault, etag: next.etag });
      assert.deepEqual(await call('delete', config), { ok: true });
      assert.deepEqual(await call('delete', config), { ok: true });
      assert.deepEqual(await call('download', config), { syncedFile: null });
    });
    await compare({ noMove: true, noTempDelete: true, growBeforePut: true,
      files: [[canonical, JSON.stringify(longVault)], [temporary, JSON.stringify(longVault)]] },
    async call => {
      const upload = await call('upload', config, shortVault);
      assert.deepEqual(upload, { resourceId, etag: '"v2"' });
      assert.equal(fixture.requests.filter(entry => entry.path === canonical && entry.method === 'PUT').length, 2);
      assert(!fixture.requests.some(entry => entry.path === canonical && entry.method === 'DELETE'));
      assert.equal(fixture.files.size, 2);
      assert.deepEqual(await call('download', config), { syncedFile: shortVault, etag: upload.etag });
    });
    await compare({ noTemp: true, noRead: true, files: [[canonical, JSON.stringify(longVault)]] }, async call => {
      await assert.rejects(call('upload', config, shortVault), /could not read existing file length/);
      assert.equal(fixture.files.get(canonical).toString(), JSON.stringify(longVault));
      assert(!fixture.requests.some(entry => entry.path === canonical && entry.method === 'PUT'));
    });
    await compare({ noEtag: true, files: [[canonical, legacyVault]] }, async call => {
      const { syncedFile, etag } = await call('download', config, '"old"');
      assert.deepEqual(syncedFile, shortVault);
      assert.equal(etag, undefined);
    });
    await compare({ files: [[canonical, '{"truncated":']] }, async call => {
      await assert.rejects(call('download', config), /WebDAV download failed/);
    });
    await compare({ digest: true }, async call => {
      const digest = { endpoint, authType: 'digest', username: digestUsername, password: digestPassword };
      assert.deepEqual(await call('initialize', digest), { resourceId });
      assert.deepEqual(await call('upload', digest, shortVault), { resourceId, etag: '"v1"' });
      assert.deepEqual(await call('download', digest), { syncedFile: shortVault, etag: '"v1"' });
    });
    await compare({ token: 'fixture-webdav-token' }, async call => {
      const auth = { endpoint, authType: 'token', token: 'fixture-webdav-token' };
      assert.deepEqual(await call('initialize', auth), { resourceId });
      await assert.rejects(call('initialize', { ...auth, token: 'incorrect' }), /401 Unauthorized/);
    });
    await compare({}, async call => {
      const tls = { ...config, endpoint: tlsEndpoint };
      await assert.rejects(call('initialize', tls), /WebDAV initialize failed/);
      assert.deepEqual(await call('initialize', { ...tls, allowInsecure: true }), { resourceId });
      await assert.rejects(call('initialize', tls), /WebDAV initialize failed/);
    });
    await assert.rejects(native('initialize', null), { message: 'WebDAV initialize failed: Missing WebDAV config' });
    fixture.reset({ delayTempPut: true });
    const uploads = await evaluate(`Promise.all([${JSON.stringify(longVault)}, ${JSON.stringify(shortVault)}]
      .map(file => window.netcatty.cloudSyncWebdavUpload(${JSON.stringify(config)}, file)))`);
    assert.deepEqual(uploads.map(result => result.etag).sort(), ['"v1"', '"v2"']);
    assert.equal(fixture.files.size, 1);
    assert.deepEqual(
      JSON.parse(fixture.files.get(canonical).toString()),
      uploads[0].etag === '"v2"' ? longVault : shortVault,
    );
    console.log('WebDAV matched the original requests and vault bytes, including Digest and TLS, conditional GET, and non-truncating PUT recovery.');
  } finally {
    server.close();
    https.close();
  }
}
