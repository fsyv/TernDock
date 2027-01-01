(() => {
  const isAppOrigin =
    (location.protocol === "tauri:" && location.host === "localhost") ||
    (["http:", "https:"].includes(location.protocol) && location.host === "tauri.localhost");
  if (window.top !== window || !isAppOrigin) return;

  const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
  async function invokeWithError(command, args) {
    try {
      return await invoke(command, args);
    } catch (error) {
      throw error instanceof Error ? error : new Error(String(error));
    }
  }
  const googleDrive = (operation, payload) => invokeWithError("google_drive", { operation, payload: payload ?? null });
  const oneDrive = (operation, payload) => invokeWithError("onedrive", { operation, payload: payload ?? null });
  const gitHub = (operation, payload) => invokeWithError("github_sync", { operation, payload: payload ?? null });
  const webdav = (operation, config, { syncedFile = null, etag = null } = {}) =>
    invokeWithError("webdav_sync", { operation, config: config ?? null, syncedFile, etag });
  const s3 = (operation, config, syncedFile = null) =>
    invokeWithError("s3_sync", { operation, config: config ?? null, syncedFile });
  const aiCallbacks = new Map();
  const codexQuestionListeners = new Set();
  const codexQuestionClearedListeners = new Set();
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
  const report = (error) => console.error("[TernDock desktop]", error);
  const send = (command, args) => void invoke(command, args).catch(report);
  const encoder = new TextEncoder();
  const sessions = new Map();
  const drainResponses = new Map();
  const hostKeyListeners = new Set();
  const hostKeyCancelledListeners = new Set();
  const chainProgressListeners = new Set();
  const sftpProgressListeners = new Set();
  const connectionReuseFallbackListeners = new Set();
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
  const pasteWriteListeners = new Set();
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
        authenticationFailures: new Set(),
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
    if (event.kind === "sftpProgress") {
      const { sessionId, label, status, detail } = event.request;
      for (const callback of sftpProgressListeners) deliver(() => callback(sessionId, label, status, detail ?? undefined));
      return;
    }
    if (event.kind === "connectionReuseFallback") {
      for (const callback of connectionReuseFallbackListeners) deliver(() => callback(event.sessionId, event.sourceSessionId));
      return;
    }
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
      if (event.kind === "replay" && !data) return;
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
    } else if (event.kind === "authFailed") {
      for (const callback of state.authenticationFailures) deliver(callback, event.request);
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
    if (sessions.get(sessionId)?.command === "start_plugin_connection") {
      return invoke("write_plugin_connection", args);
    }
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
    const requestId = options?.pasteRequestId;
    const sendReceipt = (details) => {
      if (typeof requestId !== "string" || requestId.length === 0) return;
      for (const callback of pasteWriteListeners) {
        deliver(callback, { sessionId, requestId, ...details });
      }
    };
    const state = sessions.get(sessionId);
    if (!state || state.closing) {
      sendReceipt({ done: true });
      return;
    }
    const epoch = state.inputEpoch;
    let completed = false;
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
        if (sessions.get(sessionId) !== state || epoch !== state.inputEpoch) break;
        completed = index + 1 === lines.length;
        sendReceipt(completed ? { index, done: true } : { index });
        if (!completed) {
          await new Promise((resolve) => setTimeout(resolve, delay));
        }
      }
    }).catch(report).finally(() => {
      if (!completed) sendReceipt({ done: true });
    });
  }

  const windowAction = (action, title) => invoke("window_action", { action, title });
  const windowState = (kind) => invoke("window_state", { kind });
  const appLock = (action, input) => invoke("app_lock", { action, input });
  const externalMcpSetup = (action, client) =>
    invoke("external_mcp", { operation: "clientSetup", input: { action, client } });
  const updateAiSessionScope = (sessions, chatSessionId, merge, delegationTag) => {
    if (!(isWindows || isMac) || typeof chatSessionId !== "string" || !chatSessionId) return;
    if (chatSessionId === "__external_mcp__" && !delegationTag) {
      return invoke("external_mcp", {
        operation: merge ? "mergeSessions" : "sessions", input: { sessions, chatSessionId },
      });
    }
    return invoke("update_ai_scope", { sessions, chatSessionId, merge, delegationTag });
  };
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
  const subscribe = (eventName, callback, onReady, options) => {
    let active = true;
    const listener = window.__TAURI__.event.listen(eventName, ({ payload }) => {
      if (active) deliver(callback, payload);
    }, options);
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
  let terminalKeyboardFocus = false;
  let keyboardGrabRequest = 0;
  let shortcutTarget = null;
  let shortcutQueue = Promise.resolve();
  const shortcutCodes = {
    9: "Tab", 13: "Enter", 27: "Escape", 32: "Space", 33: "PageUp", 34: "PageDown",
    35: "End", 36: "Home", 37: "ArrowLeft", 38: "ArrowUp", 39: "ArrowRight", 40: "ArrowDown",
    91: "MetaLeft", 92: "MetaRight", 115: "F4", 188: "Comma", 190: "Period",
  };
  const focusedRemoteCanvas = () => {
    const el = document.activeElement;
    return remoteKeyboardGrab && !document.hidden && document.hasFocus() &&
      el?.matches?.('canvas[data-remote-keyboard]') &&
      el.closest('[data-remote-desktop-capture="true"]') ? el : null;
  };
  const syncRemoteShortcuts = () => {
    const target = focusedRemoteCanvas();
    if (target === shortcutTarget) return shortcutQueue;
    shortcutTarget = target;
    const request = ++keyboardGrabRequest;
    shortcutQueue = shortcutQueue.then(async () => {
      if (request !== keyboardGrabRequest) return;
      const shortcuts = new window.__TAURI__.core.Channel();
      if (target) shortcuts.onmessage = ([vk, down, repeat, metaKey, altKey, ctrlKey]) => {
        // A queued key must never follow focus to a different session or dialog.
        if (request !== keyboardGrabRequest || target !== focusedRemoteCanvas()) return;
        const code = shortcutCodes[vk] ??
          (vk >= 65 && vk <= 90 ? "Key" + String.fromCharCode(vk) :
            vk >= 48 && vk <= 57 ? "Digit" + String.fromCharCode(vk) : null);
        if (!code) return;
        const key = code.startsWith("Meta") ? "Meta" : code.startsWith("Key") ? code.slice(3).toLowerCase() :
          code.startsWith("Digit") ? code.slice(5) : code === "Space" ? " " : code;
        target.dispatchEvent(new KeyboardEvent(down ? "keydown" : "keyup", {
          code, key, repeat, metaKey, altKey, ctrlKey, bubbles: true, cancelable: true,
          location: vk === 91 ? 1 : vk === 92 ? 2 : 0,
        }));
      };
      const result = await invoke("set_remote_desktop_keyboard_grab", { active: !!target, shortcuts });
      if (request === keyboardGrabRequest && target && !result.active) releaseRemoteKeyboardGrab();
    }).catch((error) => {
      if (request === keyboardGrabRequest) releaseRemoteKeyboardGrab();
      report(error);
    });
    return shortcutQueue;
  };
  const releaseRemoteKeyboardGrab = () => {
    if (!remoteKeyboardGrab) return;
    remoteKeyboardGrab = false;
    if (isWindows) void syncRemoteShortcuts();
    for (const callback of keyboardGrabListeners) deliver(callback, { active: false });
  };
  const resetRemoteKeyboardGrab = releaseRemoteKeyboardGrab;
  const refreshRemoteTarget = () => {
    if (remoteKeyboardGrab && isWindows) queueMicrotask(syncRemoteShortcuts);
  };
  document.addEventListener("focusin", refreshRemoteTarget);
  document.addEventListener("focusout", refreshRemoteTarget);
  window.addEventListener("blur", resetRemoteKeyboardGrab);
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) resetRemoteKeyboardGrab();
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
  // Native events can already be queued when a pane closes or a plugin
  // restarts. Keep the native handler until this WebView closes and let
  // components remove only their own JS subscriptions.
  function sharedEvent(name, options) {
    const subscribers = new Set();
    let listening = false;
    return (callback) => {
      const receive = (payload) => deliver(callback, payload);
      subscribers.add(receive);
      if (!listening) {
        listening = true;
        void window.__TAURI__.event.listen(name, ({ payload }) => {
          for (const subscriber of [...subscribers]) {
            if (subscribers.has(subscriber)) subscriber(payload);
          }
        }, options?.()).catch((error) => {
          listening = false;
          report(error);
        });
      }
      return () => { subscribers.delete(receive); };
    };
  }
  const desktopEvent = name => sharedEvent(name, () => ownWindowEvent());
  const isWindows = navigator.userAgent.includes("Windows");
  const isMac = /Macintosh|Mac OS X/.test(navigator.userAgent) || /^Mac/.test(navigator.platform);
  const remoteDesktop = Object.freeze({
    ...(isMac ? { delayInput: (ms) => invoke("remote_input_delay", { ms }) } : {}),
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
      if (isWindows) await syncRemoteShortcuts();
      return { success: true, active: remoteKeyboardGrab };
    },
    onKeyboardGrabChanged(callback) {
      keyboardGrabListeners.add(callback);
      const unlisten = isWindows && subscribe(
        "netcatty:remote-desktop:keyboard-grab-changed", releaseRemoteKeyboardGrab, undefined, ownWindowEvent(),
      );
      return () => {
        if (unlisten) unlisten();
        keyboardGrabListeners.delete(callback);
      };
    },
    getLocalDisplays: () => invoke("remote_desktop_displays"),
    onCertVerify: desktopEvent("netcatty:remote-desktop:cert-verify"),
    onStatus: desktopEvent("netcatty:remote-desktop:status"),
    onStats: desktopEvent("netcatty:remote-desktop:stats"),
  });

  const ownWindowEvent = () => ({ target: {
    kind: "WebviewWindow",
    label: window.__TAURI__.webviewWindow.getCurrentWebviewWindow().label,
  } });
  const launchEvents = (() => {
    const listeners = new Map();
    const startup = new Set();
    let settled = false;
    let ready;
    return {
      start() {
        return ready ??= Promise.all([
          window.__TAURI__.event.listen("netcatty:launch-intent", ({ payload }) => {
            for (const callback of listeners.get(payload.kind) ?? []) deliver(callback, payload);
          }, ownWindowEvent()),
          window.__TAURI__.event.listen("netcatty:startup:coldStartIntentsSettled", () => {
            settled = true;
            for (const callback of startup) deliver(callback);
            startup.clear();
          }, ownWindowEvent()),
        ]);
      },
      listen(kind, callback) {
        if (!listeners.has(kind)) listeners.set(kind, new Set());
        const group = listeners.get(kind);
        group.add(callback);
        return () => group.delete(callback);
      },
      settled(callback) {
        startup.add(callback);
        if (settled) queueMicrotask(() => { if (startup.delete(callback)) deliver(callback); });
        return () => startup.delete(callback);
      },
    };
  })();
  let windowSetPaneFullscreen;
  if (isWindows) {
    // WebView2 can consume Escape before the page gets a keydown, including
    // when a menu is open. Use a manual top-layer pane and let Tauri alone
    // own the native fullscreen transition. The canvas stays mounted.
    let pane = null;
    let expanded = false;
    let transitions = Promise.resolve();
    const clearPane = () => {
      const previous = pane;
      if (!previous) return;
      pane = null;
      previous.removeAttribute("popover");
      previous.removeAttribute("data-pane-fullscreen");
      document.dispatchEvent(new Event("terndock-pane-fullscreenchange"));
    };
    windowSetPaneFullscreen = async (root, enabled) => {
      if (enabled) {
        if (pane === root) return;
        if (pane || document.fullscreenElement || !root.isConnected ||
            !root.matches('[data-section="remote-desktop-pane"]')) throw new Error("Remote desktop is not available");
        root.setAttribute("popover", "manual");
        try {
          root.showPopover();
        } catch (error) {
          root.removeAttribute("popover");
          throw error;
        }
        pane = root;
        root.setAttribute("data-pane-fullscreen", "true");
        document.dispatchEvent(new Event("terndock-pane-fullscreenchange"));
      } else {
        if (pane !== root) return;
        clearPane();
      }
      const apply = transitions.then(async () => {
        if (pane) {
          if (expanded || await windowState("fullscreen") || !pane) return;
          await windowAction("enter-pane-fullscreen");
          expanded = true;
        } else if (expanded) {
          await windowAction("exit-pane-fullscreen");
          expanded = false;
        }
      });
      transitions = apply.catch(() => {});
      try {
        await apply;
      } catch (error) {
        if (enabled && pane === root) clearPane();
        throw error;
      }
    };
    window.addEventListener("resize", () => {
      if (!expanded || !pane) return;
      const owner = pane;
      const pending = transitions;
      void windowState("fullscreen").then(active => {
        if (!active && expanded && pane === owner && pending === transitions) {
          expanded = false;
          clearPane();
        }
      }).catch(report);
    });

    let zoom = Promise.resolve();
    window.addEventListener("keydown", (event) => {
      if (terminalKeyboardFocus || remoteKeyboardGrab || !event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
      const action = { "=": "in", "-": "out", "0": "reset" }[event.key];
      if (typeof action !== "string") return;
      const label = window.__TAURI__?.webviewWindow.getCurrentWebviewWindow().label;
      if (label !== "main" && !label?.startsWith("session-window-")) return;
      event.preventDefault();
      event.stopImmediatePropagation();
      zoom = zoom.then(() => invoke("desktop_zoom", { action })).catch(report);
    }, true);
  }
  const nativeDropPaths = new WeakMap();
  let activeFileDrag;
  if (isWindows) window.addEventListener("drop", (event) => {
    if (!event.isTrusted || !activeFileDrag || !event.dataTransfer) return;
    const files = Array.from(event.dataTransfer.files);
    const paths = activeFileDrag.paths;
    if (files.length !== paths.length || files.some((file, index) =>
      file.name.toLowerCase() !== paths[index].split(/[\\/]/).at(-1).toLowerCase())) return;
    files.forEach((file, index) => nativeDropPaths.set(file, paths[index]));
  }, true);
  const launchPreference = (kind, enabled) => invoke("launch_preferences", { kind, enabled });
  const setAppearance = (op, fields) => invoke("set_appearance", { request: { op, ...fields } });
  const aiCli = (op, fields = {}) => invoke("ai_cli_request", { request: { op, ...fields } });
  const plugins = (op, request = {}) => invoke("plugins_request", { op, request });
  const pluginSync = (operation, request = {}) => plugins("syncProvider", {
    ...request, operation, requestId: request.requestId || crypto.randomUUID(),
  });
  const fromBase64 = (data) => typeof Uint8Array.fromBase64 === "function"
    ? Uint8Array.fromBase64(data) : Uint8Array.from(atob(data), (byte) => byte.charCodeAt(0));
  const pluginMarket = (op, fields = {}) => invoke("plugin_catalog_request", { request: { op, ...fields } });
  const uploadStages = new Map();
  const uploadStage = (op, fields) => invoke("upload_stage", { request: { op, ...fields } });
  const toolOutput = (op, fields = {}) => invoke("tool_output", { request: { op, ...fields } });
  async function stageUploadFile(file, transferId) {
    if (!file || typeof file.stream !== "function") throw new Error("Upload file streaming is unavailable");
    uploadStages.get(transferId)?.abort(new Error("Upload staging superseded"));
    const controller = new AbortController();
    const { signal } = controller;
    uploadStages.set(transferId, controller);
    let reader;
    let id;
    let completed;
    const cancelRead = () => { void reader?.cancel(signal.reason).catch(() => {}); };
    try {
      const stage = await uploadStage("open", { name: file.name || "upload.bin", size: file.size });
      id = stage.stageId;
      signal.throwIfAborted();
      reader = file.stream().getReader();
      signal.addEventListener("abort", cancelRead, { once: true });
      const limit = 512 * 1024;
      while (true) {
        signal.throwIfAborted();
        const { done, value } = await reader.read();
        signal.throwIfAborted();
        if (done) break;
        if (!value?.byteLength) continue;
        for (let offset = 0; offset < value.byteLength; offset += limit) {
          signal.throwIfAborted();
          const chunk = value.subarray(offset, offset + limit);
          await uploadStage("write", { id, data: desktopBase64(chunk) });
        }
      }
      const result = await uploadStage("finish", { id });
      completed = result.localPath;
      signal.throwIfAborted();
      return completed;
    } catch (error) {
      if (completed) await uploadStage("delete", { path: completed }).catch(() => {});
      else if (id) await uploadStage("abort", { id }).catch(() => {});
      throw error;
    } finally {
      signal.removeEventListener("abort", cancelRead);
      reader?.releaseLock();
      if (uploadStages.get(transferId) === controller) uploadStages.delete(transferId);
    }
  }

  const api = {
    ...(typeof netcattyDoubleClick !== "undefined" && netcattyDoubleClick
      ? { doubleClickMetrics: Object.freeze(netcattyDoubleClick) } : {}),
    sunshineAvailable: isWindows || isMac,
    ...(isMac ? { sunshineWebInput: true, sunshineMouseCapture: true,
      finderAppLinks: typeof netcattyFinderLinks !== "undefined" && netcattyFinderLinks === true,
      nativeAv1: typeof netcattyNativeAv1 !== "undefined" && netcattyNativeAv1 === true } : {}),
    ...(isMac ? { updateSource: "manual" } : {}),
    ...(isMac || isWindows ? {
      // Only the native desktop manager is shared. On macOS the runtime
      // returns nativeDesktopOnly and an empty contributions snapshot.
      getPluginRuntimeStatus: () => plugins("status"),
      getPluginContributions: (options) => plugins("contributions", options),
      onPluginContributionsChanged: sharedEvent("netcatty:plugins:contributions-changed"),
      listPlugins: () => plugins("list"),
      previewLocalPlugin: (archivePath) => plugins("previewLocal", { archivePath }),
      installPluginPackage: (archivePath, options) => plugins("install", { archivePath, enable: options?.enable === true,
        ...(options?.reviewed ? { reviewed: options.reviewed } : {}) }),
      nativeDesktop: (pluginId, action, options) => {
        if (action === "removeVersions") return plugins("native", { pluginId, action, versions: options?.versions, archiveSha256: options?.archiveSha256 });
        if (action === "enable") return plugins("native", { pluginId, action, archiveSha256: options?.archiveSha256 });
        if (action === "rollback") return plugins("native", { pluginId, action, version: options?.version, archiveSha256: options?.archiveSha256 });
        if (action === "probe") return plugins("native", { pluginId, action });
        return Promise.reject(new Error("Unsupported desktop extension action"));
      },
      setPluginEnabled: (pluginId, enabled) => plugins("enabled", { pluginId, enabled }),
      uninstallPlugin: (pluginId, clearNative, standbyArchiveSha256) => plugins("uninstall", {
        pluginId, clearNative, ...(standbyArchiveSha256 === undefined ? {} : { standbyArchiveSha256 }),
      }),
      showSystemNotification: (payload) => invoke("show_notification", { payload: payload ?? {} }),
      getSessionPwd: (sessionId, options) => invoke("session_pwd", { sessionId, options: options ?? null }),
      ptyGetChildProcesses: (sessionId) => invoke("pty_get_child_processes", { sessionId }),
      getSystemInfo: () => invoke("get_system_info"),
      confirmCloseBusy: (payload) => invoke("confirm_close_busy", { payload: payload ?? null }),
    } : {}),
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
    onSftpConnectionProgress(callback) {
      sftpProgressListeners.add(callback);
      return () => sftpProgressListeners.delete(callback);
    },
    onConnectionReuseFallback(callback) {
      connectionReuseFallbackListeners.add(callback);
      return () => connectionReuseFallbackListeners.delete(callback);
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
    generateKeyPair: (options) => invoke("generate_key_pair", { options }),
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
    openExternal: (url) => invokeWithError("open_external_link", { url }),
    focusHostBrowser: (hostId) => invokeWithError("focus_host_browser", { hostId }),
    openHostBrowser: (options) => invokeWithError("open_host_browser", {
      options, output: new window.__TAURI__.core.Channel(authenticationEvent),
    }),
    openHostBrowserUrl: (options) => invokeWithError("open_host_browser_url", { options }),
    getHostBrowserPanelState: (browserId) => invokeWithError("get_host_browser_panel_state", { browserId }),
    setHostBrowserPanelLayout: (options) => invokeWithError("set_host_browser_panel_layout", { options }),
    commandHostBrowserPanel: (browserId, command) => invokeWithError("command_host_browser_panel", { browserId, command }),
    closeHostBrowserPanel: (browserId) => invokeWithError("close_host_browser_panel", { browserId }),
    requestHostBrowserPanel: (request) => invokeWithError("request_host_browser_panel", { request }),
    onHostBrowserPanelRequest: (callback) => subscribe("netcatty:host-browser:panel-request", callback),
    onHostBrowserPanelEvent: (callback) => subscribe("netcatty:host-browser:panel-event", callback),
    listHostBrowserPanelBookmarks: (browserId) => invokeWithError("list_host_browser_panel_bookmarks", { browserId }),
    saveHostBrowserPanelBookmark: (browserId, bookmark) => invokeWithError("save_host_browser_panel_bookmark", { browserId, bookmark }),
    removeHostBrowserPanelBookmark: (browserId, id) => invokeWithError("remove_host_browser_panel_bookmark", { browserId, id }),
    listHostBrowserPanelDownloads: (browserId) => invokeWithError("list_host_browser_panel_downloads", { browserId }),
    commandHostBrowserPanelDownload: (browserId, command) => invokeWithError("command_host_browser_panel_download", { browserId, command }),
    getHostBrowserBookmarks: () => invokeWithError("get_host_browser_bookmarks"),
    applyHostBrowserBookmarks: (items) => invokeWithError("apply_host_browser_bookmarks", { items }),
    onHostBrowserBookmarksChanged: (callback) => subscribe("netcatty:host-browser:bookmarks-changed", () => callback()),
    getHttpNetworkProxy: () => invoke("get_http_network_proxy"),
    setHttpNetworkProxy: (settings) => invokeWithError("set_http_network_proxy", { settings: settings ?? null }),
    aiSyncProviders: (providers) => invoke("ai_sync_providers", { providers }),
    aiSyncWebSearch: (apiHost, apiKey) => invoke("ai_sync_web_search", { apiHost: apiHost ?? null, apiKey: apiKey ?? null }),
    aiMcpSyncPermissionGrants: (grants) => invoke("ai_privacy", { operation: "syncNoteGrants", payload: grants }),
    ...(isWindows || isMac ? {
      externalMcpGetStatus: () => invoke("external_mcp", { operation: "status", input: null }),
      externalMcpSetEnabled: (enabled) => invoke("external_mcp", { operation: "enabled", input: { enabled } }),
      externalMcpSetConfig: (input) => invoke("external_mcp", { operation: "configure", input: input ?? {} }),
      externalMcpGetUniversalSetupPrompt: () => externalMcpSetup("prompt"),
      externalMcpCodexGetStatus: () => externalMcpSetup("status", "codex"),
      externalMcpCodexAdd: () => externalMcpSetup("add", "codex"),
      externalMcpClaudeGetStatus: () => externalMcpSetup("status", "claude"),
      externalMcpClaudeAdd: () => externalMcpSetup("add", "claude"),
      externalMcpGrokGetStatus: () => externalMcpSetup("status", "grok"),
      externalMcpGrokAdd: () => externalMcpSetup("add", "grok"),
      aiMcpSetPermissionMode: (mode) => invoke("external_mcp", { operation: "permissionMode", input: { mode } }),
      setExternalMcpApprovalAlertMode: (input) => invoke("external_mcp", { operation: "approvalAlertMode", input }),
      respondMcpApproval: (approvalId, approved) => invoke("external_mcp", { operation: "approval", input: { approvalId, approved } }),
      cancelMcpApprovalTimeout: (approvalId) => invoke("external_mcp", { operation: "approvalReview", input: { approvalId } }),
      onMcpApprovalRequest: (callback) => subscribe("netcatty:ai:mcp:approval-request", callback),
      onMcpApprovalCleared: (callback) => subscribe("netcatty:ai:mcp:approval-cleared", callback),
      aiMcpUpdateSessions: (sessions, chatSessionId, delegationTag) => updateAiSessionScope(sessions, chatSessionId, false, delegationTag),
      aiMcpMergeSessions: (sessions, chatSessionId, delegationTag) => updateAiSessionScope(sessions, chatSessionId, true, delegationTag),
      aiMcpUpdateLiveSessions: (sessions) => invoke("update_ai_live_sessions", { sessions }),
      aiMcpUpdateAttachments: (attachments, chatSessionId) =>
        invoke("update_ai_attachments", { attachments, chatSessionId: chatSessionId ?? "" }),
      aiExecRequiresNativeReview: true,
      aiNativeReviews: Object.freeze(typeof netcattyCattyNativeReviews === "undefined" ? [] : netcattyCattyNativeReviews),
      aiExec: (sessionId, command, chatSessionId, delegationTag) =>
        invoke("ai_exec_terminal", { sessionId, command, chatSessionId: chatSessionId ?? "", delegationTag }),
      aiCattyCancelExec: (chatSessionId, delegationTag) => invoke("ai_terminal_control", {
        operation: "cancel", input: { chatSessionId, delegationTag },
      }),
      aiSetChatSessionCancelled: (chatSessionId, cancelled = true, delegationTag) => invoke("ai_terminal_control", {
        operation: "setCancelled", input: { chatSessionId, cancelled, delegationTag },
      }),
      aiMcpSetCommandBlocklist: (blocklist) => invoke("ai_terminal_control", { operation: "blocklist", input: { blocklist } }),
      aiMcpSetCommandTimeout: (timeout) => invoke("ai_terminal_control", { operation: "timeout", input: { timeout } }),
      aiCapability: (rpcMethod, params, chatSessionId, delegationTag) =>
        rpcMethod === "netcatty/exec"
          ? invoke("ai_exec_terminal", { sessionId: params?.sessionId ?? "", command: params?.command ?? "",
              chatSessionId: chatSessionId ?? "", delegationTag })
          : invoke("ai_capability", { rpcMethod, params: params ?? {}, chatSessionId: chatSessionId ?? "", delegationTag }),
    } : {}),
    aiAllowlistAddHost: (baseURL) => invoke("ai_allowlist_add_host", { baseUrl: baseURL }),
    aiFetch: (url, method, headers, body, providerId, publicUrl, followRedirects, skipTLSVerify, requestId) =>
      invoke("ai_fetch", { request: { url, method, headers, body, providerId, publicUrl: Boolean(publicUrl), followRedirects: Boolean(followRedirects), skipTLSVerify: Boolean(skipTLSVerify), requestId } }),
    aiChatStream,
    onVaultAgentRequest: (callback) => subscribe("netcatty:ai:vault-agent:request", callback),
    respondVaultAgent: (requestId, response) => invoke("terminal_snapshot_reply", { requestId, response }),
    aiPrivacySetConfig: (payload) => invoke("external_mcp", { operation: "configure", input: { redaction: payload ?? null } }),
    aiPrivacyStatus: () => invoke("ai_privacy", { operation: "status", payload: null }),
    aiPrivacyTransform: (payload) => invoke("ai_privacy", { operation: "transform", payload }),
    aiPrivacyClearSession: (sessionId) => invoke("ai_privacy", { operation: "clear", payload: sessionId }),
    aiUserSkillsGetStatus: () => invoke("ai_skills", { operation: "status", payload: null }),
    aiUserSkillsOpenFolder: () => invoke("ai_skills", { operation: "open", payload: null }),
    aiUserSkillsBuildContext: (prompt, selectedSkillSlugs) =>
      invoke("ai_skills", { operation: "context", payload: { prompt, selectedSkillSlugs } }),
    aiChatSaveTextFile: ({ name, content } = {}) =>
      invoke("ai_chat_save_text_file", { input: { name, content } }),
    aiSessionsBackupWrite: (payload) => invoke("ai_sessions_backup", { operation: "write", payload: payload ?? null }),
    aiSessionsBackupReadLatest: () => invoke("ai_sessions_backup", { operation: "readLatest", payload: null }),
    aiSessionsBackupExport: (payload) => invoke("ai_sessions_backup", { operation: "export", payload: payload ?? null }),
    aiSessionsBackupImport: () => invoke("ai_sessions_backup", { operation: "import", payload: null }),
    getCrashLogs: () => invoke("crash_log", { operation: "list", payload: null }),
    readCrashLog: (fileName) => invoke("crash_log", { operation: "read", payload: fileName }),
    clearCrashLogs: () => invoke("crash_log", { operation: "clear", payload: null }),
    openCrashLogsDir: () => invoke("crash_log", { operation: "open", payload: null }),
    logDiagnostic: (payload) => invoke("crash_log", { operation: "diagnostic", payload: payload ?? null }),
    notifySettingsChanged: (payload) => send("settings_changed", { payload }),
    onSettingsChanged: (callback) => subscribe("netcatty:settings:changed", callback, undefined, ownWindowEvent()),
    async aiChatCancel(requestId) {
      const pending = aiPendingStarts.get(requestId);
      if (pending) pending.cancelled = true;
      const cancelled = await invoke("ai_chat_cancel", { requestId });
      return Boolean(pending) || cancelled;
    },
    onAiStreamData: (requestId, callback) => listenAiStream("data", requestId, callback),
    onAiStreamEnd: (requestId, callback) => listenAiStream("end", requestId, callback),
    onAiStreamError: (requestId, callback) => listenAiStream("error", requestId, callback),
    prepareOAuthCallback: () => invokeWithError("oauth_prepare"),
    awaitOAuthCallback: (expectedState, sessionId) => invokeWithError("oauth_await", {
      expectedState: expectedState ?? null, sessionId: sessionId ?? null,
    }),
    cancelOAuthCallback: (sessionId) => invokeWithError("oauth_cancel", { sessionId: sessionId ?? null }),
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
    githubRefreshDeviceFlowToken: (options) => gitHub("refresh", options),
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
      password: options?.sudo === true ? options.password : undefined,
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
    createEmptySftp: (sftpId, path, encoding) => sftp(sftpId, { kind: "createEmpty", path }, encoding),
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
    readRemoteHistory: (sessionId, limit) => invoke("read_remote_history", { sessionId, limit: limit ?? null }),
    sameHostCopyDirectory: (sftpId, sourcePath, targetPath, encoding, transferId) =>
      invoke("same_host_copy_directory", { request: { sftpId, sourcePath, targetPath, encoding, transferId } }),
    downloadSftpToTempWithProgress: (sftpId, remotePath, fileName, encoding, transferId) =>
      invoke("download_sftp_edit", { options: { sftpId, remotePath, fileName, encoding, transferId } }),
    startFileWatch: (localPath, remotePath, sftpId, encoding) =>
      invoke("sftp_editor_watch", { request: { op: "start", localPath, remotePath, sftpId, encoding } }),
    stopFileWatch: (watchId, cleanupTempFile = false) =>
      invoke("sftp_editor_watch", { request: { op: "stop", watchId, cleanupTempFile } }),
    listFileWatches: () => invoke("sftp_editor_watch", { request: { op: "list" } }),
    registerTempFile: (sftpId, localPath) => invoke("sftp_editor_watch", { request: { op: "register", sftpId, localPath } }),
    unregisterTempFile: (sftpId, localPath) => invoke("sftp_editor_watch", { request: { op: "unregister", sftpId, localPath } }),
    async deleteTempFile(localPath) {
      const editor = await invoke("sftp_editor_watch", { request: { op: "delete", localPath } });
      return editor?.success ? editor : uploadStage("delete", { path: localPath });
    },
    stageUploadFile,
    getToolOutputPersistenceStatus: () => toolOutput("status"),
    writeToolOutputTemp: (record, content) => toolOutput("write", { record, content }),
    restoreToolOutputTemp: (handleId, chatSessionId) => toolOutput("restore", { handleId, chatSessionId }),
    readToolOutputTemp: (path, request) => toolOutput("read", { path, request }),
    deleteToolOutputTemp: (path) => toolOutput("delete", { path }),
    deleteChatToolOutputsTemp: (chatSessionId) => toolOutput("deleteChat", { chatSessionId }),
    deleteTerminalToolOutputsTemp: (chatSessionId, terminalSessionId) => toolOutput("deleteChatTerminal", { chatSessionId, terminalSessionId }),
    deleteTerminalToolOutputsEverywhereTemp: (terminalSessionId) => toolOutput("deleteTerminal", { terminalSessionId }),
    async cancelStagedUploadFile(transferId) {
      const controller = uploadStages.get(transferId);
      controller?.abort(new Error("Upload staging cancelled"));
      return { success: Boolean(controller) };
    },
    onFileWatchSynced: (callback) => subscribe("netcatty:filewatch:synced", callback),
    onFileWatchError: (callback) => subscribe("netcatty:filewatch:error", callback),
    onFileWatchStopped: (callback) => subscribe("netcatty:filewatch:stopped", callback),
    getTempDirInfo: () => invoke("temp_directory", { request: { op: "info" } }),
    chooseTempDir: () => invoke("temp_directory", { request: { op: "choose" } }),
    setCustomTempDir: (directory) => invoke("temp_directory", { request: { op: "set", directory } }),
    resetCustomTempDir: () => invoke("temp_directory", { request: { op: "reset" } }),
    clearTempDir: () => invoke("temp_directory", { request: { op: "clear" } }),
    getTempDirPath: () => invoke("temp_directory", { request: { op: "path" } }),
    openTempDir: () => invoke("temp_directory", { request: { op: "open" } }),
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
    listFigSpecs: async (hostOs) => {
      const index = await loadFigSpecIndex();
      return index?.lists[hostOs === "macos" ? "macos" : "default"] ?? [];
    },
    loadFigSpec: async (commandName, hostOs) => {
      const index = await loadFigSpecIndex();
      if (!index || typeof commandName !== "string") return null;
      const ids = hostOs === "macos" && Object.hasOwn(index.macOverrides, commandName)
        ? index.macOverrides : index.defaultIds;
      return Object.hasOwn(ids, commandName) && Number.isSafeInteger(ids[commandName])
        ? figSpecAsset(ids[commandName]) : null;
    },
    listAutocompleteLocalDir: (path, foldersOnly, filterPrefix, limit) =>
      invoke("autocomplete_local_dir", { query: { path, foldersOnly, filterPrefix, limit } }),
    listAutocompleteRemoteDir: (sessionId, path, foldersOnly, filterPrefix, limit) =>
      invoke("autocomplete_remote_dir", { sessionId, query: { path, foldersOnly, filterPrefix, limit } }),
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
    createEmptyLocal: (path) => localFiles({ kind: "createEmpty", path }),
    lstatLocal: (path) => localFiles({ kind: "stat", path, follow: false }),
    realpathLocal: (path) => localFiles({ kind: "realpath", path }),
    mkdirLocal: (path) => localFiles({ kind: "mkdir", path }),
    renameLocalFile: (oldPath, newPath) => localFiles({ kind: "rename", oldPath, newPath }),
    deleteLocalFile: (path, expectedType) => localFiles({ kind: "delete", path, expectedType }),
    writeToSession,
    onAuthFailed(sessionId, callback) {
      const listeners = sessionFor(sessionId).authenticationFailures;
      listeners.add(callback);
      return () => listeners.delete(callback);
    },
    getSshDebugLogInfo: () => invoke("ssh_debug_log_info"),
    openSshDebugLogDir: () => invoke("open_ssh_debug_log_dir"),
    onTerminalPasteWrite(callback) {
      pasteWriteListeners.add(callback);
      return () => pasteWriteListeners.delete(callback);
    },
    execCommand: (options) => invoke("export_ssh_key", {
      options,
      output: new window.__TAURI__.core.Channel(authenticationEvent),
    }),
    interruptSession(sessionId, _trace, options) {
      const state = sessions.get(sessionId);
      if (!state) return;
      state.inputEpoch += 1;
      if (options?.cancelPendingWritesOnly !== true) {
        void sendBytes(sessionId, Uint8Array.of(3)).catch(report);
      }
    },
    resizeSession: (sessionId, cols, rows) => {
      if (sessions.get(sessionId)?.command === "start_plugin_connection") {
        send("control_plugin_connection", { sessionId, operation: "resize", payload: { columns: cols, rows } });
      } else send("resize_local", { sessionId, cols, rows });
    },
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
      if (state?.command === "start_plugin_connection") {
        await invoke("control_plugin_connection", { sessionId, operation: "close", payload: {}, bootEpoch });
      } else await invoke("close_local", { sessionId, bootEpoch });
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
    rendererReady: () => void (isWindows ? launchEvents.start() : Promise.resolve())
      .then(() => windowAction("renderer-ready")).catch(report),
    windowMinimize: () => windowAction("minimize"),
    windowMaximize: async () => {
      await windowAction("maximize");
      return windowState("maximized");
    },
    windowClose: () => windowAction("close"),
    windowIsMaximized: () => windowState("maximized"),
    windowIsFullscreen: () => windowState("fullscreen"),
    ...(isWindows ? {
      windowSetPaneFullscreen,
      windowPointerAtPaneTop: (centerOnly) => windowState(centerOnly ? "pane-top-center" : "pane-top-edge"),
    } : {}),
    windowFocus: () => windowAction("focus"),
    ...(isMac ? { setTheme: (theme) => invoke("set_window_theme", { theme }) } : {}),
    setTerminalKeyboardFocus: (focused) => { terminalKeyboardFocus = focused === true; },
    setCloseToTray: (enabled) => trayPreferences("close", enabled),
    isCloseToTray: () => trayPreferences("close"),
    setShowTrayIcon: (enabled) => trayPreferences("icon", enabled),
    isShowTrayIcon: () => trayPreferences("icon"),
    registerGlobalHotkey: (hotkey) => setWindowShortcut(hotkey),
    unregisterGlobalHotkey: () => setWindowShortcut(),
    getGlobalHotkeyStatus: () => shortcutUpdate.then(() => invoke("window_shortcut_status")),
    onWindowShown: (callback) => subscribe("netcatty:window:shown", callback),
    onWindowCommandCloseRequested: (callback) => subscribe("netcatty:window:command-close", () => callback(), undefined, ownWindowEvent()),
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
    async openSettingsWindow() {
      // The native command resolves with unit. The renderer expects a success flag.
      await invoke("settings_window", { open: true });
      return true;
    },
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
    notifyTerminalSessionDisplayReady(sessionId) {
      void handoff(sessionId, undefined, "displayReady").catch(report);
    },
    requestTerminalSessionSnapshot: (sessionId, authorization) => handoff(sessionId, authorization, "snapshot"),
    applyTerminalSessionSnapshot: (sessionId, snapshot, context, authorization) =>
      handoff(sessionId, authorization, "apply", { snapshot, context }),
    reportTerminalAttachReady: (sessionId, authorization) => handoff(sessionId, authorization, "ready"),
    reportTerminalAttachFailed: (sessionId, authorization, error) => handoff(sessionId, authorization, "failed", { error }),
    markAttachPopupClosePrepared: (sessionId, authorization) => handoff(sessionId, authorization, "closePrepared"),
    getDetachedTerminalReplayData: (sessionId) => handoff(sessionId, undefined, "replay"),
    onTerminalPopupPrepareClose: (callback) => subscribe("netcatty:terminal-popup:prepare-close", callback),
    onTerminalPopupAttachClosed(callback) {
      const stopClosed = subscribe("netcatty:terminal-popup:attach-closed", callback);
      const stopRestore = subscribe("netcatty:terminal-popup:restore-output", ({ sessionId, authorization }) => {
        const state = sessionFor(sessionId);
        const output = new window.__TAURI__.core.Channel((event) => handleEvent(state, sessionId, event));
        void handoff(sessionId, authorization, "restoreOutput", { output }).catch(report);
      }, undefined, ownWindowEvent());
      return () => { stopClosed(); stopRestore(); };
    },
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
    listSystemFonts: () => invoke("system_font_families"),
    // Only xterm's local shaping path needs more than family names.
    async readLigatureFont(family) {
      if (!netcattyWindowsBuild) return null;
      const data = await invoke("terminal_ligature_font", { family });
      return data.byteLength ? data : null;
    },
    readClipboardText: () => invoke("clipboard_text", { text: null }),
    ...(isMac ? {
      async readClipboardForSync(includeImage) {
        const bytes = new Uint8Array(await invoke("clipboard_for_sync", { includeImage }));
        if (!bytes.length) return { text: "", pngBytes: null };
        if (bytes[0] === 1) return { text: new TextDecoder().decode(bytes.subarray(1)), pngBytes: null };
        if (bytes[0] === 2 && includeImage) return { text: "", pngBytes: bytes.subarray(1) };
        throw new Error("Unexpected clipboard format");
      },
    } : {}),
    previewTotp: (payload) => invoke("preview_totp", { payload: payload ?? null }),
    readClipboardFiles: () => invoke("clipboard_data", { operation: "files" }),
    readClipboardImage: () => invoke("clipboard_data", { operation: "image" }),
    hasClipboardImage: () => invoke("clipboard_data", { operation: "hasImage" }),
    async readClipboardImagePng() {
      const bytes = new Uint8Array(await invoke("clipboard_image_png"));
      return bytes.length ? bytes : null;
    },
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
    getAppLockSystemUnlockStatus: () => appLock("system-status"),
    setAppLockSystemUnlockEnabled: (input) => appLock("system-settings", input),
    requestAppLockSystemUnlock: () => appLock("system-unlock"),
    reportAppLockActivity: () => appLock("activity"),
    onAppLockRuntimeStateChanged: (callback) => subscribe("netcatty:appLock:runtimeStateChanged", callback),
    onAppLockSettingsChanged: (callback) => subscribe("netcatty:appLock:settingsChanged", callback),
    onAppLockReopen: (callback) => subscribe("netcatty:app-lock:reopen", callback),
    credentialsAvailable: () => invoke("credentials_available"),
    credentialsEncrypt: (value) => invoke("credentials_field", { value, encrypt: true }),
    credentialsDecrypt: (value) => invoke("credentials_field", { value, encrypt: false }),
    getVaultBackupCapabilities: () => invoke("vault_backup", { request: { op: "capabilities" } }),
    createVaultBackup: (options) => invoke("vault_backup", {
      request: { op: "create", options: options ?? {}, locale: new Intl.Collator().resolvedOptions().locale },
    }),
    listVaultBackups: () => invoke("vault_backup", { request: { op: "list" } }),
    readVaultBackup: ({ id } = {}) => invoke("vault_backup", { request: { op: "read", id } }),
    trimVaultBackups: ({ maxCount } = {}) => invoke("vault_backup", { request: { op: "trim", maxCount: maxCount ?? null } }),
    clearVaultBackups: () => invoke("vault_backup", { request: { op: "clear" } }),
    openVaultBackupDir: () => invoke("vault_backup", { request: { op: "openDir" } }),
    onVaultBackupsChanged: (callback) => subscribe("netcatty:vaultBackups:changed", () => callback()),
    scriptRecordingStart: (sessionId) => invoke("script_recording", { sessionId, request: { op: "start" } }),
    scriptRecordingStop: (sessionId) => invoke("script_recording", { sessionId, request: { op: "stop" } }),
    scriptRecordingAppendStep: (sessionId, step) => invoke("script_recording", { sessionId, request: { op: "append", step } }),
    scriptRun: (params) => invoke("script_run", { params }),
    scriptStop: (runId) => invoke("script_control", { request: { op: "stop", runId } }),
    scriptPause: (runId) => invoke("script_control", { request: { op: "pause", runId } }),
    scriptResume: (runId) => invoke("script_control", { request: { op: "resume", runId } }),
    scriptGetRuns: (sessionId) => invoke("script_control", { request: { op: "list", sessionId } }),
    scriptDialogResponse: (requestId, value, cancelled) => invoke("script_control", { request: { op: "reply", requestId, dialog: true, value, cancelled } }),
    scriptScreenSnapshotResponse: (requestId, value) => invoke("script_control", { request: { op: "reply", requestId, dialog: false, value } }),
    onScriptRunsUpdated: (callback) => subscribe("netcatty:script:runs-updated", callback),
    onScriptDialogRequest: (callback) => subscribe("netcatty:script:dialog-request", callback),
    onScriptScreenSnapshotRequest: (callback) => subscribe("netcatty:script:screen-snapshot-request", callback),
    onScriptSessionInput: (callback) => subscribe("netcatty:script:session-input", callback),
    ...(isWindows ? {
      onSshDeepLink: (callback) => launchEvents.listen("ssh", callback),
      onTelnetDeepLink: (callback) => launchEvents.listen("telnet", callback),
      onJmsDeepLink: (callback) => launchEvents.listen("jms", callback),
      onOpenTerminalPath: (callback) => launchEvents.listen("terminalPath", callback),
      onColdStartIntentsSettled: (callback) => launchEvents.settled(callback),
      getSshDeepLinkEnabled: () => launchPreference("ssh"),
      setSshDeepLinkEnabled: (enabled) => launchPreference("ssh", enabled),
      getJmsDeepLinkEnabled: () => launchPreference("jms"),
      setJmsDeepLinkEnabled: (enabled) => launchPreference("jms", enabled),
      getExplorerContextMenuEnabled: () => launchPreference("explorer"),
      setExplorerContextMenuEnabled: (enabled) => launchPreference("explorer", enabled),
      setTheme: (theme) => setAppearance("theme", { theme }),
      setBackgroundColor: (color) => setAppearance("background", { color }),
      setWindowOpacity: (opacity) => setAppearance("opacity", { opacity }),
      setWindowBackgroundBlur: async () => false,
      setAppIconVariant: (variant) => setAppearance("icon", { variant }),
      setLanguage: (language) => setAppearance("language", { language }),
      onLanguageChanged: (callback) => subscribe("netcatty:languageChanged", callback, undefined, ownWindowEvent()),
      onSystemThemeChanged: (callback) => subscribe("netcatty:system-theme-changed", callback, undefined, ownWindowEvent()),
      aiDiscoverAgents: (options) => aiCli("discover", options),
      aiPrewarmShellEnv: () => aiCli("prewarm"),
      aiResolveCli: (options) => aiCli("resolve", options),
      aiCodexGetIntegration: (options) => aiCli("codexStatus", options),
      codexAppServerGetStatus: (agentCommand, agentEnv) => aiCli("codexAppServerStatus", { agentCommand, agentEnv }),
      aiSdkAgentAccountInfo: (agentEnv, agentCommand) => aiCli("codebuddyAccountInfo", { agentCommand, agentEnv }),
      aiSdkAgentMcpStatus: (agentEnv, agentCommand) => aiCli("codebuddyMcpStatus", { agentCommand, agentEnv }),
      aiSdkAgentPluginInstall: ({ name, marketplace } = {}) => aiCli("codebuddyPlugin", { change: { operation: "installPlugin", name, marketplace } }),
      aiSdkAgentPluginEnable: (name, marketplace) => aiCli("codebuddyPlugin", { change: { operation: "enablePlugin", name, marketplace } }),
      aiSdkAgentPluginDisable: (name, marketplace) => aiCli("codebuddyPlugin", { change: { operation: "disablePlugin", name, marketplace } }),
      aiSdkAgentMarketplaceInstall: ({ name, repo, autoUpdate } = {}) => aiCli("codebuddyPlugin", { change: { operation: "installMarketplace", name, repo, autoUpdate } }),
      aiSdkAgentMarketplaceRemove: ({ name, removePlugins } = {}) => aiCli("codebuddyPlugin", { change: { operation: "removeMarketplace", name, removePlugins } }),
      aiSdkAgentListModels: (sdkBackend, _cwd, _providerId, _chatSessionId, agentEnv, agentCommand, codexRuntime, force, cacheOnly) =>
        aiCli("sdkModels", { sdkBackend, agentEnv, agentCommand, codexRuntime, force, cacheOnly }),
      aiSdkAgentStream(requestId, chatSessionId, sdkBackend, prompt, cwd, _providerId, model, existingSessionId, historyMessages, images,
        toolIntegrationMode, _defaultTargetSession, userSkillsContext, agentEnv, agentCommand, codexRuntime, permissionMode,
        codebuddyOptions, _chooseGrokMode, allowNativeUserQuestions) {
        const output = new window.__TAURI__.core.Channel(({ kind, event, error, value }) => {
          if (kind === "interaction-request" || kind === "interaction-cleared") {
            const listeners = kind === "interaction-request" ? codexQuestionListeners : codexQuestionClearedListeners;
            for (const callback of listeners) deliver(callback, value);
            return;
          }
          for (const callback of aiCallbacks.get(`sdk-${kind}:${requestId}`) ?? []) {
            deliver(callback, kind === "event" ? event : error);
          }
        });
        return invoke("sdk_agent_start", { request: { requestId, chatSessionId, sdkBackend, prompt, cwd, model, existingSessionId, historyMessages, images,
          toolIntegrationMode, userSkillsContext, agentEnv, agentCommand, codexRuntime, permissionMode, codebuddyOptions, allowNativeUserQuestions }, output });
      },
      aiSdkAgentSteer: (requestId, chatSessionId, prompt, images) => invoke("sdk_agent_control", { operation: "steer", request: { requestId, chatSessionId, prompt, images } }),
      aiSdkAgentCancel: (requestId, chatSessionId) => invoke("sdk_agent_control", { operation: "cancel", request: { requestId, chatSessionId } }),
      aiSdkAgentCleanup: (chatSessionId) => invoke("sdk_agent_control", { operation: "cleanup", request: { chatSessionId } }),
      aiSdkAgentElicitationResponse: (elicitationId, action, content) =>
        invoke("sdk_agent_elicitation", { elicitationId, action, content }),
      onCodexAppServerInteractionRequest(callback) {
        codexQuestionListeners.add(callback);
        return () => codexQuestionListeners.delete(callback);
      },
      onCodexAppServerInteractionCleared(callback) {
        codexQuestionClearedListeners.add(callback);
        return () => codexQuestionClearedListeners.delete(callback);
      },
      respondCodexAppServerInteraction: (request) => invoke("sdk_agent_control", { operation: "interaction", request }),
      cancelCodexAppServerInteractionTimeout: (interactionId) => invoke("sdk_agent_control", { operation: "interactionReview", request: { interactionId } }),
      onAiSdkAgentEvent: (requestId, callback) => listenAiStream("sdk-event", requestId, callback),
      onAiSdkAgentDone: (requestId, callback) => listenAiStream("sdk-done", requestId, callback),
      onAiSdkAgentError: (requestId, callback) => listenAiStream("sdk-error", requestId, callback),
      aiCodexStartLogin: (options) => invoke("codex_login", { operation: "start", input: options ?? {} }),
      aiCodexGetLoginSession: (sessionId) => invoke("codex_login", { operation: "get", input: { sessionId } }),
      aiCodexCancelLogin: (sessionId) => invoke("codex_login", { operation: "cancel", input: { sessionId } }),
      aiCodexLogout: (options) => invoke("codex_login", { operation: "logout", input: options ?? {} }),
      async startLocalFileDrag(request) {
        const gesture = { requestId: request?.requestId, paths: [...(request?.paths ?? [])] };
        activeFileDrag = gesture;
        try { return await invoke("start_local_file_drag", { request }); }
        finally { if (activeFileDrag === gesture) activeFileDrag = undefined; }
      },
      cancelLocalFileDrag(requestId) {
        if (activeFileDrag?.requestId === requestId) activeFileDrag = undefined;
        send("cancel_local_file_drag", { requestId });
      },
      getPathForFile: (file) => nativeDropPaths.get(file) ?? "",
      readLocalSessionDirectory: (sessionId, operation, path) => invoke("read_local_session_directory", { sessionId, operation, path }),
      scanTotpQrFromScreen: () => invoke("scan_totp_screen"),
      clearSessionPtyBuffer: (sessionId) => send("clear_pty_screen", { sessionId }),
      getWindowsPtyInfo: () => netcattyWindowsBuild === null
        ? { backend: "conpty" }
        : { backend: "conpty", buildNumber: netcattyWindowsBuild },
      externalEditor: {
        detect: () => invoke("detect_remote_editors"),
        getBridgeConfigStatus: () => invoke("remote_editor_bridge_status"),
        installBridgeConfig: () => invoke("install_remote_editor_bridge"),
        removeBridgeConfig: () => invoke("remove_remote_editor_bridge"),
        openRemote: (payload) => invoke("open_remote_editor", { payload }),
      },
      readLocalSessionGitHead: async () => ({ kind: "unavailable" }),
      listLocalSessionGitBranches: async () => ({ kind: "unavailable" }),
      readLocalSessionGitChanges: async () => ({ kind: "unavailable" }),
      onFidoPromptRequest: (callback) => subscribe("netcatty:fido-prompt-request", callback, undefined, ownWindowEvent()),
      onFidoPromptTimeout: (callback) => subscribe("netcatty:fido-prompt-timeout", callback, undefined, ownWindowEvent()),
      onFidoPromptCancelled: (callback) => subscribe("netcatty:fido-prompt-cancelled", callback, undefined, ownWindowEvent()),
      respondFidoPrompt: (requestId, response, cancelled = false) => invoke("respond_fido_prompt", { requestId, response, cancelled }),
      getPluginSourceBinding: (pluginId) => plugins("sourceBinding", { pluginId }),
      listPluginExtensionProviders: (options) => plugins("extensionProviders", options ?? {}),
      updatePluginCredentialCatalog: (entries) => plugins("credentialCatalog", { entries }),
      respondPluginAuthenticationChallenge: (response) => plugins("authenticationResponse", response),
      onPluginAuthenticationChallenge: (callback) => subscribe("netcatty:plugins:authentication-challenge", callback, undefined, ownWindowEvent()),
      invokePluginExtensionProvider: (request) => plugins("extensionInvoke", { requestId: crypto.randomUUID(), ...request }),
      cancelPluginExtensionRequest: (requestId) => plugins("extensionCancel", { requestId }),
      startPluginConnection: (options) => startSession("start_plugin_connection", { requestId: crypto.randomUUID(), ...options }),
      writePluginConnection: (sessionId, data) => invoke("write_plugin_connection", { sessionId, bytes: Array.from(data) }),
      controlPluginConnection: (sessionId, operation, payload) => invoke("control_plugin_connection", { sessionId, operation, payload: payload ?? {} }),
      onPluginConnectionClosed: (callback) => subscribe("netcatty:plugins:connection-closed", callback, undefined, ownWindowEvent()),
      onPluginConnectionData: (callback) => subscribe("netcatty:plugins:connection-data", callback, undefined, ownWindowEvent()),
      async selectPluginImporterFile() {
        const selection = await plugins("importerSelect");
        return selection && { ...selection, sample: Uint8Array.from(atob(selection.sample), (byte) => byte.charCodeAt(0)) };
      },
      releasePluginImporterFile: (selectionToken) => plugins("importerRelease", { selectionToken }),
      detectPluginImporter: (request) => plugins("importerDetect", { requestId: crypto.randomUUID(), ...request, sample: desktopBase64(request.sample) }),
      parsePluginImporterFile: (request) => plugins("importerParse", { requestId: crypto.randomUUID(), ...request }),
      onPluginImporterProgress: (callback) => subscribe("netcatty:plugins:importer-progress", callback, undefined, ownWindowEvent()),
      pluginSyncConnect: (request) => pluginSync("connect", request),
      pluginSyncDisconnect: (request) => pluginSync("disconnect", request),
      pluginSyncGetAccount: (request) => pluginSync("getAccount", request),
      pluginSyncGetCapabilities: (request) => pluginSync("getCapabilities", request),
      async pluginSyncReadObject(request) {
        const result = await pluginSync("readObject", request);
        return typeof result.data === "string" ? { ...result, data: fromBase64(result.data) } : result;
      },
      async pluginSyncReadChunk(request) {
        const result = await pluginSync("readChunk", request);
        return { ...result, chunk: fromBase64(result.chunk) };
      },
      pluginSyncWriteObject: (request) => pluginSync("writeObject", { ...request, data: desktopBase64(request.data) }),
      pluginSyncWriteBegin: (request) => pluginSync("writeBegin", request),
      pluginSyncWriteChunk: (request) => pluginSync("writeChunk", { ...request, chunk: desktopBase64(request.chunk) }),
      pluginSyncWriteCommit: (request) => pluginSync("writeCommit", request),
      pluginSyncDeleteObject: (request) => pluginSync("deleteObject", request),
      pluginSyncPutSecret: (request) => plugins("syncPutSecret", request ?? {}),
      pluginSyncDeleteSecrets: (request) => plugins("syncDeleteSecrets", request ?? {}),
      pluginSyncRestoreSecrets: (request) => plugins("syncRestoreSecrets", request ?? {}),
      collectPluginSyncSidecars: () => plugins("collectSidecars"),
      applyPluginSyncSidecars: (bundle) => plugins("applySidecars", bundle ?? { version: 1, entries: [] }),
      pluginHostReady: () => netcattyPluginHostAvailable,
      getPluginScopeCatalog: () => plugins("getScopeCatalog"),
      setPluginScopeCatalog: (catalog) => plugins("setScopeCatalog", catalog),
      onPluginScopeCatalogChanged: (callback) => subscribe("netcatty:plugins:scope-catalog-changed", callback, undefined, ownWindowEvent()),
      setPluginInteractionReady: (ready) => plugins("interactionReady", { ready }),
      setPluginAIHostReady: (ready) => plugins("aiHostReady", { ready }),
      respondPluginAIHost: (response) => plugins("aiHostResponse", response),
      onPluginAIHostRequest: (callback) => subscribe("netcatty:plugins:ai-host-request", callback, undefined, ownWindowEvent()),
      getPluginAiSidebarState: () => plugins("aiSidebarState"),
      onPluginAiSidebarStateChanged: (callback) => subscribe("netcatty:plugins:ai-sidebar-state-changed", callback),
      onPluginAiSidebarCommand: (callback) => subscribe("netcatty:plugins:ai-sidebar-command", callback),
      invokePluginAiTool: (request) => plugins("aiSidebarInvokeTool", request),
      setPluginVaultDataReady: (ready) => plugins("vaultDataReady", { ready }),
      respondPluginVaultData: (response) => plugins("vaultDataResponse", response),
      onPluginVaultDataRequest: (callback) => subscribe("netcatty:plugins:vault-data-request", callback, undefined, ownWindowEvent()),
      setPluginTerminalTarget: (target) => plugins("terminalTarget", target),
      respondPluginInteraction: (payload) => plugins("interactionResponse", payload),
      openPluginHostStream: ({ response, connectionOptions }) => invoke("commit_plugin_host_stream", {
        response, connectionOptions, output: new window.__TAURI__.core.Channel(authenticationEvent),
      }),
      onPluginInteraction: (callback) => subscribe("netcatty:plugins:host-interaction", callback, undefined, ownWindowEvent()),
      resetPluginSource: (pluginId, expectedSourceId) => plugins("resetSource", { pluginId, expectedSourceId }),
      listPluginSources: () => pluginMarket("sources"),
      addPluginSource: (source) => pluginMarket("addSource", source),
      updatePluginSource: (source) => pluginMarket("updateSource", source),
      removePluginSource: (id, disablePlugins) => pluginMarket("removeSource", { id, disablePlugins }),
      listPluginCatalog: (sourceId) => pluginMarket("catalog", { sourceId }),
      getPluginAuthorPresentation: (request) => pluginMarket("author", { request }),
      onPluginCatalogChanged: (callback) => subscribe("netcatty:plugins:catalog-changed", callback),
      getPluginCatalogReadme: (id, selectionToken, sourceId) => pluginMarket("readme", { id, selectionToken, sourceId }),
      getPluginCatalogReadmeImages: (id, selectionToken, sourceId) => pluginMarket("readmeImages", { id, selectionToken, sourceId }),
      getPluginCatalogBrandIcon: (id, selectionToken, sourceId) => pluginMarket("brandIcon", { id, selectionToken, sourceId }),
      installCatalogPlugin: (id, selectionToken, sourceId, acceptedSourceId) => pluginMarket("install", { id, selectionToken, sourceId, acceptedSourceId }),
      prepareGitHubPlugin: (repository) => pluginMarket("githubPrepare", { repository }),
      installGitHubPlugin: (token) => pluginMarket("githubInstall", { token }),
      discardGitHubPlugin: (token) => pluginMarket("githubDiscard", { token }),
      restartPlugin: (pluginId) => plugins("restart", { pluginId }),
      getPluginLogStatus: () => plugins("logStatus"),
      configurePluginLogs: (settings) => plugins("logConfigure", settings),
      openPluginLogFolder: () => plugins("logOpen"),
      exportPluginLogs: () => plugins("logExport"),
      clearPluginLogs: () => plugins("logClear"),
      revokePluginPermissions: (pluginId) => plugins("revoke", { pluginId }),
      getPluginPermissions: (pluginId) => plugins("permissions", { pluginId }),
      setPluginPermissionMode: (pluginId, permission, mode, policyRevision) => plugins("permissionMode", { pluginId, permission, mode, policyRevision }),
      setPluginPermissionReady: (ready) => plugins("permissionReady", { ready }),
      respondPluginPermission: (response) => plugins("permissionResponse", response),
      onPluginPermission: (callback) => subscribe("netcatty:plugins:permission-prompt", callback, undefined, ownWindowEvent()),
      getPluginBrandIcon: (pluginId) => plugins("brandIcon", { pluginId }),
      getPluginContributionIcon: (pluginId, icon) => plugins("contributionIcon", { pluginId, icon }),
      openHostDrawnPluginView: (request) => plugins("viewOpen", request),
      prewarmHostDrawnPluginView: (viewId) => plugins("viewPrewarm", { viewId }),
      closeHostDrawnPluginView: (instanceId) => plugins("viewClose", { instanceId }),
      sendHostDrawnPluginViewEvent: (instanceId, event) => plugins("viewEvent", { instanceId, event }),
      getPluginViewResource: (request) => plugins("viewResource", request),
      onHostDrawnPluginViewUpdate: (callback) => subscribe("netcatty:plugins:host-ui-update", callback, undefined, ownWindowEvent()),
      onPluginViewClosed: (callback) => subscribe("netcatty:plugins:view-closed", callback, undefined, ownWindowEvent()),
      listPluginViewBadges: () => plugins("viewBadges"),
      onPluginViewBadgesChanged: (callback) => subscribe("netcatty:plugins:view-badges-changed", callback),
      getPluginThemes: () => plugins("themes"),
      applyPluginTheme: (request) => plugins("applyTheme", request),
      onPluginThemesChanged: (callback) => subscribe("netcatty:plugins:themes-changed", () => callback()),
      executePluginCommand: (command, args, context) => plugins("command", { command, args, context }),
      updatePluginSetting: (pluginId, settingId, value, scopeId) => plugins("updateSetting", { pluginId, settingId, value, scopeId }),
      resetPluginSetting: (pluginId, settingId, scopeId) => plugins("resetSetting", { pluginId, settingId, scopeId }),
      setPluginEnvironment: (environment) => plugins("environment", environment),
      listPluginTerminalProviders: (options) => plugins("terminalProviders", options),
      providePluginTerminal: (request) => plugins("terminalProvide", request),
      cancelPluginTerminalRequest: (requestId) => plugins("terminalCancel", { requestId }),
      publishPluginTerminalSessionEvent: (event) => plugins("terminalSessionEvent", event),
      updateSource: "native",
      checkForUpdate: () => invoke("auto_update", { request: { op: "check" } }),
      downloadUpdate: () => invoke("auto_update", { request: { op: "download" } }),
      installUpdate: () => invoke("auto_update", { request: { op: "install" } }),
      getUpdateStatus: () => invoke("auto_update", { request: { op: "status" } }),
      getAutoUpdate: () => invoke("auto_update", { request: { op: "getPreference" } }),
      setAutoUpdate: (enabled) => invoke("auto_update", { request: { op: "setPreference", enabled } }),
      onUpdateAvailable: (callback) => subscribe("netcatty:update:update-available", callback),
      onUpdateNotAvailable: (callback) => subscribe("netcatty:update:update-not-available", () => callback()),
      onUpdateDownloadProgress: (callback) => subscribe("netcatty:update:download-progress", callback),
      onUpdateDownloaded: (callback) => subscribe("netcatty:update:downloaded", () => callback()),
      onUpdateError: (callback) => subscribe("netcatty:update:error", callback),
      onUpdateNeedsSave: (callback) => subscribe("netcatty:update:needs-save", () => callback()),
    } : {}),
  };

  Object.defineProperty(window, "netcatty", { value: Object.freeze(api) });

  function sftp(sftpId, operation, encoding) {
    return invokeWithError("operate_sftp", { sftpId, operation, encoding });
  }

  let figSpecIndex;
  async function figSpecAsset(id) {
    try {
      const response = await fetch("/fig-specs/" + id + ".json");
      return response.ok ? await response.json() : null;
    } catch {
      return null;
    }
  }

  function loadFigSpecIndex() {
    figSpecIndex ??= figSpecAsset("index").then(index => {
      if (!index) figSpecIndex = undefined;
      return index;
    });
    return figSpecIndex;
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
