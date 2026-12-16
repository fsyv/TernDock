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
import { Button } from "./ui/button";
import { TooltipProvider } from "./ui/tooltip";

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

