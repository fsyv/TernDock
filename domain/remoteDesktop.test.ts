import assert from 'node:assert/strict';
import test from 'node:test';
import type { Host, Identity } from './models';
import {
  buildStandaloneRdpHost,
  buildStandaloneVncHost,
  classifyNetworkQualityTier,
  computeMonitorLayoutEntries,
  computeMonitorVirtualBounds,
  resolveRdpViewport,
  DEFAULT_RDP_PORT,
  DEFAULT_RDP_RESOLUTION_MODE,
  DEFAULT_VNC_PORT,
  formatBandwidthBps,
  formatStandardRdpSecurityBadge,
  formatVncDisplayNumber,
  getAvailableRemoteDesktopProtocols,
  getHostProtocolPort,
  buildHostForProtocolOverride,
  hasCompanionRdp,
  hasCompanionVnc,
  hasValidRdpFixedResolution,
  initialRemoteDesktopAction,
  parseRdpDimensionDraft,
  isRdpProtocol,
  isRemoteDesktopProtocol,
  isVncProtocol,
  mapViewportToVirtualDesktopCoords,
  normalizeRdpConfig,
  normalizeVncConfig,
  parseVncPortOrDisplay,
  RDP_RESOLUTION_PRESETS,
  resolveEffectiveRdpSecurityMode,
  resolveNextRdpAutoFallback,
  resolveRemoteDesktopConnectionSpec,
  windowsSignInSpec,
  resolveRemoteDesktopDisconnectHint,
  sanitizeRdpConfig,
  sanitizeVncConfig,
  splitWindowsUserDomain,
} from './remoteDesktop';

test('RDP restores a disconnected tab on every client without taking over the console or prompting', () => {
  const saved = { protocol: 'rdp' as const, username: 'user', needsPasswordPrompt: false };
  const missing = { ...saved, needsPasswordPrompt: true };
  for (const spec of [saved, missing, { ...saved, username: '' }]) {
    assert.equal(initialRemoteDesktopAction(spec, true), 'wait');
    assert.equal(initialRemoteDesktopAction(spec, false), spec === saved ? 'connect' : 'prompt');
  }
  assert.equal(initialRemoteDesktopAction({ ...missing, protocol: 'vnc' }, true), 'connect');
});

test('RDP explains an empty socket close without hiding explicit reasons or changing VNC', () => {
  const raw = 'read frame: WebSocket Closed: code: 1005, reason:';
  const wasm = raw.replace('read frame:', '[read frame by hint] custom error:');
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', wasm, false), 'transportClosed');
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', wasm + ' Access denied', false), null);
  assert.equal(resolveRemoteDesktopDisconnectHint('vnc', wasm, false), null);
  for (const currentStage of ['none', 'tls'] as const) {
    assert.equal(resolveNextRdpAutoFallback({
      configuredMode: 'auto', currentStage, isNegotiationFailure: true, errorMessage: wasm,
    }), null);
  }
  for (const isMac of [true, false]) {
    assert.equal(resolveRemoteDesktopDisconnectHint('rdp', raw, isMac), 'transportClosed');
    assert.equal(resolveRemoteDesktopDisconnectHint('rdp', raw.replace('1005', '1006'), isMac), 'transportClosed');
    assert.equal(resolveRemoteDesktopDisconnectHint('vnc', raw, isMac), null);
    assert.equal(resolveRemoteDesktopDisconnectHint('rdp', raw + ' Access denied', isMac), null);
    assert.equal(resolveRemoteDesktopDisconnectHint('rdp', raw.replace('1005', '1008'), isMac), null);
  }
});

test('RDP recognizes a displaced session on every client and restricts the local network hint to macOS', () => {
  const unreachable = 'received an RDCleanPath error: target unreachable (code 103)';
  const displaced = 'Another user connected to the server, forcing the disconnection of the current connection.';
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', unreachable, true), 'macLocalNetwork');
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', displaced, true), 'otherUser');
  const fromWindows = '[Protocol independent error] ' + displaced;
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', fromWindows, false), 'otherUser');
  assert.equal(resolveRemoteDesktopDisconnectHint('rdp', unreachable, false), null);
  for (const error of [unreachable, displaced, fromWindows]) {
    assert.equal(resolveRemoteDesktopDisconnectHint('vnc', error, true), null);
    assert.equal(resolveRemoteDesktopDisconnectHint('vnc', error, false), null);
  }
  for (const error of [
    null, 'target unreachable', 'connection failed (code 103)', 'Another user connected',
    unreachable.replace('103', '1030'), 'RDCleanPath error: DNS resolution failed (code 104)',
    'RDCleanPath error: TLS handshake failed (code 105)',
  ]) {
    assert.equal(resolveRemoteDesktopDisconnectHint('rdp', error, true), null);
  }
});

