import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";

const runFile = promisify(execFile);

async function performTrayAction(action, pid) {
  const script = `
    $ErrorActionPreference = 'Stop'
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
    $element = [System.Windows.Automation.AutomationElement]
    $tree = [System.Windows.Automation.TreeScope]
    $root = $element::RootElement
    if ('${action}' -in @('visible', 'minimized')) {
      $process = [System.Windows.Automation.PropertyCondition]::new($element::ProcessIdProperty, ${pid})
      $title = [System.Windows.Automation.PropertyCondition]::new($element::NameProperty, 'Netcatty tray lifecycle fixture')
      $query = [System.Windows.Automation.AndCondition]::new($process, $title)
      $window = $root.FindFirst($tree::Children, $query)
      if ('${action}' -eq 'visible') {
        [Console]::WriteLine(($null -ne $window -and -not $window.Current.IsOffscreen).ToString())
      } else {
        $mode = if ($null -ne $window) { $window.GetCurrentPattern([System.Windows.Automation.WindowPattern]::Pattern).Current.WindowVisualState }
        [Console]::WriteLine(($mode -eq 'Minimized').ToString())
      }
      exit
    }
    Add-Type -TypeDefinition @'
    using System;
    using System.Runtime.InteropServices;
    public static class TrayFixture {
      [DllImport("user32", CharSet = CharSet.Unicode)] private static extern IntPtr FindWindowEx(
        IntPtr parent, IntPtr previous, string className, string title);
      [DllImport("user32")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
      [DllImport("user32")] private static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
      [DllImport("user32")] private static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);

      public static void PressShortcut() {
        byte[] keys = { 0x11, 0x10, 0x78 };
        foreach (byte key in keys) keybd_event(key, 0, 0, UIntPtr.Zero);
        Array.Reverse(keys);
        foreach (byte key in keys) keybd_event(key, 0, 2, UIntPtr.Zero);
      }

      public static IntPtr Find(uint process) {
        var window = IntPtr.Zero;
        while ((window = FindWindowEx(IntPtr.Zero, window, "tray_icon_app", null)) != IntPtr.Zero) {
          uint pid;
          GetWindowThreadProcessId(window, out pid);
          if (pid == process) return window;
        }
        return IntPtr.Zero;
      }

      public static bool Notify(uint process, bool rightClick) {
        var window = Find(process);
        // The tray-icon 0.27 notification callback receives WM_*BUTTONUP in LPARAM.
        return window != IntPtr.Zero &&
          PostMessage(window, 6002, IntPtr.Zero, new IntPtr(rightClick ? 0x0205 : 0x0202));
      }
    }
'@
    if ('${action}' -eq 'press-shortcut') {
      [TrayFixture]::PressShortcut()
      exit
    }
    if ('${action}' -eq 'has-icon') {
      [Console]::WriteLine(([TrayFixture]::Find(${pid}) -ne [IntPtr]::Zero).ToString())
      exit
    }
    if (-not [TrayFixture]::Notify(${pid}, '${action}' -eq 'right')) {
      throw 'The test process did not own a Windows tray notification window'
    }
  `;
  const { stdout } = await runFile("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64"),
  ], { windowsHide: true, timeout: 12000 }).catch(error => {
    const detail = error.stderr?.match(/<S S="Error">([^<]+)/)?.[1]?.replace(/_x[\dA-F]{4}_/g, "").trim();
    throw new Error(detail || "Windows tray fixture command failed");
  });
  return stdout.trim() === "True";
}

async function sendSecondaryLaunch(binary, appLaunch, args = []) {
  const second = spawn(binary, args, appLaunch);
  try {
    const result = await Promise.race([once(second, "exit"), delay(8000).then(() => null)]);
    assert.deepEqual(result, [0, null], "a second launch should forward to the running instance");
  } finally {
    if (second.exitCode === null) second.kill();
  }
}

