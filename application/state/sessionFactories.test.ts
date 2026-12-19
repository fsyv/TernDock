import assert from "node:assert/strict";
import test from "node:test";

import { resolveEffectiveTerminalProtocol } from "../../domain/terminalProtocol";
import { getSunshinePort } from "../../domain/sunshine";
import { resolveTelnetPort } from "../../domain/host";
import { hostProtocolSettings, shouldPromptHostProtocolOnConnect, applyHostDefaultConnectProtocol, buildHostForProtocolOverride, resolveRemoteDesktopConnectionSpec } from "../../domain/remoteDesktop";
import { hostChoices } from "../../domain/protocols/builtins";
import type { Host } from "../../domain/models";
import { prepareSerialConfigForSavedHost } from "../../domain/serialBackspace";
import { buildTelnetDeepLinkConnectionHost } from "../../domain/telnetDeepLink";
import { resolveEffectiveTerminalHost, resolveTerminalSessionHost } from "../../domain/terminalHostResolution";
import {
  createRemoteDesktopSession,
  createHostTerminalSession,
  createSerialTerminalSession,
  createWorkspaceHostTerminalSession,
} from "./sessionFactories";

const host = (overrides: Partial<Host>): Host => ({
  id: "host-1",
  label: "Host",
  hostname: "example.com",
  username: "alice",
  port: 22,
  group: "",
  tags: [],
  os: "linux",
  protocol: "ssh",
  createdAt: 1,
  ...overrides,
});

test("createHostTerminalSession keeps telnet deep-link default port for ssh hosts with telnet enabled", () => {
  const connectionHost = buildTelnetDeepLinkConnectionHost(
    host({
      protocol: "ssh",
      telnetEnabled: true,
      telnetPort: undefined,
    }),
  );

  const session = createHostTerminalSession("session-1", connectionHost);

  assert.equal(session.protocol, "telnet");
  assert.equal(session.port, 23);
});

test("serial session factories snapshot effective legacy Backspace behavior", () => {
  const savedHostSession = createHostTerminalSession("session-1", host({
    protocol: "serial",
    hostname: "COM3",
    port: 115200,
    username: "",
    serialConfig: {
      path: "COM3",
      baudRate: 115200,
    },
    backspaceBehavior: "ctrl-h",
  }));
  const quickSession = createSerialTerminalSession("session-2", {
    path: "COM4",
    baudRate: 9600,
  });
  const explicitDefaultSession = createHostTerminalSession("session-3", host({
    protocol: "serial",
    hostname: "COM5",
    port: 115200,
    username: "",
    backspaceBehavior: "ctrl-h",
    serialConfig: {
      path: "COM5",
      baudRate: 115200,
      backspaceBehavior: "default",
    },
  }));

  assert.equal(savedHostSession.serialConfig?.backspaceBehavior, "ctrl-h");
  assert.equal(quickSession.serialConfig?.backspaceBehavior, "default");
  assert.equal(explicitDefaultSession.serialConfig?.backspaceBehavior, "default");
});

test("workspace host factory creates a complete serial session", () => {
  const session = createWorkspaceHostTerminalSession("session-serial", host({
    protocol: "serial",
    hostname: "COM7",
    port: 57600,
    username: "",
    serialConfig: {
      path: "COM7",
      baudRate: 57600,
      dataBits: 7,
      stopBits: 2,
      parity: "even",
    },
  }), "workspace-1");

  assert.equal(session.workspaceId, "workspace-1");
  assert.equal(session.protocol, "serial");
  assert.deepEqual(session.serialConfig, {
    path: "COM7",
    baudRate: 57600,
    dataBits: 7,
    stopBits: 2,
    parity: "even",
    backspaceBehavior: "default",
  });
});

test("serial session factories preserve byteOrientedBackspace", () => {
  const quickSession = createSerialTerminalSession("session-q", {
    path: "COM4",
    baudRate: 9600,
    byteOrientedBackspace: false,
  });
  const savedHostSession = createHostTerminalSession("session-h", host({
    protocol: "serial",
    hostname: "COM3",
    port: 115200,
    username: "",
    serialConfig: {
      path: "COM3",
      baudRate: 115200,
      byteOrientedBackspace: false,
    },
  }));

  assert.equal(quickSession.serialConfig?.byteOrientedBackspace, false);
  assert.equal(savedHostSession.serialConfig?.byteOrientedBackspace, false);
});