test('protocol predicates identify VNC and RDP accurately', () => {
  assert.equal(isVncProtocol('vnc'), true);
  assert.equal(isVncProtocol('VNC'), true);
  assert.equal(isVncProtocol('rdp'), false);
  assert.equal(isRdpProtocol('rdp'), true);
  assert.equal(isRdpProtocol('RDP'), true);
  assert.equal(isRdpProtocol('vnc'), false);
  assert.equal(isRemoteDesktopProtocol('vnc'), true);
  assert.equal(isRemoteDesktopProtocol('rdp'), true);
  assert.equal(isRemoteDesktopProtocol('ssh'), false);
  assert.equal(isRemoteDesktopProtocol(undefined), false);
});

test('companion desktop predicates and available protocol list respect primary and host type', () => {
  const sshHost: Host = {
    id: 'h1',
    label: 'Linux Workstation',
    hostname: '10.0.0.10',
    username: 'alice',
    tags: [],
    os: 'linux',
    protocol: 'ssh',
    rdpConfig: { enabled: true, port: 3389 },
    vncConfig: { enabled: true, port: 5901 },
  };
  assert.equal(hasCompanionRdp(sshHost), true);
  assert.equal(hasCompanionVnc(sshHost), true);
  assert.deepEqual(getAvailableRemoteDesktopProtocols(sshHost), ['rdp', 'vnc']);

  const standaloneRdp = buildStandaloneRdpHost({ hostname: '10.0.0.20', rdpConfig: { enabled: true } });
  assert.equal(hasCompanionRdp(standaloneRdp), false);
  assert.equal(hasCompanionVnc(standaloneRdp), false);
  assert.deepEqual(getAvailableRemoteDesktopProtocols(standaloneRdp), ['rdp']);

  const localWithStaleConfig: Host = {
    id: 'local-1',
    label: 'Local',
    hostname: 'localhost',
    username: '',
    tags: [],
    os: 'macos',
    protocol: 'local',
    vncConfig: { enabled: true },
    rdpConfig: { enabled: true },
  };
  assert.equal(hasCompanionVnc(localWithStaleConfig), false);
  assert.equal(hasCompanionRdp(localWithStaleConfig), false);
  assert.deepEqual(getAvailableRemoteDesktopProtocols(localWithStaleConfig), []);
});

test('parseVncPortOrDisplay converts :0..:99 and 0..99 display numbers to 5900+N and validates TCP ports', () => {
  assert.equal(parseVncPortOrDisplay(':0'), 5900);
  assert.equal(parseVncPortOrDisplay(':1'), 5901);
  assert.equal(parseVncPortOrDisplay(':99'), 5999);
  assert.equal(parseVncPortOrDisplay('0'), 5900);
  assert.equal(parseVncPortOrDisplay('5'), 5905);
  assert.equal(parseVncPortOrDisplay(0), 5900);
  assert.equal(parseVncPortOrDisplay(99), 5999);
  assert.equal(parseVncPortOrDisplay(5900), 5900);
  assert.equal(parseVncPortOrDisplay('5902'), 5902);
  assert.equal(parseVncPortOrDisplay('65535'), 65535);
  assert.equal(parseVncPortOrDisplay(':100'), null);
  assert.equal(parseVncPortOrDisplay('-1'), null);
  assert.equal(parseVncPortOrDisplay(65536), null);
  assert.equal(parseVncPortOrDisplay(''), null);
  assert.equal(parseVncPortOrDisplay('abc'), null);

  assert.equal(formatVncDisplayNumber(5900), ':0');
  assert.equal(formatVncDisplayNumber(5901), ':1');
  assert.equal(formatVncDisplayNumber(5999), ':99');
  assert.equal(formatVncDisplayNumber(6000), null);
});

test('splitWindowsUserDomain splits only on backslash and preserves JumpServer user|uuid and UPNs verbatim', () => {
  assert.deepEqual(splitWindowsUserDomain('CORP\\Administrator'), {
    domain: 'CORP',
    username: 'Administrator',
  });
  assert.deepEqual(splitWindowsUserDomain('.\\localuser'), {
    domain: '.',
    username: 'localuser',
  });
  assert.deepEqual(
    splitWindowsUserDomain('alice|550e8400-e29b-41d4-a716-446655440000'),
    {
      domain: '',
      username: 'alice|550e8400-e29b-41d4-a716-446655440000',
    },
  );
  assert.deepEqual(
    splitWindowsUserDomain('alice@corp.example.com'),
    {
      domain: '',
      username: 'alice@corp.example.com',
    },
  );
  assert.deepEqual(
    splitWindowsUserDomain('CORP\\alice', 'OVERRIDE'),
    {
      domain: 'OVERRIDE',
      username: 'alice',
    },
  );
  assert.deepEqual(
    splitWindowsUserDomain('alice|token-id', 'CORP'),
    {
      domain: 'CORP',
      username: 'alice|token-id',
    },
  );
});

