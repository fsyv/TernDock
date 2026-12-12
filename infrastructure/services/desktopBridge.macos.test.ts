import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../../rust/app/src/bridge.js', import.meta.url), 'utf8');

function loadBridge(userAgent: string) {
  const calls: { cmd: string; args: Record<string, unknown> }[] = [];
  const listeners = new Map<string, { target: string; receive: (event: { payload?: unknown }) => void }>();
  const webview: Record<string, unknown> = {
    addEventListener() {},
    __TAURI__: {
      core: {
        invoke: async (cmd: string, args: Record<string, unknown>) => { calls.push({ cmd, args }); },
      },
      webviewWindow: { getCurrentWebviewWindow: () => ({ label: 'main' }) },
      event: {
        listen: async (name: string, receive: (event: { payload?: unknown }) => void, options: { target: { label: string } }) => {
          listeners.set(name, { target: options.target.label, receive });
          return () => listeners.delete(name);
        },
      },
    },
  };
  webview.top = webview;
  runInNewContext(source, {
    window: webview, navigator: { userAgent }, document: { addEventListener() {} },
    location: { protocol: 'tauri:', host: 'localhost' },
    TextEncoder, TextDecoder, crypto, setTimeout, clearTimeout, console,
  });
  return { api: webview.netcatty as NetcattyBridge, calls, listeners };
}

test('macOS WebKit can report readiness and inspect PTY sessions without Windows commands', async () => {
  const { api, calls } = loadBridge('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15');
  assert.equal(api.sunshineAvailable, false);
  assert.equal(api.updateSource, 'manual');
  for (const key of ['checkForUpdate', 'installUpdate', 'getAutoUpdate', 'externalMcpGetStatus',
    'externalMcpSetEnabled', 'aiMcpUpdateSessions', 'getWindowsPtyInfo', 'readLocalSessionDirectory']) {
    assert.equal(key in api, false, key);
  }
  api.rendererReady!();
  await Promise.resolve();
  await api.getSystemInfo!();
  await api.getSessionPwd!('pty-1');
  await api.ptyGetChildProcesses!('pty-1');
  await api.confirmCloseBusy!({ command: 'top' });
  assert.deepEqual(calls.map(call => call.cmd),
    ['window_action', 'get_system_info', 'session_pwd', 'pty_get_child_processes', 'confirm_close_busy']);
  assert.equal(calls[0].args.action, 'renderer-ready');
  assert.equal(calls[2].args.sessionId, 'pty-1');
  assert.equal(calls[3].args.sessionId, 'pty-1');
});

test('macOS Command-W is delivered to the owning window until unmounted', async () => {
  const { api, listeners } = loadBridge('Macintosh');
  let delivered = 0;
  const dispose = api.onWindowCommandCloseRequested!(() => delivered++);
  const listener = listeners.get('netcatty:window:command-close');
  assert.equal(listener?.target, 'main');
  listener.receive({});
  assert.equal(delivered, 1);
  dispose();
  listener.receive({});
  assert.equal(delivered, 1);
  await Promise.resolve();
  assert.equal(listeners.size, 0);
});

test('Windows keeps streaming, updates, MCP and ConPTY support', () => {
  const { api } = loadBridge('Mozilla/5.0 (Windows NT 10.0; Win64; x64)');
  assert.equal(api.sunshineAvailable, true);
  assert.equal(api.updateSource, 'native');
  for (const key of ['checkForUpdate', 'installUpdate', 'getAutoUpdate', 'externalMcpGetStatus',
    'externalMcpSetEnabled', 'aiMcpUpdateSessions', 'getWindowsPtyInfo', 'readLocalSessionDirectory',
    'getSystemInfo', 'getSessionPwd', 'ptyGetChildProcesses', 'confirmCloseBusy']) {
    assert.ok(key in api, key);
  }
});
