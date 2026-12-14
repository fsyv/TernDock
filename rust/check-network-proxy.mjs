import assert from 'node:assert/strict';
import { once } from 'node:events';
import { createServer as httpServer } from 'node:http';
import { createServer as httpsServer } from 'node:https';
import { createConnection, createServer as tcpServer } from 'node:net';
import original from '../test-support/bridges/httpNetworkProxyBridge.cjs';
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

export async function startPacFixture() {
  const hostname = 'pac-storage.example.test';
  const socksHost = '192.0.2.12';
  let proxy;
  let fetches = 0;
  const server = httpServer((request, response) => {
    if (request.url !== '/proxy.pac' || !proxy) return response.writeHead(404).end();
    fetches += 1;
    response.writeHead(200, { 'Content-Type': 'application/x-ns-proxy-autoconfig' });
    response.end(`function FindProxyForURL(url, host) {
      if (host === "${hostname}" && (url.indexOf("/backup-two") !== -1 || url.indexOf("?lane=2") !== -1))
        return "PROXY 127.0.0.1:${proxy.secondPort}";
      if (host === "${hostname}") return "PROXY 127.0.0.1:${proxy.httpPort}; DIRECT";
      if (host === "${socksHost}") return "SOCKS 127.0.0.1:${proxy.socksPort}";
      return "DIRECT";
    }`);
  });
  const port = await listen(server);
  return {
    hostname,
    socksHost,
    url: `http://127.0.0.1:${port}/proxy.pac`,
    pointAt(ports) { proxy = ports; },
    get fetches() { return fetches; },
    close() { server.close(); server.closeAllConnections(); },
  };
}

export async function checkNetworkProxy(evaluate, profile, applyViaSettings, pac) {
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
      assert.deepEqual(await apply(settings), { success: baseline.success, settings: baseline.settings });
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
      if (!['127.0.0.1', pac?.hostname].some(host => request.url.startsWith(`http://${host}:${plainPort}/`))) {
        return response.writeHead(403).end();
      }
      forwarded.push(request.method);
      request.resume();
      if (pac && request.url === `http://${pac.hostname}:${plainPort}/models/start`) {
        return response.writeHead(302, { Location: '/models/result?lane=2' }).end();
      }
      response.writeHead(404).end();
    });
    forward.on('connect', (request, socket, pending) => {
      if (!['127.0.0.1', pac?.hostname].some(host => request.url === host + ':' + tlsPort)) return socket.destroy();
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
    if (pac) {
      const secondRequests = [];
      const secondPort = await track(httpServer((request, response) => {
        const base = `http://${pac.hostname}:${plainPort}`;
        if (!request.url.startsWith(base + '/')) return response.writeHead(403).end();
        const resource = request.url.slice(base.length);
        secondRequests.push({ method: request.method, resource });
        request.resume();
        if (resource === '/models/result?lane=2') return response.writeHead(200).end('second proxy');
        response.writeHead(404).end();
      }));
      const socks4Requests = [];
      const socks4Port = await track(tcpServer(socket => {
        let buffer = Buffer.alloc(0);
        const receive = data => {
          buffer = Buffer.concat([buffer, data]);
          if (buffer.length < 9) return;
          const port = buffer.readUInt16BE(2);
          const host = buffer.subarray(4, 8).join('.');
          if (buffer[0] !== 4 || buffer[1] !== 1 || buffer[8] !== 0 ||
            host !== pac.socksHost || ![plainPort, tlsPort].includes(port)) return socket.destroy();
          socks4Requests.push(port);
          socket.removeListener('data', receive);
          relay(socket, port, buffer.subarray(9), () => socket.write(Buffer.from([0, 90, 0, 0, 0, 0, 0, 0])));
        };
        socket.on('data', receive);
      }));
      pac.pointAt({ httpPort: forwardPort, secondPort, socksPort: socks4Port });
      await apply({ mode: 'system' });
      await verify('http://' + pac.hostname + ':' + plainPort);
      await verify('https://' + pac.hostname + ':' + tlsPort, true);
      assert(pac.fetches > 0, 'WinHTTP fetched the local PAC script');
      assert.deepEqual(forwarded.slice(2), ['PROPFIND', 'HEAD']);
      assert.deepEqual(tunneled.slice(2), Array(2).fill(pac.hostname + ':' + tlsPort));
      await verify('http://' + pac.socksHost + ':' + plainPort);
      await verify('https://' + pac.socksHost + ':' + tlsPort, true);
      assert.deepEqual(socks4Requests, [plainPort, plainPort, tlsPort, tlsPort]);
      const proxyRequests = forwarded.length + tunneled.length;
      await verify(http);
      assert.equal(forwarded.length + tunneled.length, proxyRequests);
      assert.deepEqual(direct.slice(-2), ['PROPFIND', 'HEAD']);
      console.log('The Windows system proxy evaluated a local PAC script for WebDAV and S3 HTTP, HTTPS CONNECT and SOCKS4 requests, and bypassed loopback.');
      const endpoint = 'http://' + pac.hostname + ':' + plainPort;
      await verify(endpoint + '/backup-one');
      await verify(endpoint + '/backup-two');
      assert.deepEqual(secondRequests, [
        { method: 'PROPFIND', resource: '/backup-two/netcatty-vault.json' },
        { method: 'HEAD', resource: '/backup-two/fixture-bucket/netcatty-vault.json' },
      ]);
      assert.deepEqual(await evaluate(`window.netcatty.aiAllowlistAddHost(${JSON.stringify(endpoint)})`), { ok: true });
      assert.deepEqual(await evaluate(`window.netcatty.aiFetch(${JSON.stringify(endpoint + '/models/start')},
        'GET', {}, null, null, false, true)`), { ok: true, status: 200, data: 'second proxy' });
      assert.deepEqual(secondRequests.at(-1), { method: 'GET', resource: '/models/result?lane=2' });
      console.log('The same HTTP host used different PAC routes for the WebDAV and S3 endpoint paths and for an AI request redirect.');
    }
  } finally {
    await apply(originalSettings);
    await original.applyHttpNetworkProxy(originalSettings, { env: {} });
    for (const socket of openSockets) socket.destroy();
    for (const server of activeServers) server.close();
  }
}
