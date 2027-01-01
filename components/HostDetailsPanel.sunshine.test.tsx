import assert from "node:assert/strict";
import test from "node:test";
import React from "react";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { I18nProvider } from "../application/i18n/I18nProvider";
import type { Host } from "../types";
import { getHostEnabledProtocols, resolveHostDefaultConnectProtocol } from "../domain/remoteDesktop";
import { installDomEnvironment } from "./test-support/renderReactDom";
import HostDetailsPanel from "./HostDetailsPanel";
import { HostDetailsConnectionSections } from "./HostDetailsConnectionSections";
import { SunshineSelect } from "./sunshine/SunshineSelect";
import { Input } from "./ui/input";
import { Switch } from "./ui/switch";
import { Button } from "./ui/button";
import { AsidePanel } from "./ui/aside-panel";
import { TooltipProvider } from "./ui/tooltip";
import { desktopPluginId, desktopPort, type NativeDesktopChoice } from "../domain/nativeDesktop";

function installEditorDom() {
  const dom = installDomEnvironment();
  const previousRaf = globalThis.requestAnimationFrame;
  const previousCancelRaf = globalThis.cancelAnimationFrame;
  globalThis.requestAnimationFrame = (callback) => setTimeout(() => callback(0), 0) as unknown as number;
  globalThis.cancelAnimationFrame = (id) => clearTimeout(id);
  return {
    window: dom.window,
    cleanup() {
      globalThis.requestAnimationFrame = previousRaf;
      globalThis.cancelAnimationFrame = previousCancelRaf;
      dom.cleanup();
    },
  };
}