async function withReservedShortcut(check) {
  const script = `
    $ErrorActionPreference = 'Stop'
    Add-Type -TypeDefinition @'
    using System;
    using System.Runtime.InteropServices;
    public static class ShortcutReservation {
      [DllImport("user32")] public static extern bool RegisterHotKey(IntPtr hwnd, int id, uint mods, uint key);
      [DllImport("user32")] public static extern bool UnregisterHotKey(IntPtr hwnd, int id);
    }
'@
    if (-not [ShortcutReservation]::RegisterHotKey([IntPtr]::Zero, 9, 6, 0x78)) { exit 1 }
    try {
      [Console]::WriteLine('ready')
      [void][Console]::ReadLine()
    } finally {
      [void][ShortcutReservation]::UnregisterHotKey([IntPtr]::Zero, 9)
    }
  `;
  const child = spawn("powershell.exe", [
    "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64"),
  ], { windowsHide: true, stdio: ["pipe", "pipe", "ignore"] });
  const exited = once(child, "exit");
  try {
    const ready = await Promise.race([
      once(child.stdout, "data").then(([chunk]) => String(chunk).trim()),
      exited.then(() => null),
      delay(8000).then(() => null),
    ]);
    assert.equal(ready, "ready", "the second process could not reserve Ctrl+Shift+F9");
    await check();
  } finally {
    if (child.exitCode === null) {
      child.stdin.end();
      if (!await Promise.race([exited, delay(3000).then(() => null)])) {
        child.kill();
        await exited;
      }
    }
  }
}

export async function checkWindowsHiddenStart({ evaluate, app, appLaunch, binary, eventually }) {
  await evaluate(`(async () => {
    const api = window.netcatty;
    await api.setWindowTitle('Netcatty tray lifecycle fixture');
    await api.setCloseToTray(false);
    await api.setShowTrayIcon(false);
    await window.__TAURI_INTERNALS__.invoke('window_action', {action: 'renderer-ready'});
  })()`);
  assert.equal(await performTrayAction("visible", app.pid), false);
  assert.equal(await performTrayAction("has-icon", app.pid), true);
  await sendSecondaryLaunch(binary, appLaunch, ["--hidden"]);
  assert.equal(await performTrayAction("visible", app.pid), false);
  await performTrayAction("left", app.pid);
  await eventually(() => performTrayAction("visible", app.pid), Boolean, "a hidden start restored from the tray");
  await eventually(() => performTrayAction("has-icon", app.pid), hasIcon => !hasIcon, "hidden start released its temporary icon");
  console.log("The original WebView loaded hidden, kept a tray icon until its first restore, and ignored a later hidden launch.");
}

