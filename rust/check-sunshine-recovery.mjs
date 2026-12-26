// Windows loopback checks stop before RTSP. No real host profile or previously
// paired identity is loaded. The Rust recovery test also uses this TLS fixture.
import { strict as assert } from 'node:assert';
import { execFileSync, spawn } from 'node:child_process';
import { X509Certificate } from 'node:crypto';
import { once } from 'node:events';
import { mkdir, mkdtemp, rm } from 'node:fs/promises';
import { createServer as httpServer } from 'node:http';
import { createServer as httpsServer } from 'node:https';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { selfSignedLoopbackCertificate } from './check-provider-fixture.mjs';

const target = fileURLToPath(new URL('./sunshine-player/target/', import.meta.url));
const binary = resolve(process.env.TERNDOCK_STREAM_EXE || join(target, 'bundle', 'terndock-stream.exe'));
const deferred = 'DISPLAY_CONFIG_DEFERRED';
const mode = '1920x1080x60';
const app = 17;
const root = body => '<root status_code="200">' + body + '</root>';

function protectFixture(client, host) {
  const bytes = JSON.stringify({
    certificate: [...client.cert], private_key: [...client.key],
    server_id: 'recovery-test', server_certificate: [...new X509Certificate(host.cert).raw],
  });
  const command = [
    'Add-Type -AssemblyName System.Security',
    '$data = [Text.Encoding]::UTF8.GetBytes([Console]::In.ReadToEnd())',
    '$encrypted = [Security.Cryptography.ProtectedData]::Protect($data, $null, "CurrentUser")',
    '[Console]::Write([Convert]::ToBase64String($encrypted))',
  ].join('; ');
  const encoded = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', command],
    { input: bytes, windowsHide: true, timeout: 15_000 });
  return [...Buffer.from(encoded.toString(), 'base64')];
}