test('sanitize and normalize configs enforce zero-password invariant and clamp numeric options', () => {
  const dirtyRdp = {
    port: 3390,
    domain: 'CORP',
    password: 'MUST-NEVER-BE-STORED',
    width: 99999,
    height: 100,
    colorDepth: 32,
    securityMode: 'nla',
    loadBalanceInfo: 'tsv://MS Terminal Services Plugin.1.Desktop',
  } as Record<string, unknown>;
  const sanitizedRdp = sanitizeRdpConfig(dirtyRdp);
  assert.equal('password' in (sanitizedRdp ?? {}), false);
  assert.equal(sanitizedRdp?.port, 3390);
  assert.equal(sanitizedRdp?.width, 8192);
  assert.equal(sanitizedRdp?.height, 200);

  const normalizedRdp = normalizeRdpConfig(dirtyRdp);
  assert.equal('password' in normalizedRdp, false);
  assert.equal(normalizedRdp.port, 3390);
  assert.equal(normalizedRdp.audioEnabled, true);
  assert.equal(normalizedRdp.clipboardSync, true);
  assert.equal(normalizedRdp.clipboardFilesEnabled, true);

  const dirtyVnc = {
    port: 5902,
    password: 'MUST-NEVER-BE-STORED',
    quality: 15,
    compressionLevel: -4,
    scalingMode: 'dynamic',
    viewOnly: true,
  } as Record<string, unknown>;
  const sanitizedVnc = sanitizeVncConfig(dirtyVnc);
  assert.equal('password' in (sanitizedVnc ?? {}), false);
  assert.equal(sanitizedVnc?.quality, 9);
  assert.equal(sanitizedVnc?.compressionLevel, 0);

  const normalizedVnc = normalizeVncConfig(dirtyVnc);
  assert.equal('password' in normalizedVnc, false);
  assert.equal(normalizedVnc.port, 5902);
  assert.equal(normalizedVnc.quality, 9);
  assert.equal(normalizedVnc.compressionLevel, 0);
  assert.equal(normalizedVnc.sharedSession, true);
});

test('standalone VNC and RDP host builders satisfy cross-client iOS sync invariants', () => {
  const rdpHost = buildStandaloneRdpHost({
    id: 'rdp-1',
    hostname: '10.0.0.5',
    password: 'secret',
    createdAt: 100,
  });
  assert.equal(rdpHost.protocol, 'rdp');
  assert.equal(rdpHost.username, '');
  assert.equal(rdpHost.os, 'windows');
  assert.equal(rdpHost.port, DEFAULT_RDP_PORT);
  assert.deepEqual(rdpHost.tags, []);
  assert.equal(rdpHost.authMethod, 'password');
  assert.equal(rdpHost.password, 'secret');
  assert.equal('password' in (rdpHost.rdpConfig ?? {}), false);

  const vncHost = buildStandaloneVncHost({
    id: 'vnc-1',
    hostname: '10.0.0.9',
    password: 'vnc-secret',
    createdAt: 200,
  });
  assert.equal(vncHost.protocol, 'vnc');
  assert.equal(vncHost.username, '');
  assert.equal(vncHost.os, 'linux');
  assert.equal(vncHost.port, DEFAULT_VNC_PORT);
  assert.deepEqual(vncHost.tags, []);
  assert.equal(vncHost.authMethod, 'password');
  assert.equal(vncHost.password, 'vnc-secret');
  assert.equal('password' in (vncHost.vncConfig ?? {}), false);
});

test('Windows sign-in is explicit, uses TLS and sends no saved desktop credentials', () => {
  const host = buildStandaloneRdpHost({ hostname: 'example.test', rdpConfig: { enabled: true } });
  const spec = { ...resolveRemoteDesktopConnectionSpec(host, 'rdp', []),
    username: 'user', password: 'saved', domain: 'domain', identityId: 'saved-id' };
  const interactive = windowsSignInSpec(spec);
  assert.ok(interactive);
  assert.equal(interactive.rdpConfig?.securityMode, 'tls');
  assert.equal(interactive.rdpConfig?.ignoreCertErrors, false);
  assert.deepEqual([interactive.username, interactive.domain, interactive.password], ['', '', '']);
  assert.equal(interactive.identityId, undefined);
  assert.equal(spec.password, 'saved');
  assert.equal(spec.rdpConfig?.securityMode, 'auto');
  for (const override of [{ securityMode: 'nla' }, { securityMode: 'rdp' },
    { remoteApplicationMode: true }, { loadBalanceInfo: 'broker' }] as const) {
    assert.equal(windowsSignInSpec({ ...spec, rdpConfig: { ...spec.rdpConfig!, ...override } }), null);
  }
});

