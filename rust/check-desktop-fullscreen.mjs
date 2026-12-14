import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";

// Drive the installed toolbar through WebView input, including both ends of
// the edge. Check the DOM and the Tauri window independently.
export async function checkDesktopFullscreen({ evaluate, request, until, checkFrame }) {
  await delay(550);
  const state = () => evaluate(`(async () => ({
    pane: Boolean(document.querySelector('[data-section="remote-desktop-pane"][data-pane-fullscreen]:popover-open')),
    native: await netcatty.windowIsFullscreen()
  }))()`);
  assert.deepEqual(await state(), { pane: false, native: false });
  const viewport = () => evaluate("[innerWidth, innerHeight]");
  const [initialWidth, initialHeight] = await viewport();
  const pressKey = async key => {
    const code = key === "F11" ? 122 : 27;
    for (const type of ["rawKeyDown", "keyUp"]) {
      await request("Input.dispatchKeyEvent", { type, key, code: key, windowsVirtualKeyCode: code, nativeVirtualKeyCode: code });
    }
  };
  const click = async point => {
    for (const type of ["mousePressed", "mouseReleased"]) {
      await request("Input.dispatchMouseEvent", { type, ...point, button: "left",
        buttons: type === "mousePressed" ? 1 : 0, clickCount: 1 });
    }
  };
  if (process.argv.includes("--narrow-toolbar")) {
    // Resize the live pane without moving the user's window or changing system DPI.
    const root = 'document.querySelector(\'[data-section="remote-desktop-pane"]\')';
    const prior = await evaluate(root + ".style.maxWidth");
    try {
      for (const width of [480, 390]) {
        await evaluate(root + ".style.maxWidth = '" + width + "px'");
        await until(() => evaluate(root + ".querySelector('[data-testid=remote-desktop-overflow-btn]') != null"), "narrow toolbar");
        await delay(250);
        const buttons = await evaluate(`(() => {
          const pane = ${root};
          const rect = pane.getBoundingClientRect();
          return ['[data-testid=remote-desktop-overflow-btn]', '.lucide-maximize', '.lucide-refresh-cw', '.lucide-power'].map(selector => {
            const btn = pane.querySelector(selector)?.closest('button');
            if (!btn) return { selector, missing: true };
            const b = btn.getBoundingClientRect();
            const x = b.x + b.width / 2, y = b.y + b.height / 2;
            return { selector, x, y, visible: b.left >= rect.left && b.right <= rect.right && btn.contains(document.elementFromPoint(x, y)) };
          });
        })()`);
        assert(buttons.every(button => button.visible), "Unreachable controls at " + width + "px: " + JSON.stringify(buttons));
        const [{ x, y }] = buttons;
        await click({ x, y });
        const open = root + ".querySelector('[data-testid=remote-desktop-overflow-btn]').getAttribute('aria-expanded') === 'true'";
        await until(() => evaluate(open), "narrow menu opens");
        await until(() => evaluate(`(() => {
          const b = document.querySelector('[data-radix-popper-content-wrapper] [data-state=open]')?.getBoundingClientRect();
          return b && b.left >= 0 && b.right <= innerWidth && b.bottom <= innerHeight && b.top >= 0;
        })()`), "narrow menu fits viewport");
        await pressKey("Escape");
        await until(() => evaluate("!(" + open + ")"), "narrow menu dismisses");
      }
      console.log("Narrow desktop toolbar and overflow menu were reachable at 480 and 390 CSS pixels.");
    } finally {
      await evaluate(root + ".style.maxWidth = " + JSON.stringify(prior));
      await delay(1100);
    }
  }
  let minimize = process.argv.includes("--fullscreen-minimize");
  const rapid = process.argv.includes("--fullscreen-rapid");
  // Simulate WebView2 rejecting the HTML fullscreen request. Native pane
  // fullscreen must still work without relying on browser permission.
  if (process.argv.includes("--fullscreen-reject-once")) {
    await evaluate(`(() => {
      const pane = document.querySelector('[data-section="remote-desktop-pane"]');
      window.tdHtmlFullscreenAttempts = 0;
      pane.requestFullscreen = () => {
        window.tdHtmlFullscreenAttempts++;
        return Promise.reject(new TypeError("Transient fullscreen failure"));
      };
    })()`);
  }
  const actions = rapid ? [...Array(3).fill([true, "F11", true, "Escape"]).flat(), true, false, true, false] : [true, false, true, false];
  for (const action of actions) {
    const enter = action === true;
    const key = typeof action === "string" ? action : null;
    if (!enter && !key) {
      const move = (x, y) => request("Input.dispatchMouseEvent", { type: "mouseMoved", x, y, buttons: 0 });
      const width = await evaluate("innerWidth");
      const pill = 'document.querySelector(\'[data-testid="remote-desktop-fullscreen-toolbar-pill"]\')';
      for (const [x, y] of [[12, 8], [width / 2, 0], [width - 12, 8]]) {
        await move(width / 2, 180);
        await until(() => evaluate(pill + "?.dataset.revealed === 'false'"), "toolbar hidden");
        await delay(190);
        await move(x, y);
        await until(() => evaluate(pill + "?.dataset.revealed === 'true'"), `toolbar revealed at (${x}, ${y})`);
        await delay(200);
        await move(width / 2, 22);
        await delay(300);
        assert.equal(await evaluate(pill + "?.contains(document.elementFromPoint(innerWidth / 2, 22))"), true);
      }
      console.log("Toolbar hidden, revealed at left, middle and right and remained interactive.");
      if (process.argv.includes("--fullscreen-menu")) {
        const display = await evaluate(`(() => {
          const button = [...${pill}.querySelectorAll('button[aria-label]')].find(node =>
            /^(显示缩放|顯示縮放|Display Scaling)$/i.test(node.ariaLabel));
          const rect = button?.getBoundingClientRect();
          return rect && { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 };
        })()`);
        assert.ok(display, "display menu on the fullscreen toolbar");
        await click(display);
        const menu = 'document.querySelector(\'[data-pane-fullscreen]:popover-open\')?.querySelector(\'[data-radix-popper-content-wrapper] [data-state="open"]\')';
        await until(() => evaluate(`Boolean(${menu})`), "display popover inside fullscreen pane");
        await move(40, 220);
        await delay(650);
        assert(await evaluate(`Boolean(${menu}) && ${pill}.dataset.revealed === 'true'`), "open menu retains toolbar");
        await evaluate(`(() => {
          const controller = new AbortController();
          window.tdMenuTrace = { controller, events: [] };
          for (const type of ["keydown", "keyup", "fullscreenchange"]) {
            window.addEventListener(type, e => {
              const trace = [type, e.code, Boolean(document.fullscreenElement),
                Boolean(document.querySelector('[data-radix-popper-content-wrapper] [data-state="open"]')),
                e.defaultPrevented, e.target?.tagName];
              window.tdMenuTrace.events.push(trace);
              queueMicrotask(() => trace.push(e.defaultPrevented));
            }, { capture: true, signal: controller.signal });
          }
        })()`);
        await pressKey("Escape");
        await until(() => evaluate(`!(${menu})`), "Escape closes the display menu");
        await delay(200);
        const menuTrace = await evaluate("(tdMenuTrace.controller.abort(), tdMenuTrace.events)");
        assert.deepEqual(await state(), { pane: true, native: true }, "Escape must close the menu first: " + JSON.stringify(menuTrace));
        await move(width / 2, 0);
        await until(() => evaluate(pill + "?.dataset.revealed === 'true'"), "toolbar returns after dismissing display menu");
        await delay(200);
        await move(width / 2, 22);
        console.log("Fullscreen display menu stayed above the canvas and Escape dismissed only the menu.");
      }
    }
    const point = key ? null : await until(() => evaluate(`(() => {
      const root = document.querySelector('[data-section="remote-desktop-pane"]');
      const button = [...root.querySelectorAll('button[aria-label]')].find(el =>
        /^(Fullscreen|Full Screen|Exit Fullscreen|Exit Full Screen|全屏|退出全屏|全螢幕|離開全螢幕)$/i.test(el.getAttribute('aria-label')));
      if (!button) return null;
      const box = button.getBoundingClientRect();
      const x = box.x + box.width / 2, y = box.y + box.height / 2;
      return button.contains(document.elementFromPoint(x, y)) ? {x, y} : null;
    })()`), "visible fullscreen toggle");
    await evaluate(`(() => {
      const events = window.tdFullscreenEvents = [];
      const controller = window.tdFullscreenTrace = new AbortController();
      const notices = new MutationObserver(() => {
        for (const node of document.querySelectorAll("[data-sonner-toast]")) {
          if (events.at(-1)?.[1] !== node.innerText) events.push(["toast", node.innerText]);
        }
      });
      notices.observe(document.body, { childList: true, subtree: true });
      controller.signal.addEventListener("abort", () => notices.disconnect(), { once: true });
      for (const type of ["mousedown", "mouseup", "click", "fullscreenerror", "fullscreenchange", "terndock-pane-fullscreenchange", "blur", "focus"]) {
        window.addEventListener(type, event => {
          const button = event.target.closest?.("button");
          events.push([type, button?.getAttribute("aria-label") ?? event.target.tagName, document.hasFocus(),
            navigator.userActivation.isActive, Boolean(document.fullscreenElement)]);
        }, { capture: true, signal: controller.signal });
      }
    })()`);
    if (key) await pressKey(key);
    else await click(point);
    await until(async () => {
      const current = await state();
      return current.pane === enter && current.native === enter;
    }, "DOM and native fullscreen " + enter).catch(async error => {
      console.error("Fullscreen transition failed", { point, key, current: await state(), size: await viewport(),
        events: await evaluate("tdFullscreenEvents"), notices: await evaluate(
          "[...document.querySelectorAll('[data-sonner-toast]')].map(el => el.innerText)") });
      throw error;
    }).finally(() => evaluate("tdFullscreenTrace.abort()"));
    // On Windows the WebView can still be fullscreen-sized after both
    // fullscreen flags were cleared. Check that it really restores.
    if (enter) {
      await until(() => evaluate(`(() => {
        const box = document.querySelector('[data-pane-fullscreen]:popover-open')?.getBoundingClientRect();
        return box && box.x === 0 && box.y === 0 && Math.abs(innerWidth - box.width) < 1 && Math.abs(innerHeight - box.height) < 1;
      })()`), "top-layer desktop fills the viewport");
      if (process.argv.includes("--fullscreen-reject-once")) {
        assert.equal(await evaluate("tdHtmlFullscreenAttempts"), 0);
      }
    } else {
      await until(async () => {
        const [w, h] = await viewport();
        return w === initialWidth && h === initialHeight;
      }, `restored WebView size ${initialWidth}x${initialHeight}`);
    }
    await checkFrame(enter);
    if (enter && minimize) {
      minimize = false;
      const { checkMinimizedFixture } = await import("./check-external-mcp.mjs");
      const title = "TernDock fullscreen " + randomUUID();
      await evaluate(`netcatty.setWindowTitle(${JSON.stringify(title)})`);
      await evaluate("netcatty.windowMinimize()");
      await checkMinimizedFixture(title);
      await checkMinimizedFixture(title, true);
      await delay(500);
      assert.deepEqual(await state(), { pane: true, native: true }, "restoring must retain the fullscreen pane");
      await checkFrame(true);
      console.log("Minimized native fullscreen window reopened with its full-size desktop.");
    }
    if (key) console.log("Keyboard fullscreen exit and restored frame verified:", key);
  }
}
