import { execFile } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createServer as createHttpServer } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import { createConnection } from 'node:net';
import { join } from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);

export async function selfSignedLoopbackCertificate(profile, name) {
  const key = join(profile, name + '-key.pem');
  const cert = join(profile, name + '-cert.pem');
  const config = join(profile, name + '-openssl.cnf');
  await writeFile(config, '[req]\ndistinguished_name = fixture_dn\n[fixture_dn]\n');
  await run('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=Netcatty ' + name + ' fixture', '-addext', 'subjectAltName=IP:127.0.0.1',
    '-config', config, '-keyout', key, '-out', cert]);
  return { key: await readFile(key), cert: await readFile(cert) };
}

export async function startProviderFixture(profile, name, hosts, native) {
  const folder = join(profile, name + '-fixture');
  await mkdir(folder);
  const ca = join(folder, 'ca.pem');
  const caKey = join(folder, 'ca.key');
  const key = join(folder, 'endpoint.key');
  const certificate = join(folder, 'endpoint.pem');
  const csr = join(folder, 'endpoint.csr');
  const san = join(folder, 'san.cnf');
  await run('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=Netcatty ' + name + ' fixture root', '-keyout', caKey, '-out', ca,
    '-addext', 'basicConstraints=critical,CA:TRUE']);
  await run('openssl', ['req', '-new', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=' + hosts[0], '-keyout', key, '-out', csr]);
  await writeFile(san, 'subjectAltName=' + hosts.map(host => 'DNS:' + host).join(',') + '\nextendedKeyUsage=serverAuth\n');
  await run('openssl', ['x509', '-req', '-in', csr, '-CA', ca, '-CAkey', caKey, '-CAcreateserial',
    '-out', certificate, '-days', '1', '-sha256', '-extfile', san]);
  const server = createHttpsServer({ key: await readFile(key), cert: await readFile(certificate) }, async (request, response) => {
    try {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      const resource = new URL(request.url, `https://${request.headers.host}`).href;
      const reply = await native.respond(resource, request.method, request.headers, Buffer.concat(chunks).toString('utf8'));
      response.writeHead(reply.status, reply.headers ?? { 'Content-Type': 'application/json' }).end(reply.body);
    } catch (error) {
      response.writeHead(500).end(JSON.stringify({ error: error.message }));
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');

  const connections = new Set();
  const proxy = createHttpServer((_request, response) => response.writeHead(405).end());
  proxy.on('connection', socket => {
    connections.add(socket);
    socket.on('close', () => connections.delete(socket));
  });
  const authorities = new Set(hosts.map(host => host + ':443'));
  proxy.on('connect', (request, socket, pending) => {
    if (!authorities.has(request.url)) {
      socket.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      return;
    }
    const endpoint = createConnection(server.address().port, '127.0.0.1');
    endpoint.once('connect', () => {
      socket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (pending.length) endpoint.write(pending);
      socket.pipe(endpoint).pipe(socket);
    });
    endpoint.on('error', () => socket.destroy());
    socket.on('error', () => endpoint.destroy());
    socket.on('close', () => endpoint.destroy());
  });
  proxy.listen(0, '127.0.0.1');
  await once(proxy, 'listening');
  const proxyUrl = `http://127.0.0.1:${proxy.address().port}`;
  return {
    env: { HTTPS_PROXY: proxyUrl, https_proxy: proxyUrl, NO_PROXY: '127.0.0.1,localhost', no_proxy: '127.0.0.1,localhost', SSL_CERT_FILE: ca },
    native,
    close() {
      for (const connection of connections) connection.destroy();
      proxy.close();
      server.close();
    },
  };
}