test('resolveRemoteDesktopConnectionSpec resolves standalone and companion credentials and SSH tunneling', () => {
  const rdpIdentity: Identity = {
    id: 'id-win',
    label: 'Windows Admin',
    username: 'Administrator',
    domain: 'ACME',
    authMethod: 'password',
    password: 'id-password',
    created: 1,
  };

  // Standalone RDP with Identity
  const standaloneRdp = buildStandaloneRdpHost({
    id: 'win-1',
    label: 'Win Box',
    hostname: '10.1.0.5',
    port: 3390,
    identityId: 'id-win',
  });
  const standaloneSpec = resolveRemoteDesktopConnectionSpec(standaloneRdp, 'rdp', [rdpIdentity]);
  assert.equal(standaloneSpec.isCompanion, false);
  assert.equal(standaloneSpec.tunnelViaHostSsh, false);
  assert.equal(standaloneSpec.hostname, '10.1.0.5');
  assert.equal(standaloneSpec.port, 3390);
  assert.equal(standaloneSpec.username, 'Administrator');
  assert.equal(standaloneSpec.domain, 'ACME');
  assert.equal(standaloneSpec.password, 'id-password');
  assert.equal(standaloneSpec.credentialSource, 'identity');
  assert.equal(standaloneSpec.needsPasswordPrompt, false);

  // Companion VNC on SSH host defaults to tunneling via SSH to 127.0.0.1
  const sshHostWithCompanion: Host = {
    id: 'linux-1',
    label: 'Dev Box',
    hostname: 'dev.example.com',
    port: 22,
    username: 'dev',
    password: 'ssh-password',
    tags: [],
    os: 'linux',
    protocol: 'ssh',
    vncConfig: {
      enabled: true,
      port: 5901,
    },
    rdpConfig: {
      enabled: true,
      port: 3389,
      useHostCredentials: true,
      tunnelViaHostSsh: false,
    },
  };

  const companionVncSpec = resolveRemoteDesktopConnectionSpec(sshHostWithCompanion, 'vnc', [rdpIdentity]);
  assert.equal(companionVncSpec.isCompanion, true);
  assert.equal(companionVncSpec.tunnelViaHostSsh, true);
  assert.equal(companionVncSpec.hostname, '127.0.0.1');
  assert.equal(companionVncSpec.hostHostname, 'dev.example.com');
  assert.equal(companionVncSpec.port, 5901);
  assert.equal(companionVncSpec.password, undefined);
  assert.equal(companionVncSpec.credentialSource, 'prompt');
  assert.equal(companionVncSpec.needsPasswordPrompt, true);

  const companionRdpSpec = resolveRemoteDesktopConnectionSpec(sshHostWithCompanion, 'rdp', [rdpIdentity]);
  assert.equal(companionRdpSpec.isCompanion, true);
  assert.equal(companionRdpSpec.tunnelViaHostSsh, false);
  assert.equal(companionRdpSpec.hostname, 'dev.example.com');
  assert.equal(companionRdpSpec.username, 'dev');
  assert.equal(companionRdpSpec.password, 'ssh-password');
  assert.equal(companionRdpSpec.credentialSource, 'host');
  assert.equal(companionRdpSpec.needsPasswordPrompt, false);
});

test('sanitizeRdpConfig preserves portable multiMonitorMode and strips local path fields', () => {
  const sanitized = sanitizeRdpConfig({
    multiMonitorMode: 'dual',
    sharedFolders: [{ path: '/Users/alice/secret', name: 'Secret' }],
    localPath: '/tmp/nope',
  });
  assert.equal(sanitized?.multiMonitorMode, 'dual');
  assert.equal('sharedFolders' in (sanitized ?? {}), false);
  assert.equal('localPath' in (sanitized ?? {}), false);

  const invalidMode = sanitizeRdpConfig({ multiMonitorMode: 'quad' });
  assert.equal(invalidMode, undefined);
});

test('RDP_RESOLUTION_PRESETS contains expected standard presets', () => {
  assert.deepEqual(
    RDP_RESOLUTION_PRESETS.map((p) => `${p.width}x${p.height}`),
    ['2560x1440', '1920x1080', '1600x900', '1440x900', '1366x768', '1280x800', '1280x720'],
  );
});

test('RDP defaults to dynamic size and device pixels unless high DPI is disabled', () => {
  assert.equal(DEFAULT_RDP_RESOLUTION_MODE, 'dynamic');
  const viewport = { paneWidth: 1280, paneHeight: 720, dpr: 1.5 };
  const [scaled] = computeMonitorLayoutEntries('single', viewport);
  const [unscaled] = computeMonitorLayoutEntries('single', { ...viewport, highDpi: false });
  assert.deepEqual([scaled.width, scaled.height, scaled.scaleFactor], [1920, 1080, 150]);
  assert.deepEqual([unscaled.width, unscaled.height, unscaled.scaleFactor], [1280, 720, 100]);
});

