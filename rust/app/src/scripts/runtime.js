(() => {
  "use strict";
  const native = globalThis.__netcattyHost;
  const parse = JSON.parse;
  const stringify = JSON.stringify;
  const initial = parse(globalThis.__netcattyInitial);
  const clock = Date.now;
  let snapshot = initial.screen;
  let cursor = 0;
  let revision = -1;
  let notificationTail = Promise.resolve();
  let notifications = 0;
  let logs = 0;

  async function invoke(method, ...args) {
    const reply = parse(await native(method, stringify(args)));
    if (reply.error) throw new Error(reply.error);
    return reply.value;
  }

  function notify(method, ...args) {
    notifications++;
    if (method === "log") logs++;
    if (notifications > 20_000 || logs > 512) throw new Error("Script exceeded the notification limit");
    notificationTail = notificationTail.then(() => invoke(method, ...args));
  }

  function delay(value, fallback) {
    const number = Number(value);
    return Number.isFinite(number) && value != null ? Math.max(0, Math.floor(number)) : fallback;
  }

  function confirmation(kind, fields) {
    return invoke("dialog", kind, fields);
  }

  async function form(spec) {
    if (!spec || typeof spec !== "object" || !Array.isArray(spec.fields) || spec.fields.length === 0) {
      throw new Error("Dialog form requires at least one field");
    }
    const normalized = { ...spec, message: String(spec.message ?? "") };
    return confirmation("form", { message: normalized.message, form: normalized });
  }

  function choice(type, message, options, defaultValue) {
    const values = options.map(option => typeof option === "string" ? { value: option, label: option } : option);
    const field = { name: "value", label: String(message), type, options: values, defaultValue: defaultValue ?? values[0]?.value ?? "" };
    return form({ message, fields: [field] }).then(result => String(result?.value ?? ""));
  }

  function find(text, patterns) {
    for (let index = 0; index < patterns.length; index++) {
      const pattern = patterns[index];
      if (pattern instanceof RegExp) {
        pattern.lastIndex = 0;
        const found = pattern.exec(text);
        if (found) return { index, match: found[0], offset: found.index };
      } else {
        const offset = text.indexOf(pattern);
        if (offset >= 0) return { index, match: pattern, offset };
      }
    }
    return null;
  }

  async function waitMatching(patterns, timeout, label) {
    await invoke("screen.waiting", label);
    try {
      while (true) {
        const deadline = clock() + timeout;
        while (true) {
          const output = await invoke("screen.output");
          if (output.revision !== revision && output.text.length < cursor) cursor = 0;
          revision = output.revision;
          const found = find(output.text.slice(cursor), patterns);
          if (found) {
            cursor += found.offset + found.match.length;
            return { index: found.index, match: found.match };
          }
          const left = deadline - clock();
          if (output.closed) throw new Error("Terminal session closed");
          if (left <= 0) break;
          await invoke("screen.waitChanged", revision, left);
        }
        const action = await confirmation("waitForTimeout", {
          message: 'Timed out waiting for "' + label + '" after ' + timeout + 'ms',
          pattern: label, timeoutMs: timeout,
        });
        if (action === "retry") continue;
        if (action === "skip") return { index: -1, match: "" };
        throw new Error("Script stopped by user");
      }
    } finally {
      await invoke("screen.waiting", null);
    }
  }

  const prompt = /(?:^|[\r\n])[^\r\n]*[#$%>]\s*$/;
  const label = pattern => pattern instanceof RegExp ? pattern.source : String(pattern);
  const session = {
    ...initial.session, connected: true,
    sleep: ms => invoke("session.sleep", delay(ms, 0)),
    startLog: path => invoke("session.startLog", String(path ?? "")),
    stopLog: () => invoke("session.stopLog"),
    disconnect: () => invoke("session.disconnect"),
  };
  const send = (kind, text, options) => {
    cursor = 0;
    return invoke(kind, String(text ?? ""), options?.sensitive === true);
  };
  const screen = {
    send: (text, options) => send("screen.send", text, options),
    sendLine: (text, options) => send("screen.sendLine", text, options),
    waitFor: (pattern, timeout) => waitMatching([pattern], delay(timeout, 30000), label(pattern)).then(result => result.match),
    waitForText: (text, timeout) => waitMatching([String(text)], delay(timeout, 30000), String(text)).then(result => result.match),
    waitForRegex: (pattern, timeout) => waitMatching([pattern instanceof RegExp ? pattern : new RegExp(pattern)], delay(timeout, 30000), label(pattern)).then(result => result.match),
    waitForAny: (patterns, timeout) => waitMatching(patterns, delay(timeout, 30000), patterns.map(label).join(", ")),
    async waitForPrompt(timeout) {
      const output = await invoke("screen.output");
      if (!output.text) {
        snapshot = await invoke("screen.snapshot");
        const previous = prompt.exec(snapshot.lines.join("\n"));
        if (previous) return previous[0];
      }
      return (await waitMatching([prompt], delay(timeout, 60000), "shell prompt")).match;
    },
    async getText(startRow, endRow) {
      snapshot = await invoke("screen.snapshot");
      const start = typeof startRow === "number" ? Math.max(0, startRow) : 0;
      const end = typeof endRow === "number" ? Math.min(snapshot.lines.length - 1, endRow) : snapshot.lines.length - 1;
      return snapshot.lines.slice(start, end + 1).join("\n");
    },
    get currentRow() { return snapshot.currentRow ?? 0; },
    get rows() { return snapshot.rows ?? 24; },
    get cols() { return snapshot.cols ?? 80; },
    clear: () => invoke("screen.clear"),
  };
  const dialog = {
    alert: message => confirmation("alert", { message: String(message ?? "") }),
    confirm: message => confirmation("confirm", { message: String(message ?? "") }).then(Boolean),
    prompt: (message, defaultValue, options) => confirmation("prompt", { message: String(message ?? ""), defaultValue: String(defaultValue ?? ""), sensitive: options?.sensitive === true }),
    form,
    select: (message, options, defaultValue) => choice("select", message, options, defaultValue),
    radio: (message, options, defaultValue) => choice("radio", message, options, defaultValue),
    checkbox: (message, defaultChecked) => form({ message, fields: [{ name: "value", label: message, type: "checkbox", defaultValue: Boolean(defaultChecked) }] }).then(result => Boolean(result?.value)),
  };
  const log = message => notify("log", String(message ?? ""));
  const progress = {
    start: (name, total) => notify("progress.start", String(name ?? ""), delay(total, 1)),
    set: (current, detail) => notify("progress.set", delay(current, 0), String(detail ?? "")),
    step: detail => notify("progress.step", String(detail ?? "")),
    done: () => notify("progress.done"),
  };

  // User scripts get only the terminal, progress and dialog interfaces.
  delete globalThis.__netcattyHost;
  delete globalThis.__netcattyInitial;
  for (const prototype of [Function.prototype, Object.getPrototypeOf(async function () {}),
    Object.getPrototypeOf(function* () {}), Object.getPrototypeOf(async function* () {})]) {
    Object.defineProperty(prototype, "constructor", { value: undefined, writable: false, configurable: false });
  }
  delete globalThis.eval;
  delete globalThis.Function;
  delete globalThis.SharedArrayBuffer;
  delete globalThis.Atomics;
  Object.defineProperty(globalThis, "nct", { value: { session, screen, dialog, progress, log, sleep: session.sleep, version: initial.version } });
  Object.defineProperty(globalThis, "console", { value: { log: (...args) => log(args.map(String).join(" ")) } });
  Object.defineProperty(globalThis, "__netcattyFlush", { value: () => notificationTail });
})();