test("native desktop protocols share the host editor, never export credentials, and survive plugin changes", async t => {
  const dom = installEditorDom();
  const plugin = (id: string, api: number, kind: string, enabled = true) => ({
    id, enabled, manifest: { name: id, main: { native: { api, kind, defaultPort: 45970 } } },
  });
  let plugins = [
    plugin("td.client", 2, "desktop"), plugin("td.legacy", 1, "desktop"),
    plugin("td.host", 2, "host"), plugin("td.disabled", 2, "desktop", false),
  ];
  let changed: (() => void) | undefined;
  Object.assign(dom.window, { netcatty: {
    sunshineAvailable: true, nativeDesktop: () => assert.fail("editing never starts a connection"),
    listPlugins: async () => plugins,
    onPluginContributionsChanged: (cb: () => void) => { changed = cb; return () => { changed = undefined; }; },
  } });
  let renderer: ReactTestRenderer | undefined;
  t.after(async () => {
    if (renderer) await act(async () => { renderer!.unmount(); });
    dom.cleanup();
  });
  const saved: Host[] = [];
  const opened: string[] = [];
  const panel = (initialData?: Host, initialProtocol?: NativeDesktopChoice) => <I18nProvider locale="en"><TooltipProvider>
    <HostDetailsPanel key={initialData?.id ?? initialProtocol?.id ?? "new"} initialData={initialData} initialProtocol={initialProtocol}
      availableKeys={[]} identities={[]} groups={[]}
      terminalThemeId="default" terminalFontSize={14} layout="inline" onSave={host => saved.push(host)}
      onSaveAndConnect={(host, tab) => { assert.equal(host, saved.at(-1)); opened.push(tab); }} onCancel={() => {}} />
  </TooltipProvider></I18nProvider>;
  await act(async () => { renderer = create(panel()); });
  const root = renderer!.root;
  const tabs = () => root.findAll(node => node.type === "button" && node.props["data-primary-protocol"]);
  const select = (id: string) => act(async () => tabs().find(n => n.props["data-primary-protocol"] === id)!.props.onClick());
  const form = () => root.findByType(HostDetailsConnectionSections).props.form as Host;
  const launch = () => root.findAllByType(Button).find(button => button.props.children === "Save & connect");
  const input = (placeholder: string) => root.findAllByType(Input).find(field => field.props.placeholder === placeholder)!;
  const proto = "plugin:td.client.nativeDesktop";
  assert.deepEqual(tabs().map(n => n.props["data-primary-protocol"]).filter(p => p.startsWith("plugin:")),
    [proto], "only enabled API 2 desktop viewers are connectable");
  const id = form().id;
  await act(async () => input("IP or Hostname").props.onChange({ target: { value: "8.8.8.8" } }));
  await select(proto);
  assert.equal(desktopPort(form()), 45970);
  assert.equal(input("LAN IPv4 address").props["aria-label"], "LAN IPv4 address");
  const errorId = input("LAN IPv4 address").props["aria-describedby"];
  assert.ok(errorId);
  assert.equal(root.findByProps({ id: errorId }).props.role, "alert");
  assert.equal(launch()!.props.disabled, true);
  await act(async () => input("LAN IPv4 address").props.onChange({ target: { value: "169.254.12.34" } }));
  assert.equal(launch()!.props.disabled, true);
  assert.match(root.findByProps({ id: errorId }).children.join(""), /169\.254/);
  await act(async () => input("LAN IPv4 address").props.onChange({ target: { value: "192.168.1.2" } }));
  assert.equal(input("LAN IPv4 address").props["aria-describedby"], undefined);
  await act(async () => input("45970").props.onChange({ target: { value: "46000" } }));
  const preference = (name: string) => root.findAllByType(Switch).find(control => control.props["aria-label"] === name)!;
  assert.equal(preference("Allow keyboard and mouse").props.checked, true);
  await act(async () => preference("Allow keyboard and mouse").props.onCheckedChange(false));
  assert.equal(preference("Allow gamepad").props.disabled, true);
  await act(async () => preference("Allow remote audio").props.onCheckedChange(false));
  await select("rdp");
  assert.equal(form().port, 3389);
  assert.equal(form().desktopPreferences, undefined);
  assert.equal(input("IP or Hostname").props["aria-label"], "IP or Hostname");
  assert.equal(form().pluginConnection, undefined);
  await select(proto);
  assert.equal(input("LAN IPv4 address").props["aria-label"], "LAN IPv4 address");
  assert.equal(preference("Allow remote audio").props.checked, false);
  assert.equal(preference("Allow keyboard and mouse").props.checked, false);
  await act(async () => launch()!.props.onClick());
  assert.deepEqual(opened, [proto]);
  assert.equal(saved[0].id, id);
  assert.equal(desktopPluginId(saved[0]), "td.client");
  assert.equal(desktopPort(saved[0]), 46000);
  assert.equal(saved[0].desktopPreferences?.["td.client"].viewOnly, true);
  assert.equal(saved[0].desktopPreferences?.["td.client"].audio, false);
  assert.equal(saved[0].rdpConfig, undefined);
  assert.equal(saved[0].port, undefined);
  assert.equal(saved[0].username, "");
  await act(async () => renderer!.update(panel(saved[0])));
  assert.equal(launch()!.props.disabled, false);
  assert.equal(preference("Allow keyboard and mouse").props.checked, false);
  await act(async () => preference("Allow keyboard and mouse").props.onCheckedChange(true));
  assert.equal(preference("Allow gamepad").props.disabled, false);
  plugins = [plugin("td.client", 2, "desktop", false)];
  await act(async () => changed?.());
  assert.equal(launch(), undefined);
  assert.match(JSON.stringify(renderer!.toJSON()), /This extension is disabled/);
  plugins = [];
  await act(async () => changed?.());
  assert.match(JSON.stringify(renderer!.toJSON()), /This extension is unavailable/);
  await act(async () => root.findAllByType(Button).find(button => button.props.children === "Save")!.props.onClick());
  assert.equal(desktopPort(saved[1]), 46000);
  assert.equal(saved[1].desktopPreferences?.["td.client"].viewOnly, false);
  assert.equal(saved[1].desktopPreferences?.["td.client"].audio, false);
  assert.equal(saved[1].id, id);
  plugins = [plugin("td.client", 2, "desktop")];
  await act(async () => changed?.());
  const shortcut = { id: "td.client", name: "TD Remote", enabled: true, defaultPort: 45970 };
  await act(async () => renderer!.update(panel(undefined, shortcut)));
  assert.equal(desktopPluginId(form()), shortcut.id);
  assert.equal(preference("Allow remote audio").props.checked, true);
  assert.equal(desktopPort(form()), shortcut.defaultPort);
  assert.equal(launch()!.props.disabled, true);
  await act(async () => input("LAN IPv4 address").props.onChange({ target: { value: "192.168.1.3" } }));
  await act(async () => launch()!.props.onClick());
  assert.equal(opened[1], proto);
  assert.equal(desktopPort(saved[2]), shortcut.defaultPort);
  assert.notEqual(saved[2].id, id);

  const td = { ...shortcut, id: "terndock.remote", capabilities: ["discovery"] };
  const remote = plugin(td.id, 2, "desktop");
  Object.assign(remote.manifest.main.native, { platform: "windows-x86_64", capabilities: td.capabilities });
  plugins = [remote];
  await act(async () => changed?.());
  await act(async () => renderer!.update(panel(undefined, td)));
  assert.equal(root.findAllByType(Button).filter(n => n.props.children === "Find nearby computers").length, 1);
  const manual = root.findAllByType("details").find(n => n.findAllByType(Input).some(field => field.props.placeholder === "Computer address"))!;
  assert.equal(manual.props.open, false);
  assert.equal(launch()!.props.disabled, true);
  await act(async () => manual.props.onToggle({ currentTarget: { open: true } }));
  await act(async () => input("Computer address").props.onChange({ target: { value: "192.168" } }));
  assert.equal(input("Computer address").props["aria-invalid"], true);
  await act(async () => input("Computer address").props.onChange({ target: { value: "192.168.1.9" } }));
  assert.equal(manual.props.open, true);
  await act(async () => launch()!.props.onClick());
  assert.equal(saved[3].label, "Remote PC");
  assert.equal(saved[3].hostname, "192.168.1.9");
});

