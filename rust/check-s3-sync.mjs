import assert from 'node:assert/strict';
import { createHash, createHmac, timingSafeEqual } from 'node:crypto';
import { once } from 'node:events';
import { createServer as createHttpServer } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import original from '../test-support/bridges/cloudSyncBridge.cjs';
import { selfSignedLoopbackCertificate } from './check-provider-fixture.mjs';

const bucket = 'netcatty-s3-fixture';
const region = 'us-east-1';
const accessKeyId = 'fixture-s3-access';
const secretAccessKey = 'fixture-s3-secret';
const sessionToken = 'fixture-token+/=';
const virtualEndpoint = 'http://s3-fixture.example.test/tenant/';
const virtualHost = bucket + '.s3-fixture.example.test';
const virtualKeyPath = '/tenant//netcatty-vault.json';
const prefix = '空 格/~!+/vault/./inner/../data//preserve %';
const key = prefix + '/netcatty-vault.json';
const plainKey = 'netcatty-vault.json';
const vault = { meta: { version: 1 }, payload: '实际保存的加密文件' };

const awsEncode = component => encodeURIComponent(component).replace(/[!'()*]/g, char => '%' + char.charCodeAt(0).toString(16).toUpperCase());
const pathFor = key => '/tenant/' + bucket + '/' + key.split('/').map(awsEncode).join('/');
const sha256 = value => createHash('sha256').update(value).digest('hex');
const hmac = (key, value) => createHmac('sha256', key).update(value).digest();

function verifySignature(request, body, token) {
  const headers = request.headers;
  const auth = headers.authorization?.match(/^AWS4-HMAC-SHA256 Credential=([^, ]+),\s*SignedHeaders=([^, ]+),\s*Signature=([a-f\d]{64})$/);
  if (!auth) return false;
  const [, credential, signed, signature] = auth;
  const timestamp = headers['x-amz-date'];
  const date = timestamp?.slice(0, 8);
  if (!date || credential !== `${accessKeyId}/${date}/${region}/s3/aws4_request`) return false;
  if (headers['x-amz-security-token'] !== token) return false;
  if (token && !signed.split(';').includes('x-amz-security-token')) return false;
  const hash = headers['x-amz-content-sha256'];
  // SDKs can send UNSIGNED-PAYLOAD when TLS authenticates the connection. On HTTP
  // this fixture requires the transmitted object's bytes to match the signed hash.
  if (hash !== sha256(body) && (hash !== 'UNSIGNED-PAYLOAD' || !request.socket.encrypted)) return false;
  const [path, query = ''] = request.url.split('?', 2);
  const queryString = [...new URLSearchParams(query)].map(pair => pair.map(awsEncode).join('=')).sort().join('&');
  const signedHeaders = signed.split(';').map(name => {
    const value = headers[name];
    const text = Array.isArray(value) ? value.join(',') : value ?? '';
    return name + ':' + text.trim().replace(/\s+/g, ' ') + '\n';
  }).join('');
  const canonical = [request.method, path, queryString, signedHeaders, signed, hash].join('\n');
  const stringToSign = ['AWS4-HMAC-SHA256', timestamp, credential.slice(accessKeyId.length + 1), sha256(canonical)].join('\n');
  const signingKey = ['s3', 'aws4_request'].reduce(hmac, hmac(hmac('AWS4' + secretAccessKey, date), region));
  return timingSafeEqual(hmac(signingKey, stringToSign), Buffer.from(signature, 'hex'));
}

function provider() {
  const requests = [];
  let objects = new Map();
  let mode = {};
  return {
    requests,
    get objects() { return objects; },
    reset(options = {}) {
      mode = { ...options };
      objects = new Map(options.objects);
      requests.length = 0;
    },
    async respond(request, response) {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      const body = Buffer.concat(chunks);
      const [path] = request.url.split('?');
      const { method, headers } = request;
      const error = (status, code, message) => response.writeHead(status, {
        'Content-Type': 'application/xml', 'x-amz-request-id': 'fixture-request-id',
      }).end(method === 'HEAD' ? undefined : `<Error><Code>${code}</Code><Message>${message}</Message></Error>`);
      if (!verifySignature(request, body, mode.sessionToken)) {
        return error(403, 'SignatureDoesNotMatch', 'fixture signature mismatch');
      }
      requests.push({ path, method, body: body.toString('utf8'), contentType: headers['content-type'] });
      const allowed = mode.virtual
        ? path === virtualKeyPath && headers.host === virtualHost
        : path === pathFor(key) || path === pathFor(plainKey);
      if (!allowed) {
        return error(400, 'InvalidArgument', 'fixture object key mismatch');
      }
      if (Object.keys(headers).some(name => name.startsWith('x-amz-checksum-') || name === 'x-amz-sdk-checksum-algorithm')) {
        return error(400, 'InvalidRequest', 'fixture does not implement optional checksum extensions');
      }
      if (mode.denied) return error(403, 'AccessDenied', 'fixture does not allow this operation');
      if (mode.retryOnce) {
        mode.retryOnce = false;
        return error(503, 'SlowDown', 'fixture asks the client to retry');
      }
      if (method === 'PUT') {
        if (headers['content-type'] !== 'application/json') return error(400, 'InvalidRequest', 'fixture wanted JSON');
        objects.set(path, body.toString('utf8'));
        return response.writeHead(200, { ETag: '"fixture-etag"' }).end();
      }
      const value = objects.get(path);
      if (value === undefined) return error(404, 'NoSuchKey', 'fixture object is missing');
      if (method === 'HEAD' || method === 'GET') {
        response.writeHead(200, {
          'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(value),
          'x-amz-checksum-crc32': 'AAAAAA==',
        });
        return response.end(method === 'HEAD' ? undefined : value);
      }
      if (method === 'DELETE') {
        objects.delete(path);
        return response.writeHead(204).end();
      }
      return error(405, 'MethodNotAllowed', 'unexpected method');
    },
  };
}

function serve(fixture) {
  return (request, response) => fixture.respond(request, response).catch(error => {
    response.writeHead(500).end(error.message);
  });
}

async function listen(server, scheme) {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return scheme + '://127.0.0.1:' + server.address().port + '/tenant/';
}

const methods = {
  initialize: 'cloudSyncS3Initialize',
  upload: 'cloudSyncS3Upload',
  download: 'cloudSyncS3Download',
  delete: 'cloudSyncS3Delete',
};

export async function startS3UiFixture() {
  const fixture = provider();
  const server = createHttpServer(serve(fixture));
  const endpoint = await listen(server, 'http');
  return {
    config: { endpoint, region, bucket, accessKeyId, secretAccessKey },
    get storedFile() {
      const body = fixture.objects.get(pathFor(plainKey));
      return body && JSON.parse(body);
    },
    close: () => server.close(),
  };
}

export async function startS3ProxyFixture() {
  const fixture = provider();
  const handler = serve(fixture);
  const proxy = createHttpServer((request, response) => {
    const origin = 'http://' + virtualHost;
    if (!request.url.startsWith(origin + '/') || request.headers.host !== virtualHost) {
      return response.writeHead(403).end();
    }
    request.url = request.url.slice(origin.length);
    handler(request, response);
  });
  proxy.listen(0, '127.0.0.1');
  await once(proxy, 'listening');
  const address = '127.0.0.1:' + proxy.address().port;
  return {
    env: {
      HTTP_PROXY: 'http://' + address, http_proxy: 'http://' + address,
      NO_PROXY: '127.0.0.1,localhost', no_proxy: '127.0.0.1,localhost',
    },
    close: () => proxy.close(),
    async verify(evaluate) {
      const handlers = new Map();
      original.registerHandlers({ handle: (event, handler) => handlers.set(event, handler) }, {
        session: { defaultSession: { resolveProxy: async () => 'PROXY ' + address } },
      });
      const config = { endpoint: virtualEndpoint, region, bucket, accessKeyId, secretAccessKey, forcePathStyle: false };
      fixture.reset({ virtual: true });
      const baseline = await handlers.get('netcatty:cloudSync:s3:upload')(null, { config, syncedFile: vault });
      const requests = [...fixture.requests];
      assert.equal(requests.length, 1);
      fixture.reset({ virtual: true });
      const result = await evaluate(`window.netcatty.cloudSyncS3Upload(${JSON.stringify(config)}, ${JSON.stringify(vault)})`);
      assert.deepEqual(result, baseline);
      assert.deepEqual(fixture.requests, requests);
      assert.equal(fixture.objects.get(virtualKeyPath), JSON.stringify(vault));
      console.log('S3 virtual-host addressing and SigV4 matched the original through a local HTTP proxy.');
    },
  };
}

export async function checkS3(evaluate, profile) {
  const fixture = provider();
  const httpsServer = createHttpsServer(await selfSignedLoopbackCertificate(profile, 's3'), serve(fixture));
  const tlsEndpoint = await listen(httpsServer, 'https');
  const server = createHttpServer(serve(fixture));
  const endpoint = await listen(server, 'http');
  const config = { endpoint, region, bucket, accessKeyId, secretAccessKey };
  const handlers = new Map();
  original.registerHandlers({ handle: (event, handler) => handlers.set(event, handler) });
  const reference = (action, config, syncedFile) => handlers.get('netcatty:cloudSync:s3:' + action)(null, { config, syncedFile });
  const native = async (action, config, syncedFile) => {
    const result = await evaluate(`window.netcatty.${methods[action]}(...${JSON.stringify([config, syncedFile])})
      .then(value => ({ value }), error => ({ error: error.message }))`);
    if (result.error) throw new Error(result.error);
    return result.value;
  };
  const compare = async (initial, sequence) => {
    fixture.reset(initial);
    await sequence(reference);
    const requests = [...fixture.requests];
    const objects = [...fixture.objects];
    fixture.reset(initial);
    await sequence(native);
    assert.deepEqual(fixture.requests, requests);
    assert.deepEqual([...fixture.objects], objects);
  };
  try {
    await compare({ sessionToken }, async call => {
      const cfg = { ...config, prefix: ' /' + prefix + '// ', sessionToken };
      assert.deepEqual(await call('initialize', cfg), { resourceId: key });
      assert.deepEqual(await call('download', cfg), { syncedFile: null });
      assert.deepEqual(await call('upload', cfg, vault), { resourceId: key });
      assert.equal(fixture.objects.get(pathFor(key)), JSON.stringify(vault));
      assert.deepEqual(await call('initialize', cfg), { resourceId: key });
      assert.deepEqual(await call('download', cfg), { syncedFile: vault });
      assert.deepEqual(await call('delete', cfg), { ok: true });
      assert.deepEqual(await call('delete', cfg), { ok: true });
      assert.deepEqual(await call('download', cfg), { syncedFile: null });
    });
    await compare({ retryOnce: true }, async call => {
      assert.deepEqual(await call('upload', { ...config, forcePathStyle: false }, vault), { resourceId: plainKey });
      assert.equal(fixture.requests.filter(request => request.method === 'PUT').length, 2);
    });
    await compare({}, async call => {
      const cfg = { ...config, endpoint: endpoint.slice(0, -1) };
      assert.deepEqual(await call('upload', cfg, vault), { resourceId: plainKey });
      assert.deepEqual(await call('download', cfg), { syncedFile: vault });
    });
    await compare({ denied: true }, async call => {
      await assert.rejects(call('initialize', config), { message: 'S3 access denied' });
      await assert.rejects(call('download', config), { message: 'S3 download failed: fixture does not allow this operation' });
      await assert.rejects(call('delete', config), { message: 'S3 delete failed: fixture does not allow this operation' });
    });
    await compare({ objects: [[pathFor(plainKey), '']] }, async call => {
      assert.deepEqual(await call('download', config), { syncedFile: null });
      fixture.objects.set(pathFor(plainKey), '{"invalid":');
      await assert.rejects(call('download', config), /S3 download failed/);
    });
    await compare({}, async call => {
      const tls = { ...config, endpoint: tlsEndpoint };
      await assert.rejects(call('initialize', tls), /S3 initialize failed/);
      assert.deepEqual(await call('upload', { ...tls, allowInsecure: true }, vault), { resourceId: plainKey });
      assert.deepEqual(await call('download', { ...tls, allowInsecure: true }), { syncedFile: vault });
      await assert.rejects(call('initialize', tls), /S3 initialize failed/);
    });
    await assert.rejects(native('initialize', null), { message: 'Missing S3 config' });
    console.log('S3 matched the original operations and object bytes over HTTP and HTTPS with independently verified SigV4 signatures.');
  } finally {
    server.close();
    httpsServer.close();
  }
}
