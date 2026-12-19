import type { Terminal as XTerm } from "@xterm/xterm";
import { buildTermEnv, tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { resolveStartupCommand, scheduleStartupCommand } from "../terminalStartupCommands";
import { isEncryptedCredentialPlaceholder, sanitizeCredentialValue } from "../../../../domain/credentials";
import { resolveTelnetPassword, resolveTelnetPort, resolveTelnetUsername } from "../../../../domain/host";
import { hasUsableProxyConfig } from "../../../../domain/proxyProfiles";
import { type TerminalServices, type TerminalSessionStartOptions } from "./services";

const TELNET_SESSION_REPLACED_ERROR = "Telnet session start was replaced";
export function createTelnetStarter(services: TerminalServices) {
  const {
    ctx,
    tr,
    abortSessionStartAfterUnmount,
    failSessionStart,
    validateHostProxyConfig,
    createAttemptGuards,
  } = services;
  let fallbackDisposeTelnetEchoMode: (() => void) | null = null;
  const clearTelnetEchoMode = ({ resetLocalEcho = true }: { resetLocalEcho?: boolean } = {}) => {
    ctx.disposeTelnetEchoModeRef?.current?.();
    if (ctx.disposeTelnetEchoModeRef) ctx.disposeTelnetEchoModeRef.current = null;
    fallbackDisposeTelnetEchoMode?.();
    fallbackDisposeTelnetEchoMode = null;
    if (resetLocalEcho && ctx.telnetLocalEchoRef) ctx.telnetLocalEchoRef.current = false;
  };

  const attachTelnetEchoMode = (
    backendSessionId: string,
    { resetLocalEcho = true }: { resetLocalEcho?: boolean } = {},
  ) => {
    if (ctx.host.protocol !== "telnet") return;
    if (!ctx.telnetLocalEchoRef || !ctx.terminalBackend.onTelnetEchoMode) return;
    clearTelnetEchoMode({ resetLocalEcho });
    if (resetLocalEcho) ctx.telnetLocalEchoRef.current = false;
    let receivedLiveUpdate = false;
    const dispose = ctx.terminalBackend.onTelnetEchoMode(
      backendSessionId,
      (evt) => {
        receivedLiveUpdate = true;
        ctx.telnetLocalEchoRef!.current = Boolean(evt.localEcho);
      },
    ) ?? null;
    void ctx.terminalBackend.getTelnetEchoMode?.(backendSessionId).then((mode) => {
      if (!receivedLiveUpdate && mode?.success) {
        ctx.telnetLocalEchoRef!.current = Boolean(mode.localEcho);
      }
    }).catch(() => {});
    if (ctx.disposeTelnetEchoModeRef) {
      ctx.disposeTelnetEchoModeRef.current = dispose;
    } else {
      fallbackDisposeTelnetEchoMode = dispose;
    }
  };
  const startTelnet = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.terminalBackend.telnetAvailable()) {
      failSessionStart(term, "Telnet bridge unavailable. Please run the desktop build.");
      return;
    }

    if (!validateHostProxyConfig(term)) return;

    if (hasUsableProxyConfig(ctx.host.proxyConfig)) {
      failSessionStart(
        term,
        "Telnet does not support proxy connections. Use SSH for this host or remove the proxy from this connection.",
      );
      return;
    }

    let disposeAutoLoginComplete: (() => void) | undefined;
    let disposeAutoLoginCancelled: (() => void) | undefined;
    let cancelPendingStartupCommand: (() => void) | undefined;
    const disposeAutoLoginListener = () => {
      disposeAutoLoginComplete?.();
      disposeAutoLoginComplete = undefined;
    };
    const disposeAutoLoginCancelListener = () => {
      disposeAutoLoginCancelled?.();
      disposeAutoLoginCancelled = undefined;
    };
    const cleanupTelnetStartupWait = () => {
      disposeAutoLoginListener();
      disposeAutoLoginCancelListener();
      cancelPendingStartupCommand?.();
      cancelPendingStartupCommand = undefined;
    };
    const cleanupTelnetSession = () => {
      cleanupTelnetStartupWait();
      clearTelnetEchoMode();
    };
    try {
      const telnetEnv = buildTermEnv(ctx.host, ctx.terminalSettings);
      const telnetIdentity = ctx.host.telnetIdentityId
        ? ctx.identities.find((identity) => identity.id === ctx.host.telnetIdentityId)
        : undefined;
      if (ctx.host.telnetIdentityId && !telnetIdentity) {
        failSessionStart(term, "Telnet identity is missing. Open host settings and select a valid identity.");
        return;
      }
      if (telnetIdentity && (!telnetIdentity.username?.trim() || telnetIdentity.password === undefined)) {
        failSessionStart(
          term,
          "Telnet identity must include a username and password. Open host settings and select a password identity.",
        );
        return;
      }
      const telnetUsername = telnetIdentity
        ? telnetIdentity.username?.trim()
        : resolveTelnetUsername(ctx.host);
      const rawTelnetPassword = telnetIdentity
        ? telnetIdentity.password
        : resolveTelnetPassword(ctx.host);
      const telnetPassword = sanitizeCredentialValue(rawTelnetPassword);
      const hasTelnetPasswordForAutoLogin = rawTelnetPassword !== undefined;
      if (isEncryptedCredentialPlaceholder(rawTelnetPassword)) {
        const message = tr(
          "terminal.auth.credentialsUnavailable",
          "Saved credentials cannot be decrypted on this device. Please re-enter and save them again.",
        );
        ctx.setNeedsAuth(false);
        ctx.setAuthRetryMessage(null);
        failSessionStart(term, message);
        return;
      }
      const commandToRun = resolveStartupCommand(ctx);
      const waitsForAutoLogin = Boolean(
        commandToRun &&
        (telnetUsername || hasTelnetPasswordForAutoLogin) &&
        ctx.terminalBackend.onTelnetAutoLoginComplete,
      );
      let telnetSessionId = ctx.sessionId;
      if (waitsForAutoLogin) {
        disposeAutoLoginComplete = ctx.terminalBackend.onTelnetAutoLoginComplete?.(
          ctx.sessionId,
          (evt) => {
            if (
              Number.isFinite(bootEpoch)
              && Number.isFinite(evt?.bootEpoch)
              && evt.bootEpoch !== bootEpoch
            ) {
              return;
            }
            disposeAutoLoginListener();
            cancelPendingStartupCommand = scheduleStartupCommand(ctx, term, telnetSessionId, () => {
              cancelPendingStartupCommand = undefined;
              disposeAutoLoginCancelListener();
            });
          },
        );
        disposeAutoLoginCancelled = ctx.terminalBackend.onTelnetAutoLoginCancelled?.(
          ctx.sessionId,
          (evt) => {
            if (
              Number.isFinite(bootEpoch)
              && Number.isFinite(evt?.bootEpoch)
              && evt.bootEpoch !== bootEpoch
            ) {
              return;
            }
            cleanupTelnetStartupWait();
          },
        );
      }
      attachTelnetEchoMode(ctx.sessionId);
      const id = await ctx.terminalBackend.startTelnetSession({
        sessionId: ctx.sessionId,
        protocol: ctx.host.protocol,
        hostname: ctx.host.hostname,
        port: resolveTelnetPort(ctx.host),
        username: telnetUsername,
        password: telnetPassword,
        cols: term.cols,
        rows: term.rows,
        charset: ctx.host.charset,
        env: telnetEnv,
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        bootEpoch,
      });
      telnetSessionId = id;
      if (id !== ctx.sessionId) {
        attachTelnetEchoMode(id);
      }

      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onExitMessage: (evt) =>
          `\r\n[Telnet session closed${evt?.exitCode !== undefined ? ` (code ${evt.exitCode})` : ""}]`,
        onExit: cleanupTelnetSession,
      })) {
        cleanupTelnetSession();
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }

      // Many telnet endpoints (especially no-auth devices) stay silent until
      // the client sends data. Mark connected once the socket session is
      // attached so the connection overlay dismisses and keyboard input works
      // (issue #1632).
      ctx.updateStatus("connected");
      ctx.setProgressValue(100);

      if (waitsForAutoLogin) {
        return;
      }
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      if (message.includes(TELNET_SESSION_REPLACED_ERROR)) {
        cleanupTelnetStartupWait();
        return;
      }
      cleanupTelnetSession();
      if (ignoreStaleAttemptUi()) return;
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[Failed to start Telnet: ${message}]`);
      ctx.updateStatus("disconnected");
    }
  };

  return { startTelnet, attachTelnetEchoMode };
}