test("Mac viewer discovery is manual, fills the endpoint and preserves only deliberate labels", async t => {
  const dom = installEditorDom();
  Object.defineProperty(dom.window.navigator, "platform", { value: "MacIntel", configurable: true });
  const choice = { id: "terndock.remote", name: "TD Remote", defaultPort: 45970, enabled: true };
  const native = { api: 2, kind: "desktop", platform: "macos-aarch64", defaultPort: choice.defaultPort,
    capabilities: ["lan", "discovery", "wake"] };
  const candidates = [
    { deviceName: "Studio", address: "192.168.1.10", port: 45970, discoveryId: "AABBCCDDEEFF", latencyMs: 4 },
    { deviceName: "Laptop", address: "192.168.1.11", port: 45971, discoveryId: "112233445566", latencyMs: 7 },
  ];
  let requests = 0;
  Object.assign(dom.window, {
    netcatty: {
      nativeDesktop: () => assert.fail("selecting a hint must not connect"),
      listPlugins: async () => [{ ...choice, manifest: { name: choice.name, main: { native } } }],
    },
    __TAURI__: { core: { invoke: async (name: string, value: unknown) => {
      assert.equal(name, "native_lan");
      assert.deepEqual(value, { pluginId: choice.id, command: { type: "discover" } });
      return ++requests === 1 ? [] : candidates;
    } } },
  });
  let renderer: ReactTestRenderer | undefined;
  t.after(async () => { if (renderer) await act(() => renderer!.unmount()); dom.cleanup(); });
  await act(async () => {
    renderer = create(<I18nProvider locale="en"><TooltipProvider>
      <HostDetailsPanel initialProtocol={choice} availableKeys={[]} identities={[]} groups={[]}
        terminalThemeId="default" terminalFontSize={14} layout="inline"
        onSave={() => assert.fail("discovery must not save")} onCancel={() => {}} />
    </TooltipProvider></I18nProvider>);
  });
  const root = renderer!.root;
  const form = () => root.findByType(HostDetailsConnectionSections).props.form as Host;
  const discover = () => act(async () => {
    root.findAllByType(Button).find(b => b.props.children === "Find nearby computers")!.props.onClick();
  });
  const pick = async (name: string) => {
    await discover();
    await act(() => root.findAllByType("bdi").find(el => el.children[0] === name)!.parent!.props.onClick());
  };
  assert.equal(requests, 0);
  await discover();
  assert.match(JSON.stringify(renderer!.toJSON()), /Privacy & Security → Local Network/);
  await pick("Studio");
  assert.equal(form().label, "Studio");
  await pick("Laptop");
  assert.equal(form().label, "Laptop");
  assert.equal(form().hostname, candidates[1].address);
  assert.equal(desktopPort(form()), candidates[1].port);
  await act(() => root.findAllByType(Input).find(el => el.props.placeholder === "Computer name (optional)")!
    .props.onChange({ target: { value: "My PC" } }));
  await pick("Studio");
  assert.equal(form().label, "My PC");
  assert.equal(form().hostname, candidates[0].address);
  assert.equal(requests, 4);
});

