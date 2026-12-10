import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer as httpServer } from 'node:http';
import { createServer as httpsServer } from 'node:https';
import { createConnection, createServer as tcpServer } from 'node:net';
import original from '../electron/bridges/httpNetworkProxyBridge.cjs';
import { selfSignedLoopbackCertificate } from './check-provider-fixture.mjs';

async function listen(server) {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return server.address().port;
}

function relay(socket, port, pending, ready) {
  const target = createConnection(port, '127.0.0.1');
  const close = () => socket.destroy();
  target.on('error', close);
  socket.once('close', () => target.destroy());
  socket.on('error', () => target.destroy());
  target.once('connect', () => {
    ready();
    if (pending.length) target.write(pending);
    socket.pipe(target).pipe(socket);
  });
}

function socksFixture(httpPort, httpsPort, routes) {
  return tcpServer(socket => {
    let buffer = Buffer.alloc(0);
    let greeted = false;
    const abort = () => socket.destroy();
    socket.on('error', abort);
    const ingest = bytes => {
      buffer = Buffer.concat([buffer, bytes]);
      if (!greeted) {
        if (buffer.length < 2 || buffer.length < 2 + buffer[1]) return;
        if (buffer[0] !== 5 || !buffer.subarray(2, 2 + buffer[1]).includes(0)) return abort();
        buffer = buffer.subarray(2 + buffer[1]);
        greeted = true;
        socket.write(Buffer.from([5, 0]));
      }
      if (buffer.length < 5) return;
      const type = buffer[3];
      if (buffer[0] !== 5 || buffer[1] !== 1 || ![1, 3].includes(type)) return abort();
      const length = type === 1 ? 8 : 5 + buffer[4];
      if (buffer.length < length + 2) return;
      const host = type === 1 ? [...buffer.subarray(4, 8)].join('.') : buffer.subarray(5, length).toString();
      const port = buffer.readUInt16BE(length);
      if (!['127.0.0.1', 'storage.example.test'].includes(host) || ![httpPort, httpsPort].includes(port)) return abort();
      routes.push({ host, port });
      socket.removeListener('data', ingest);
      relay(socket, port, buffer.subarray(length + 2), () => {
        socket.write(Buffer.from([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]));
      });
    };
    socket.on('data', ingest);
  });
}

export async function checkNetworkProxy(evaluate, profile, applyViaSettings) {
  const direct = [];
  const forwarded = [];
  const tunneled = [];
  const socksRoutes = [];
  const openSockets = new Set();
  const activeServers = [];
  const track = async server => {
    activeServers.push(server);
    server.on('connection', socket => {
      openSockets.add(socket);
      socket.on('close', () => openSockets.delete(socket));
    });
    return listen(server);
  };
  const apply = settings => evaluate('window.netcatty.setHttpNetworkProxy(' + JSON.stringify(settings) + ')');
  const get = () => evaluate('window.netcatty.getHttpNetworkProxy()');
  const originalSettings = (await get()).settings;
  try {
    for (const settings of [
      null, { mode: 'direct', url: 'http://ignored:81', bypass: 'other.example.test' },
      { mode: 'unknown', url: 'http://ignored:81' },
      { mode: 'custom', url: '', bypass: 'storage.example.test' },
      { mode: 'custom', url: '  http://fixture:password@127.0.0.1:3080 ', bypass: ' host.test ' },
      { mode: 'custom', url: ' fixture:password@127.0.0.1: ', bypass: ' ' },
    ]) {
      const baseline = await original.applyHttpNetworkProxy(settings, { env: {} });
      assert.deepEqual(await apply(settings), baseline);
      assert.deepEqual(await get(), { settings: baseline.settings });
    }

    const origin = (request, response) => {
      direct.push(request.method);
      request.resume();
      response.writeHead(404).end();
    };
    const plainPort = await track(httpServer(origin));
    const tlsPort = await track(httpsServer(await selfSignedLoopbackCertificate(profile, 'network-proxy'), origin));
    const forward = httpServer((request, response) => {
      if (!request.url.startsWith('http://127.0.0.1:' + plainPort + '/')) return response.writeHead(403).end();
      forwarded.push(request.method);
      request.resume();
      response.writeHead(404).end();
    });
    forward.on('connect', (request, socket, pending) => {
      if (request.url !== '127.0.0.1:' + tlsPort) return socket.destroy();
      tunneled.push(request.url);
      relay(socket, tlsPort, pending, () => socket.write('HTTP/1.1 200 Connection Established\r\n\r\n'));
    });
    const forwardPort = await track(forward);
    const socksPort = await track(socksFixture(plainPort, tlsPort, socksRoutes));
    const s3 = { region: 'us-east-1', bucket: 'fixture-bucket', accessKeyId: 'fixture-key', secretAccessKey: 'fixture-secret' };
    const verify = async (endpoint, allowInsecure = false) => {
      const dav = { endpoint, authType: 'basic', allowInsecure };
      assert.deepEqual(await evaluate(`window.netcatty.cloudSyncWebdavInitialize(${JSON.stringify(dav)})`),
        { resourceId: '/netcatty-vault.json' });
      assert.deepEqual(await evaluate(`window.netcatty.cloudSyncS3Initialize(${JSON.stringify({ ...s3, endpoint, allowInsecure })})`),
        { resourceId: 'netcatty-vault.json' });
    };
    const http = 'http://127.0.0.1:' + plainPort;
    const https = 'https://127.0.0.1:' + tlsPort;
    const custom = { mode: 'custom', url: 'http://127.0.0.1:' + forwardPort };
    await apply({ mode: 'direct' });
    await verify(http);
    assert.deepEqual(direct, ['PROPFIND', 'HEAD']);
    await (applyViaSettings ?? apply)({ ...custom, bypass: '<-loopback>' });
    await verify(http);
    assert.deepEqual(forwarded, ['PROPFIND', 'HEAD']);
    assert.equal(direct.length, 2);
    await verify(https, true);
    assert.equal(tunneled.length, 2);
    assert.deepEqual(direct.slice(-2), ['PROPFIND', 'HEAD']);
    await apply({ ...custom, bypass: '<-loopback>,127.0.0.0/8' });
    await verify(http);
    assert.equal(forwarded.length, 2);
    assert.equal(direct.length, 6);
    await apply({ ...custom, bypass: '<local>' });
    await verify(http);
    assert.equal(forwarded.length, 2);
    assert.equal(direct.length, 8);
    await apply({ mode: 'custom', url: 'socks5://127.0.0.1:' + socksPort, bypass: '<-loopback>' });
    await verify('http://storage.example.test:' + plainPort);
    await verify(https, true);
    assert.deepEqual(socksRoutes, [
      { host: 'storage.example.test', port: plainPort }, { host: 'storage.example.test', port: plainPort },
      { host: '127.0.0.1', port: tlsPort }, { host: '127.0.0.1', port: tlsPort },
    ]);
    assert.equal(direct.length, 12);
    await apply({ mode: 'direct' });
    await verify(http);
    assert.equal(socksRoutes.length, 4);
    assert.equal(direct.length, 14);
    console.log('The HTTP proxy settings matched the original. Native WebDAV and S3 switched live among direct, HTTP proxy, bypass rules and SOCKS5.');
  } finally {
    await apply(originalSettings);
    await original.applyHttpNetworkProxy(originalSettings, { env: {} });
    for (const socket of openSockets) socket.destroy();
    for (const server of activeServers) server.close();
  }
}
