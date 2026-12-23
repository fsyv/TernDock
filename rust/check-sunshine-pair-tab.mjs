import assert from "node:assert/strict";
import { sunshineLoopback } from "./check-sunshine-loopback.mjs";
import { setTimeout as delay } from "node:timers/promises";

// Only used in a fresh debug WebView with the xrdp fixture already connected.
export async function checkSunshinePairTab(evaluate, rdpId, profile) {
  const dropPairReceipt = process.argv.includes("--sunshine-drop-pair-receipt");
  const refuseFirstConfirmation = process.argv.includes("--sunshine-refuse-first-confirmation");
  const expected = refuseFirstConfirmation ? 2 : 1;
  const server = await sunshineLoopback(profile, { dropPairReceipt, refuseFirstConfirmation });
  const until = async (probe, label) => {
    for (let i = 0; i < 100; i++) {
      if (await probe()) return;
      await delay(120);
    }
    const diagnostics = await evaluate(`({state:document.querySelector('[data-sunshine-state]')?.dataset.sunshineState,
      tab:!!document.querySelector('[data-tab-id="vault"]'),
      host:!!document.querySelector('[data-host-id="test-sunshine"]')})`);
    assert.fail(label + " " + JSON.stringify({ challenges:server.challenges, signatures:server.signatures, diagnostics }));
  };
  const port = server.port;
  const host = { id:"test-sunshine", label:"Sunshine Test", hostname:"127.0.0.1", protocol:"sunshine",
    username:"", tags:[], os:"windows", port, sunshineConfig:{enabled:true, port}, createdAt:Date.now() };
  try {
    await evaluate(`(() => {
      document.querySelector('[data-tab-id="vault"]').click();
      const key = 'netcatty_hosts_v1', oldValue = localStorage.getItem(key);
      const newValue = JSON.stringify([...JSON.parse(oldValue || '[]').filter(item => item.id !== 'test-sunshine'), ${JSON.stringify(host)}]);
      localStorage.setItem(key, newValue);
      window.dispatchEvent(new StorageEvent('storage', { key, oldValue, newValue, storageArea:localStorage }));
    })()`);
    await until(() => evaluate(`(() => {
      const button = document.querySelector('[data-host-id="test-sunshine"]');
      button?.dispatchEvent(new MouseEvent('dblclick', { bubbles:true, detail:2 }));
      return Boolean(button);
    })()`), "Sunshine fixture host");
    const section = '[data-section="sunshine-pair"]';
    const pin = `document.querySelector('${section} button[aria-label*="PIN"]')?.previousElementSibling?.textContent`;
    await until(async () => server.challenges === 1 && await evaluate(`/^\\d{4}$/.test(${pin})`), "inline PIN");
    const requestName = `document.querySelector('${section} [data-testid="sunshine-pair-request"]')?.textContent`;
    assert.match(server.requestName, /^TernDock-[0-9A-F]{8}$/);
    assert.equal(await evaluate(requestName), server.requestName);
    const pairing = action => evaluate(`window.__TAURI__.core.invoke('sunshine', {
      action:${JSON.stringify(action)}, input:{hostId:'test-sunshine'} })`);
    if (refuseFirstConfirmation) {
      const first = server.requestName;
      server.approve(await evaluate(pin));
      await until(() => evaluate(`!!document.querySelector('${section} [role="alert"]')`), "explicit denial shown");
      assert.equal(server.challenges, 1);
      assert.equal(server.signatures, 1);
      assert.equal(await pairing("hasPairing"), false);
      assert.equal(server.appRequests, 0);
      assert.equal(await evaluate(pin), undefined);
      await evaluate(`document.querySelector('${section} button:last-child').click()`);
      await until(async () => server.challenges === 2 && await evaluate(`/^\\d{4}$/.test(${pin})`), "new request after denial");
      assert.notEqual(server.requestName, first);
      assert.equal(await evaluate(requestName), server.requestName);
      console.log("An unpaired TLS status stored nothing. Manual retry created a distinct pending request.");
    }
    await evaluate(`window.testPairCode = ${pin}; void 0`);
    assert.equal(await evaluate(`!!document.querySelector('${section}')?.closest('[role="dialog"]')`), false);
    const sunId = await evaluate(`document.querySelector('[data-sunshine-state="pairing"]').dataset.sessionId`);
    assert.ok(sunId && sunId !== rdpId);
    const clickTab = id => evaluate(`document.querySelector('[data-tab-id="' + CSS.escape(${JSON.stringify(id)}) + '"]').click()`);
    for (let i = 0; i < 2; ++i) {
      await clickTab(rdpId);
      await until(() => evaluate(`!document.querySelector('${section}')`), "RDP tab unobstructed");
      await clickTab(sunId);
      await until(() => evaluate(`window.testPairCode === ${pin}`), "original PIN on return");
      assert.equal(await evaluate(requestName), server.requestName);
    }
    assert.equal(server.challenges, expected);
    await clickTab(rdpId);
    await until(() => evaluate(`!document.querySelector('${section}')`), "RDP active while pairing");
    server.approve(await evaluate("window.testPairCode"));
    await evaluate("delete window.testPairCode");
    await until(() => pairing("hasPairing"), "verified paired host saved in the test profile");
    assert.equal(server.signatures, expected, "never repeat the client signature");
    assert.equal(server.appRequests, 0);
    await clickTab(sunId);
    await until(() => server.appRequests === 1, "resume desktop negotiation on return");
    assert.equal(server.challenges, expected);
    if (dropPairReceipt) console.log("Recovered an absent HTTP receipt via pinned TLS without replaying the signature.");
    server.revoke();
    const probe = await evaluate(`window.__TAURI__.core.invoke('sunshine', {
      action:'probe', input:{hostId:'test-sunshine',address:'127.0.0.1',port:${port}} })`);
    assert.equal(probe.paired, false);
    assert.equal(probe.pairingRejected, true);
    assert.equal(await pairing("hasPairing"), true);
    assert.equal(server.challenges, expected, "probe must not start another pairing");
    await pairing("forget");
    assert.equal(await pairing("hasPairing"), false);
    await clickTab(rdpId);
    console.log("One PIN survived RDP switches. Loopback mutual TLS pairing completed in the background, desktop negotiation resumed on return and the isolated pairing was forgotten.");
  } finally {
    server.close();
  }
}