test("a new host only prompts for real edits or a pending pairing when browsing protocols", async t => {
  const dom = installEditorDom();
  Object.assign(dom.window, { netcatty: {
    sunshineAvailable: true,
    nativeDesktop: () => assert.fail("browsing protocols must not connect"),
    listPlugins: async () => [{ id: "td.client", enabled: true, manifest: {
      name: "TD Remote", main: { native: { api: 2, kind: "desktop", defaultPort: 45970 } },
    } }],
  } });
  let closed = 0;
  let renderer: ReactTestRenderer | undefined;
  t.after(async () => {
    if (renderer) await act(async () => { renderer!.unmount(); });
    dom.cleanup();
  });
  const panel = (key: string) => <I18nProvider locale="en"><TooltipProvider>
    <HostDetailsPanel key={key} availableKeys={[]} identities={[]} groups={[]} layout="inline"
      terminalThemeId="default" terminalFontSize={14} onSave={() => assert.fail("no save")}
      onCancel={() => { closed++; }} />
  </TooltipProvider></I18nProvider>;
  await act(async () => { renderer = create(panel("preview")); });
  const root = renderer!.root;
  const select = (id: string) => act(async () => root.find(node => node.type === "button"
    && node.props["data-primary-protocol"] === id).props.onClick());
  const prompt = () => root.find(n => n.props.open && n.props.destructive && typeof n.props.onConfirm === "function");
  await select("sunshine");
  await select("rdp");
  await select("plugin:td.client.nativeDesktop");
  await act(async () => root.findByType(AsidePanel).props.onClose());
  assert.equal(closed, 1);
  await act(async () => renderer!.update(panel("port")));
  await select("plugin:td.client.nativeDesktop");
  const port = root.findAllByType(Input).find(n => n.props.placeholder === "45970")!;
  await act(async () => port.props.onChange({ target: { value: "46000" } }));
  await select("vnc");
  await act(async () => root.findByType(AsidePanel).props.onEscape());
  assert.equal(closed, 1);
  await act(async () => prompt().props.onConfirm());
  assert.equal(closed, 2);

  await act(async () => renderer!.update(panel("address")));
  const address = root.findAllByType(Input).find(n => n.props.placeholder === "IP or Hostname")!;
  await act(async () => address.props.onChange({ target: { value: "192.168.1.10" } }));
  await select("plugin:td.client.nativeDesktop");
  await act(async () => root.findByType(AsidePanel).props.onClose());
  await act(async () => prompt().props.onOpenChange(false));
  assert.equal(root.findByType(HostDetailsConnectionSections).props.form.hostname, "192.168.1.10");
  assert.equal(closed, 2);

  await act(async () => renderer!.update(panel("pairing")));
  await select("sunshine");
  await act(async () => root.findByType(HostDetailsConnectionSections).props.onSunshinePaired());
  await select("rdp");
  await act(async () => root.findByType(AsidePanel).props.onEscape());
  assert.ok(prompt());
  assert.equal(closed, 2);
});