test('computeMonitorLayoutEntries produces normalized even-width non-overlapping layouts with primary at (0,0)', () => {
  const single = computeMonitorLayoutEntries('single', {
    paneWidth: 1281,
    paneHeight: 801,
    dpr: 2,
    highDpi: true,
  });
  assert.equal(single.length, 1);
  assert.equal(single[0].left, 0);
  assert.equal(single[0].top, 0);
  assert.equal(single[0].width % 2, 0);
  assert.equal(single[0].height % 2, 0);
  assert.equal(single[0].isPrimary, true);
  assert.equal(single[0].scaleFactor, 200);

  const dual = computeMonitorLayoutEntries('dual', {
    paneWidth: 1280,
    paneHeight: 720,
    dpr: 1,
    highDpi: false,
  });
  assert.equal(dual.length, 2);
  assert.deepEqual(dual[0], { left: 0, top: 0, width: 1280, height: 720, isPrimary: true, scaleFactor: 100 });
  assert.deepEqual(dual[1], { left: 1280, top: 0, width: 1280, height: 720, isPrimary: false, scaleFactor: 100 });

  // maxMonitors = 1 clamps dual back to single
  const clamped = computeMonitorLayoutEntries('dual', {
    paneWidth: 1280,
    paneHeight: 720,
    maxMonitors: 1,
  });
  assert.equal(clamped.length, 1);

  // all-local with secondary monitor to the left of primary normalizes primary to (0,0) and keeps adjacency
  const allLocal = computeMonitorLayoutEntries('all-local', {
    paneWidth: 1280,
    paneHeight: 800,
    highDpi: false,
    localDisplays: [
      { left: -1920, top: 0, width: 1920, height: 1080, scaleFactor: 1, isPrimary: false },
      { left: 0, top: 0, width: 2560, height: 1440, scaleFactor: 2, isPrimary: true },
    ],
  });
  assert.equal(allLocal.length, 2);
  const primary = allLocal.find((m) => m.isPrimary)!;
  const secondary = allLocal.find((m) => !m.isPrimary)!;
  assert.equal(primary.left, 0);
  assert.equal(primary.top, 0);
  assert.equal(secondary.left + secondary.width, primary.left);
  assert.equal(primary.width % 2, 0);
  assert.equal(secondary.width % 2, 0);

  const bounds = computeMonitorVirtualBounds(allLocal)!;
  assert.equal(bounds.width, 1920 + 2560);
  assert.equal(bounds.height, 1440);
  assert.equal(bounds.monitorRects[0].left, 0);
  assert.equal(bounds.monitorRects[1].left, 1920);
});

test('RDP matches physical display edges above and left of a fractional DPI primary', () => {
  const localDisplays = [
    { left: -804, top: 160, width: 804, height: 1280, scaleFactor: 1.5,
      pixelBounds: { left: -1206, top: 240, width: 1206, height: 1920 } },
    { left: 0, top: -1440, width: 2560, height: 1440, scaleFactor: 1,
      pixelBounds: { left: 0, top: -1440, width: 2560, height: 1440 } },
    { left: 0, top: 0, width: 1707, height: 960, scaleFactor: 2.25, isPrimary: true,
      pixelBounds: { left: 0, top: 0, width: 3840, height: 2160 } },
  ];
  const options = { paneWidth: 1280, paneHeight: 720, localDisplays };
  const actual = computeMonitorLayoutEntries('all-local', options);
  assert.deepEqual(actual, [
    { left: -1206, top: 240, width: 1206, height: 1920, scaleFactor: 150, isPrimary: false },
    { left: 0, top: -1440, width: 2560, height: 1440, scaleFactor: 100, isPrimary: false },
    { left: 0, top: 0, width: 3840, height: 2160, scaleFactor: 225, isPrimary: true },
  ]);
  assert.deepEqual(resolveRdpViewport({ width: 5046, height: 3600 }, actual, 2),
    { left: 1206, top: 1440, width: 3840, height: 2160 });
  const logical = computeMonitorLayoutEntries('all-local', { ...options, highDpi: false });
  assert.deepEqual(logical.map(m => [m.left, m.top, m.scaleFactor]),
    [[-804, 106, 100], [0, -1440, 100], [0, 0, 100]]);
});