export async function checkWindowsTray({ evaluate, connectWebView, app, appLaunch, binary, eventually }) {
  await evaluate(`(async () => {
    const api = window.netcatty;
    await api.setWindowTitle('Netcatty tray lifecycle fixture');
    await api.setShowTrayIcon(true);
    await api.setCloseToTray(true);
    api.onTrayPanelJumpToSession((id) => { window.trayFixtureJump = id; });
  })()`);
  try {
    await eventually(() => performTrayAction("visible", app.pid), Boolean, "initially visible main window");
    await evaluate("window.netcatty.windowClose()");
    await eventually(() => performTrayAction("visible", app.pid), visible => !visible, "main window hidden to tray");
    assert.equal(app.exitCode, null);
    await performTrayAction("right", app.pid);
    const panel = await connectWebView("#/tray");
    try {
      await eventually(() => panel.evaluate(`Boolean(document.querySelector('#tray-panel-root'))`),
        Boolean, "original tray panel");
      await evaluate(`window.netcatty.updateTrayMenuData({ sessions: [{
        id: 'tray-fixture', hostLabel: 'Tray fixture terminal', label: 'Fixture', status: 'connected',
      }] })`);
      await eventually(() => panel.evaluate(`document.querySelector('#tray-panel-root')?.textContent.includes('Tray fixture terminal')`),
        Boolean, "original tray panel session");
      await panel.evaluate(`[...document.querySelectorAll('#tray-panel-root button')].find(button => button.textContent.includes('Tray fixture terminal')).click()`);
      assert.equal(await eventually(() => evaluate("window.trayFixtureJump"), Boolean, "tray panel session action"), "tray-fixture");
      await panel.evaluate("window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
    } finally {
      panel.socket.close();
    }
    await performTrayAction("left", app.pid);
    await eventually(() => performTrayAction("visible", app.pid), Boolean, "main window restored from tray");
    await evaluate("window.netcatty.setShowTrayIcon(false)");
    await evaluate("window.netcatty.windowClose()");
    await eventually(() => performTrayAction("visible", app.pid), visible => !visible, "close to tray with icon disabled");
    await sendSecondaryLaunch(binary, appLaunch);
    await eventually(() => performTrayAction("visible", app.pid), Boolean, "main window reopened by a second launch");
  } finally {
    await evaluate("window.netcatty.setCloseToTray(false)");
  }
  console.log("Windows notification callbacks opened the original tray panel and restored the app. A second launch reopened the same window with the icon disabled.");
}

export async function checkWindowsShortcut({ evaluate, connectWebView, app, eventually }) {
  const shortcut = "Ctrl + Shift + F9";
  const action = (name) => performTrayAction(name, app.pid);
  await evaluate(`(async () => {
    const api = window.netcatty;
    await api.setWindowTitle('Netcatty tray lifecycle fixture');
    window.shortcutFixture = { hidden: 0, shown: 0, focused: 0 };
    api.onWindowWillHide(() => window.shortcutFixture.hidden++);
    api.onWindowShown(() => window.shortcutFixture.shown++);
    api.onWindowFocusRequested(() => window.shortcutFixture.focused++);
    await api.openMainWindow();
  })()`);
  const status = () => evaluate("window.netcatty.getGlobalHotkeyStatus()");
  const register = (key) => evaluate(`window.netcatty.registerGlobalHotkey(${JSON.stringify(key)})`);
  const waitFocused = () => eventually(() => evaluate("document.hasFocus()"), Boolean, "the OS focused the main WebView");
  let settings;
  try {
    await waitFocused();
    assert.deepEqual(await register(shortcut), { success: true, enabled: true, accelerator: "Control+Shift+F9" });
    assert.deepEqual(await status(), { enabled: true, hotkey: shortcut });
    await action("press-shortcut");
    await eventually(() => action("visible"), value => !value, "global shortcut hid the focused main window");
    await action("press-shortcut");
    await eventually(() => action("visible"), Boolean, "global shortcut restored the hidden main window");
    await waitFocused();
    await evaluate("window.netcatty.windowMinimize()");
    await eventually(() => action("minimized"), Boolean, "the main window minimized");
    await action("press-shortcut");
    await eventually(() => action("minimized"), value => !value, "global shortcut restored the minimized main window");
    await waitFocused();

    await evaluate("window.netcatty.openSettingsWindow()");
    settings = await connectWebView("#/settings");
    await eventually(() => settings.evaluate("document.hasFocus() && Boolean(document.querySelector('#root button'))"),
      Boolean, "settings window was loaded and focused");
    assert.equal(await register(shortcut).then(result => result.success), true);
    await action("press-shortcut");
    await waitFocused();
    assert.equal(await action("visible"), true);
    const events = await evaluate("window.shortcutFixture");
    assert.equal(events.hidden, 1);
    assert.equal(events.shown, 2);
    assert(events.focused >= 3);

    const invalid = await register("Ctrl + Shift");
    assert.equal(invalid.success, false);
    assert.deepEqual(await status(), { enabled: false, hotkey: null });
    await action("press-shortcut");
    await delay(300);
    assert.equal(await action("visible"), true);
    await withReservedShortcut(async () => {
      assert.deepEqual(await register(shortcut), {
        success: false, error: "Hotkey may be in use by another application",
      });
      assert.deepEqual(await status(), { enabled: false, hotkey: null });
    });
    assert.equal(await register(shortcut).then(result => result.success), true);
    assert.deepEqual(await register("Disabled"), { success: true, enabled: false });
  } finally {
    if (settings) {
      await settings.evaluate("window.netcatty.windowClose()").catch(() => {});
      settings.socket.close();
    }
    await evaluate("window.netcatty.unregisterGlobalHotkey()");
  }
  console.log("Windows registered a native shortcut, hid and restored the main window, focused it from Settings, handled a conflict from another process, and released the registration.");
}
