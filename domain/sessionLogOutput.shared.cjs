"use strict";

const { createProgrammaticCommandLogRewriter } = require("./programmaticCommandLog.shared.cjs");

const SUDO_AUTOFILL_MARKER_PATTERN = /__NETCATTY_SUDO_[a-z0-9_]+__/gi;
const SUDO_AUTOFILL_REWRITE_PATTERN =
  // The injected terminal command may begin with Ctrl+U.
  // eslint-disable-next-line no-control-regex
  /\x15?((?:builtin\s+|command\s+)?sudo)\s+-p\s+'\[sudo\] password for %p: (__NETCATTY_SUDO_[a-z0-9_]+__)'([^\r\n]*)(?:\r\n|\r|\n|$)/i;

function formatLogTimestamp(timestamp = Date.now()) {
  const date = new Date(timestamp);
  const pad = (n) => String(n).padStart(2, "0");
  // Millisecond precision so sub-second timings stay visible in logs (#3414).
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${String(date.getMilliseconds()).padStart(3, "0")}`;
}

function parseSudoAutofillRewrite(input) {
  if (!input || typeof input !== "string") return null;
  const match = input.match(SUDO_AUTOFILL_REWRITE_PATTERN);
  if (!match) return null;
  return {
    marker: match[2],
    preparedCommand: `${match[1]} -p '[sudo] password for %p: ${match[2]}'${match[3]}`,
    originalCommand: `${match[1]}${match[3]}`,
  };
}

function applySudoAutofillRewrites(entry, data) {
  if (!data || !entry.sudoAutofillRewrites?.length) return data;
  let nextData = data;
  for (const rewrite of entry.sudoAutofillRewrites) {
    nextData = nextData.replaceAll(rewrite.preparedCommand, rewrite.originalCommand);
    nextData = nextData.replaceAll(rewrite.marker, "");
  }
  return nextData.replace(SUDO_AUTOFILL_MARKER_PATTERN, "");
}

function isPotentialSudoAutofillCommandPending(entry, data) {
  if (!data) return true;
  return (entry.sudoAutofillRewrites ?? []).some((rewrite) =>
    rewrite.preparedCommand.startsWith(data) || data.startsWith(rewrite.preparedCommand)
  );
}

function hasSudoAutofillMarkerPrefix(entry, data) {
  if (!data) return false;
  return (entry.sudoAutofillRewrites ?? []).some((rewrite) => {
    const maxPrefixLength = Math.min(data.length, rewrite.marker.length - 1);
    for (let length = maxPrefixLength; length > 0; length -= 1) {
      if (data.endsWith(rewrite.marker.slice(0, length))) return true;
    }
    return false;
  });
}

function sanitizeSudoAutofillLogData(entry, dataChunk, { final = false } = {}) {
  if (!entry.sudoAutofillRewrites?.length) return dataChunk;
  entry.sudoAutofillPending += dataChunk;
  const lastLineBreakIndex = Math.max(
    entry.sudoAutofillPending.lastIndexOf("\n"),
    entry.sudoAutofillPending.lastIndexOf("\r"),
  );
  if (!final && lastLineBreakIndex < 0) {
    if (
      isPotentialSudoAutofillCommandPending(entry, entry.sudoAutofillPending) ||
      hasSudoAutofillMarkerPrefix(entry, entry.sudoAutofillPending)
    ) {
      return "";
    }
    const pending = entry.sudoAutofillPending;
    const sanitizedPending = applySudoAutofillRewrites(entry, pending);
    entry.sudoAutofillPending = "";
    return sanitizedPending;
  }
  const readyLength = final
    ? entry.sudoAutofillPending.length
    : lastLineBreakIndex + 1;
  const readyData = entry.sudoAutofillPending.slice(0, readyLength);
  entry.sudoAutofillPending = entry.sudoAutofillPending.slice(readyLength);
  return applySudoAutofillRewrites(entry, readyData);
}

function createSessionLogOutputFilter() {
  const rewriter = createProgrammaticCommandLogRewriter();
  const state = { sudoAutofillRewrites: [], sudoAutofillPending: "" };
  return {
    append(data) {
      return sanitizeSudoAutofillLogData(state, rewriter.append(data));
    },
    finish() {
      return sanitizeSudoAutofillLogData(state, rewriter.finish(), { final: true });
    },
    registerSudoAutofillInput(input) {
      const rewrite = parseSudoAutofillRewrite(input);
      if (rewrite) {
        state.sudoAutofillRewrites.unshift(rewrite);
        state.sudoAutofillRewrites.length = Math.min(state.sudoAutofillRewrites.length, 8);
      }
    },
    registerProgrammaticCommandLogRewrite(rewrite) {
      rewriter.queueRewrite(rewrite);
    },
    get pendingLength() {
      return state.sudoAutofillPending.length;
    },
  };
}

module.exports = { createSessionLogOutputFilter, formatLogTimestamp };
