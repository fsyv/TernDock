import type { Terminal as XTerm } from "@xterm/xterm";
import type { ProviderValidationIssue } from "@netcatty/plugin-contract";
import { logger } from "../../../../lib/logger";
import { type TerminalSessionExitEvent } from "../../../../application/state/resolveTerminalSessionExitIntent";
import { closeOrphanBackendSession, tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { scheduleStartupCommand } from "../terminalStartupCommands";
import { isPluginHostProtocol, sanitizePluginConnection } from "../../../../domain/pluginConnection";
import { type TerminalServices, type TerminalSessionStartOptions } from "./services";

const createPluginConnectionRequestId = (): string => {
  const randomId = globalThis.crypto?.randomUUID?.()
    ?? `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 18)}`;
  return `plugin-connection-${randomId}`.slice(0, 128);
};
const formatPluginDiagnosticLines = (
  diagnostics: ReadonlyArray<ProviderValidationIssue> | undefined,
): string[] => (diagnostics ?? [])
  .map((issue) => `[Plugin ${issue.severity}] ${issue.message}`);

const formatPluginConnectionExitMessage = (event: TerminalSessionExitEvent): string => {
  const lines = [
    event.error
      ? `[Plugin connection closed: ${event.error}]`
      : "[Plugin connection closed]",
    ...formatPluginDiagnosticLines(event.diagnostics),
  ];
  return `\r\n${lines.join("\r\n")}`;
};
export function createPluginConnectionStarter(services: TerminalServices) {
  const { ctx, abortSessionStartAfterUnmount, createAttemptGuards } = services;
  const startPluginConnection = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.terminalBackend.pluginConnectionAvailable()) {
      ctx.setError("Plugin connection bridge unavailable. Please run the desktop build with Plugin Development enabled.");
      writeTerminalLine(ctx, term, "\r\n[Plugin connection bridge unavailable.]");
      ctx.updateStatus("disconnected");
      return;
    }
    if (!isPluginHostProtocol(ctx.host.protocol)) {
      ctx.setError("Plugin connection protocol is invalid.");
      ctx.updateStatus("disconnected");
      return;
    }
    const connection = sanitizePluginConnection(ctx.host.pluginConnection, ctx.host.protocol);
    if (!connection) {
      const message = "Plugin connection configuration is missing or invalid. Open host settings and select an installed connection Provider.";
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[${message}]`);
      ctx.updateStatus("disconnected");
      return;
    }
    const requestId = createPluginConnectionRequestId();
    const startController = new AbortController();
    let pendingCancelReleased = false;
    let bootMonitorTimer: ReturnType<typeof setTimeout> | null = null;
    const previousDisposeExit = ctx.disposeExitRef.current;
    const clearBootMonitor = () => {
      if (bootMonitorTimer === null) return;
      clearTimeout(bootMonitorTimer);
      bootMonitorTimer = null;
    };
    const cancelPendingStart = () => {
      previousDisposeExit?.();
      if (pendingCancelReleased) return;
      pendingCancelReleased = true;
      clearBootMonitor();
      startController.abort(new DOMException("Plugin connection request was cancelled", "AbortError"));
      if (ctx.terminalBackend.cancelPluginExtensionRequest) {
        try {
          const cancelPromise = Promise.resolve(
            ctx.terminalBackend.cancelPluginExtensionRequest(requestId),
          ).catch((err) => {
            logger.warn("Failed to cancel pending plugin connection request", err);
          });
          ctx.trackSessionCleanup?.(cancelPromise);
        } catch (err) {
          logger.warn("Failed to cancel pending plugin connection request", err);
        }
      }
    };
    const scheduleBootMonitor = () => {
      if (pendingCancelReleased) return;
      bootMonitorTimer = setTimeout(() => {
        bootMonitorTimer = null;
        if (pendingCancelReleased) return;
        if (!isCurrentAttempt()) {
          cancelPendingStart();
          return;
        }
        scheduleBootMonitor();
      }, 50);
    };
    // The mount effect aborts its boot controller before the async teardown
    // runs, so forward that straight to the in-flight extension request.
    const onBootAborted = () => cancelPendingStart();
    const releasePendingStartCancellation = () => {
      options?.signal?.removeEventListener("abort", onBootAborted);
      if (ctx.disposeExitRef.current === cancelPendingStart) {
        ctx.disposeExitRef.current = previousDisposeExit;
      }
      pendingCancelReleased = true;
      clearBootMonitor();
    };
    ctx.disposeExitRef.current = cancelPendingStart;
    options?.signal?.addEventListener("abort", onBootAborted, { once: true });
    scheduleBootMonitor();
    try {
      const startPromise = ctx.terminalBackend.startPluginConnection({
        requestId,
        sessionId: ctx.sessionId,
        protocol: ctx.host.protocol,
        hostLabel: ctx.host.label,
        hostname: ctx.host.hostname,
        providerId: connection.providerId,
        configuration: connection.configuration,
        columns: term.cols,
        rows: term.rows,
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        ...(connection.authenticationProviderId
          ? { authenticationProviderId: connection.authenticationProviderId }
          : {}),
        ...(connection.credentialId
          ? { credential: { kind: "credential" as const, id: connection.credentialId } }
          : {}),
        signal: startController.signal,
      });
      // Disconnect may cancel before this settles; reconnect must wait until
      // finishExternalSession cleared the shared sessionId registration.
      ctx.trackSessionCleanup?.(startPromise);
      const opened = await startPromise;
      releasePendingStartCancellation();
      if (!isCurrentAttempt()) {
        closeOrphanBackendSession(ctx, opened.sessionId, { bootEpoch });
        return;
      }
      if (startController.signal.aborted) {
        closeOrphanBackendSession(ctx, opened.sessionId, { bootEpoch });
        abortSessionStartAfterUnmount();
        return;
      }
      const id = opened.sessionId;
      if (opened.diagnostics.length > 0) {
        ctx.setProgressLogs((previous) => [
          ...previous,
          ...formatPluginDiagnosticLines(opened.diagnostics),
        ]);
      }
      let startupScheduled = false;
      const schedulePluginStartup = () => {
        if (startupScheduled) return;
        startupScheduled = true;
        scheduleStartupCommand(ctx, term, id);
      };
      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onExitMessage: formatPluginConnectionExitMessage,
        requireExplicitConnectionReady: true,
        onConnected: (meta) => {
          if (meta?.pluginConnectionReady === true) schedulePluginStartup();
        },
      })) {
        // Only the current attempt may clear UI; a stale attach must not
        // disconnect a newer reconnect that already re-armed boot.
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }
      if (opened.status === "connected") {
        ctx.updateStatus("connected");
        schedulePluginStartup();
      }
    } catch (error) {
      releasePendingStartCancellation();
      if (ignoreStaleAttemptUi()) return;
      const message = error instanceof Error ? error.message : String(error);
      ctx.setError(message);
      writeTerminalLine(ctx, term, "\r\n[Failed to start plugin connection. See connection details.]");
      ctx.updateStatus("disconnected");
    }
  };

  return startPluginConnection;
}