test("workspace append snapshots serial Backspace behavior inherited from a group", () => {
  const savedHost = host({
    protocol: "serial",
    hostname: "COM3",
    port: 115200,
    username: "",
    group: "network/serial",
    serialConfig: prepareSerialConfigForSavedHost({
      path: "COM3",
      baudRate: 115200,
      backspaceBehavior: "default",
    }),
  });
  const effectiveHost = resolveEffectiveTerminalHost({
    host: savedHost,
    groupConfigs: [{ path: "network", backspaceBehavior: "ctrl-h" }],
    proxyProfiles: [],
  });

  const session = createWorkspaceHostTerminalSession("session-1", effectiveHost, "workspace-1");

  assert.equal(session.workspaceId, "workspace-1");
  assert.equal(session.serialConfig?.backspaceBehavior, "ctrl-h");
});

test("host session factories snapshot plugin connection configuration", () => {
  const providerId = "com.example.transport.connection";
  const pluginConnection = {
    providerId,
    authenticationProviderId: "com.example.transport.auth",
    configuration: { endpoint: "gateway.example", tags: ["prod"] },
    credentialId: "credential-reference-1234",
  };
  const pluginHost = host({
    protocol: `plugin:${providerId}`,
    pluginConnection,
  });

  const regular = createHostTerminalSession("session-plugin", pluginHost);
  const workspace = createWorkspaceHostTerminalSession("session-workspace-plugin", pluginHost, "workspace-1");

  assert.equal(regular.protocol, `plugin:${providerId}`);
  assert.deepEqual(regular.pluginConnection, pluginConnection);
  assert.notEqual(regular.pluginConnection, pluginConnection);
  assert.equal(workspace.workspaceId, "workspace-1");
  assert.deepEqual(workspace.pluginConnection, pluginConnection);
  assert.notEqual(workspace.pluginConnection, pluginConnection);
});

test("local sessions preserve intentionally absent display metadata when the saved shell changes", () => {
  const original = host({ protocol: "local", hostname: "localhost", localShell: "/bin/bash" });
  const source = createHostTerminalSession("original-bash", original);
  const edited = { ...original, localShell: "/bin/zsh", localShellName: "Zsh", localShellIcon: "zsh" };
  const copied = resolveTerminalSessionHost({ session: source, hosts: [edited], groupConfigs: [], proxyProfiles: [], localOs: "macos" });
  assert.equal(copied.localShell, "/bin/bash");
  assert.equal(copied.localShellName, "");
  assert.equal(copied.localShellIcon, "");
  const named = createHostTerminalSession("named-zsh", edited);
  assert.equal(named.localShellName, "Zsh");
  assert.equal(named.localShellIcon, "zsh");
});

for (const protocol of ['rdp', 'vnc'] as const) {
  test(protocol + ' picker, session and transport agree for direct, SSH and explicitly untunneled hosts', () => {
    const key = protocol === 'rdp' ? 'rdpConfig' : 'vncConfig';
    const fallback = protocol === 'rdp' ? 3389 : 5900;
    for (const [primary, config, expected, tunnel] of [
      [protocol, { port: 6471 }, 6471, false],
      [protocol, {}, 2233, false],
      ['ssh', { enabled: true }, fallback, true],
      ['ssh', { enabled: true, port: 6472, tunnelViaHostSsh: false }, 6472, false],
    ] as const) {
      const saved = host({ protocol: primary, port: 2233, [key]: config });
      const option = hostChoices(saved).find(o => o.protocol === protocol);
      const session = createRemoteDesktopSession('test', saved, protocol);
      const spec = resolveRemoteDesktopConnectionSpec(saved, protocol);
      assert.equal(option?.port, expected);
      assert.equal(session.port, expected);
      assert.equal(spec.port, expected);
      assert.equal(option?.description.includes('via SSH'), tunnel);
      assert.equal(spec.tunnelViaHostSsh, tunnel);
      if (primary === protocol) assert.deepEqual(createHostTerminalSession('test', saved), session);
      assert.equal(saved.port, 2233);
    }
  });
}

for (const transport of ["mosh", "et"] as const) {
  test("remembering SSH overrides " + transport + " without removing it as a manual option", () => {
    const saved = host({ protocol: "ssh", port: 2200, telnetEnabled: true,
      moshEnabled: transport === "mosh", etEnabled: transport === "et" });
    const selected = applyHostDefaultConnectProtocol(saved, "ssh");
    assert.equal(resolveEffectiveTerminalProtocol(selected), "ssh");
    assert.equal(resolveEffectiveTerminalProtocol(saved), transport);
    assert.equal(hostChoices(selected).find(option => option.protocol === transport)?.port, 2200);
    assert.equal(hostChoices(host({protocol:transport})).some(option => option.protocol === transport), true);
    assert.equal(resolveEffectiveTerminalProtocol(applyHostDefaultConnectProtocol(selected, transport)), transport);
  });
}