async function scenario({ profile, identity, host, clientCert }, {
  name, current = app, code = deferred, next = current, driver = true, auto = true, expected, stall = false,
  explicitVirtual = false, headless = false, lostReply = false, malformed = false, recoverable = true,
  handoff = false, vddAfter = 1, waitForDisplay = false, takeover = false,
}) {
  const requests = [];
  // During handoff the retired listener accepts serverinfo, then the new
  // listener responds to serverinfo but its display inventory still hangs.
  const hungReads = [...Array(4).fill('/serverinfo'), '/serverinfo', '/displays'];
  let prepared = false;
  const vdd = { index: 0, device_id: 'current-vdd', display_name: 'DISPLAY3', is_primary: true, friendly_name: 'Zako HDR' };
  const info = paired => {
    const id = takeover && requests.length >= 2 ? 99 : requests.length ? next : current;
    return root('<uniqueid>recovery-test</uniqueid><appversion>7.1.1.0</appversion>' +
      '<HttpsPort>' + secure.address().port + '</HttpsPort><PairStatus>' + Number(paired) + '</PairStatus>' +
      '<state>SUNSHINE_SERVER_' + (id ? 'BUSY' : 'FREE') + '</state><currentgame>' + id + '</currentgame>');
  };
  const secure = httpsServer({ ...host, requestCert: true, rejectUnauthorized: false }, (req, res) => {
    if (!clientCert.equals(req.socket.getPeerCertificate().raw ?? Buffer.alloc(0))) {
      res.writeHead(403).end();
      return;
    }
    const { pathname, searchParams: query } = new URL(req.url, 'https://127.0.0.1');
    if (handoff && prepared && pathname === hungReads[0]) {
      hungReads.shift();
      return;
    }
    if (pathname === '/serverinfo') return res.end(info(true));
    if (pathname === '/displays') {
      prepared = true;
      // First inventory was gathered while the physical desktop was still up.
      const displays = explicitVirtual ? (requests.length >= vddAfter ? [vdd] : []) : requests.length || headless ? [] : [
        { index: 0, device_id: 'monitor', display_name: 'DISPLAY1', is_primary: true },
      ];
      return res.end(JSON.stringify({ status_code: 200, count: displays.length, displays,
        vdd: { state: driver ? 'ready' : 'driver_missing' } }));
    }
    if (explicitVirtual && pathname === '/display-scale-options' && query.get('device_id') === vdd.device_id) {
      return res.end(JSON.stringify(vdd));
    }
    const request = [pathname, query.get('mode'), query.get('useVdd'), query.get('customScreenMode')];
    if (explicitVirtual) request.push(query.get('display_name'));
    requests.push(request);
    // The host accepted TLS, then its display service stopped responding.
    if (stall) return;
    if (lostReply) return res.destroy();
    if (malformed) return res.end(root('<sessionUrl0>not-a-session</sessionUrl0>'));
    const reason = requests.length > 1 ? deferred : code;
    const message = reason === 'NO_WORKING_ENCODER'
      ? 'could not find a working display capture path and video encoder' : 'fixture';
    return res.end('<root status_code="503" status_message="' + message + '">' +
      '<sunshine_error_code>' + reason + '</sunshine_error_code><sunshine_recoverable>' +
      Number(recoverable) + '</sunshine_recoverable></root>');
  });
  const plain = httpServer((_req, res) => res.end(info(false)));
  try {
    for (const peer of [secure, plain]) {
      peer.listen(0, '127.0.0.1');
      await once(peer, 'listening');
    }
    if (handoff) {
      process.stdout.write(JSON.stringify([plain.address().port, app, identity]) + '\n');
      const done = once(process.stdin, 'end');
      process.stdin.resume();
      await done;
      assert.deepEqual(hungReads, []);
      assert.deepEqual(requests, []);
      return;
    }
    // Match the installed launcher so Windows resolves the shipped DLLs beside the executable.
    const child = spawn(binary, [], { cwd: dirname(binary), windowsHide: true, timeout: stall ? 48_000 : 25_000,
      env: { ...process.env, LOCALAPPDATA: profile } });
    const closed = once(child, 'close');
    let output = '';
    child.stdout.on('data', data => { output += data; });
    child.stdin.write(JSON.stringify({
      type: 'start', address: '127.0.0.1:' + plain.address().port, appId: app, pairing: identity,
      config: { width: 1920, height: 1080, fps: 60, codec: 'h264', scaling: 'fit',
        gameMode: false, lockMouse: false, remoteKeys: false, gamepad: false, rumble: false,
        clipboard: false, audio: false, volume: 0, autoReconnect: auto, displayId: explicitVirtual ? '@vdd:secondary' : '' },
    }) + '\n');
    const [exit] = await closed;
    const events = output.trim().split('\n').filter(Boolean).map(line => JSON.parse(line));
    assert.equal(exit, 0, name + ' player exit ' + events.at(-1)?.message);
    assert.deepEqual(requests, expected, name);
    assert.equal(events.at(-1)?.type, 'error', name);
    if (stall) {
      assert.equal(events.filter(event => event.type === 'error').length, 1, name);
      assert.match(events.at(-1).message, /连接 Sunshine 超时/, name);
      assert.equal(events.filter(event => event.type === 'status' && event.message.includes('仍在等待')).length, 1, name);
    } else if (lostReply || malformed) {
      assert.equal(events.at(-1).startCode, 'START_UNCONFIRMED', name);
      assert.match(events.at(-1).message, /已停止自动重试/, name);
    } else if (code === 'DISPLAY_TOPOLOGY_FAILED' && (!recoverable || !auto)) {
      assert.match(events.at(-1).message, /503/);
    } else if (!recoverable || code === 'NO_WORKING_ENCODER') {
      assert.equal(events.at(-1).startCode, 'START_FAILED', name);
      if (code === 'NO_WORKING_ENCODER') assert.match(events.at(-1).message, /无法采集或编码/, name);
    } else if (takeover) {
      assert.match(events.at(-1).message, /其他应用/, name);
    } else if (waitForDisplay || (explicitVirtual && auto && next !== 99)) {
      assert.match(events.at(-1).message, /已尝试重连 3 次/, name);
    } else if (next !== 99) assert.equal(events.at(-1).startCode, deferred, name);
    assert(!events.some(event => ['ready', 'patch'].includes(event.type)), name);
    console.log('PASS', name, requests);
  } finally {
    for (const peer of [secure, plain]) {
      peer.closeAllConnections();
      peer.close();
    }
  }
}

