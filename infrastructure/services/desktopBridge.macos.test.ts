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
        listen: async (name: string, receive: (event: { payload?: unknown }) => void, options?: { target: { label: string } }) => {
          listeners.set(name, { target: options?.target.label ?? "*", receive });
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

test('only the Mac desktop bridge delegates short input delays to the native clock', async () => {
  const { api, calls } = loadBridge('Macintosh');
  await api.remoteDesktop!.delayInput!(5);
  assert.equal(calls.at(-1)?.cmd, 'remote_input_delay');
  assert.equal(calls.at(-1)?.args.ms, 5);
  assert.equal(loadBridge('Windows NT 10.0').api.remoteDesktop?.delayInput, undefined);
});

test('plugin changes keep one global listener across a restart and only notify current subscribers', async () => {
  const { api, listeners } = loadBridge('Windows NT 10.0');
  const event = 'netcatty:plugins:contributions-changed';
  const seen: string[] = [];
  const subscribe = api.onPluginContributionsChanged!;
  const off = subscribe(() => seen.push('stale'));
  const listener = listeners.get(event)!;
  assert.equal(listener.target, '*');
  off();
  await Promise.resolve();
  const stop = subscribe(change => seen.push(change.reason));
  assert.equal(listeners.get(event), listener);
  listener.receive({ payload: { reason: 'restarted' } });
  stop();
  listener.receive({ payload: { reason: 'disabled' } });
  assert.deepEqual(seen, ['restarted']);
});

test('desktop events keep a single native handler but drop closed pane callbacks', async () => {
  const { api, listeners } = loadBridge('Windows NT 10.0');
  const seen: string[] = [];
  const first = api.remoteDesktop!.onStatus(() => seen.push('first'));
  const event = 'netcatty:remote-desktop:status';
  const listener = listeners.get(event);
  assert.ok(listener);
  const second = api.remoteDesktop!.onStatus(() => seen.push('second'));
  assert.equal(listeners.get(event), listener);
  assert.equal(listener.target, 'main');
  listener.receive({ payload: { sessionId: 'one', status: 'connected' } });
  first();
  await Promise.resolve();
  listener.receive({ payload: { sessionId: 'two', status: 'connected' } });
  second();
  await Promise.resolve();
  listener.receive({ payload: { sessionId: 'two', status: 'closed' } });
  const third = api.remoteDesktop!.onStatus(() => seen.push('third'));
  assert.equal(listeners.get(event), listener);
  listener.receive({ payload: { sessionId: 'three', status: 'connected' } });
  third();
  assert.deepEqual(seen, ['first', 'second', 'second', 'third']);
});

test('macOS WebKit can report readiness and inspect PTY sessions without Windows commands', async () => {
  const { api, calls } = loadBridge('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15');
  assert.equal(api.sunshineAvailable, true);
  assert.equal(api.sunshineWebInput, true);
  assert.equal(api.updateSource, 'manual');
  for (const key of ['checkForUpdate', 'installUpdate', 'getAutoUpdate', 'getWindowsPtyInfo', 'readLocalSessionDirectory']) {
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

test('macOS WebKit routes MCP activation, scoped sessions, client setup and revocation to Rust', async () => {
  const { api, calls } = loadBridge('Macintosh');
  const chat = '__external_mcp__';
  const sessions = [{ sessionId: 'tab-1', hostname: 'localhost', label: 'test', protocol: 'vnc', connected: true }];
  await api.externalMcpGetStatus!();
  await api.externalMcpSetConfig!({ mode: 'temporary' });
  await api.externalMcpSetEnabled!(true);
  await api.aiMcpUpdateSessions!(sessions, chat);
  await api.externalMcpSetConfig!({ mode: 'persistent' });
  await api.aiMcpMergeSessions!(sessions, chat);
  await api.externalMcpCodexGetStatus!();
  await api.aiMcpUpdateSessions!(sessions, 'private-chat');
  await api.externalMcpSetEnabled!(false);
  assert.deepEqual(calls.map(({ cmd, args }) => [cmd, args.operation]), [
    ['external_mcp', 'status'], ['external_mcp', 'configure'], ['external_mcp', 'enabled'],
    ['external_mcp', 'sessions'], ['external_mcp', 'configure'], ['external_mcp', 'mergeSessions'],
    ['external_mcp', 'clientSetup'], ['update_ai_scope', undefined], ['external_mcp', 'enabled'],
  ]);
  assert.deepEqual(JSON.parse(JSON.stringify(calls[3].args.input)), { sessions, chatSessionId: chat });
  assert.deepEqual(JSON.parse(JSON.stringify(calls[6].args.input)), { action: 'status', client: 'codex' });
  assert.deepEqual(JSON.parse(JSON.stringify(calls[8].args.input)), { enabled: false });
});

test('macOS exposes the desktop viewer lifecycle without activating the Windows plugin host', async () => {
  const { api, calls, listeners } = loadBridge('Macintosh');
  for (const key of ['pluginHostReady', 'restartPlugin', 'nativeHost', 'getPluginThemes',
    'installGitHubPlugin', 'executePluginCommand', 'getPluginScopeCatalog']) {
    assert.equal(key in api, false, key);
  }
  // Settings checks for both getters before it shows the extensions tab.
  assert.equal(typeof api.getPluginContributions, 'function');
  assert.equal(typeof api.selectFile, 'function');
  await api.getPluginRuntimeStatus!();
  await api.listPlugins!();
  await api.installPluginPackage!('/test/viewer.ncpkg', { enable: false });
  await api.nativeDesktop!('example.viewer', 'enable', { archiveSha256: 'reviewed' });
  await api.nativeDesktop!('example.viewer', 'probe');
  // Old webviews cannot use the package manager as a second session launcher.
  for (const action of ['connect', 'installer', 'stop']) {
    await assert.rejects(api.nativeDesktop!('example.viewer', action as never), /Unsupported desktop extension action/);
  }
  await api.setPluginEnabled!('example.viewer', false);
  await api.uninstallPlugin!('example.viewer', true);
  assert.ok(calls.every(c => c.cmd === 'plugins_request'));
  assert.deepEqual(calls.map(c => c.args.op), ['status', 'list', 'install', 'native', 'native', 'enabled', 'uninstall']);
  assert.deepEqual({ ...calls[2].args.request as object }, { archivePath: '/test/viewer.ncpkg', enable: false });
  assert.deepEqual({ ...calls[3].args.request as object }, { pluginId: 'example.viewer', action: 'enable', archiveSha256: 'reviewed' });
  assert.deepEqual({ ...calls[4].args.request as object }, { pluginId: 'example.viewer', action: 'probe' });
  assert.deepEqual({ ...calls[6].args.request as object }, { pluginId: 'example.viewer', clearNative: true });
  const reviewed = { archiveSha256: 'verified-package', manifest: { id: 'example.viewer' } } as NetcattyPluginReview;
  await api.previewLocalPlugin!('/test/viewer.ncpkg');
  await api.installPluginPackage!('/test/viewer.ncpkg', { enable: false, reviewed });
  assert.equal(calls[7].args.op, 'previewLocal');
  assert.deepEqual({ ...calls[8].args.request as object }, { archivePath: '/test/viewer.ncpkg', enable: false, reviewed });
  let changed = false;
  const unsubscribe = api.onPluginContributionsChanged!(() => { changed = true; });
  listeners.get('netcatty:plugins:contributions-changed')!.receive({ payload: { reason: 'installed' } });
  assert.ok(changed);
  unsubscribe();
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

test('native notifications are requested only on demand on macOS and Windows', async () => {
  for (const system of ['Macintosh', 'Windows NT 10.0']) {
    const { api, calls } = loadBridge(system);
    assert.equal(calls.length, 0);
    const payload = { title: 'TernDock', body: 'Review', whenUnfocused: true, dedupeKey: 'approval' };
    await api.showSystemNotification!(payload);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].cmd, 'show_notification');
    assert.equal(calls[0].args.payload, payload);
  }
});

test('macOS theme selection forwards the system preference without forcing light mode', async () => {
  const { api, calls } = loadBridge('Macintosh');
  for (const theme of ['dark', 'light', 'system'] as const) await api.setTheme!(theme);
  assert.deepEqual(calls.map(({ cmd, args }) => [cmd, args.theme]), [
    ['set_window_theme', 'dark'], ['set_window_theme', 'light'], ['set_window_theme', 'system'],
  ]);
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