test("editing a synced host without a player preserves the profile and offers no pairing or launch", async (t) => {
  const dom = installEditorDom();
  Object.defineProperty(dom.window, "netcatty", { value: { sunshineAvailable: false } });
  let renderer: ReactTestRenderer | undefined;
  t.after(async () => {
    if (renderer) await act(async () => { renderer!.unmount(); });
    dom.cleanup();
  });
  const saved: Host[] = [];
  const host: Host = {
    id: "synced", label: "Work", hostname: "work.example.com", username: "", os: "windows",
    protocol: "sunshine", port: 48989, tags: [],
    sunshineConfig: { enabled: true, port: 48989, width: 2560, height: 1440, fps: 120 },
  };
  await act(async () => {
    renderer = create(
      <I18nProvider locale="en"><TooltipProvider>
        <HostDetailsPanel initialData={host} availableKeys={[]} identities={[]} groups={[]}
          terminalThemeId="default" terminalFontSize={14} layout="inline"
          onSave={value => saved.push(value)} onCancel={() => {}}
          onSaveAndConnect={() => assert.fail("streaming is unavailable")} />
      </TooltipProvider></I18nProvider>,
    );
  });
  const root = renderer!.root;
  const buttons = root.findAllByType(Button);
  assert.ok(!buttons.some(button => button.props.children === "Save & connect"));
  assert.match(JSON.stringify(renderer!.toJSON()), /Sunshine is unavailable on this client/);
  const save = buttons.find(button => button.props.children === "Save");
  assert.ok(save);
  await act(async () => save.props.onClick());
  assert.equal(saved[0].protocol, "sunshine");
  assert.equal(saved[0].port, 48989);
  assert.equal(saved[0].sunshineConfig?.port, 48989);
  assert.equal(saved[0].sunshineConfig?.fps, 120);
  assert.equal(saved[0].sunshineConfig?.width, 2560);
});

for (const available of [true, false]) {
  test("New Host protocol tabs respect Sunshine availability: " + available, async (t) => {
    const dom = installEditorDom();
    Object.defineProperty(dom.window, "netcatty", { value: { sunshineAvailable: available } });
    const saved: Host[] = [];
    const opened: string[] = [];
    let renderer: ReactTestRenderer | undefined;
    t.after(async () => {
      if (renderer) await act(async () => { renderer!.unmount(); });
      dom.cleanup();
    });
    await act(async () => {
      renderer = create(
        <I18nProvider locale="en"><TooltipProvider>
          <HostDetailsPanel availableKeys={[]} identities={[]} groups={[]}
            terminalThemeId="default" terminalFontSize={14} layout="inline"
            onSave={host => saved.push(host)} onSaveAndConnect={(host, tab) => { assert.equal(host, saved.at(-1)); opened.push(tab); }} onCancel={() => {}} />
        </TooltipProvider></I18nProvider>,
      );
    });
    const root = renderer!.root;
    const tabs = () => root.findAll(node => node.type === "button" && node.props["data-primary-protocol"]);
    const tab = (id: string) => tabs().find(node => node.props["data-primary-protocol"] === id)!;
    assert.deepEqual(tabs().map(node => node.props["data-primary-protocol"]),
      available ? ["ssh", "rdp", "vnc", "sunshine", "telnet"] : ["ssh", "rdp", "vnc", "telnet"]);
    assert.equal(tab("ssh").props["aria-checked"], true);
    if (!available) {
      const launch = () => root.findAllByType(Button).find(button => button.props.children === "Save & connect")!;
      assert.equal(launch().props.disabled, true);
      const address = root.findAllByType(Input).find(input => input.props.placeholder === "IP or Hostname")!;
      await act(async () => address.props.onChange({ target: { value: "desktop.example.com" } }));
      await act(async () => tab("rdp").props.onClick());
      await act(async () => launch().props.onClick());
      assert.deepEqual(opened, ["rdp"]);
      assert.equal(saved[0].protocol, "rdp");
      return;
    }

    const address = root.findAllByType(Input).find(input => input.props.placeholder === "IP or Hostname")!;
    await act(async () => address.props.onChange({ target: { value: "desktop.example.com" } }));
    await act(async () => tab("sunshine").props.onClick());
    assert.equal(tab("sunshine").props["aria-checked"], true);
    const fps = root.findAllByType(SunshineSelect).find(field => field.props.label === "Frame rate")!;
    await act(async () => fps.props.onChange("120", null));
    await act(async () => tab("rdp").props.onClick());
    const rdp = root.findByType(HostDetailsConnectionSections).props.form;
    assert.deepEqual(getHostEnabledProtocols(rdp), ["rdp"]);
    assert.equal(rdp.port, 3389);
    assert.equal(rdp.sunshineConfig, undefined);
    await act(async () => tab("sunshine").props.onClick());
    const save = root.findAllByType(Button).find(button => button.props.children === "Save")!;
    await act(async () => save.props.onClick());
    assert.equal(saved.length, 1);
    assert.deepEqual(getHostEnabledProtocols(saved[0]), ["sunshine"]);
    assert.equal(saved[0].hostname, "desktop.example.com");
    assert.equal(saved[0].port, 47989);
    assert.equal(saved[0].username, "");
    assert.equal(saved[0].sunshineConfig?.fps, 120);
  });
}