test('RDP preserves portrait aspect and bounds a row after an intermediate monitor disappears', () => {
  const localDisplays = [
    { left: 0, top: 0, width: 2160, height: 3840, isPrimary: true },
    { left: 4000, top: 0, width: 3840, height: 2160 },
    { left: 7840, top: 0, width: 3840, height: 2160 },
    { left: 11680, top: 0, width: 200, height: 500 },
  ];
  const options = { paneWidth: 1280, paneHeight: 720, localDisplays };
  const [portrait] = computeMonitorLayoutEntries('all-local', { ...options, localDisplays: localDisplays.slice(0, 1) });
  assert.deepEqual([portrait.width, portrait.height], [2160, 3840]);
  const stacked = computeMonitorLayoutEntries('all-local', {
    ...options,
    localDisplays: [0, 3840, 7680].map((top, i) => ({ ...localDisplays[0], top, isPrimary: i === 1 })),
  });
  assert.ok(stacked.every(s => s.left === 0));
  assert.equal(stacked[0].top + stacked[0].height, 0);
  assert.equal(stacked[2].top, stacked[1].height);
  assert.ok(computeMonitorVirtualBounds(stacked)!.height <= 8192);
  const layout = computeMonitorLayoutEntries('all-local', options);
  const bounds = computeMonitorVirtualBounds(layout)!;
  assert.ok(bounds.width <= 8192 && bounds.height <= 8192);
  for (const [index, monitor] of layout.entries()) {
    assert.ok(monitor.width >= 200 && monitor.width % 2 === 0);
    if (index > 0) assert.equal(monitor.left, layout[index - 1].left + layout[index - 1].width);
  }
});

test('classifyNetworkQualityTier and formatBandwidthBps format telemetry accurately', () => {
  assert.equal(classifyNetworkQualityTier(null), 'unknown');
  assert.equal(classifyNetworkQualityTier(undefined), 'unknown');
  assert.equal(classifyNetworkQualityTier(-5), 'unknown');
  assert.equal(classifyNetworkQualityTier(12), 'excellent');
  assert.equal(classifyNetworkQualityTier(39.9), 'excellent');
  assert.equal(classifyNetworkQualityTier(40), 'good');
  assert.equal(classifyNetworkQualityTier(99), 'good');
  assert.equal(classifyNetworkQualityTier(100), 'fair');
  assert.equal(classifyNetworkQualityTier(199), 'fair');
  assert.equal(classifyNetworkQualityTier(200), 'poor');
  assert.equal(classifyNetworkQualityTier(550), 'poor');

  assert.equal(formatBandwidthBps(0), '0 B/s');
  assert.equal(formatBandwidthBps(-10), '0 B/s');
  assert.equal(formatBandwidthBps(512), '512 B/s');
  assert.equal(formatBandwidthBps(12.4 * 1024), '12.4 KB/s');
  assert.equal(formatBandwidthBps(3.2 * 1024 * 1024), '3.2 MB/s');
});

test('RDP monitor pixels share rounded edges after scaling and translating a negative origin', () => {
  const layout = [0, -1920].map(left => ({
    left, top: 0, width: 1920, height: 1080, scaleFactor: 100, isPrimary: left === 0,
  }));
  const framebuffer = { width: 2731, height: 768 };
  assert.deepEqual(resolveRdpViewport(framebuffer, layout, 1), { left: 0, top: 0, width: 1366, height: 768 });
  assert.deepEqual(resolveRdpViewport(framebuffer, layout, 0), { left: 1366, top: 0, width: 1365, height: 768 });
  const stacked = [layout[0], { ...layout[1], left: 0, top: -1080 }];
  assert.deepEqual(resolveRdpViewport(framebuffer, stacked, 0), { left: 0, top: 384, width: 2731, height: 384 });
  assert.deepEqual(resolveRdpViewport(framebuffer, [], 'all'), { left: 0, top: 0, ...framebuffer });
  assert.equal(resolveRdpViewport(framebuffer, layout, 2), null);
  assert.equal(resolveRdpViewport(framebuffer, [layout[0]], 0), null);
  assert.equal(resolveRdpViewport({ width: 0, height: 768 }, layout, 1), null);
});

test('mapViewportToVirtualDesktopCoords maps full view and cropped single-monitor view accurately', () => {
  const rect = { left: 100, top: 50, width: 1000, height: 500 };
  const virtualSize = { width: 3840, height: 1080 };

  // Full view (no activeMonitorRect): midpoint maps to center of 3840x1080
  assert.deepEqual(
    mapViewportToVirtualDesktopCoords(600, 300, rect, virtualSize, null),
    { x: 1920, y: 540 },
  );

  // Monitor 1 pixels: [0..1919, 0..1079]
  assert.deepEqual(
    mapViewportToVirtualDesktopCoords(600, 300, rect, virtualSize, { left: 0, top: 0, width: 1920, height: 1080 }),
    { x: 960, y: 540 },
  );

  // Monitor 2 pixels: [1920..3839, 0..1079]
  assert.deepEqual(
    mapViewportToVirtualDesktopCoords(600, 300, rect, virtualSize, { left: 1920, top: 0, width: 1920, height: 1080 }),
    { x: 2880, y: 540 },
  );

  // Edge clamping
  assert.deepEqual(
    mapViewportToVirtualDesktopCoords(1200, 600, rect, virtualSize, { left: 1920, top: 0, width: 1920, height: 1080 }),
    { x: 3839, y: 1079 },
  );
});

