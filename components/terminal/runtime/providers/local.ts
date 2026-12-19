import type { Terminal as XTerm } from "@xterm/xterm";
import { logger } from "../../../../lib/logger";
import { acknowledgeDroppedTerminalDisplayBytes, closeOrphanBackendSession, getFlowController, notePendingOutputScrollIfEnabled, resetTerminalLineTimestampState, writeSessionData, writeTerminalLine } from "../terminalSessionAttachment";
import { teardownTerminalOutputPipeline } from "../terminalOutputPipeline";
import { resetTerminalSyncBlockFilter } from "../terminalSyncBlockFilter";
import { flushTerminalWriteCoalescer } from "../terminalWriteCoalescer";
import { scheduleStartupCommand } from "../terminalStartupCommands";
import { type TerminalServices, type TerminalSessionStartOptions } from "./services";

export function createLocalStarter(services: TerminalServices) {
  const { ctx, createAttemptGuards, consumeRestoreCwdIntent } = services;
  const startLocal = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.terminalBackend.localAvailable()) {
      ctx.setError("Local shell bridge unavailable. Please run the desktop build.");
      writeTerminalLine(
        ctx,
        term,
        "\r\n[Local shell bridge unavailable. Please run the desktop build to spawn a local terminal.]",
      );
      ctx.updateStatus("disconnected");
      return;
    }

    try {
      // Per-session shell (from QuickSwitcher discovery or split/copy) takes priority.
      // The global terminalSettings.localShell may contain a shell ID (e.g., "wsl-ubuntu")
      // which was already resolved to command+args and stored on the session object by App.tsx.
      // Only pass shell/shellArgs when we have concrete per-session values;
      // otherwise omit them so the backend uses its own default shell detection.
      // An empty array is truthy, so `|| undefined` does not filter it out.
      // Vault local hosts snapshot absent args as `[]` (to preserve
      // launch-time no-args semantics for clone/popup relaunch), but the
      // snapshot must still be omitted here: the bridge only applies its
      // discovered-shell args and getLocalShellArgs fallbacks when shellArgs
      // is absent (#1221).
      const sessionShell = ctx.host.localShell;
      const sessionShellArgs = ctx.host.localShellArgs?.length ? ctx.host.localShellArgs : undefined;
      const localStartDir = ctx.host.localStartDir || ctx.terminalSettings?.localStartDir;

      const id = await ctx.terminalBackend.startLocalSession({
        sessionId: ctx.sessionId,
        cols: term.cols,
        rows: term.rows,
        shell: sessionShell || undefined,
        shellArgs: sessionShellArgs,
        cwd: localStartDir,
        env: {
          TERM: ctx.terminalSettings?.terminalEmulationType ?? "xterm-256color",
        },
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        bootEpoch,
      });

      if (!isCurrentAttempt()) {
        closeOrphanBackendSession(ctx, id, { bootEpoch });
        return;
      }

      ctx.sessionRef.current = id;
      const flow = getFlowController(ctx, term);
      teardownTerminalOutputPipeline(ctx, term, id, flow);
      flushTerminalWriteCoalescer(term);
      resetTerminalSyncBlockFilter(term);
      resetTerminalLineTimestampState(term);
      ctx.disposeDataRef.current = ctx.terminalBackend.onSessionData(
        id,
        (chunk, meta) => {
          const pluginPipelineIngressBytes = Number.isFinite(meta?.pluginPipelineIngressBytes)
            ? Math.max(0, Number(meta.pluginPipelineIngressBytes))
            : chunk.length;
          if (!chunk && pluginPipelineIngressBytes > 0) {
            acknowledgeDroppedTerminalDisplayBytes(ctx, pluginPipelineIngressBytes);
          } else {
            writeSessionData(ctx, term, chunk, pluginPipelineIngressBytes, meta);
          }
          ctx.onTerminalOutput?.(chunk, meta);
          if (!ctx.hasConnectedRef.current) {
            ctx.updateStatus("connected");
            setTimeout(() => {
              if (ctx.isVisibleRef?.current === false) {
                notePendingOutputScrollIfEnabled(ctx);
                return;
              }
              if (!ctx.fitAddonRef.current) return;
              try {
                ctx.fitAddonRef.current.fit();
                if (ctx.sessionRef.current) {
                  ctx.terminalBackend.resizeSession(ctx.sessionRef.current, term.cols, term.rows);
                }
              } catch (err) {
                logger.warn("Post-connect fit failed", err);
              }
            }, 100);
          }
        },
        { replayBacklog: true },
      );

      let localSessionExited = false;
      let cancelPendingStartupCommand: (() => void) | undefined;
      const isLocalConnectionCurrent = () =>
        !localSessionExited
        && options?.signal?.aborted !== true
        && (ctx.bootEpochRef?.current ?? 0) === bootEpoch;
      const handleAbortStartupCommand = () => {
        cancelPendingStartupCommand?.();
        cancelPendingStartupCommand = undefined;
      };
      const clearAbortStartupListener = () => {
        options?.signal?.removeEventListener("abort", handleAbortStartupCommand);
      };

      ctx.disposeExitRef.current = ctx.terminalBackend.onSessionExit(id, async (evt) => {
        localSessionExited = true;
        handleAbortStartupCommand();
        clearAbortStartupListener();
        ctx.updateStatus("disconnected");
        const exitMessage = `\r\n[session closed${evt?.exitCode !== undefined ? ` (code ${evt.exitCode})` : ""}]`;
        writeTerminalLine(ctx, term, exitMessage);

        logger.info("[Terminal] Session exit, capturing data", {
          sessionId: ctx.sessionId,
          hasCallback: !!ctx.onTerminalDataCapture,
          hasSerializeAddon: !!ctx.serializeAddonRef.current,
        });

        if (ctx.onTerminalDataCapture && ctx.serializeAddonRef.current) {
          try {
            await ctx.prepareKeywordHighlightSerialization?.();
            const terminalData = ctx.serializeAddonRef.current.serialize();
            logger.info("[Terminal] Serialized terminal data", {
              sessionId: ctx.sessionId,
              dataLength: terminalData.length,
            });
            const pendingCapture: unknown = ctx.onTerminalDataCapture(ctx.sessionId, terminalData);
            if (
              pendingCapture !== undefined
              && pendingCapture !== null
              && typeof (pendingCapture as Promise<void>).then === "function"
            ) {
              await (pendingCapture as Promise<void>);
            }
          } catch (err) {
            logger.warn("Failed to serialize terminal data:", err);
          }
        }

        ctx.onSessionExit?.(ctx.sessionId, evt);
      });

      ctx.onSessionAttached?.(id);
      consumeRestoreCwdIntent(term, id);
      cancelPendingStartupCommand = scheduleStartupCommand(
        ctx,
        term,
        id,
        () => {
          cancelPendingStartupCommand = undefined;
          clearAbortStartupListener();
        },
        isLocalConnectionCurrent,
      );
      if (cancelPendingStartupCommand && options?.signal) {
        if (options.signal.aborted) {
          handleAbortStartupCommand();
        } else {
          options.signal.addEventListener("abort", handleAbortStartupCommand, { once: true });
        }
      }
    } catch (err) {
      if (ignoreStaleAttemptUi()) return;
      const message = err instanceof Error ? err.message : String(err);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[Failed to start local shell: ${message}]`);
      ctx.updateStatus("disconnected");
    }
  };

  return startLocal;
}
