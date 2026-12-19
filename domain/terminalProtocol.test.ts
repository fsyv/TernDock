import assert from 'node:assert/strict';
import test from 'node:test';

import {
  terminalLaunch,
  canServeAsSshJumpHost,
  resolveEffectiveTerminalProtocol,
} from './terminalProtocol.ts';

test('effective terminal protocol reflects enabled ET and Mosh transports', () => {
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'ssh' }), 'ssh');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'ssh', moshEnabled: true }), 'mosh');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'ssh', etEnabled: true }), 'et');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'ssh', hostname: 'localhost' }), 'local');
  assert.equal(
    resolveEffectiveTerminalProtocol({ protocol: 'ssh', hostname: 'localhost', moshEnabled: true }),
    'mosh',
  );
  assert.equal(
    resolveEffectiveTerminalProtocol({ protocol: 'ssh', hostname: 'localhost', etEnabled: true }),
    'et',
  );
  assert.equal(
    resolveEffectiveTerminalProtocol({ protocol: 'ssh', moshEnabled: true, etEnabled: true }),
    'mosh',
  );
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'serial', moshEnabled: true }), 'serial');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'mosh' }), 'mosh');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'et' }), 'et');
  assert.equal(
    resolveEffectiveTerminalProtocol({ protocol: 'et', moshEnabled: true }),
    'et',
  );
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'rdp' }), 'rdp');
  assert.equal(resolveEffectiveTerminalProtocol({ protocol: 'vnc' }), 'vnc');
});

test('canServeAsSshJumpHost rejects vnc and rdp hosts', () => {
  assert.equal(canServeAsSshJumpHost({ protocol: 'ssh' }), true);
  assert.equal(canServeAsSshJumpHost({ protocol: undefined }), true);
  assert.equal(canServeAsSshJumpHost({ protocol: 'vnc' }), false);
  assert.equal(canServeAsSshJumpHost({ protocol: 'rdp' }), false);
});

test('boot, prompt and reconnect select the same registered starter for the effective transport', () => {
  for (const [host, starter] of [
    [{}, 'startSSH'],
    [{ protocol: 'ssh', hostname: 'localhost' }, 'startLocal'],
    [{ protocol: 'ssh', moshEnabled: true, etEnabled: true }, 'startMosh'],
    [{ protocol: 'ssh', etEnabled: true }, 'startEt'],
    [{ protocol: 'telnet', hostname: 'localhost' }, 'startTelnet'],
    [{ protocol: 'serial', moshEnabled: true }, 'startSerial'],
    [{ protocol: 'plugin:org.example.terminal' }, 'startPluginConnection'],
  ] as const) {
    assert.equal(terminalLaunch(resolveEffectiveTerminalProtocol(host)).starter, starter);
  }
  for (const id of ['rdp', 'vnc', 'sunshine', 'plugin:invalid', 'plugin:', 'constructor'] as const) {
    assert.throws(() => terminalLaunch(id as Parameters<typeof terminalLaunch>[0]), /Unsupported terminal/);
  }
});
