// Started only by the Windows Rust test. Simulate a login transition in which
// capture lags behind the inventory, then a restart that removes the old VDD.
import { strict as assert } from 'node:assert';
import { once } from 'node:events';
import { createServer as httpServer } from 'node:http';
import { createServer as httpsServer } from 'node:https';
import { createInterface } from 'node:readline';

export async function unlockPeer({ host, identity, clientCert }, app) {
  const root = body => '<root status_code="200">' + body + '</root>';
  const physical = { device_id: 'main', display_name: 'DISPLAY1', index: 0, is_primary: true };
  const virtual = { device_id: 'vdd-a', display_name: 'DISPLAY2', index: 1, is_primary: false, friendly_name: 'Zako HDR' };
  let displays = [physical, virtual];
  let captures = 0;
  let current = app;
  const requests = [];
  const info = paired => root('<uniqueid>recovery-test</uniqueid><appversion>7.1.1.0</appversion>' +
    '<HttpsPort>' + secure.address().port + '</HttpsPort><PairStatus>' + Number(paired) + '</PairStatus>' +
    '<state>SUNSHINE_SERVER_' + (current ? 'BUSY' : 'FREE') + '</state><currentgame>' + current + '</currentgame>');
  const secure = httpsServer({ ...host, requestCert: true, rejectUnauthorized: false }, (req, res) => {
    if (!clientCert.equals(req.socket.getPeerCertificate().raw ?? Buffer.alloc(0))) return res.writeHead(403).end();
    const { pathname, searchParams: q } = new URL(req.url, 'https://127.0.0.1');
    if (pathname === '/serverinfo') return res.end(info(true));
    if (pathname === '/displays') return res.end(JSON.stringify({
      status_code: 200, count: displays.length, displays, vdd: { state: 'ready', capability_version: 1 },
    }));
    if (pathname === '/display-scale-options') {
      const output = q.get('target') === 'current'
        ? displays[++captures === 1 ? 0 : 1]
        : displays.find(d => d.device_id === q.get('device_id'));
      return res.end(JSON.stringify(output ?? {}));
    }
    requests.push([pathname, q.get('display_name'), q.get('mode'), q.get('useVdd'), q.get('customScreenMode')]);
    if (pathname === '/launch') displays = [physical, { ...virtual, device_id: 'vdd-b', display_name: 'DISPLAY3' }];
    return res.end(root('<sessionUrl0>rtsp://127.0.0.1:1</sessionUrl0>'));
  });
  const plain = httpServer((_req, res) => res.end(info(false)));
  try {
    for (const peer of [secure, plain]) {
      peer.listen(0, '127.0.0.1');
      await once(peer, 'listening');
    }
    process.stdout.write(JSON.stringify([plain.address().port, app, identity]) + '\n');
    for await (const message of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
      if (message === 'restart') {
        assert.equal(captures, 2);
        current = 0;
        displays = [physical];
      } else {
        assert.equal(message, 'other-app');
        current = app + 1;
      }
      process.stdout.write('ok\n');
    }
    assert.equal(captures, 3);
    assert.deepEqual(requests, [
      ['/resume', 'vdd-a', '0x0x0', '0', '0'],
      ['/launch', null, '3840x2160x60', '1', '4'],
    ]);
  } finally {
    for (const peer of [secure, plain]) {
      peer.closeAllConnections();
      peer.close();
    }
  }
}
