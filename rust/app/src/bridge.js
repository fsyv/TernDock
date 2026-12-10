(() => {
  const isAppOrigin =
    (location.protocol === "tauri:" && location.host === "localhost") ||
    (["http:", "https:"].includes(location.protocol) && location.host === "tauri.localhost");
  if (window.top !== window || !isAppOrigin) return;

  const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
  async function invokeBrowserAction(command, args) {
    try {
      return await invoke(command, args);
    } catch (error) {
      throw error instanceof Error ? error : new Error(String(error));
    }
  }
  const googleDrive = (operation, payload) => invokeBrowserAction("google_drive", { operation, payload: payload ?? null });
  const oneDrive = (operation, payload) => invokeBrowserAction("onedrive", { operation, payload: payload ?? null });
  const gitHub = (operation, payload) => invokeBrowserAction("github_sync", { operation, payload: payload ?? null });
  const webdav = (operation, config, { syncedFile = null, etag = null } = {}) =>
    invokeBrowserAction("webdav_sync", { operation, config: config ?? null, syncedFile, etag });
  const s3 = (operation, config, syncedFile = null) =>
    invokeBrowserAction("s3_sync", { operation, config: config ?? null, syncedFile });
  const aiCallbacks = new Map();
  const aiPendingStarts = new Map();
  let aiEventListener;
  const listenAiStream = (kind, requestId, callback) => {
    const key = kind + ":" + requestId;
    const callbacks = aiCallbacks.get(key) ?? new Set();
    callbacks.add(callback);
    aiCallbacks.set(key, callbacks);
    return () => {
      callbacks.delete(callback);
      if (!callbacks.size) aiCallbacks.delete(key);
    };
  };
  async function aiChatStream(requestId, url, headers, body, providerId, idleTimeoutMs) {
    if (aiPendingStarts.has(requestId)) return { ok: false, error: "AI stream request already exists" };
    const pending = { cancelled: false };
    aiPendingStarts.set(requestId, pending);
    try {
      aiEventListener ??= window.__TAURI__.event.listen("netcatty:ai:stream", ({ payload }) => {
        const callbacks = aiCallbacks.get(payload.kind + ":" + payload.requestId);
        for (const callback of callbacks ?? []) {
          deliver(callback, payload.kind === "end" ? undefined : payload.value);
        }
      }).catch(error => {
        aiEventListener = undefined;
        throw error;
      });
      await aiEventListener;
      if (pending.cancelled) return { ok: false, aborted: true, error: "Aborted" };
      return await invoke("ai_chat_stream", { request: { requestId, url, headers, body, providerId, idleTimeoutMs } });
    } finally {
      aiPendingStarts.delete(requestId);
    }
  }
  const report = (error) => console.error("[Netcatty desktop]", error);
  const send = (command, args) => void invoke(command, args).catch(report);
  const encoder = new TextEncoder();
  const sessions = new Map();
  const drainResponses = new Map();
  const hostKeyListeners = new Set();
  const hostKeyCancelledListeners = new Set();
  const chainProgressListeners = new Set();
  const portForwardRuntimeListeners = new Set();
  const portForwardStatusListeners = new Map();
  let portForwardWatch;
  let portForwardRuntimeSubscribed = false;
  const keyboardInteractiveListeners = new Set();
  const keyboardCancelledListeners = new Set();
  const passphraseListeners = new Set();
  const passphraseTimeoutListeners = new Set();
  const passphraseCancelledListeners = new Set();
  const passphraseFailedListeners = new Set();
  const logFinalizers = new Set();
  const automaticLogs = new Map();
  const manualLogs = new Map();
  const pendingAutomaticLogs = new Map();
  const localTreeScans = new Map();
  const backlogLimit = 64 * 1024;
  let sessionLogFormatter;
  let terminalPopupConfig;
  let peerSessionRequest;
  let peerSessionDelivered = false;

  function sessionFor(id) {
    if (!sessions.has(id)) {
      sessions.set(id, {
        output: new Set(),
        display: new Set(),
        exit: new Set(),
        drains: new Set(),
        moshReady: new Set(),
        zmodem: new Set(),
        zmodemOverwrite: new Set(),
        telnet: new Map(),
        backlog: "",
        writes: Promise.resolve(),
        inputEpoch: 0,
      });
    }
    return sessions.get(id);
  }

  function deliver(callback, value) {
    try {
      callback(value);
    } catch (error) {
      report(error);
    }
  }

  function authenticationEvent(event) {
    if (event.kind === "chainProgress") {
      const { sessionId, hop, total, label, status, error, address } = event.request;
      for (const callback of chainProgressListeners) {
        deliver(() => callback(sessionId, hop, total, label, status, error ?? undefined, address));
      }
      return;
    }
    const listeners = {
      hostKey: hostKeyListeners,
      hostKeyCancelled: hostKeyCancelledListeners,
      keyboardInteractive: keyboardInteractiveListeners,
      keyboardInteractiveCancelled: keyboardCancelledListeners,
      passphrase: passphraseListeners,
      passphraseTimeout: passphraseTimeoutListeners,
      passphraseCancelled: passphraseCancelledListeners,
      passphraseAuthFailed: passphraseFailedListeners,
    }[event.kind];
    if (!listeners) return;
    for (const callback of listeners) deliver(callback, event.request);
  }

  function watchPortForwards() {
    if (!portForwardWatch) {
      const output = new window.__TAURI__.core.Channel((event) => {
        if (event.kind === "upsert" && event.record.phase !== "stopping") {
          const { tunnelId, phase, error } = event.record;
          for (const callback of portForwardStatusListeners.get(tunnelId) || []) {
            deliver(() => callback(phase, error ?? undefined));
          }
        }
        if (portForwardRuntimeSubscribed) {
          for (const callback of portForwardRuntimeListeners) deliver(callback, event);
        }
      });
      portForwardWatch = invoke("watch_port_forwards", { output }).catch((error) => {
        portForwardWatch = undefined;
        throw error;
      });
    }
    return portForwardWatch;
  }

  function acknowledge(id, units) {
    if (Number.isSafeInteger(units) && units > 0) {
      send("ack_local", { sessionId: id, units });
    }
  }

  function handleEvent(state, id, event) {
    if (sessions.get(id) !== state) return;
    if (event.kind === "logOutput") {
      appendLog(automaticLogs.get(id), event.data);
      appendLog(manualLogs.get(id), event.data);
    } else if (event.kind === "output" || event.kind === "replay") {
      const { data } = event;
      if (event.kind === "output") {
        appendLog(automaticLogs.get(id), data);
        appendLog(manualLogs.get(id), data);
      }
      if (state.display.size === 0) {
        state.backlog += data;
        const overflow = state.backlog.length - backlogLimit;
        if (overflow > 0) {
          state.backlog = state.backlog.slice(overflow);
          acknowledge(id, overflow);
        }
      }
      for (const callback of state.output) deliver(callback, data);
    } else if (event.kind === "outputDrain") {
      if (state.drains.size === 0) return;
      const { requestId } = event;
      const timer = setTimeout(() => drainResponses.delete(requestId), 2000);
      drainResponses.set(requestId, { id, timer });
      for (const callback of state.drains) deliver(callback, { requestId, sessionId: id });
    } else if (event.kind === "exit") {
      const { sessionId, exitCode, reason } = event;
      state.zmodemRequestId = undefined;
      state.exitEvent = { sessionId, exitCode: exitCode ?? undefined, reason };
      const recording = automaticLogs.get(id);
      if (recording?.active) void stopRecording(id, recording).catch(report);
      if (state.closing) return;
      for (const callback of state.exit) deliver(callback, state.exitEvent);
    } else if (event.kind === "telnet") {
      for (const callback of state.telnet.get(event.name) || []) deliver(callback, event.payload);
    } else if (event.kind === "moshReady") {
      const { sessionId, bootEpoch } = event;
      for (const callback of state.moshReady) deliver(callback, { sessionId, bootEpoch });
    } else if (event.kind === "zmodem") {
      if (event.payload.type === "complete" || event.payload.type === "error") state.zmodemRequestId = undefined;
      for (const callback of state.zmodem) deliver(callback, event.payload);
    } else if (event.kind === "zmodemOverwrite") {
      const { sessionId, requestId, filename } = event;
      state.zmodemRequestId = requestId;
      for (const callback of state.zmodemOverwrite) deliver(callback, { sessionId, requestId, filename });
    } else {
      authenticationEvent(event);
    }
  }

  const sendBytes = (sessionId, bytes, options) => {
    const args = { sessionId, bytes: Array.from(bytes) };
    if (usesStreamTerminal(sessionId)) {
      return invoke("write_stream", {
        ...args, binary: options?.binary === true, automated: options?.automated === true,
        serialEraseChar: options?.serialEraseChar,
      });
    }
    return invoke("write_local", args);
  };

  function usesStreamTerminal(sessionId) {
    return ["start_telnet", "start_serial"].includes(sessions.get(sessionId)?.command);
  }

  function inputBytes(data, binary) {
    if (typeof data !== "string") return new Uint8Array(data);
    if (binary) {
      return Uint8Array.from({ length: data.length }, (_, index) => data.charCodeAt(index));
    }
    return encoder.encode(data);
  }

  function writeToSession(sessionId, data, options) {
    const state = sessions.get(sessionId);
    if (!state || state.closing) return;
    const epoch = state.inputEpoch;
    state.writes = state.writes.then(async () => {
      if (sessions.get(sessionId) !== state || epoch !== state.inputEpoch) return;
      const delay = Number(options?.lineDelayMs);
      const lines = !options?.binary && typeof data === "string" && delay > 0
        ? data.match(/[^\r\n]*(?:\r\n|\r|\n)|[^\r\n]+/g) || []
        : [data];
      if (!options?.binary) {
        for (const recording of [automaticLogs.get(sessionId), manualLogs.get(sessionId)]) {
          if (recording?.active) recording.stream.registerInput(data, options?.logRewrite);
        }
      }
      for (let index = 0; index < lines.length; index += 1) {
        if (sessions.get(sessionId) !== state || epoch !== state.inputEpoch) break;
        await sendBytes(sessionId, inputBytes(lines[index], options?.binary), options);
        if (index + 1 < lines.length) {
          await new Promise((resolve) => setTimeout(resolve, delay));
        }
      }
    }).catch(report);
  }

  const windowAction = (action, title) => invoke("window_action", { action, title });
  const windowState = (kind) => invoke("window_state", { kind });
  const appLock = (action, input) => invoke("app_lock", { action, input });
  const trayPreferences = (kind, enabled) => invoke("tray_preferences", { kind, enabled });
  const trayPanel = (action, id) => invoke("tray_panel", { action, id })
    .catch(error => ({ success: false, error: String(error) }));
  let shortcutUpdate = Promise.resolve();
  const setWindowShortcut = (hotkey) => {
    const result = shortcutUpdate.then(() => invoke("register_window_shortcut", { hotkey }));
    shortcutUpdate = result.then(() => {}, () => {});
    return result;
  };
  const handoff = (sessionId, authorization, action, fields) =>
    invoke("terminal_handoff", { sessionId, authorization, request: { ...fields, action } });
  const snapshotReply = (requestId, response) => send("terminal_snapshot_reply", { requestId, response });
  const subscribe = (eventName, callback, onReady) => {
    let active = true;
    const listener = window.__TAURI__.event.listen(eventName, ({ payload }) => {
      if (active) deliver(callback, payload);
    });
    void listener.then(() => { if (active) onReady?.(); }).catch(report);
    return () => {
      active = false;
      void listener.then((unsubscribe) => unsubscribe()).catch(report);
    };
  };
  const editorReply = (kind, payload) => send("editor_window_reply", { kind, payload });
  const editorResult = (command, fields, failure) => invoke(command, fields)
    .catch(error => ({ ...failure, error: String(error) }));
  const observeWindowState = (kind, callback) => {
    let previous;
    let active = true;
    const resize = () => void windowState(kind).then((current) => {
      if (active && previous !== current) {
        previous = current;
        deliver(callback, current);
      }
    }).catch(report);
    window.addEventListener("resize", resize);
    resize();
    return () => {
      active = false;
      window.removeEventListener("resize", resize);
    };
  };

  window.addEventListener("DOMContentLoaded", () => {
    subscribe("netcatty:finalize-session-logs", async (request) => {
      const results = await Promise.allSettled(
        [
          ...[...logFinalizers].map((finalize) => Promise.resolve().then(finalize)),
          ...[...automaticLogs, ...manualLogs].filter(([, recording]) => recording.active)
            .map(([id, recording]) => stopRecording(id, recording)),
        ],
      );
      for (const result of results) {
        if (result.status === "rejected") report(result.reason);
      }
      send("session_logs_finalized", {
        request, success: results.every((result) => result.status === "fulfilled"),
      });
    });
  }, { once: true });

  function logFormat(format, fallback) {
    return ["txt", "raw", "html"].includes(format) ? format : fallback;
  }

  function appendLog(recording, data) {
    if (!recording?.active) return;
    try {
      recording.stream.append(data);
    } catch (error) {
      report(error);
    }
  }

  async function createRecording(sessionId, source, options, manual) {
    const started = await invoke("start_live_log", { sessionId, source });
    const { id, filePath, format } = started;
    const write = (content, finalize) =>
      invoke("update_live_log", { sessionId, id, manual, content, finalize });
    const stream = sessionLogFormatter.createLive({ ...options, format }, write);
    const recording = { id, filePath, stream, manual, active: true };
    (manual ? manualLogs : automaticLogs).set(sessionId, recording);
    return recording;
  }

  function stopRecording(sessionId, recording) {
    recording.stopping ??= recording.stream.flush(true)
      .catch(async (error) => {
        recording.error = String(error);
        await invoke("update_live_log", {
          sessionId, id: recording.id, manual: recording.manual, content: null, finalize: true,
        }).catch(report);
        throw error;
      })
      .finally(() => { recording.active = false; });
    return recording.stopping;
  }

  async function startAutomaticLog(sessionId, command, options, isCurrent) {
    const previous = automaticLogs.get(sessionId);
    if (previous?.active) await stopRecording(sessionId, previous).catch(report);
    if (!isCurrent()) return;
    const settings = options?.sessionLog;
    if (!settings?.enabled || !settings.directory) return;
    const hostLabel = options.hostLabel || options.label || options.hostname ||
      (command === "start_serial" ? options.path : command === "start_local" ? "Local" : "unknown");
    const startTime = Date.now();
    const recording = await createRecording(sessionId, {
      kind: "automatic", directory: settings.directory, host: hostLabel,
      timestamp: sessionLogFormatter.timestamp(startTime), format: logFormat(settings.format, "txt"),
    }, { hostLabel, startTime, timestampsEnabled: settings.timestampsEnabled }, false);
    if (!isCurrent()) await stopRecording(sessionId, recording);
  }

  function queueAutomaticLog(sessionId, command, options, isCurrent) {
    const pending = pendingAutomaticLogs.get(sessionId) ?? Promise.resolve();
    const next = pending.then(() => {
      if (isCurrent()) return startAutomaticLog(sessionId, command, options, isCurrent);
    }).catch(report).finally(() => {
      if (pendingAutomaticLogs.get(sessionId) === next) pendingAutomaticLogs.delete(sessionId);
    });
    pendingAutomaticLogs.set(sessionId, next);
    return next;
  }

  async function forgetStoppedLog(sessionId, logs, old) {
    if (old && logs.get(sessionId) === old && !old.active) {
      logs.delete(sessionId);
      await invoke("forget_live_log", { sessionId, id: old.id, manual: old.manual }).catch(report);
    }
  }

  async function locateSessionLog(sessionId, revealFile) {
    const recording = manualLogs.get(sessionId) ?? automaticLogs.get(sessionId);
    try {
      if (recording?.active) await recording.stream.flush(false, true);
      if (recording?.error) throw new Error(recording.error);
      if (!recording) return { success: false, error: "No saved log is available for this session" };
      return await invoke("locate_live_log", { sessionId, id: recording.id, manual: recording.manual, revealFile });
    } catch (error) {
      return { success: false, error: String(error) };
    }
  }

  async function startSession(command, options) {
    const id = options?.sessionId || crypto.randomUUID();
    const state = sessionFor(id);
    const token = {};
    state.token = token;
    state.command = command;
    state.closing = false;
    state.exitEvent = undefined;
    state.backlog = "";
    const isCurrent = () => sessions.get(id) === state && state.token === token;
    const output = new window.__TAURI__.core.Channel((event) => {
      if (isCurrent()) handleEvent(state, id, event);
      else if (["hostKeyCancelled", "keyboardInteractiveCancelled", "passphraseCancelled", "passphraseTimeout"].includes(event.kind)) {
        authenticationEvent(event);
      }
    });
    const previousLog = automaticLogs.get(id);
    const previousManualLog = manualLogs.get(id);
    await queueAutomaticLog(id, command, options, isCurrent);
    const startedLog = automaticLogs.get(id);
    if (!isCurrent()) throw new Error("Session start was superseded");
    try {
      const result = await invoke(command, { options: { ...options, sessionId: id }, output });
      if (isCurrent()) {
        await Promise.all([
          forgetStoppedLog(id, automaticLogs, previousLog),
          forgetStoppedLog(id, manualLogs, previousManualLog),
        ]);
      }
      return result;
    } catch (error) {
      if (isCurrent()) sessions.delete(id);
      if (startedLog?.active && previousLog !== startedLog) {
        await stopRecording(id, startedLog).catch(report);
      }
      throw new Error(String(error));
    }
  }

  function onTelnet(sessionId, name, callback) {
    const state = sessionFor(sessionId);
    if (!state.telnet.has(name)) state.telnet.set(name, new Set());
    const listeners = state.telnet.get(name);
    listeners.add(callback);
    return () => listeners.delete(callback);
  }

  const systemOperation = (sessionId, operation, options) =>
    invoke("system_operation", { sessionId, request: { ...options, operation } });
  const tmuxOperation = (sessionId, kind, options) => systemOperation(sessionId, "tmux", { ...options, kind });
  const containerOperation = (sessionId, runtime, kind, options) =>
    systemOperation(sessionId, "containers", { ...options, runtime, kind });

  const keyboardGrabListeners = new Set();
  let remoteKeyboardGrab = false;
  const releaseRemoteKeyboardGrab = () => {
    if (!remoteKeyboardGrab) return;
    remoteKeyboardGrab = false;
    for (const callback of keyboardGrabListeners) deliver(callback, { active: false });
  };
  window.addEventListener("blur", releaseRemoteKeyboardGrab);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) releaseRemoteKeyboardGrab();
  });
  const desktopInvoke = (command, config) =>
    invoke(command, { config, output: new window.__TAURI__.core.Channel(authenticationEvent) });
  const desktopBase64 = (view) => {
    const bytes = new Uint8Array(view.buffer, view.byteOffset, view.byteLength);
    if (typeof bytes.toBase64 === "function") return bytes.toBase64();
    const parts = [];
    for (let offset = 0; offset < bytes.length; offset += 0x6000) {
      parts.push(btoa(String.fromCharCode(...bytes.subarray(offset, offset + 0x6000))));
    }
    return parts.join("");
  };
  const saveRemoteClipboardFile = (options) => invoke("save_remote_clipboard_file", {
    options: ArrayBuffer.isView(options?.data)
      ? { ...options, data: desktopBase64(options.data), encoding: "base64" } : options,
  });
  const rdpdrOp = async (sessionId, request) => {
    const response = await invoke("rdpdr_op", {
      sessionId,
      request: ArrayBuffer.isView(request?.data) ? { ...request, data: desktopBase64(request.data) } : request,
    });
    if (typeof response?.data === "string") {
      response.data = typeof Uint8Array.fromBase64 === "function"
        ? Uint8Array.fromBase64(response.data)
        : Uint8Array.from(atob(response.data), character => character.charCodeAt(0));
    }
    return response;
  };
  const recording = (op, options) => invoke("recordings_operation", { options: { ...options, op } });
  const remoteDesktopRecordings = {
    begin: () => recording("begin"),
    append: ({ recordingId, chunk }) => recording("append", { recordingId, chunk: desktopBase64(chunk) }),
    finish: (options) => recording("finish", options),
    abort: (options) => recording("abort", options),
    getPlaybackUrl: (options) => recording("getPlaybackUrl", options),
    saveThumbnail: ({ id, data }) => recording("saveThumbnail", { id, data: desktopBase64(data) }),
    getThumbnailUrl: (options) => recording("getThumbnailUrl", options),
    export: (options) => invoke("recording_export", options),
    delete: (options) => recording("delete", options),
    deleteMany: (options) => recording("deleteMany", options),
    clearAll: (options) => recording("clearAll", options),
    getStats: () => recording("getStats"),
    openFolder: () => recording("openFolder"),
    runGc: (options) => recording("runGc", options),
  };
  const remoteDesktop = Object.freeze({
    start: (config) => desktopInvoke("start_remote_desktop", config),
    stop: (sessionId) => invoke("stop_remote_desktop", { sessionId }),
    testConnection: (config) => desktopInvoke("test_remote_desktop", config),
    cancelTestConnection: (sessionId) => invoke("cancel_remote_desktop_test", { sessionId }),
    saveClipboardFile: saveRemoteClipboardFile,
    rdpdrPickFolder: () => invoke("rdpdr_pick_folder"),
    rdpdrRegisterDrives: (sessionId, drives) => invoke("rdpdr_register_drives", { sessionId, drives }),
    rdpdrOp,
    rdpdrCleanup: (sessionId) => invoke("rdpdr_cleanup", { sessionId }),
    openSystemClient: (config) => desktopInvoke("open_system_remote_desktop", config),
    stopSystemTunnel: (tunnelId) => invoke("stop_system_remote_desktop_tunnel", { tunnelId }),
    respondCertDecision: (requestId, decision) => {
      const verdict = typeof decision === "string" ? decision : decision?.decision;
      const accepted = verdict ? ["accept-once", "accept-always", "trust-once", "trust-always"].includes(verdict) : decision?.accepted === true;
      return invoke("remote_desktop_certificate", { requestId, accepted });
    },
    async setKeyboardGrab(active) {
      remoteKeyboardGrab = active === true;
      return { success: true, active: remoteKeyboardGrab };
    },
    onKeyboardGrabChanged(callback) {
      keyboardGrabListeners.add(callback);
      return () => keyboardGrabListeners.delete(callback);
    },
    getLocalDisplays: () => invoke("remote_desktop_displays"),
    onCertVerify: (callback) => subscribe("netcatty:remote-desktop:cert-verify", callback),
    onStatus: (callback) => subscribe("netcatty:remote-desktop:status", callback),
    onStats: (callback) => subscribe("netcatty:remote-desktop:stats", callback),
  });

  const api = {
    remoteDesktop,
    remoteDesktopRecordings,
    startRemoteDesktopSession: remoteDesktop.start,
    stopRemoteDesktopSession: remoteDesktop.stop,
    testRemoteDesktopConnection: remoteDesktop.testConnection,
    cancelRemoteDesktopTestConnection: remoteDesktop.cancelTestConnection,
    saveRemoteDesktopClipboardFile: remoteDesktop.saveClipboardFile,
    pickRemoteDesktopRdpdrFolder: remoteDesktop.rdpdrPickFolder,
    registerRemoteDesktopRdpdrDrives: remoteDesktop.rdpdrRegisterDrives,
    invokeRemoteDesktopRdpdrOp: remoteDesktop.rdpdrOp,
    cleanupRemoteDesktopRdpdr: remoteDesktop.rdpdrCleanup,
    openRemoteDesktopSystemClient: remoteDesktop.openSystemClient,
    stopRemoteDesktopSystemTunnel: remoteDesktop.stopSystemTunnel,
    respondRemoteDesktopCertDecision: remoteDesktop.respondCertDecision,
    setRemoteDesktopKeyboardGrab: remoteDesktop.setKeyboardGrab,
    getRemoteDesktopLocalDisplays: remoteDesktop.getLocalDisplays,
    onRemoteDesktopCertVerify: remoteDesktop.onCertVerify,
    onRemoteDesktopStatus: remoteDesktop.onStatus,
    onRemoteDesktopStats: remoteDesktop.onStats,
    onRemoteDesktopKeyboardGrabChanged: remoteDesktop.onKeyboardGrabChanged,
    startLocalSession: (options) => startSession("start_local", options),
    startSSHSession: (options) => startSession("start_ssh", options),
    async testConnection(options) {
      const sessionId = options.sessionId || crypto.randomUUID();
      const output = new window.__TAURI__.core.Channel(authenticationEvent);
      try {
        return await invoke("test_ssh_connection", { options: { ...options, sessionId }, output });
      } catch (error) {
        throw new Error(String(error));
      }
    },
    cancelTestConnection: (sessionId) => invoke("cancel_ssh_test", { sessionId }),
    getSessionRemoteInfo: (sessionId) => invoke("ssh_remote_info", { sessionId }),
    getSessionDistroInfo: (sessionId) => invoke("ssh_distro_info", { sessionId }),
    getServerStats: (sessionId) => invoke("ssh_server_stats", { sessionId }),
    probeSystemCapabilities: (sessionId) => systemOperation(sessionId, "probe"),
    listSystemProcesses: (sessionId) => systemOperation(sessionId, "processes"),
    signalSystemProcess: ({ sessionId, ...options }) => systemOperation(sessionId, "signal", options),
    setupOsc7Tracking: (sessionId, command) => systemOperation(sessionId, "osc7", { command }),
    listSystemServices: (sessionId) => systemOperation(sessionId, "services"),
    listListeningPorts: (sessionId) => systemOperation(sessionId, "ports"),
    listTmuxSessions: (sessionId) => tmuxOperation(sessionId, "sessions"),
    createTmuxSession: ({ sessionId, ...options }) => tmuxOperation(sessionId, "create", options),
    listTmuxWindows: ({ sessionId, ...options }) => tmuxOperation(sessionId, "windows", options),
    listTmuxPanes: ({ sessionId, ...options }) => tmuxOperation(sessionId, "panes", options),
    listTmuxClients: ({ sessionId, ...options }) => tmuxOperation(sessionId, "clients", options),
    getTmuxAttachCommand: ({ sessionId, ...options }) => tmuxOperation(sessionId, "attachCommand", options),
    tmuxAction: ({ sessionId, ...options }) => tmuxOperation(sessionId, "manage", options),
    listDockerContainers: (sessionId, runtime) => containerOperation(sessionId, runtime, "list"),
    listAccelerators: (sessionId) => systemOperation(sessionId, "accelerators"),
    listDockerImages: (sessionId, runtime) => containerOperation(sessionId, runtime, "images"),
    getDockerStats: ({ sessionId, runtime, ...options }) => containerOperation(sessionId, runtime, "stats", options),
    dockerInspect: ({ sessionId, runtime, ...options }) => containerOperation(sessionId, runtime, "inspect", options),
    dockerImageInspect: ({ sessionId, runtime, ...options }) => containerOperation(sessionId, runtime, "inspectImage", options),
    dockerAction: ({ sessionId, runtime, ...options }) => containerOperation(sessionId, runtime, "manage", options),
    dockerImageAction: ({ sessionId, runtime, ...options }) => containerOperation(sessionId, runtime, "manageImage", options),
    kubectl: ({ sessionId, ...options }) => systemOperation(sessionId, "kubectl", options),
    systemServiceAction: ({ sessionId, ...options }) => systemOperation(sessionId, "service", options),
    monitorUpdate: (panels) => {
      const output = new window.__TAURI__.core.Channel(authenticationEvent);
      return invoke("monitor_update", { panels, output });
    },
    monitorSnapshot: (cursor) => invoke("monitor_snapshot", { cursor: cursor ?? null }),
    monitorStopAll: () => invoke("monitor_stop_all"),
    monitorRetry: (hostId) => invoke("monitor_retry", { hostId }),
    onChainProgress(callback) {
      chainProgressListeners.add(callback);
      return () => chainProgressListeners.delete(callback);
    },
    async startPortForward(options) {
      await watchPortForwards();
      const output = new window.__TAURI__.core.Channel(authenticationEvent);
      return invoke("start_port_forward", { options, output });
    },
    stopPortForward: (tunnelId) => invoke("stop_port_forward", { tunnelId }),
    getPortForwardStatus: (tunnelId) => invoke("port_forward_status", { tunnelId }),
    async subscribePortForward(tunnelId) {
      await watchPortForwards();
      return invoke("port_forward_status", { tunnelId });
    },
    listPortForwards: () => invoke("list_port_forwards"),
    getPortForwardSnapshot: () => invoke("port_forward_snapshot"),
    async subscribePortForwardRuntime() {
      portForwardRuntimeSubscribed = true;
      if (!portForwardWatch) return watchPortForwards();
      await portForwardWatch;
      return invoke("port_forward_snapshot");
    },
    async unsubscribePortForwardRuntime() {
      portForwardRuntimeSubscribed = false;
      return { success: true };
    },
    stopAllPortForwards: () => invoke("stop_port_forwards", { ruleId: null }),
    stopPortForwardByRuleId: (ruleId) => invoke("stop_port_forwards", { ruleId }),
    onPortForwardStatus(tunnelId, callback) {
      let listeners = portForwardStatusListeners.get(tunnelId);
      if (!listeners) portForwardStatusListeners.set(tunnelId, listeners = new Set());
      listeners.add(callback);
      return () => {
        listeners.delete(callback);
        if (!listeners.size) portForwardStatusListeners.delete(tunnelId);
      };
    },
    onPortForwardRuntime(callback) {
      portForwardRuntimeListeners.add(callback);
      return () => portForwardRuntimeListeners.delete(callback);
    },
    checkSshAgent: (options) => invoke("check_ssh_agent", {
      options: typeof options === "string" ? { identityAgent: options } : options,
    }),
    getDefaultKeys: () => invoke("get_default_keys"),
    startTelnetSession: (options) => startSession("start_telnet", options),
    startMoshSession: (options) => startSession("start_mosh", options),
    startEtSession: (options) => startSession("start_et", options),
    onMoshSessionReady(sessionId, callback) {
      const listeners = sessionFor(sessionId).moshReady;
      listeners.add(callback);
      return () => listeners.delete(callback);
    },
    onZmodemEvent(sessionId, callback) {
      const listeners = sessionFor(sessionId).zmodem;
      listeners.add(callback);
      return () => listeners.delete(callback);
    },
    onZmodemOverwriteRequest(sessionId, callback) {
      const listeners = sessionFor(sessionId).zmodemOverwrite;
      listeners.add(callback);
      return () => listeners.delete(callback);
    },
    respondZmodemOverwrite({ requestId, action, applyToRest }) {
      for (const [sessionId, state] of sessions) {
        if (state.zmodemRequestId !== requestId) continue;
        state.zmodemRequestId = undefined;
        send("respond_zmodem_overwrite", { sessionId, requestId, action, applyToRest });
        break;
      }
    },
    cancelZmodem(sessionId, options) {
      send("cancel_zmodem", { sessionId, interrupt: options?.interrupt });
    },
    async startZmodemDragDropUpload(sessionId, files, uploadCommand) {
      try {
        const offers = files.map(({ path, name, remoteName, data }) => ({
          path, name, remoteName,
          data: !path && data ? desktopBase64(new Uint8Array(data)) : undefined,
        }));
        await invoke("start_zmodem_upload", { sessionId, files: offers, uploadCommand });
        return { success: true };
      } catch (error) {
        return { success: false, error: error.message || String(error) };
      }
    },
    startSerialSession: (options) => startSession("start_serial", options),
    listSerialPorts: () => invoke("list_serial_ports"),
    sendSerialYmodem: (sessionId, filePath) => invoke("send_serial_ymodem", { sessionId, filePath }),
    receiveSerialYmodem: (sessionId, destinationDir) => invoke("receive_serial_ymodem", { sessionId, destinationDir }),
    selectFile: (title, defaultPath, filters) =>
      invoke("select_path", { options: { selection: "file", title, defaultPath, filters } }),
    selectDirectory: (title, defaultPath, directoryOptions) =>
      invoke("select_path", { options: { selection: "directory", title, defaultPath, directoryOptions } }),
    showSaveDialog: (defaultPath, filters, directoryOptions) =>
      invoke("select_path", { options: { selection: "saveFile", defaultPath, filters, directoryOptions } }),
    installSessionLogFormatter(formatter) {
      sessionLogFormatter ??= formatter;
    },
    async exportSessionLog(payload) {
      if (!payload.terminalData && !(payload.plainText === true && payload.terminalData === "")) {
        throw new Error("No terminal data to export");
      }
      const { hostLabel, hostname, format, startTime } = payload;
      const selection = await invoke("choose_session_log_export", {
        host: hostLabel || hostname || "", timestamp: sessionLogFormatter.timestamp(startTime), format,
      });
      if (!selection) return { success: false, canceled: true };
      const content = sessionLogFormatter.content(payload, selection.format);
      return invoke("write_session_log_export", { token: selection.token, content });
    },
    async selectSessionLogsDir() {
      const directory = await api.selectDirectory("Select Session Logs Directory");
      return directory ? { success: true, directory } : { success: false, canceled: true };
    },
    async autoSaveSessionLog(payload) {
      const { terminalData, directory, hostLabel, hostname, hostId, format, startTime } = payload;
      if (!terminalData || !directory) {
        return { success: false, error: "Missing terminal data or directory" };
      }
      try {
        return await invoke("auto_save_session_log", {
          log: {
            directory, host: hostLabel || hostname || hostId || "", format,
            timestamp: sessionLogFormatter.timestamp(startTime),
            content: sessionLogFormatter.content(payload, format),
          },
        });
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    openSessionLogsDir: (directory) => invoke("session_logs_directory", { directory, clear: false }),
    clearSessionLogsDir: (directory) => invoke("session_logs_directory", { directory, clear: true }),
    onFinalizeSessionLogs(callback) {
      logFinalizers.add(callback);
      return () => logFinalizers.delete(callback);
    },
    async chooseManualSessionLogPath(payload) {
      try {
        const { sessionId, sessionName, preferredDirectory } = payload;
        return await invoke("choose_live_log", {
          selection: {
            sessionId, sessionName, preferredDirectory,
            format: logFormat(payload.format, "raw"),
            timestamp: sessionLogFormatter.timestamp(Date.now()),
          },
        });
      } catch (error) {
        return { success: false, canceled: false, error: String(error) };
      }
    },
    async startManualSessionLog(payload) {
      const { sessionId, sessionName, initialLine, timestampsEnabled, alternateScreenActive } = payload;
      let { selectionToken } = payload;
      try {
        if (manualLogs.get(sessionId)?.active) throw new Error("Session log is already active");
        if (!selectionToken) {
          if (payload.filePath) throw new Error("Session log path must be chosen via the save dialog");
          const chosen = await api.chooseManualSessionLogPath(payload);
          if (!chosen.success) throw new Error(chosen.error);
          if (chosen.canceled) return { success: true, started: false, canceled: true };
          selectionToken = chosen.selectionToken;
        }
        const recording = await createRecording(sessionId, { kind: "manual", selectionToken }, {
          hostLabel: sessionName || sessionId, startTime: Date.now(),
          initialLine, timestampsEnabled, alternateScreenActive,
        }, true);
        return { success: true, started: true, filePath: recording.filePath };
      } catch (error) {
        return { success: false, started: false, error: String(error) };
      }
    },
    async stopManualSessionLog({ sessionId }) {
      const recording = manualLogs.get(sessionId);
      if (!recording?.active || !recording.manual) return { success: true, stopped: false };
      try {
        await stopRecording(sessionId, recording);
        return { success: true, stopped: true, filePath: recording.filePath };
      } catch (error) {
        return { success: false, stopped: true, error: String(error) };
      }
    },
    async getManualSessionLogStatus({ sessionId }) {
      if (!sessionId?.trim()) {
        return { success: false, isLogging: false, hasSessionLog: false, error: "Missing sessionId" };
      }
      const manual = manualLogs.get(sessionId);
      const recording = manual ?? automaticLogs.get(sessionId);
      return {
        success: true, isLogging: !!manual?.active,
        hasSessionLog: !!recording && !recording.error,
      };
    },
    prepareSessionLog: ({ sessionId }) => locateSessionLog(sessionId, false),
    revealSessionLog: ({ sessionId }) => locateSessionLog(sessionId, true),
    selectApplication: () => invoke("select_application"),
    openExternal: (url) => invokeBrowserAction("open_external_link", { url }),
    openHostBrowser: (options) => invokeBrowserAction("open_host_browser", {
      options, output: new window.__TAURI__.core.Channel(authenticationEvent),
    }),
    openHostBrowserUrl: (options) => invokeBrowserAction("open_host_browser_url", { options }),
    getHostBrowserPanelState: (browserId) => invokeBrowserAction("get_host_browser_panel_state", { browserId }),
    setHostBrowserPanelLayout: (options) => invokeBrowserAction("set_host_browser_panel_layout", { options }),
    commandHostBrowserPanel: (browserId, command) => invokeBrowserAction("command_host_browser_panel", { browserId, command }),
    closeHostBrowserPanel: (browserId) => invokeBrowserAction("close_host_browser_panel", { browserId }),
    requestHostBrowserPanel: (request) => invokeBrowserAction("request_host_browser_panel", { request }),
    onHostBrowserPanelRequest: (callback) => subscribe("netcatty:host-browser:panel-request", callback),
    onHostBrowserPanelEvent: (callback) => subscribe("netcatty:host-browser:panel-event", callback),
    listHostBrowserPanelBookmarks: (browserId) => invokeBrowserAction("list_host_browser_panel_bookmarks", { browserId }),
    saveHostBrowserPanelBookmark: (browserId, bookmark) => invokeBrowserAction("save_host_browser_panel_bookmark", { browserId, bookmark }),
    removeHostBrowserPanelBookmark: (browserId, id) => invokeBrowserAction("remove_host_browser_panel_bookmark", { browserId, id }),
    listHostBrowserPanelDownloads: (browserId) => invokeBrowserAction("list_host_browser_panel_downloads", { browserId }),
    commandHostBrowserPanelDownload: (browserId, command) => invokeBrowserAction("command_host_browser_panel_download", { browserId, command }),
    getHostBrowserBookmarks: () => invokeBrowserAction("get_host_browser_bookmarks"),
    applyHostBrowserBookmarks: (items) => invokeBrowserAction("apply_host_browser_bookmarks", { items }),
    onHostBrowserBookmarksChanged: (callback) => subscribe("netcatty:host-browser:bookmarks-changed", () => callback()),
    getHttpNetworkProxy: () => invoke("get_http_network_proxy"),
    setHttpNetworkProxy: (settings) => invokeBrowserAction("set_http_network_proxy", { settings: settings ?? null }),
    aiSyncProviders: (providers) => invoke("ai_sync_providers", { providers }),
    aiSyncWebSearch: (apiHost, apiKey) => invoke("ai_sync_web_search", { apiHost: apiHost ?? null, apiKey: apiKey ?? null }),
    aiAllowlistAddHost: (baseURL) => invoke("ai_allowlist_add_host", { baseUrl: baseURL }),
    aiFetch: (url, method, headers, body, providerId, _skipHostCheck, followRedirects, skipTLSVerify, requestId) =>
      invoke("ai_fetch", { request: { url, method, headers, body, providerId, followRedirects: Boolean(followRedirects), skipTLSVerify: Boolean(skipTLSVerify), requestId } }),
    aiChatStream,
    async aiChatCancel(requestId) {
      const pending = aiPendingStarts.get(requestId);
      if (pending) pending.cancelled = true;
      const cancelled = await invoke("ai_chat_cancel", { requestId });
      return Boolean(pending) || cancelled;
    },
    onAiStreamData: (requestId, callback) => listenAiStream("data", requestId, callback),
    onAiStreamEnd: (requestId, callback) => listenAiStream("end", requestId, callback),
    onAiStreamError: (requestId, callback) => listenAiStream("error", requestId, callback),
    prepareOAuthCallback: () => invokeBrowserAction("oauth_prepare"),
    awaitOAuthCallback: (expectedState, sessionId) => invokeBrowserAction("oauth_await", {
      expectedState: expectedState ?? null, sessionId: sessionId ?? null,
    }),
    cancelOAuthCallback: (sessionId) => invokeBrowserAction("oauth_cancel", { sessionId: sessionId ?? null }),
    googleExchangeCodeForTokens: (options) => googleDrive("exchange", options),
    googleRefreshAccessToken: (options) => googleDrive("refresh", options),
    googleGetUserInfo: (options) => googleDrive("userInfo", options),
    googleDriveFindSyncFile: (options) => googleDrive("find", options),
    googleDriveCreateSyncFile: (options) => googleDrive("create", options),
    googleDriveUpdateSyncFile: (options) => googleDrive("update", options),
    googleDriveDownloadSyncFile: (options) => googleDrive("download", options),
    googleDriveDeleteSyncFile: (options) => googleDrive("delete", options),
    onedriveExchangeCodeForTokens: (options) => oneDrive("exchange", options),
    onedriveRefreshAccessToken: (options) => oneDrive("refresh", options),
    onedriveGetUserInfo: (options) => oneDrive("userInfo", options),
    onedriveFindSyncFile: (options) => oneDrive("find", options),
    onedriveUploadSyncFile: (options) => oneDrive("upload", options),
    onedriveDownloadSyncFile: (options) => oneDrive("download", options),
    onedriveDeleteSyncFile: (options) => oneDrive("delete", options),
    githubStartDeviceFlow: (options) => gitHub("start", options),
    githubPollDeviceFlowToken: (options) => gitHub("poll", options),
    githubCancelDeviceFlowPoll: async (pollId) => { await gitHub("cancel", pollId); },
    githubDownloadGistRawContent: (options) => gitHub("downloadRaw", options),
    githubApiRequest: (options) => gitHub("api", options),
    githubCancelApiRequest: async (requestId) => { await gitHub("cancel", requestId); },
    cloudSyncWebdavInitialize: (config) => webdav("initialize", config),
    cloudSyncWebdavUpload: (config, syncedFile) => webdav("upload", config, { syncedFile }),
    cloudSyncWebdavDownload: (config, etag) => webdav("download", config, { etag }),
    cloudSyncWebdavDelete: (config) => webdav("delete", config),
    cloudSyncS3Initialize: (config) => s3("initialize", config),
    cloudSyncS3Upload: (config, syncedFile) => s3("upload", config, syncedFile),
    cloudSyncS3Download: (config) => s3("download", config),
    cloudSyncS3Delete: (config) => s3("delete", config),
    cloudSyncSetSessionPassword: (password) => invoke("cloud_sync_session_password", { action: "set", password }),
    cloudSyncGetSessionPassword: () => invoke("cloud_sync_session_password", { action: "get", password: null }),
    cloudSyncClearSessionPassword: () => invoke("cloud_sync_session_password", { action: "clear", password: null }),
    onCloudSyncSessionPasswordAvailable: (callback) => subscribe("netcatty:cloudSync:session:passwordAvailable", callback),
    getAppInfo: () => invoke("app_info"),
    async openWithApplication(path, application) {
      await invoke("open_file", { path, application });
      return true;
    },
    async openWithSystemDefault(path) {
      try {
        await invoke("open_file", { path });
        return { success: true };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    async openPath(path) {
      if (typeof path !== "string" || !path.trim()) return { success: false, error: "Invalid path" };
      try {
        await invoke("open_path", { path });
        return { success: true };
      } catch (error) {
        return { success: false, error: String(error) };
      }
    },
    onTelnetEchoMode: (sessionId, callback) => onTelnet(sessionId, "echo", callback),
    getTelnetEchoMode: (sessionId) => invoke("telnet_echo", { sessionId }),
    onTelnetAutoLoginComplete: (sessionId, callback) => onTelnet(sessionId, "autoLoginComplete", callback),
    onTelnetAutoLoginCancelled: (sessionId, callback) => onTelnet(sessionId, "autoLoginCancelled", callback),
    notifySessionUserInput(sessionId) {
      if (usesStreamTerminal(sessionId)) send("stream_input", { sessionId });
    },
    setSessionEncoding: (sessionId, charset) => invoke("stream_encoding", { sessionId, charset }),
    onHostKeyVerification(callback) {
      hostKeyListeners.add(callback);
      return () => hostKeyListeners.delete(callback);
    },
    onHostKeyVerificationCancelled(callback) {
      hostKeyCancelledListeners.add(callback);
      return () => hostKeyCancelledListeners.delete(callback);
    },
    respondHostKeyVerification: (requestId, accept) =>
      invoke("respond_host_key", { requestId, accept: Boolean(accept) }),
    onKeyboardInteractive(callback) {
      keyboardInteractiveListeners.add(callback);
      return () => keyboardInteractiveListeners.delete(callback);
    },
    onKeyboardInteractiveCancelled(callback) {
      keyboardCancelledListeners.add(callback);
      return () => keyboardCancelledListeners.delete(callback);
    },
    respondKeyboardInteractive: (requestId, responses, cancelled = false) =>
      invoke("respond_keyboard_interactive", { requestId, responses, cancelled }),
    onPassphraseRequest(callback) {
      passphraseListeners.add(callback);
      return () => passphraseListeners.delete(callback);
    },
    onPassphraseTimeout(callback) {
      passphraseTimeoutListeners.add(callback);
      return () => passphraseTimeoutListeners.delete(callback);
    },
    onPassphraseCancelled(callback) {
      passphraseCancelledListeners.add(callback);
      return () => passphraseCancelledListeners.delete(callback);
    },
    onPassphraseAuthFailed(callback) {
      passphraseFailedListeners.add(callback);
      return () => passphraseFailedListeners.delete(callback);
    },
    respondPassphrase: (requestId, passphrase, cancelled = false) =>
      invoke("respond_passphrase", { requestId, passphrase, cancelled, skipped: false }),
    respondPassphraseSkip: (requestId) =>
      invoke("respond_passphrase", { requestId, passphrase: "", cancelled: false, skipped: true }),
    async openSftp(options) {
      const sessionId = options.sessionId || crypto.randomUUID();
      const output = new window.__TAURI__.core.Channel(authenticationEvent);
      try {
        return await invoke("open_sftp", { options: { ...options, sessionId }, output });
      } catch (error) {
        throw new Error(String(error));
      }
    },
    openSftpForSession: (sessionId, options) => invoke("open_sftp_for_session", {
      sessionId,
      expectedEndpoint: !options || options.reuseExactSessionOnly === true ? undefined : {
        ...options,
        checkRoute: "proxy" in options || "jumpHosts" in options,
        checkAlgorithms: ["legacyAlgorithms", "skipEcdsaHostKey", "algorithmOverrides"].some((key) => key in options),
      },
      fileProtocol: options?.fileProtocol,
      sudo: options?.sudo,
    }),
    closeSftp: (sftpId) => invoke("close_sftp", { sftpId }),
    retainSftpTransferSession: (sftpId, leaseId) => invoke("retain_sftp_transfer_session", { sftpId, leaseId }),
    releaseSftpTransferSession: (sftpId, leaseId) => invoke("release_sftp_transfer_session", { sftpId, leaseId }),
    async listSftp(sftpId, path, encoding) {
      const files = await sftp(sftpId, { kind: "list", path }, encoding);
      return files.map(({ size, lastModified, ...file }) => ({
        ...file,
        size: size + " bytes",
        lastModified: new Date(lastModified || Date.now()).toISOString(),
      }));
    },
    realpathSftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "realpath", path }, encoding),
    getSftpHomeDir: (sftpId, encoding) => sftp(sftpId, { kind: "home" }, encoding),
    statSftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "stat", path, follow: true }, encoding),
    lstatSftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "stat", path, follow: false }, encoding),
    readSftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "read", path, binary: false }, encoding),
    async readSftpBinary(sftpId, path, encoding) {
      return Uint8Array.from(await sftp(sftpId, { kind: "read", path, binary: true }, encoding)).buffer;
    },
    writeSftp: (sftpId, path, content, encoding) =>
      sftp(sftpId, { kind: "writeText", path, content }, encoding),
    writeSftpBinary: (sftpId, path, content, encoding) =>
      sftp(sftpId, { kind: "writeBinary", path, content: Array.from(new Uint8Array(content)) }, encoding),
    mkdirSftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "mkdir", path }, encoding),
    deleteSftp: (sftpId, path, encoding, expectedType) =>
      sftp(sftpId, { kind: "delete", path, expectedType }, encoding),
    renameSftp: (sftpId, oldPath, newPath, encoding) =>
      sftp(sftpId, { kind: "rename", oldPath, newPath }, encoding),
    chmodSftp: (sftpId, path, mode, encoding) => sftp(sftpId, { kind: "chmod", path, mode }, encoding),
    createSftpArchive: (sftpId, options, encoding) =>
      invoke("create_sftp_archive", { sftpId, options, encoding }),
    extractSftpArchive: (sftpId, path, encoding) =>
      invoke("extract_sftp_archive", { sftpId, path, encoding }),
    registerPackedDownload: (registration) => invoke("register_packed_download", { registration }),
    finishPackedDownload: (transferId, { status, error }) =>
      invoke("finish_packed_download", { transferId, status, error }),
    listActivePackedDownloads: () => invoke("list_active_packed_downloads"),
    cancelPackedSftp: (transferId) => invoke("cancel_packed_download", { transferId }),
    downloadPackedSftp(options, onProgress) {
      const progress = new window.__TAURI__.core.Channel((event) => {
        if (typeof onProgress === "function") deliver(onProgress, event);
      });
      return invoke("download_packed_sftp", { options, progress });
    },
    startStreamTransfer: (transfer) => invoke("start_transfer", { transfer }),
    checkCompressedUploadSupport: (sftpId) => invoke("check_compressed_upload_support", { sftpId }),
    startCompressedUpload: (request) => invoke("start_compressed_upload", { request }),
    pauseCompressedUpload: (compressionId) => invoke("pause_compressed_upload", { compressionId }),
    resumeCompressedUpload: (compressionId) => invoke("resume_compressed_upload", { compressionId }),
    cancelCompressedUpload: (compressionId) => invoke("cancel_compressed_upload", { compressionId }),
    cancelTransfer: (transferId) => invoke("cancel_transfer", { transferId }),
    pauseTransfer: (transferId) => invoke("pause_transfer", { transferId }),
    resumeTransfer: (transferId) => invoke("resume_transfer", { transferId }),
    cleanupTransferArtifacts: (payload) => invoke("cleanup_transfer_artifacts", { payload }),
    clearPendingTransferCancel: (transferId) => invoke("clear_pending_transfer_cancel", { transferId }),
    prioritizeTransfer: (transferId) => invoke("prioritize_transfer", { transferId }),
    setGlobalTransferConcurrency: (limit) => invoke("set_global_transfer_concurrency", { limit }),
    onGlobalSftpTransferEvent: (callback) => subscribe("netcatty:transfer:global", callback),
    getHomeDir: () => localFiles({ kind: "home" }),
    listDrives: () => localFiles({ kind: "drives" }),
    async listLocalTree(path, options = {}) {
      const scanId = options.scanId || crypto.randomUUID();
      if (localTreeScans.has(scanId)) throw new Error("Local directory traversal is already running");
      const scan = { started: false, cancelled: false };
      localTreeScans.set(scanId, scan);
      let complete;
      const finished = new Promise((resolve) => { complete = resolve; });
      const events = new window.__TAURI__.core.Channel((event) => {
        if (event.kind === "started") {
          scan.started = true;
          if (scan.cancelled) send("cancel_local_tree_scan", { scanId });
        } else if (event.kind === "progress" && typeof options.onProgress === "function") {
          const { fileCount, directoryCount, entryCount } = event;
          deliver(options.onProgress, { fileCount, directoryCount, entryCount });
        } else if (event.kind === "entries" && typeof options.onEntries === "function") {
          deliver(options.onEntries, event.batch);
        } else if (event.kind === "end") {
          complete();
        }
      });
      let deadline;
      try {
        const result = await invoke("list_local_tree", {
          request: {
            path, scanId, limits: options.limits,
            locale: new Intl.Collator().resolvedOptions().locale,
            streamEntries: typeof options.onEntries === "function",
            reportProgress: typeof options.onProgress === "function",
          },
          events,
        });
        await Promise.race([finished, new Promise((_, reject) => {
          deadline = setTimeout(() => reject(new Error("Local tree scan ended without a completion marker")), 5000);
        })]);
        if (scan.cancelled) throw new Error("Local directory traversal cancelled");
        return result;
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        const cause = new Error(message);
        if (scan.cancelled || message === "Local directory traversal cancelled") cause.code = "ERR_LOCAL_TREE_CANCELLED";
        throw cause;
      } finally {
        clearTimeout(deadline);
        localTreeScans.delete(scanId);
      }
    },
    async cancelLocalTreeScan(scanId) {
      const scan = localTreeScans.get(scanId);
      if (!scan) return;
      scan.cancelled = true;
      if (scan.started) await invoke("cancel_local_tree_scan", { scanId });
    },
    readKnownHosts: () => localFiles({ kind: "knownHosts" }),
    async listLocalDir(path) {
      const files = await localFiles({ kind: "list", path });
      return files.map(({ size, lastModified, ...file }) => ({
        ...file,
        size: size + " bytes",
        lastModified: new Date(lastModified || Date.now()).toISOString(),
      }));
    },
    readLocalFile: (path, options) => invoke("read_local_file", { path, maxBytes: options?.maxBytes }),
    extractLocalArchive: (path) => invoke("extract_local_archive", {
      path, locale: new Intl.Collator().resolvedOptions().locale,
    }),
    writeLocalFile: (path, content) =>
      localFiles({ kind: "write", path, content: Array.from(new Uint8Array(content)) }),
    statLocal: (path) => localFiles({ kind: "stat", path, follow: true }),
    lstatLocal: (path) => localFiles({ kind: "stat", path, follow: false }),
    realpathLocal: (path) => localFiles({ kind: "realpath", path }),
    mkdirLocal: (path) => localFiles({ kind: "mkdir", path }),
    renameLocalFile: (oldPath, newPath) => localFiles({ kind: "rename", oldPath, newPath }),
    deleteLocalFile: (path, expectedType) => localFiles({ kind: "delete", path, expectedType }),
    writeToSession,
    interruptSession(sessionId, _trace, options) {
      const state = sessions.get(sessionId);
      if (!state) return;
      state.inputEpoch += 1;
      if (options?.cancelPendingWritesOnly !== true) {
        void sendBytes(sessionId, Uint8Array.of(3)).catch(report);
      }
    },
    resizeSession: (sessionId, cols, rows) => send("resize_local", { sessionId, cols, rows }),
    ackSessionFlow: acknowledge,
    setSessionFlowPaused: (sessionId, paused) => send("flow_local", { sessionId, paused: Boolean(paused) }),
    setSessionFlowPausedAndWait: (sessionId, paused) =>
      invoke("pause_terminal_and_wait", { sessionId, paused: Boolean(paused) }),
    acquireSessionFlowPauseLease: (sessionId) => invoke("acquire_terminal_pause", { sessionId }),
    waitSessionFlowPauseLease: (sessionId, leaseId) => invoke("wait_terminal_pause", { sessionId, leaseId }),
    releaseSessionFlowPauseLease: (sessionId, leaseId, options) =>
      invoke("release_terminal_pause", { sessionId, leaseId, keepPaused: options?.keepPaused === true }),
    onTerminalOutputDrainRequest(sessionId, callback) {
      const listeners = sessionFor(sessionId).drains;
      listeners.add(callback);
      return () => listeners.delete(callback);
    },
    respondTerminalOutputDrain(requestId) {
      const response = drainResponses.get(requestId);
      if (!response) return;
      clearTimeout(response.timer);
      drainResponses.delete(requestId);
      send("respond_terminal_drain", { sessionId: response.id, requestId });
    },
    async closeSession(sessionId, options) {
      const bootEpoch = options?.bootEpoch;
      const unscoped = !Number.isSafeInteger(bootEpoch);
      const state = sessions.get(sessionId);
      const token = state?.token;
      const isCurrent = () => sessions.get(sessionId) === state && state?.token === token;
      if (unscoped && state) {
        state.closing = true;
        state.inputEpoch += 1;
      }
      await invoke("close_local", { sessionId, bootEpoch });
      if (unscoped && isCurrent()) {
        await Promise.all([automaticLogs.get(sessionId), manualLogs.get(sessionId)]
          .filter((recording) => recording?.active)
          .map((recording) => stopRecording(sessionId, recording).catch(report)));
        if (isCurrent()) sessions.delete(sessionId);
      }
    },
    onSessionData(sessionId, callback, options) {
      const state = sessionFor(sessionId);
      state.output.add(callback);
      if (options?.replayBacklog === true) {
        state.display.add(callback);
        if (state.backlog) {
          const backlog = state.backlog;
          state.backlog = "";
          deliver(callback, backlog);
        }
      }
      return () => {
        state.output.delete(callback);
        state.display.delete(callback);
      };
    },
    onSessionExit(sessionId, callback) {
      const state = sessionFor(sessionId);
      state.exit.add(callback);
      if (state.exitEvent) {
        queueMicrotask(() => {
          if (state.exit.has(callback) && state.exitEvent) deliver(callback, state.exitEvent);
        });
      }
      return () => state.exit.delete(callback);
    },
    discoverShells: () => invoke("discover_shells"),
    getDefaultShell: () => invoke("default_shell"),
    validatePath: (path, kind) => invoke("validate_path", { path, kind }),
    rendererReady: () => void windowAction("renderer-ready").catch(report),
    windowMinimize: () => windowAction("minimize"),
    windowMaximize: async () => {
      await windowAction("maximize");
      return windowState("maximized");
    },
    windowClose: () => windowAction("close"),
    windowIsMaximized: () => windowState("maximized"),
    windowIsFullscreen: () => windowState("fullscreen"),
    windowFocus: () => windowAction("focus"),
    setCloseToTray: (enabled) => trayPreferences("close", enabled),
    isCloseToTray: () => trayPreferences("close"),
    setShowTrayIcon: (enabled) => trayPreferences("icon", enabled),
    isShowTrayIcon: () => trayPreferences("icon"),
    registerGlobalHotkey: (hotkey) => setWindowShortcut(hotkey),
    unregisterGlobalHotkey: () => setWindowShortcut(),
    getGlobalHotkeyStatus: () => shortcutUpdate.then(() => invoke("window_shortcut_status")),
    onWindowShown: (callback) => subscribe("netcatty:window:shown", callback),
    onWindowWillHide: (callback) => subscribe("netcatty:window:will-hide", callback),
    onWindowFocusRequested: (callback) => subscribe("netcatty:window:focus-requested", callback),
    getAutoLaunch: () => invoke("auto_launch"),
    setAutoLaunch: (enabled) => invoke("auto_launch", { enabled }),
    updateTrayMenuData: (data) => invoke("tray_update_menu", { data }),
    hideTrayPanel: () => trayPanel("hide"),
    openMainWindow: () => trayPanel("open"),
    quitApp: () => trayPanel("quit"),
    jumpToSessionFromTrayPanel: (id) => trayPanel("jump", id),
    connectToHostFromTrayPanel: (id) => trayPanel("connect", id),
    startPortForwardFromTrayPanel: (id) => trayPanel("forward", id),
    closeSessionFromTrayPanel: (id) => trayPanel("close", id),
    onTrayFocusSession: (callback) => subscribe("netcatty:tray:focusSession", callback),
    onTrayTogglePortForward(callback) {
      const toggle = subscribe("netcatty:tray:togglePortForward", ([id, start]) => callback(id, start));
      const start = subscribe("netcatty:trayPanel:startPortForward", (id) => callback(id, true));
      return () => { toggle(); start(); };
    },
    onTrayPanelJumpToSession: (callback) => subscribe("netcatty:trayPanel:jumpToSession", callback),
    onTrayPanelConnectToHost: (callback) => subscribe("netcatty:trayPanel:connectToHost", callback),
    onTrayPanelCloseSession: (callback) => subscribe("netcatty:trayPanel:closeSession", callback),
    onTrayPanelCloseRequest: (callback) => subscribe("netcatty:trayPanel:closeRequest", callback),
    onTrayPanelRefresh: (callback) => subscribe("netcatty:trayPanel:refresh", callback),
    onTrayPanelMenuData(callback) {
      let active = true;
      const unsubscribe = subscribe("netcatty:trayPanel:setMenuData", callback, () => {
        void invoke("tray_panel", { action: "data" }).then((data) => {
          if (active) deliver(callback, data);
        }).catch(report);
      });
      return () => { active = false; unsubscribe(); };
    },
    openSettingsWindow: () => invoke("settings_window", { open: true }),
    closeSettingsWindow: () => invoke("settings_window", { open: false }),
    openTerminalPopup: (payload) => invoke("open_terminal_popup", { payload }),
    openSessionInNewWindow: (payload) => invoke("open_session_window", { payload }),
    openEditorWindow: (snapshot) => editorResult("open_editor_window", { snapshot }, { success: false }),
    focusEditorWindow: (editorId) => editorResult("focus_editor_window", { editorId }, { success: false }),
    closeEditorWindowTabs: (request) => invoke("close_editor_window_tabs", { request }),
    saveEditorWindowTab: (snapshot) => editorResult("save_editor_window_tab", { snapshot }, { ok: false }),
    dockEditorWindowTab: (snapshot) => editorResult("dock_editor_window_tab", { snapshot }, { success: false }),
    reportEditorWindowDirty: (payload) => send("editor_window_dirty", payload),
    reportEditorWindowTabsClosed: (payload) => send("editor_window_tabs_closed", payload),
    remapEditorWindowSession: (remap) => send("editor_window_remap", { remap }),
    onEditorWindowOpenTab: (callback) => subscribe("netcatty:editor-open", (payload) => {
      try {
        callback(payload);
        editorReply("open", { requestId: payload.requestId, ok: true });
      } catch (error) {
        editorReply("open", { requestId: payload.requestId, ok: false, error: String(error) });
      }
    }, () => send("editor_window_ready")),
    onEditorWindowActivateTab: (callback) => subscribe("netcatty:editor-activate", callback),
    onEditorWindowCloseTabs: (callback) => subscribe("netcatty:editor-close-request", callback),
    reportEditorWindowCloseTabsResult: (payload) => editorReply("close", payload),
    onEditorWindowRemapSession: (callback) => subscribe("netcatty:editor-remap", callback),
    onEditorWindowSaveRequest: (callback) => subscribe("netcatty:editor-save-request", callback),
    reportEditorWindowSaveResult: (payload) => editorReply("save", payload),
    onEditorWindowDockRequest: (callback) => subscribe("netcatty:editor-dock-request", callback),
    reportEditorWindowDockResult: (payload) => editorReply("dock", payload),
    onEditorWindowDirtyChanged: (callback) => subscribe("netcatty:editor-dirty", callback),
    onEditorWindowTabsClosed: (callback) => subscribe("netcatty:editor-closed", callback),
    onCheckDirtyEditors: (callback) => subscribe("netcatty:query-dirty-editors", callback),
    reportDirtyEditorsResult: (hasDirty, reason, options) => editorReply("dirty", { ...options, hasDirty, reason }),
    onOpenSessionInNewWindow: (callback) => {
      let active = location.hash.startsWith("#/session-window");
      if (active) {
        peerSessionRequest ??= invoke("session_window_payload");
        peerSessionRequest.then(payload => {
          if (!active || !payload || peerSessionDelivered) return;
          peerSessionDelivered = true;
          callback(payload);
          send("session_window_delivered");
        }).catch(report);
      }
      return () => { active = false; };
    },
    closeTerminalPopup: (popupId) => invoke("close_terminal_popup", { popupId }),
    onTerminalPopupConfig(callback) {
      let active = true;
      terminalPopupConfig ??= invoke("terminal_popup_config");
      void terminalPopupConfig.then((payload) => {
        if (active && payload) deliver(callback, payload);
      }).catch(report);
      return () => { active = false; };
    },
    async rebindTerminalSessionOutput(sessionId, authorization) {
      const state = sessionFor(sessionId);
      const output = new window.__TAURI__.core.Channel((event) => handleEvent(state, sessionId, event));
      const result = await invoke("terminal_rebind", { sessionId, authorization, output });
      if (result.success) {
        state.command = result.command;
        state.closing = false;
      }
      return result;
    },
    restoreTerminalSessionOutput: (sessionId, _homeId, authorization) => handoff(sessionId, authorization, "restore"),
    requestTerminalSessionSnapshot: (sessionId, authorization) => handoff(sessionId, authorization, "snapshot"),
    applyTerminalSessionSnapshot: (sessionId, snapshot, context, authorization) =>
      handoff(sessionId, authorization, "apply", { snapshot, context }),
    reportTerminalAttachReady: (sessionId, authorization) => handoff(sessionId, authorization, "ready"),
    reportTerminalAttachFailed: (sessionId, authorization, error) => handoff(sessionId, authorization, "failed", { error }),
    markAttachPopupClosePrepared: (sessionId, authorization) => handoff(sessionId, authorization, "closePrepared"),
    getDetachedTerminalReplayData: (sessionId) => handoff(sessionId, undefined, "replay"),
    onTerminalPopupPrepareClose: (callback) => subscribe("netcatty:terminal-popup:prepare-close", callback),
    onTerminalPopupAttachClosed: (callback) => subscribe("netcatty:terminal-popup:attach-closed", callback),
    onTerminalSessionSnapshotRequest: (callback) => subscribe("netcatty:terminal:snapshot-request", callback),
    respondTerminalSessionSnapshot(requestId, snapshot, kittyKeyboardModeState, kittyKeyboardProtocolEnabled,
      passwordPromptActive, cwd, title, perCharacterInput) {
      snapshotReply(requestId, { snapshot, kittyKeyboardModeState, kittyKeyboardProtocolEnabled,
        passwordPromptActive, cwd, title, perCharacterInput });
    },
    onTerminalSessionApplySnapshot(callback) {
      return subscribe("netcatty:terminal:apply-snapshot", async (payload) => {
        try {
          if (await callback(payload) === true) snapshotReply(payload.requestId, { success: true });
        } catch (error) {
          snapshotReply(payload.requestId, { success: false, error: String(error) });
        }
      });
    },
    setWindowTitle: (title) => windowAction("title", title),
    onWindowFullScreenChanged: (callback) => observeWindowState("fullscreen", callback),
    onWindowMaximizeChanged: (callback) => observeWindowState("maximized", callback),
    readClipboardText: () => invoke("clipboard_text", { text: null }),
    writeClipboardText: async (text) => {
      await invoke("clipboard_text", { text });
      return true;
    },
    getAppLockRuntimeState: () => appLock("runtime"),
    getAppLockSettings: () => appLock("settings"),
    setAppLockTimeoutMinutes: (timeoutMinutes) => appLock("timeout", { timeoutMinutes }),
    requestAppLockEnable: () => appLock("enable"),
    requestAppLockDisable: (currentPassword) => appLock("disable", { currentPassword }),
    requestAppLockReset: (currentPassword) => appLock("reset", { currentPassword }),
    requestAppLockPasswordChange: (input) => appLock("password", input),
    setAppLockRuntimeLocked: (reason) => appLock("lock", { reason }),
    requestAppLockUnlock: (currentPassword) => appLock("unlock", { currentPassword }),
    reportAppLockActivity: () => appLock("activity"),
    onAppLockRuntimeStateChanged: (callback) => subscribe("netcatty:appLock:runtimeStateChanged", callback),
    onAppLockSettingsChanged: (callback) => subscribe("netcatty:appLock:settingsChanged", callback),
    onAppLockReopen: (callback) => subscribe("netcatty:app-lock:reopen", callback),
    credentialsAvailable: () => invoke("credentials_available"),
    credentialsEncrypt: (value) => invoke("credentials_field", { value, encrypt: true }),
    credentialsDecrypt: (value) => invoke("credentials_field", { value, encrypt: false }),
  };

  Object.defineProperty(window, "netcatty", { value: Object.freeze(api) });

  function sftp(sftpId, operation, encoding) {
    return invoke("operate_sftp", { sftpId, operation, encoding });
  }

  function localFiles(operation) {
    return invoke("operate_local_files", { operation });
  }

  document.addEventListener("mousedown", (event) => {
    if (event.button !== 0 || !(event.target instanceof HTMLElement)) return;
    const region = event.target.closest(
      ".app-drag, .app-no-drag, .no-drag, button, a, input, textarea, select, [role=button]",
    );
    if (!region?.classList.contains("app-drag")) return;
    void windowAction(event.detail === 2 ? "maximize" : "drag").catch(report);
  });
})();