await mkdir(target, { recursive: true });
const profile = await mkdtemp(join(target, 'recovery-fixture-'));
try {
  const host = await selfSignedLoopbackCertificate(profile, 'host');
  const client = await selfSignedLoopbackCertificate(profile, 'player');
  const fixture = { profile, host, identity: protectFixture(client, host), clientCert: new X509Certificate(client.cert).raw };
  if (process.argv[2] === '--unlock-fixture') {
    const { unlockPeer } = await import('./check-sunshine-unlock-peer.mjs');
    await unlockPeer(fixture, app);
  } else if (process.argv[2] === '--handoff-fixture') {
    await scenario(fixture, { handoff: true });
  } else {
    await checkPlayer(fixture);
  }
} finally {
  if (dirname(profile) === resolve(target)) await rm(profile, { recursive: true, force: true });
}

async function checkPlayer(fixture) {
  const launch = ['/launch', mode, null, null];
  const resume = ['/resume', mode, null, null];
  const create = ['/resume', mode, '1', '4', null];
  const reuse = ['/resume', '0x0x0', '0', '0', 'current-vdd'];
  const follow = ['/resume', '0x0x0', null, null];
  const waiting = Array(3).fill(follow);
  for (const test of [
    { name: 'known empty desktop requests a temporary display only once', headless: true, waitForDisplay: true,
      expected: [['/resume', mode, '1', '4'], follow, ...waiting] },
    { name: 'another app takes over during desktop recovery', headless: true, takeover: true,
      expected: [['/resume', mode, '1', '4'], follow] },
    { name: 'headless host with recovery disabled makes no VDD request', headless: true, auto: false, expected: [resume] },
    { name: 'headless host without the driver stays on default', headless: true, driver: false, waitForDisplay: true,
      expected: [resume, follow, ...waiting] },
    { name: 'explicit virtual start waits for capture and reuses the new output', explicitVirtual: true, expected: [create, reuse, reuse, reuse] },
    { name: 'topology rejection activates once then attaches by ID', explicitVirtual: true, vddAfter: 2,
      code: 'DISPLAY_TOPOLOGY_FAILED', expected: [create, ['/resume', mode, '1', '1', null], reuse, reuse, reuse] },
    { name: 'nonrecoverable topology failure never changes modes', explicitVirtual: true,
      code: 'DISPLAY_TOPOLOGY_FAILED', recoverable: false, expected: [create] },
    { name: 'disabled recovery never reconfigures the VDD', explicitVirtual: true,
      code: 'DISPLAY_TOPOLOGY_FAILED', auto: false, expected: [create] },
    { name: 'explicit virtual does not replace another app', explicitVirtual: true, next: 99, expected: [create] },
    { name: 'explicit virtual honors disabled recovery', explicitVirtual: true, auto: false, expected: [create] },
    { name: 'resume on a newly headless host', waitForDisplay: true, expected: [resume, ['/resume', mode, '1', '4'], ...waiting] },
    { name: 'resume without driver keeps host mode', driver: false, waitForDisplay: true, expected: [resume, follow, ...waiting] },
    { name: 'launch always has valid dimensions', current: 0, waitForDisplay: true, expected: [launch, ['/launch', mode, '1', '4'], launch, launch, launch] },
    { name: 'expired desktop rechecks idle state', next: 0, code: 'NO_APP_TO_RESUME', waitForDisplay: true, expected: [resume, launch, launch, launch, launch] },
    { name: 'other application takes over', next: 99, expected: [resume] },
    { name: 'automatic retry disabled', auto: false, expected: [resume] },
    { name: 'lost launch response does not issue a second launch', current: 0, lostReply: true, expected: [launch] },
    { name: 'lost virtual resume response does not request a second screen', explicitVirtual: true,
      lostReply: true, expected: [create] },
    { name: 'unusable session response stops after one request', malformed: true, expected: [resume] },
    { name: 'unrecognized encoder 503 does not replay resume', code: 'NO_WORKING_ENCODER', expected: [resume] },
    { name: 'nonrecoverable missing display stops before repair', code: 'NO_ACTIVE_DISPLAY',
      recoverable: false, expected: [resume] },
    { name: 'stalled resume stops without a second launch', stall: true, expected: [resume] },
  ]) {
    if (process.argv.includes('--display-handoff-only') && !test.waitForDisplay && !test.takeover
        && !test.lostReply && test.code !== 'NO_WORKING_ENCODER' && test.auto !== false) continue;
    await scenario(fixture, test);
  }
}