test('a captured drag stays on the visible monitor when released at or beyond its edges', () => {
  const rect = { left: 100, top: 50, width: 960, height: 540 };
  const desktop = { width: 3840, height: 2160 };
  const first = { left: 0, top: 0, width: 1920, height: 1080 };
  for (const offset of [-0.1, 0, 100]) {
    assert.deepEqual(
      mapViewportToVirtualDesktopCoords(1060 + offset, 590 + offset, rect, desktop, first),
      { x: 1919, y: 1079 },
    );
  }
  const last = { ...first, left: 1920, top: 1080 };
  assert.deepEqual(mapViewportToVirtualDesktopCoords(0, 0, rect, desktop, last), { x: 1920, y: 1080 });
});

test('scaled monitor edges meet at a shared pixel boundary and stay inside the framebuffer', () => {
  const rect = { left: 0, top: 0, width: 800, height: 600 };
  const desktop = { width: 2560, height: 1440 };
  const slice = { left: 512.4, top: 120.4, width: 853.4, height: 719.4 };
  assert.deepEqual(mapViewportToVirtualDesktopCoords(801, 601, rect, desktop, slice), { x: 1365, y: 839 });
  const next = { ...slice, left: slice.left + slice.width, top: slice.top + slice.height };
  assert.deepEqual(mapViewportToVirtualDesktopCoords(-1, -1, rect, desktop, next), { x: 1366, y: 840 });
  assert.deepEqual(mapViewportToVirtualDesktopCoords(801, 601, rect, desktop, next), { x: 2218, y: 1439 });
});

test('fixed RDP resolution validation rejects invalid drafts before sanitization', () => {
  const config = { resolutionMode: 'fixed' as const, width: 1920, height: 1080 };
  for (const value of ['', ' ', '19', '192', '199', '8193', '3840.5', 'abc', 'Infinity']) {
    assert.equal(parseRdpDimensionDraft(value), undefined, value);
    assert.equal(hasValidRdpFixedResolution(config, { width: value }), false, value);
    assert.equal(hasValidRdpFixedResolution(config, { height: value }), false, value);
  }
  for (const value of ['200', '3840', '8192']) {
    assert.equal(parseRdpDimensionDraft(value), Number(value));
    assert.equal(hasValidRdpFixedResolution(config, { width: value, height: value }), true);
  }
  for (const dimension of [192, 8193, 3840.5, NaN]) {
    assert.equal(hasValidRdpFixedResolution({ ...config, width: dimension }), false);
    assert.equal(hasValidRdpFixedResolution({ ...config, height: dimension }), false);
  }
  assert.equal(hasValidRdpFixedResolution(config), true);
  assert.equal(hasValidRdpFixedResolution({ resolutionMode: 'fixed' }), true);
  for (const resolutionMode of ['dynamic', 'fit'] as const) {
    assert.equal(hasValidRdpFixedResolution({ ...config, resolutionMode }, { width: '' }), true);
  }
});

