import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { createServer as createHttpServer } from "node:http";
import { tmpdir } from "node:os";
import { resolve, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { checkOAuthCallback } from './check-oauth-callback.mjs';
import { checkGoogleDrive, startGoogleDriveFixture } from './check-google-drive.mjs';
import { checkOneDrive, startOneDriveFixture } from './check-onedrive.mjs';
import { checkGitHub, startGitHubFixture } from './check-github-sync.mjs';
import { checkWebDav, startWebDavUiFixture } from './check-webdav.mjs';
import { checkS3, startS3ProxyFixture, startS3UiFixture } from './check-s3-sync.mjs';
import { checkNetworkProxy } from './check-network-proxy.mjs';
import { checkAiProvider } from './check-ai-provider.mjs';
import { checkMosh } from './check-mosh.mjs';
import { checkEt } from './check-et.mjs';
import { checkZmodem } from './check-zmodem.mjs';
import { checkPtyZmodem } from './check-posix-zmodem.mjs';
import { checkZmodemOverwrite } from './check-zmodem-overwrite.mjs';
import { checkHostBrowserBookmarks, seedHostBrowserBookmarks } from './check-host-browser-bookmarks.mjs';
import { checkHostBrowserPanel, seedHostBrowserDownloads } from './check-host-browser-panel.mjs';
import { checkHostBrowserSsh } from './check-host-browser-ssh.mjs';
import { checkHostBrowserDownloads, seedHostBrowserDownloadFolder } from './check-host-browser-downloads.mjs';

const providers = [
  { option: 'google-drive', id: 'google', name: 'Google Drive', clientId: 'fixture-desktop-client',
    start: startGoogleDriveFixture, check: checkGoogleDrive },
  { option: 'onedrive', id: 'onedrive', name: 'Microsoft OneDrive', clientId: 'fixture-onedrive-client',
    start: startOneDriveFixture, check: checkOneDrive },
  { option: 'github', start: startGitHubFixture, check: checkGitHub },
];
const selectedProviders = providers.filter(({ option, clientId }) => process.argv.includes('--' + option)
  || (clientId && process.argv.includes('--' + option + '-ui')));
assert(selectedProviders.length < 2, 'Run each provider fixture in an isolated process');
const provider = selectedProviders[0];
const providerUi = provider?.clientId && process.argv.includes('--' + provider.option + '-ui');
const webDavUi = process.argv.includes('--webdav-ui');
const s3Ui = process.argv.includes('--s3-ui');
const hiddenStart = process.argv.includes('--hidden-start');
assert([providerUi, webDavUi, s3Ui].filter(Boolean).length <= 1, 'Run settings fixtures in isolated processes');

async function availablePort() {
  const server = createServer().listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

const binary = process.env.NETCATTY_TEST_EXECUTABLE
  ? resolve(process.env.NETCATTY_TEST_EXECUTABLE)
  : fileURLToPath(new URL("./app/target/debug/netcatty-desktop", import.meta.url));
const profile = await mkdtemp(join(tmpdir(), "netcatty-webkit-browser-"));
const browserBookmarks = process.argv.includes("--browser-bookmarks");
const browserPanel = process.argv.includes("--host-browser-panel");
const browserSsh = process.argv.includes("--host-browser-ssh");
const browserDownloadFolder = process.argv.includes("--host-browser-downloads") ? await seedHostBrowserDownloadFolder(profile) : null;
if (browserBookmarks) seedHostBrowserBookmarks(profile);
if (browserPanel) await seedHostBrowserDownloads(profile);
const bin = join(profile, "bin");
const calls = join(profile, "open.log");
const oauthLaunch = join(profile, 'oauth-launch.log');
await mkdir(bin);
const launcher = `#!/bin/sh
case "$1" in
  */system-launcher) printf '%s\\n' "$1" >> "$NETCATTY_OPEN_TEST_LOG"; exit 0;;
  https://accounts.google.com/*|https://login.microsoftonline.com/*) printf '%s\\n' "$1" >> "$NETCATTY_OAUTH_TEST_LOG"; exit 0;;
esac
exit 1
`;
for (const opener of ['xdg-open', 'gio', 'gnome-open', 'kde-open6', 'kde-open5', 'kde-open', 'wslview']) {
  await writeFile(join(bin, opener), launcher, {mode:0o700});
}
let report;
let popupCookie;
const server = createHttpServer((request, response) => {
  if (request.url === '/redirect') {
    response.writeHead(302, { Location: '/landing' }).end();
    return;
  }
  if (request.url.startsWith('/reported')) {
    report = request.url;
    response.writeHead(204).end();
    return;
  }
  response.setHeader('Content-Type', 'text/html; charset=utf-8');
  if (request.url === '/landing') {
    response.setHeader('Set-Cookie', 'browser-fixture=present; Path=/; SameSite=Lax');
    response.end(`<title>Netcatty browser fixture</title>
      <a id="popup" href="/popup" target="_blank" style="position:absolute;inset:0;display:block">Open a second page</a>
      <script>(async () => {
        let denied;
        try { await window.__TAURI_INTERNALS__.invoke('window_state', {kind: 'maximized'}); denied = false; }
        catch { denied = true; }
        await fetch('/reported?bridge=' + typeof window.netcatty + '&denied=' + denied + '&path=' + location.pathname);
      })();</script>`);
  } else {
    popupCookie = request.headers.cookie;
    response.end('<title>Netcatty browser popup</title><p id="second">Second page</p>');
  }
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const origin = `http://127.0.0.1:${server.address().port}`;
const port = await availablePort();
const nativePort = await availablePort();
const providerFixture = await provider?.start(profile);
const storeFixture = webDavUi ? await startWebDavUiFixture() : s3Ui ? await startS3UiFixture() : null;
const s3ProxyFixture = process.argv.includes('--s3-proxy') ? await startS3ProxyFixture() : null;
const driver = spawn("tauri-driver", ["--port", String(port), "--native-port", String(nativePort), "--native-host", "127.0.0.1"], {
  env: { ...process.env, ...providerFixture?.env, ...s3ProxyFixture?.env, HOME: profile, PATH: bin + ":" + process.env.PATH, NETCATTY_OPEN_TEST_LOG: calls, NETCATTY_OAUTH_TEST_LOG: oauthLaunch, XDG_DATA_HOME: profile, XDG_CONFIG_HOME: profile, XDG_CACHE_HOME: profile,
    ...(browserSsh ? { TMPDIR: profile } : {}) },
  stdio: ["ignore", "inherit", "inherit"],
});
const exited = once(driver, "exit");
const command = async (route, method = "GET", data) => {
  const response = await fetch(`http://127.0.0.1:${port}${route}`, {
    method,
    headers: { "Content-Type": "application/json" },
    body: data === undefined ? undefined : JSON.stringify(data),
    signal: AbortSignal.timeout(28000),
  });
  const body = await response.json();
  if (!response.ok) throw new Error(body.value?.message || JSON.stringify(body));
  return body.value;
};
let session;
try {
  for (let attempt = 0; ; attempt++) {
    try { await command("/status"); break; }
    catch (error) {
      if (attempt >= 30 || driver.exitCode !== null) throw error;
      await delay(150);
    }
  }
  const opened = await command("/session", "POST", {
    capabilities: { alwaysMatch: { "tauri:options": { application: binary, args: hiddenStart ? ["--hidden"] : [] } } },
  });
  session = "/session/" + opened.sessionId;
  await command(session + "/timeouts", "POST", { script: 26000 });
  const evaluate = async (expression) => {
    const result = await command(session + "/execute/async", "POST", {
      script: `const finish = arguments[arguments.length - 1];
        Promise.resolve().then(() => (${expression})).then(value => finish({ value }),
          error => finish({ error: String(error), detail: error?.message }));`,
      args: [],
    });
    if (result.error) throw new Error(result.detail || result.error);
    return result.value;
  };
  for (let attempt = 0; ; attempt++) {
    if (await evaluate("Boolean(window.netcatty && document.querySelector('#root button'))")) break;
    assert(attempt < 80, "the original WebKitGTK application did not become ready");
    await delay(100);
  }

  const wait = async (read, description) => {
    for (let attempt = 0; attempt < 120; attempt++) {
      const result = await read();
      if (result) return result;
      await delay(100);
    }
    throw new Error(description);
  };
  // WebKitWebDriver sees only the main profile. Use X11 to find and operate the isolated windows.
  const input = (...args) => execFileSync('xdotool', args, { encoding: 'utf8', timeout: 6000 });
  if (hiddenStart || process.argv.includes("--tray-lifecycle")) {
    await evaluate("window.netcatty.setWindowTitle('Netcatty tray lifecycle fixture')");
    const visible = () => {
      try { return Boolean(input("search", "--onlyvisible", "--name", "^Netcatty tray lifecycle fixture$").trim()); }
      catch { return false; }
    };
    const reopen = async (args = []) => {
      const second = spawn(binary, args, {
        env: { ...process.env, XDG_DATA_HOME: profile, XDG_CONFIG_HOME: profile },
        stdio: "ignore",
      });
      try {
        const result = await Promise.race([once(second, "exit"), delay(8000).then(() => null)]);
        assert.deepEqual(result, [0, null]);
      } finally {
        if (second.exitCode === null) second.kill();
      }
      if (args.includes("--hidden")) {
        assert.equal(visible(), false, "A hidden secondary launch revealed the main window");
      } else {
        await wait(visible, "A second launch did not restore the native main window");
      }
    };
    assert.deepEqual(await evaluate("window.netcatty.getAutoLaunch()"),
      { success: true, enabled: false, supported: false });
    if (hiddenStart) {
      await evaluate(`(async () => {
        await window.netcatty.setShowTrayIcon(false);
        await window.__TAURI_INTERNALS__.invoke('window_action', {action: 'renderer-ready'});
      })()`);
      assert.equal(visible(), false, "The renderer revealed a hidden launch");
      await reopen(["--hidden"]);
      await reopen();
    }
    await wait(visible, "The original main window did not become visible");
    await evaluate(`(async () => {
      const api = window.netcatty;
      await api.setShowTrayIcon(true);
      await api.setCloseToTray(true);
      await api.windowClose();
    })()`);
    await wait(() => !visible(), "The native main window did not close to the tray");
    await reopen();
    await evaluate(`(async () => {
      const api = window.netcatty;
      await api.setShowTrayIcon(false);
      await api.windowClose();
    })()`);
    await wait(() => !visible(), "Disabling the icon changed the close-to-tray behavior");
    await reopen();
    await evaluate("window.netcatty.setCloseToTray(false)");
    console.log("WebKitGTK preserved the main window when closing to the tray and restored it on a second launch, with and without the tray icon.");
  }
  const search = (title) => {
    try {
      return input('search', '--onlyvisible', '--name', '^' + title + '$').trim().split('\n')[0];
    } catch {
      return '';
    }
  };
  const info = await evaluate('window.netcatty.getAppInfo()');
  assert.equal(info.name, 'Netcatty');
  assert.match(info.version, /^\d+\.\d+\.\d+/);
  assert.equal(info.platform, 'linux');
  if (process.argv.includes("--mosh")) await checkMosh(evaluate);
  if (process.argv.includes("--et")) await checkEt(evaluate);
  if (process.argv.includes("--zmodem")) {
    await checkZmodem(evaluate);
    await checkZmodem(evaluate, "Telnet");
  }
  if (process.argv.includes("--pty-zmodem")) await checkPtyZmodem(evaluate, "zmodem-local-pty", "local");
  if (process.argv.includes("--zmodem-overwrite")) await checkZmodemOverwrite(evaluate);
  if (browserBookmarks) await checkHostBrowserBookmarks(evaluate, profile);
  if (browserPanel) await checkHostBrowserPanel(evaluate);
  if (browserSsh) await checkHostBrowserSsh(evaluate, profile);
  if (browserDownloadFolder) await checkHostBrowserDownloads(evaluate, browserDownloadFolder);
  if (process.argv.includes("--global-hotkey")) {
    const title = "Netcatty global shortcut fixture";
    await evaluate(`window.netcatty.setWindowTitle(${JSON.stringify(title)})`);
    await evaluate("window.netcatty.openMainWindow()");
    const id = await wait(() => search(title), "the main window did not become visible");
    const focused = () => input("getactivewindow").trim() === id;
    const press = () => input("key", "--clearmodifiers", "ctrl+shift+F9");
    const register = () => evaluate("window.netcatty.registerGlobalHotkey('Ctrl + Shift + F9')");
    try {
      await wait(focused, "the main X11 window did not get focus");
      assert.deepEqual(await register(), { success: true, enabled: true, accelerator: "Control+Shift+F9" });
      press();
      await wait(() => !search(title), "the X11 shortcut did not hide the focused window");
      press();
      await wait(() => search(title) && focused(), "the X11 shortcut did not restore the hidden window");
      await evaluate("window.netcatty.windowMinimize()");
      await wait(() => !search(title), "the X11 window did not minimize");
      press();
      await wait(() => search(title) && focused(), "the X11 shortcut did not restore the minimized window");
      assert.deepEqual(await evaluate("window.netcatty.unregisterGlobalHotkey()"), { success: true });
      press();
      await delay(300);
      assert.equal(focused(), true);
      assert.deepEqual(await evaluate("window.netcatty.getGlobalHotkeyStatus()"), { enabled: false, hotkey: null });
    } finally {
      await evaluate("window.netcatty.unregisterGlobalHotkey()");
    }
    console.log("A native X11 shortcut hid, restored and focused the main window, and no longer fired after unregistration.");
  }
  if (process.argv.includes('--credential-no-keyring')) {
    assert.equal(await evaluate('window.netcatty.credentialsAvailable()'), false);
    assert.equal(await evaluate(`window.netcatty.credentialsEncrypt('credential-fixture-no-keyring')`), 'credential-fixture-no-keyring');
    await evaluate(`window.netcatty.cloudSyncSetSessionPassword('master-fixture-no-keyring')`);
    assert.equal(await evaluate('window.netcatty.cloudSyncGetSessionPassword()'), 'master-fixture-no-keyring');
    await assert.rejects(readFile(join(profile, 'app.netcatty.rust', 'netcatty_cloud_sync_master_password_v1')), { code: 'ENOENT' });
    await evaluate('window.netcatty.cloudSyncClearSessionPassword()');
    console.log('Without a system keyring, field handling matched the original and the master password stayed in memory.');
  }
  const browser = 'Netcatty browser fixture';
  const popup = 'Netcatty browser popup';
  await assert.rejects(evaluate(`window.netcatty.openExternal('file:///tmp')`), /invalid URL/i);
  await evaluate(`window.netcatty.openExternal(${JSON.stringify(origin + '/system-launcher')})`);
  assert.equal(await readFile(calls, 'utf8'), origin + '/system-launcher\n');
  assert.equal(search(browser), '');
  await evaluate(`window.netcatty.openExternal(${JSON.stringify(origin + '/redirect')})`);
  const fallback = await wait(() => search(browser), 'The isolated native fallback browser did not open');
  await wait(() => report, 'The fallback page did not report its app isolation');
  assert.equal(report, '/reported?bridge=undefined&denied=true&path=/landing');
  input('windowactivate', '--sync', fallback, 'mousemove', '--window', fallback, '55', '70', 'click', '1');
  const child = await wait(() => search(popup), 'The isolated native popup did not open');
  assert.match(popupCookie, /browser-fixture=present/);
  input('windowactivate', '--sync', child, 'key', 'alt+F4');
  input('windowactivate', '--sync', fallback, 'key', 'alt+F4');
  await wait(() => !search(browser) && !search(popup), 'The browsers did not close');
  const unusedPort = await availablePort();
  await assert.rejects(evaluate(`window.netcatty.openExternal('http://127.0.0.1:${unusedPort}/unavailable')`));
  assert.equal(search('http://127.0.0.1:' + unusedPort + '/unavailable'), '');
  const clickExternalLink = async (target) => {
    await evaluate(`(() => {
      const existing = document.getElementById('external-browser-test-link');
      const link = existing ?? document.createElement('a');
      link.id = 'external-browser-test-link';
      link.href = ${JSON.stringify(target)};
      link.target = '_blank';
      link.textContent = 'Open fixture website';
      link.style.cssText = 'position:fixed;inset:0;z-index:2147483647';
      if (!existing) document.body.append(link);
      return true;
    })()`);
    const link = await command(session + '/element', 'POST', {
      using: 'css selector', value: '#external-browser-test-link',
    });
    await command(session + '/element/' + Object.values(link)[0] + '/click', 'POST', {});
  };
  await clickExternalLink(origin + '/landing');
  const fromWindowOpen = await wait(() => search(browser), 'A link from the application page did not open');
  input('windowactivate', '--sync', fromWindowOpen, 'key', 'alt+F4');
  console.log('WebKitGTK routed links to the system launcher and isolated fallback with redirects, popup profile, and failed-load cleanup.');
  await checkOAuthCallback(evaluate);
  const auth = await evaluate('window.netcatty.prepareOAuthCallback()');
  const popupUrl = auth.redirectUri + '?code=popup-code&state=popup-state';
  await evaluate(`(() => {
    window.oauthFixtureResult = window.netcatty.awaitOAuthCallback('popup-state', ${JSON.stringify(auth.sessionId)})
      .then(value => ({ value }), error => ({ error: error.message }));
    return true;
  })()`);
  try {
    await delay(120);
    await clickExternalLink(popupUrl);
    const authorization = await wait(() => search('Netcatty Authorization'), 'The active callback did not open a native authorization window');
    assert.deepEqual(await evaluate('window.oauthFixtureResult'), { value: { code: 'popup-code', state: 'popup-state' } });
    input('windowactivate', '--sync', authorization, 'key', 'alt+F4');
  } finally {
    await evaluate(`window.netcatty.cancelOAuthCallback(${JSON.stringify(auth.sessionId)})`);
  }
  console.log('The active OAuth callback opened in a native authorization window.');
  if (providerFixture) {
    if (process.argv.includes('--provider-custom-proxy')) {
      await evaluate(`window.netcatty.setHttpNetworkProxy({mode:'custom',url:${JSON.stringify(providerFixture.env.HTTPS_PROXY)},bypass:'<local>'})`);
    }
    await provider.check(evaluate, providerFixture.native);
    if (process.argv.includes('--provider-custom-proxy')) {
      await evaluate("window.netcatty.setHttpNetworkProxy({ mode: 'system' })");
    }
  }
  if (process.argv.includes('--webdav')) await checkWebDav(evaluate, profile);
  if (process.argv.includes('--s3')) await checkS3(evaluate, profile);
  if (s3ProxyFixture) await s3ProxyFixture.verify(evaluate);
  if (process.argv.includes('--ai-provider') || process.argv.includes('--ai-provider-ui')) {
    const checkSettings = process.argv.includes('--ai-provider-ui') ? async ({ baseURL, apiKey, modelId }) => {
      const main = await command(session + '/window');
      await evaluate('window.netcatty.openSettingsWindow()');
      const handle = await wait(async () => (await command(session + '/window/handles')).find(handle => handle !== main),
        'The original settings window did not open');
      await command(session + '/window', 'POST', { handle });
      const element = (using, value) => wait(async () => {
        const selected = await command(session + '/element', 'POST', { using, value }).catch(() => null);
        return selected && Object.values(selected)[0];
      }, 'Missing original AI settings control ' + value);
      const action = (id, operation, body = {}) => command(session + '/element/' + id + '/' + operation, 'POST', body);
      try {
        await action(await element('xpath', '//button[normalize-space()="AI"]'), 'click');
        const add = await element('xpath', '//*[@data-settings-anchor="ai-providers"]//button[normalize-space()="Add Provider" or normalize-space()="添加提供商" or normalize-space()="新增提供商"]');
        await action(add, 'click');
        const openai = await element('xpath', '//*[@role="dialog"]//span[normalize-space()="OpenAI"]/ancestor::button[1]');
        await action(openai, 'click');
        for (const [selector, value] of [
          ['input[placeholder="https://api.openai.com/v1"]', baseURL],
          ['input[type="password"]', apiKey],
        ]) {
          const input = await element('css selector', selector);
          await action(input, 'clear');
          await action(input, 'value', { text: value });
        }
        const test = await element('xpath', '//button[normalize-space()="Test" or normalize-space()="测试" or normalize-space()="測試"]');
        await action(test, 'click');
        await wait(() => evaluate('/Connected \\(\\d+ ms\\)|连接正常|連線正常/.test(document.body.innerText)'), 'The original AI connection test did not show success');
        const models = await element('css selector', 'input[placeholder^="Search or type model"], input[placeholder^="搜索或输入"], input[placeholder^="搜尋或輸入"]');
        await action(models, 'click');
        await wait(() => evaluate(`[...document.querySelectorAll('button')].some(button => button.textContent.includes(${JSON.stringify(modelId)}) && button.getClientRects().length)`),
          'The original model selector did not show the discovered model');
        console.log('The original AI provider form tested the connection and discovered a model through the Rust bridge.');
      } finally {
        await command(session + '/window', 'DELETE');
        await command(session + '/window', 'POST', { handle: main });
      }
    } : undefined;
    await checkAiProvider(evaluate, checkSettings);
  }
  if (process.argv.includes('--network-proxy') || process.argv.includes('--network-proxy-ui')) {
    const applyViaSettings = process.argv.includes('--network-proxy-ui') ? async (settings) => {
      const main = await command(session + '/window');
      await evaluate('window.netcatty.openSettingsWindow()');
      const handle = await wait(async () => (await command(session + '/window/handles')).find(handle => handle !== main),
        'The original settings window did not open');
      await command(session + '/window', 'POST', { handle });
      const element = async (using, value) => Object.values(await command(session + '/element', 'POST', { using, value }))[0];
      const action = (id, operation, body = {}) => command(session + '/element/' + id + '/' + operation, 'POST', body);
      try {
        const system = await wait(() => element('xpath', '//button[normalize-space()="System" or normalize-space()="系统" or normalize-space()="系統"]').catch(() => null),
          'The original System settings tab was missing');
        await action(system, 'click');
        const mode = await wait(() => element('css selector', '[data-settings-anchor="system-network-proxy-mode"] [role="combobox"]').catch(() => null),
          'The original network proxy settings were missing');
        await action(mode, 'click');
        const option = await element('xpath', '//*[@role="option"][normalize-space()="Custom proxy" or normalize-space()="自定义代理" or normalize-space()="自訂代理"]');
        await action(option, 'click');
        for (const [field, value] of [['url', settings.url], ['bypass', settings.bypass]]) {
          const input = await element('css selector', '[data-settings-anchor="system-network-proxy-' + field + '"] input');
          await action(input, 'clear');
          await action(input, 'value', { text: value });
        }
        await wait(async () => {
          const actual = (await evaluate('window.netcatty.getHttpNetworkProxy()')).settings;
          return Object.keys(settings).every(key => settings[key] === actual[key]);
        }, 'The saved proxy settings did not reach the Rust client');
      } finally {
        await command(session + '/window', 'DELETE');
        await command(session + '/window', 'POST', { handle: main });
      }
    } : undefined;
    await checkNetworkProxy(evaluate, profile, applyViaSettings);
  }
  if (providerUi || storeFixture) {
    assert.equal(await evaluate('window.netcatty.credentialsAvailable()'), true, 'An unlocked system keyring is required for the provider settings test');
    const firstCredential = await evaluate(`window.netcatty.credentialsEncrypt('credential-fixture-中文')`);
    const secondCredential = await evaluate(`window.netcatty.credentialsEncrypt('credential-fixture-中文')`);
    assert.match(firstCredential, /^enc:v1:/);
    assert.equal(Buffer.from(firstCredential.slice('enc:v1:'.length), 'base64').subarray(0, 4).toString('ascii'), 'NCR1');
    assert.notEqual(firstCredential, secondCredential);
    assert.equal(await evaluate(`window.netcatty.credentialsEncrypt(${JSON.stringify(firstCredential)})`), firstCredential);
    assert.equal(await evaluate(`window.netcatty.credentialsDecrypt(${JSON.stringify(firstCredential)})`), 'credential-fixture-中文');
    const main = await command(session + '/window');
    await evaluate('window.netcatty.openSettingsWindow()');
    const settings = await wait(async () => (await command(session + '/window/handles')).find(handle => handle !== main), 'Settings window did not open');
    await command(session + '/window', 'POST', { handle: settings });
    const clickByText = async (labels, search = 'document') => {
      const found = await evaluate(`(() => {
        document.querySelector('[data-sync-fixture-target]')?.removeAttribute('data-sync-fixture-target');
        const scope = ${search};
        const button = [...(scope?.querySelectorAll('button') ?? [])].find(node => !node.disabled && node.getClientRects().length
          && ${JSON.stringify(labels)}.includes(node.textContent.trim()));
        button?.setAttribute('data-sync-fixture-target', '');
        return Boolean(button);
      })()`);
      if (!found) return false;
      const element = await command(session + '/element', 'POST', {
        using: 'css selector', value: '[data-sync-fixture-target]',
      });
      await command(session + '/element/' + Object.values(element)[0] + '/click', 'POST', {});
      return true;
    };
    const syncTab = ['Sync & Cloud', '同步与云', '同步與雲'];
    await wait(() => clickByText(syncTab), 'Cloud Sync settings tab missing');
    await wait(() => evaluate("document.querySelectorAll('input[type=password]').length >= 2"), 'Master key setup was not displayed').catch(async error => {
      throw new Error(`${error.message}\n${await evaluate('document.body.innerText.slice(0, 1200)')}`);
    });
    for (const index of [1, 2]) {
      const input = await command(session + '/element', 'POST', {
        using: 'xpath', value: `(//input[@type='password'])[${index}]`,
      });
      await command(session + '/element/' + Object.values(input)[0] + '/value', 'POST', { text: 'FixtureOnly@Netcatty2026' });
    }
    const acknowledge = await command(session + '/element', 'POST', {
      using: 'xpath', value: '//form[.//input[@type="password"]]//input[@type="checkbox"]',
    });
    await command(session + '/element/' + Object.values(acknowledge)[0] + '/click', 'POST', {});
    await wait(() => clickByText(['Enable Encrypted Vault', '启用加密 Vault', '啟用加密 Vault']), 'Could not enable the encrypted vault');
    await wait(() => clickByText(['Cloud Providers', '云服务', '雲服務']), 'Cloud Providers tab missing');
    const providerNames = webDavUi ? ['WebDAV'] : s3Ui ? ['S3 Compatible', 'S3 兼容存储', 'S3 相容儲存'] : [provider.name];
    const providerName = providerNames[0];
    const cardSelector = `[...document.querySelectorAll('span')].find(node => ${JSON.stringify(providerNames)}.includes(node.textContent.trim()))?.closest('div.rounded-lg.border')`;
    await wait(() => clickByText(['Connect', '连接', '連線'], cardSelector), providerName + ' connect button missing');
    let credentialExpression;
    let originalCredential;
    if (storeFixture) {
      const config = storeFixture.config;
      const dialog = 'document.querySelector(\'[role="dialog"]\')';
      const fields = webDavUi
        ? [
            ['input[placeholder^="https://dav."]', config.endpoint],
            ['input[autocomplete="username"]', config.username],
            ['input[autocomplete="current-password"]', config.password],
          ]
        : [
            ['input[placeholder="https://s3.example.com"]', config.endpoint],
            ['input[placeholder="us-east-1"]', config.region],
            ['input[placeholder="netcatty-backups"]', config.bucket],
            ['input[autocomplete="off"]:not([type=password])', config.accessKeyId],
            ['input[type="password"]', config.secretAccessKey],
          ];
      await wait(() => evaluate(`Boolean(${dialog}?.querySelector(${JSON.stringify(fields[0][0])}))`), `The ${providerName} settings form did not open`);
      for (const [selector, text] of fields) {
        const field = await command(session + '/element', 'POST', { using: 'css selector', value: '[role="dialog"] ' + selector });
        await command(session + '/element/' + Object.values(field)[0] + '/value', 'POST', { text });
      }
      await wait(() => clickByText(['Save', '保存', '儲存'], dialog), `The ${providerName} settings form did not submit`);
      await wait(() => evaluate(`!${dialog}`), `The ${providerName} settings form stayed open after saving`).catch(async error => {
        throw new Error(`${error.message}\n${await evaluate(`${dialog}?.innerText`)}`);
      });
      const kind = webDavUi ? 'webdav' : 's3';
      const key = webDavUi ? 'password' : 'secretAccessKey';
      credentialExpression = `JSON.parse(localStorage.getItem('netcatty_provider_${kind}_v1'))?.config?.${key}`;
      originalCredential = config[key];
    } else {
      const authorizationUrl = new URL(await wait(async () => (await readFile(oauthLaunch, 'utf8').catch(() => '')).trim(), 'Settings did not start authorization'));
      assert.equal(authorizationUrl.searchParams.get('client_id'), provider.clientId);
      assert.equal(authorizationUrl.searchParams.get('code_challenge_method'), 'S256');
      const callback = new URL(authorizationUrl.searchParams.get('redirect_uri'));
      assert.equal(callback.hostname, '127.0.0.1');
      callback.searchParams.set('code', 'fixture-settings-code');
      callback.searchParams.set('state', authorizationUrl.searchParams.get('state'));
      await delay(300);
      const reply = await fetch(callback);
      assert.match(await reply.text(), /Authorization Complete/);
      await wait(() => evaluate(`(${cardSelector})?.textContent.includes('测试帐号')`), 'The connected provider account did not appear').catch(async error => {
        const card = await evaluate(`(${cardSelector})?.innerText`);
        const lastRequest = providerFixture.native.requests.at(-1);
        throw new Error(`${error.message}\n${card ?? ''}\nLast fixture request: ${lastRequest?.method} ${lastRequest?.target}`);
      });
      credentialExpression = `JSON.parse(localStorage.getItem('netcatty_provider_${provider.id}_v1'))?.tokens?.accessToken`;
      originalCredential = 'fixture-access';
    }
    await wait(() => clickByText(['Sync', '同步'], cardSelector), providerName + ' sync button missing');
    const uploaded = await wait(() => (storeFixture ?? providerFixture.native).storedFile, 'Settings did not upload a vault');
    assert.equal(typeof uploaded.payload, 'string');
    assert(uploaded.payload.length > 0);
    assert(!JSON.stringify(uploaded).includes('FixtureOnly@Netcatty2026'));
    const savedSecret = await wait(() => evaluate(credentialExpression), 'The provider credential was not persisted');
    assert.match(savedSecret, /^enc:v1:/);
    console.log(`The original Cloud Sync settings connected ${providerName} and uploaded an encrypted vault.`);
    const passwordFile = join(profile, 'app.netcatty.rust', 'netcatty_cloud_sync_master_password_v1');
    const protectedPassword = await wait(() => readFile(passwordFile, 'utf8').catch(() => ''), 'The cloud sync master password was not persisted');
    assert.equal(Buffer.from(protectedPassword, 'base64').subarray(0, 4).toString('ascii'), 'NCR1');
    await command(session + '/window', 'POST', { handle: main });
    assert.equal(await evaluate('window.netcatty.cloudSyncGetSessionPassword()'), 'FixtureOnly@Netcatty2026');
    await command(session, 'DELETE');
    session = null;
    const reopened = await command('/session', 'POST', {
      capabilities: { alwaysMatch: { 'tauri:options': { application: binary } } },
    });
    session = '/session/' + reopened.sessionId;
    await wait(() => evaluate('Boolean(window.netcatty)'), 'The desktop did not load again after restart');
    assert.equal(await evaluate(`window.netcatty.credentialsDecrypt(${JSON.stringify(firstCredential)})`), 'credential-fixture-中文');
    assert.equal(await evaluate(`window.netcatty.credentialsDecrypt(${JSON.stringify(savedSecret)})`), originalCredential);
    assert.equal(await evaluate('window.netcatty.cloudSyncGetSessionPassword()'), 'FixtureOnly@Netcatty2026');
    await evaluate(`window.netcatty.requestAppLockPasswordChange({ nextPassword: 'fixture-app-lock-2026' })`);
    assert.equal((await evaluate(`window.netcatty.setAppLockRuntimeLocked('manual')`)).locked, true);
    assert.equal(await evaluate('window.netcatty.cloudSyncGetSessionPassword()'), null);
    assert.match(await evaluate(`window.netcatty.credentialsDecrypt(${JSON.stringify(savedSecret)}).then(() => '', error => String(error))`), /Netcatty is locked/);
    assert.deepEqual(await evaluate(`window.netcatty.requestAppLockUnlock('fixture-app-lock-2026')`), { ok: true });
    await evaluate('window.netcatty.cloudSyncClearSessionPassword()');
    assert.equal(await evaluate('window.netcatty.cloudSyncGetSessionPassword()'), null);
    await assert.rejects(readFile(passwordFile, 'utf8'), { code: 'ENOENT' });
    console.log('The system keyring protected credentials and the shared master password across a desktop restart.');
  }
} finally {
  server.close();
  if (session) await command(session, "DELETE").catch(() => {});
  if (driver.exitCode === null && driver.signalCode === null) {
    driver.kill();
    await exited;
  }
  providerFixture?.close();
  storeFixture?.close();
  s3ProxyFixture?.close();
  await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
}