function materialize(saved: Host, session: ReturnType<typeof createHostTerminalSession>) {
  return resolveTerminalSessionHost({session, hosts:[saved], groupConfigs:[], proxyProfiles:[], localOs:"windows"});
}

for (const protocol of ["telnet", "rdp", "vnc", "sunshine", "ssh"] as const) {
  test(protocol + " retains the selected port all the way to the transport after vault hydration", () => {
    const saved = host({
      protocol, port: 2201, telnetPort: 2301, rdpConfig: {port:3389}, vncConfig: {port:5900},
      sunshineConfig:{enabled:true,port:47989,defaultConnect:true},
    });
    const dispatch = buildHostForProtocolOverride(saved, protocol, 54321);
    const session = createHostTerminalSession("qa", dispatch.host);
    const restored = materialize(saved, session);
    const actual = protocol === "sunshine" ? getSunshinePort(restored)
      : protocol === "telnet" ? resolveTelnetPort(restored)
      : protocol === "ssh" ? restored.port
      : resolveRemoteDesktopConnectionSpec(restored, protocol).port;
    assert.equal(actual, 54321);
    if (protocol === "ssh" || protocol === "telnet") assert.equal(resolveEffectiveTerminalProtocol(restored), protocol);
    assert.equal(saved.port, 2201);
    assert.equal(saved.sunshineConfig?.port, 47989);
    assert.equal(saved.sunshineConfig?.defaultConnect, true);
  });
}

test("a primary Telnet host keeps its service port separate from the saved SSH port", () => {
  const saved = host({protocol:"telnet",port:2200,telnetPort:2323});
  const session = createHostTerminalSession("telnet",saved);
  assert.equal(session.port, 2323);
  assert.equal(resolveTelnetPort(materialize(saved, session)), 2323);
});

for (const protocol of ["rdp", "vnc"] as const) {
  test(protocol + " override targets the companion service and leaves the tunnel port alone", () => {
    const saved = host({protocol:"ssh",port:2200,rdpConfig:{enabled:true},vncConfig:{enabled:true}});
    const launch = buildHostForProtocolOverride(saved, protocol, 55222);
    const session = createRemoteDesktopSession("desktop",launch.host,protocol);
    const restored = materialize(saved,session);
    assert.equal(restored.port,2200);
    const spec = resolveRemoteDesktopConnectionSpec(restored,protocol);
    assert.equal(spec.port,55222);
    assert.equal(spec.tunnelViaHostSsh,true);
  });
}

test("changing the default to Telnet never promotes the SSH port to the Telnet endpoint", () => {
  for (const port of [undefined, 2324]) {
    const saved = host({ protocol: "ssh", port: 2202, telnetEnabled: true,
      protocols: port ? [{ protocol: "telnet", enabled: true, port }] : undefined });
    const telnet = applyHostDefaultConnectProtocol(saved, "telnet");
    assert.equal(createHostTerminalSession("files", telnet).port, port ?? 23);
    assert.equal(hostChoices(telnet).find(c => c.protocol === "telnet")?.port, port ?? 23);
    assert.equal(applyHostDefaultConnectProtocol(telnet, "ssh").port, 2202);
  }
});

test("an explicit protocol prompt includes manually enabled SSH transports without extra editors", () => {
  for (const protocol of ["mosh", "et"] as const) {
    const saved = host({ protocol: "ssh", port: 2202, connectProtocolBehavior: "ask",
      protocols: [{ protocol, enabled: true, port: 2203 }] });
    assert(shouldPromptHostProtocolOnConnect(saved));
    const settings = hostProtocolSettings(saved);
    assert.equal(settings.count, 1);
    assert.equal(settings.behavior, "ask");
    assert.deepEqual(settings.choices, ["ssh", protocol]);
    const automatic = hostProtocolSettings(applyHostDefaultConnectProtocol(saved, protocol));
    assert.equal(automatic.editor, "ssh");
    assert.equal(automatic.behavior, protocol);
    const remembered = applyHostDefaultConnectProtocol(saved, protocol);
    assert.equal(createHostTerminalSession("auto", remembered).port, 2203);
    const once = buildHostForProtocolOverride(remembered, protocol, 2211);
    assert.equal(createHostTerminalSession("once", once.host).port, 2211);
    assert.equal(remembered.port, 2202);
    assert.equal(remembered.protocols?.[0].port, 2203);
    assert.equal(shouldPromptHostProtocolOnConnect({ ...saved, connectProtocolBehavior: undefined }), false);
  }
});