for (const primary of ["sunshine", "ssh", "rdp"] as const) {
  test("Sunshine host editor preserves " + primary + " and dispatches only the selected desktop", async () => {
    const dom = installEditorDom();
    let renderer: ReactTestRenderer | undefined;
    const saved: Host[] = [];
    const connected: Host[] = [];
    const standalone = primary === "sunshine";
    const host: Host = {
      id: "example", label: "Work", hostname: "work.example.com", username: "dev", password: "example",
      os: "windows", tags: [], protocol: primary, port: 2222,
    };
    try {
      await act(async () => {
        renderer = create(
          <I18nProvider locale="en"><TooltipProvider>
            <HostDetailsPanel
              initialProtocol={primary}
              initialData={standalone ? undefined : host}
              availableKeys={[]} identities={[]} groups={[]}
              terminalThemeId="default" terminalFontSize={14} layout="inline"
              onSave={(value) => saved.push(value)} onCancel={() => {}}
              onSaveAndConnect={(value, tab) => { assert.equal(tab, "sunshine"); connected.push(value); }}
            />
          </TooltipProvider></I18nProvider>,
        );
      });
      const section = () => renderer!.root.findByType(HostDetailsConnectionSections).props;
      if (standalone) {
        assert.deepEqual(getHostEnabledProtocols(section().form), ["sunshine"]);
        const field = renderer!.root.findAllByType(Input).find((input) => input.props.placeholder === "IP or Hostname");
        assert.ok(field);
        await act(async () => field.props.onChange({ target: { value: host.hostname } }));
      } else {
        await act(async () => section().onEnableSecondaryProtocol("sunshine"));
        assert.equal(resolveHostDefaultConnectProtocol(section().form), primary);
        await act(async () => section().onSetConnectBehavior("sunshine"));
      }
      const root = renderer!.root;
      const select = (label: string) => root.findAllByType(SunshineSelect).find((field) => field.props.label === label)!;
      assert.equal(select("Resolution").props.value, "1920×1080");
      assert.equal(select("Frame rate").props.value, "60");
      await act(async () => select("Frame rate").props.onChange("120", null));
      await act(async () => select("Resolution").props.onChange("2560×1440", null));
      const id = section().form.id;
      const save = root.findAllByType(Button).find((button) => button.props.children === "Save & connect");
      assert.ok(save);
      await act(async () => save.props.onClick());
      assert.equal(saved.length, 1);
      assert.equal(saved[0].protocol, primary);
      assert.equal(saved[0].port, standalone ? 47989 : 2222);
      assert.equal(saved[0].username, standalone ? "" : "dev");
      assert.equal(saved[0].sunshineConfig?.fps, 120);
      assert.equal(saved[0].sunshineConfig?.width, 2560);
      assert.equal(saved[0].sunshineConfig?.height, 1440);
      assert.equal(resolveHostDefaultConnectProtocol(saved[0]), "sunshine");
      assert.equal(saved[0].id, id);
      assert.equal(connected.length, 1);
      assert.equal(connected[0].id, id);
      assert.deepEqual(connected[0], saved[0]);
      if (standalone) {
        await act(async () => section().onEnableSecondaryProtocol("ssh"));
        assert.equal(section().form.port, 22);
        assert.equal(resolveHostDefaultConnectProtocol(section().form), "sunshine");
        await act(async () => section().onRemoveProtocol("ssh"));
        assert.deepEqual(getHostEnabledProtocols(section().form), ["sunshine"]);
        assert.equal(section().form.sunshineConfig.fps, 120);
      } else {
        await act(async () => section().onRemoveProtocol("sunshine"));
        assert.equal(resolveHostDefaultConnectProtocol(section().form), primary);
        assert.equal(section().form.port, 2222);
      }
    } finally {
      if (renderer) await act(async () => { renderer!.unmount(); });
      dom.cleanup();
    }
  });
}

