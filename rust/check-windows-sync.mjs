import assert from 'node:assert/strict';
import { startWebDavUiFixture } from './check-webdav.mjs';
import { startS3UiFixture } from './check-s3-sync.mjs';

// Use a fresh debug profile per provider. No OAuth accounts or external writes.
export async function checkSyncSettings(kind, main, connectWebView, eventually) {
  const wait = (read, label) => eventually(read, Boolean, label, 20000);
  const click = (evaluate, scope, labels) => wait(() => evaluate(`(() => {
    const root = document.querySelector(${JSON.stringify(scope)});
    const button = [...(root?.querySelectorAll('button') ?? [])].find(b => !b.disabled
      && b.getClientRects().length && ${JSON.stringify(labels)}.includes(b.textContent.trim()));
    button?.click();
    return !!button;
  })()`), labels[0]);
  const open = async () => {
    await wait(() => main(`(() => {
      const button = document.querySelector('button:has(.lucide-cloud-off).top-tab-utility-btn');
      button?.click();
      return !!button;
    })()`), 'toolbar sync button');
    await click(main, 'body', ['Sync Settings', '同步设置', '同步設定']);
  };
  await open();
  const { evaluate, socket } = await connectWebView('#/settings');
  const store = await (kind === 'webdav' ? startWebDavUiFixture() : startS3UiFixture());
  try {
    const onSync = () => evaluate(`!!document.querySelector('[role=tab][id$="-trigger-sync"][data-state=active]')`);
    await wait(onSync, 'sync tab on first open');
    await evaluate(`document.querySelector('[role=tab][id$="-trigger-application"]').focus()`);
    await wait(async () => !(await onSync()), 'application tab');
    await open();
    await wait(onSync, 'sync tab on reusing settings');
    await wait(() => evaluate(`document.querySelectorAll('form input[type=password]').length === 2`), 'fresh vault');
    const fill = (selector, value, index = 0) => evaluate(`(() => {
      const field = document.querySelectorAll(${JSON.stringify(selector)})[${index}];
      if (!field) throw new Error('Missing sync form field: ' + ${JSON.stringify(selector)});
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(field, ${JSON.stringify(value)});
      field.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
    const password = 'FixtureOnly@TernDock2026';
    for (const i of [0, 1]) await fill('form input[type=password]', password, i);
    await evaluate(`document.querySelector('form input[type=checkbox]').click()`);
    await click(evaluate, 'form', ['Enable Encrypted Vault', '启用加密 Vault', '啟用加密 Vault']);
    const name = kind === 'webdav' ? 'WebDAV' : 'S3';
    const card = `[data-sync-provider="${kind}"]`;
    if (process.argv.includes('--no-oauth')) {
      await wait(() => evaluate(`!!document.querySelector('${card}')`), name + ' card');
      for (const id of ['github', 'google', 'onedrive']) {
        assert.equal(await evaluate(`document.querySelector('[data-sync-provider="${id}"]')?.querySelectorAll('button').length`), 0,
          id + ' should not offer a broken authorization link');
      }
    }
    await click(evaluate, card, ['Connect', '连接', '連線']);
    const config = store.config;
    const fields = kind === 'webdav' ? [
      ['input[placeholder^="https://dav."]', config.endpoint],
      ['input[autocomplete=username]', config.username],
      ['input[autocomplete=current-password]', config.password],
    ] : [
      ['input[placeholder="https://s3.example.com"]', config.endpoint],
      ['input[placeholder="us-east-1"]', config.region],
      ['input[placeholder="netcatty-backups"]', config.bucket],
      ['input[autocomplete=off]:not([type=password])', config.accessKeyId],
      ['input[type=password]', config.secretAccessKey],
    ];
    await wait(() => evaluate(`!!document.querySelector('[role=dialog] input')`), name + ' dialog');
    for (const [selector, value] of fields) await fill('[role=dialog] ' + selector, value);
    await click(evaluate, '[role=dialog]', ['Save', '保存', '儲存']);
    await wait(() => evaluate(`!document.querySelector('[role=dialog]')`), name + ' connection');
    await click(evaluate, card, ['Sync', '同步']);
    const uploaded = await wait(() => store.storedFile, name + ' encrypted upload');
    assert.equal(typeof uploaded.payload, 'string');
    assert(uploaded.payload.length > 0);
    for (const secret of [password, config.password ?? config.secretAccessKey]) {
      assert(!JSON.stringify(uploaded).includes(secret));
    }
    const download = kind === 'webdav' ? 'cloudSyncWebdavDownload' : 'cloudSyncS3Download';
    const result = await evaluate(`window.netcatty.${download}(${JSON.stringify(config)})`);
    assert.deepEqual(result.syncedFile, uploaded, 'Native download should match the encrypted upload');
    const field = kind === 'webdav' ? 'password' : 'secretAccessKey';
    await wait(() => evaluate(`JSON.parse(localStorage.getItem('netcatty_provider_${kind}_v1'))
      ?.config?.${field}?.startsWith('enc:v1:')`), name + ' encrypted local credential');
    console.log(name + ': settings navigation, fresh vault, encrypted credentials and upload/download passed.');
  } finally {
    store.close();
    socket.close();
  }
}