test('RDP auto-fallback steps NLA -> TLS -> Standard RDP safely without downgrading explicit modes', () => {
  assert.equal(resolveEffectiveRdpSecurityMode('auto', 'none'), 'auto');
  assert.equal(resolveEffectiveRdpSecurityMode('auto', 'tls'), 'tls');
  assert.equal(resolveEffectiveRdpSecurityMode('auto', 'rdp'), 'rdp');
  assert.equal(resolveEffectiveRdpSecurityMode('nla', 'rdp'), 'nla');
  assert.equal(resolveEffectiveRdpSecurityMode('tls', 'rdp'), 'tls');

  // Generic negotiation failure steps none -> tls -> rdp -> null
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: true,
      errorMessage: 'server requires TLS without CredSSP',
    }),
    'tls',
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'tls',
      isNegotiationFailure: true,
      errorMessage: 'negotiation failure',
    }),
    'rdp',
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'rdp',
      isNegotiationFailure: true,
      errorMessage: 'negotiation failure',
    }),
    null,
  );

  // Server explicitly advertising Standard-RDP-only jumps straight to 'rdp'
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: true,
      errorMessage: '[negotiation failure] server only supports Standard RDP Security',
    }),
    'rdp',
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: true,
      errorMessage: 'SSL_NOT_ALLOWED_BY_SERVER',
    }),
    'rdp',
  );

  // IronRDP ConnectionInitiationWaitConfirm returns ConnectorErrorKind::Reason
  // (IronErrorKind::General -> isNegotiationFailure: false) when a server like xrdp
  // selects PROTOCOL_RDP (STANDARD_RDP_SECURITY) in X.224 Connection Confirm.
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: false,
      errorMessage:
        '[Initiation] reason: client advertised SSL | HYBRID | HYBRID_EX, but server selected STANDARD_RDP_SECURITY',
    }),
    'rdp',
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'tls',
      isNegotiationFailure: false,
      errorMessage:
        '[Initiation] reason: client advertised SSL, but server selected STANDARD_RDP_SECURITY',
    }),
    'rdp',
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'rdp',
      isNegotiationFailure: false,
      errorMessage:
        '[Initiation] reason: client advertised SSL | HYBRID | HYBRID_EX, but server selected STANDARD_RDP_SECURITY',
    }),
    null,
  );
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: true,
      errorMessage:
        '[Initiation] reason: client advertised SSL | HYBRID | HYBRID_EX, but server selected STANDARD_RDP_SECURITY',
    }),
    'rdp',
  );

  // Explicit modes must never auto-downgrade even on STANDARD_RDP_SECURITY mismatch
  for (const explicitMode of ['nla', 'tls', 'rdp'] as const) {
    assert.equal(
      resolveNextRdpAutoFallback({
        configuredMode: explicitMode,
        currentStage: 'none',
        isNegotiationFailure: true,
        errorMessage: 'server only supports Standard RDP Security',
      }),
      null,
      `explicit ${explicitMode} must not fallback on NegotiationFailure`,
    );
    assert.equal(
      resolveNextRdpAutoFallback({
        configuredMode: explicitMode,
        currentStage: 'none',
        isNegotiationFailure: false,
        errorMessage:
          '[Initiation] reason: client advertised SSL | HYBRID | HYBRID_EX, but server selected STANDARD_RDP_SECURITY',
      }),
      null,
      `explicit ${explicitMode} must not fallback on initiation mismatch`,
    );
  }

  // Auth errors and non-negotiation general errors must never fallback
  assert.equal(
    resolveNextRdpAutoFallback({
      configuredMode: 'auto',
      currentStage: 'none',
      isNegotiationFailure: false,
      isAuthError: true,
      errorMessage:
        '[Initiation] reason: client advertised SSL | HYBRID | HYBRID_EX, but server selected STANDARD_RDP_SECURITY',
    }),
    null,
  );
  for (const nonNegotiationMessage of [
    'wrong password',
    'TLS certificate rejected',
    'network timeout',
    'read frame: [TPKT version] unsupported version (251) at offset 1',
    '[Initiation] reason: client advertised HYBRID, but server selected SSL',
  ]) {
    assert.equal(
      resolveNextRdpAutoFallback({
        configuredMode: 'auto',
        currentStage: 'none',
        isNegotiationFailure: false,
        errorMessage: nonNegotiationMessage,
      }),
      null,
      `must not fallback on non-negotiation error: ${nonNegotiationMessage}`,
    );
  }
});

test('formatStandardRdpSecurityBadge formats RC4/FIPS/Unencrypted labels and hides TLS', () => {
  assert.equal(formatStandardRdpSecurityBadge(null), null);
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: false, encrypted: true, method: 'tls', level: 'enhanced' }),
    null,
  );
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: true, encrypted: true, method: 'rc4-128', level: 'client-compatible' }),
    'RC4-128',
  );
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: true, encrypted: true, method: 'rc4-56', level: 'client-compatible' }),
    'RC4-56',
  );
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: true, encrypted: true, method: 'rc4-40', level: 'low' }),
    'RC4-40',
  );
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: true, encrypted: true, method: 'fips', level: 'fips' }),
    'FIPS',
  );
  assert.equal(
    formatStandardRdpSecurityBadge({ standardRdp: true, encrypted: false, method: 'none', level: 'none' }),
    'Unencrypted',
  );
});

test('connecting from the host editor keeps the SSH tunnel and uses the selected service port', () => {
  const host: Host = {
    id: 'office', label: 'Office', hostname: 'office.example', os: 'windows', username: 'dev',
    protocol: 'ssh', port: 2222, tags: [], telnetPort: 2323,
    rdpConfig: { enabled: true, port: 33891, tunnelViaHostSsh: true },
    vncConfig: { enabled: true }, sunshineConfig: { enabled: true, port: 47990, defaultConnect: true },
  };
  assert.equal(getHostProtocolPort(host, 'ssh'), 2222);
  assert.equal(getHostProtocolPort(host, 'vnc'), DEFAULT_VNC_PORT);
  assert.equal(getHostProtocolPort(host, 'telnet'), 2323);
  assert.equal(getHostProtocolPort(host, 'sunshine'), 47990);
  const result = buildHostForProtocolOverride(host, 'rdp', getHostProtocolPort(host, 'rdp'));
  assert.equal(result.mode, 'remoteDesktop');
  assert.equal(result.host.port, 2222);
  assert.equal(result.host.rdpConfig?.port, 33891);
  assert.equal(result.host.rdpConfig?.tunnelViaHostSsh, true);
  assert.equal(result.host.sunshineConfig?.defaultConnect, false);
  assert.equal(host.sunshineConfig?.defaultConnect, true);
});
