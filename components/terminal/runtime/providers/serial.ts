import { isWindowsNamedPipePath } from "../../../../domain/serialEndpoint";
import type { Terminal as XTerm } from "@xterm/xterm";
import { logger } from "../../../../lib/logger";
import { tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { resolveStartupCommand, scheduleStartupCommand } from "../terminalStartupCommands";
import { isEncryptedCredentialPlaceholder, sanitizeCredentialValue } from "../../../../domain/credentials";
import { type TerminalServices, type TerminalSessionStartOptions } from "./services";

export function createSerialStarter(services: TerminalServices) {
  const { ctx, tr, abortSessionStartAfterUnmount, createAttemptGuards } = services;
  const startSerial = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.serialConfig) {
      ctx.setError("No serial configuration provided");
      writeTerminalLine(ctx, term, "\r\n[Error: No serial configuration provided]");
      ctx.updateStatus("disconnected");
      return;
    }

    // Serial auto-login (#3417): mirror Telnet — the main process answers
    // Login/Password prompts with the credentials saved on the host. When a
    // startup command is pending, defer it until auto-login finishes so it is
    // not typed at a login prompt. Quiet devices (no prompt, no banner) never
    // emit a completion event, so fall back after the main-process auto-login
    // window (60s) plus margin.
    const SERIAL_AUTO_LOGIN_FALLBACK_MS = 65_000;
    // A sleeping tab keeps its established serial connection. Only an abort
    // or a new connection generation invalidates its delayed startup work.
    const isSerialConnectionCurrent = () => options?.signal?.aborted !== true
      && (ctx.bootEpochRef?.current ?? 0) === bootEpoch;
    let disposeAutoLoginComplete: (() => void) | undefined;
    let disposeAutoLoginCancelled: (() => void) | undefined;
    let cancelPendingStartupCommand: (() => void) | undefined;
    let autoLoginFallbackTimer: ReturnType<typeof setTimeout> | undefined;
    let serialSessionId = ctx.sessionId;
    // A login exchange can complete before the startSerialSession promise
    // resolves, so the completion event may arrive while the session is not
    // attached yet. Record it and schedule the startup command only after
    // attach, otherwise scheduleStartupCommand marks it as run and its timer
    // then drops it against the unset ctx.sessionRef.current.
    let autoLoginCompletedBeforeAttach = false;
    // Auto-login can be cancelled (stalled exchange or user input) before the
    // startSerialSession promise resolves; the fallback must not be armed
    // after attach in that case, or it would blindly type the startup command
    // at whatever prompt is pending.
    let autoLoginCancelledBeforeAttach = false;
    let autoLoginAttached = false;
    const clearAutoLoginFallbackTimer = () => {
      if (autoLoginFallbackTimer) {
        clearTimeout(autoLoginFallbackTimer);
        autoLoginFallbackTimer = undefined;
      }
    };
    const disposeAutoLoginListener = () => {
      disposeAutoLoginComplete?.();
      disposeAutoLoginComplete = undefined;
    };
    const disposeAutoLoginCancelListener = () => {
      disposeAutoLoginCancelled?.();
      disposeAutoLoginCancelled = undefined;
    };
    const cleanupSerialStartupWait = () => {
      clearAutoLoginFallbackTimer();
      disposeAutoLoginListener();
      disposeAutoLoginCancelListener();
      cancelPendingStartupCommand?.();
      cancelPendingStartupCommand = undefined;
    };
    const scheduleStartupAfterAutoLogin = () => {
      if (!isSerialConnectionCurrent()) {
        cleanupSerialStartupWait();
        return;
      }
      disposeAutoLoginListener();
      cancelPendingStartupCommand = scheduleStartupCommand(ctx, term, serialSessionId, () => {
        cancelPendingStartupCommand = undefined;
        disposeAutoLoginCancelListener();
      }, isSerialConnectionCurrent);
    };

    try {
      logger.info("[Serial] Starting serial session", {
        port: ctx.serialConfig.path,
        baudRate: ctx.serialConfig.baudRate,
      });

      const serialUsername = (ctx.host.username ?? "").trim();
      const serialPassword = sanitizeCredentialValue(ctx.host.password);
      // Mirror the Telnet path: an undecryptable saved password must not start
      // a partial auto-login (username without password), which would leave a
      // startup command waiting on a password prompt that is never answered.
      if (isEncryptedCredentialPlaceholder(ctx.host.password)) {
        const message = tr(
          "terminal.auth.credentialsUnavailable",
          "Saved credentials cannot be decrypted on this device. Please re-enter and save them again.",
        );
        ctx.setNeedsAuth(false);
        ctx.setAuthRetryMessage(null);
        ctx.setError(message);
        writeTerminalLine(ctx, term, `\r\n[${message}]`);
        ctx.updateStatus("disconnected");
        return;
      }
      const hasSerialAutoLoginCredentials = Boolean(
        serialUsername || serialPassword !== undefined,
      );
      const commandToRun = resolveStartupCommand(ctx);
      const waitsForAutoLogin = Boolean(
        commandToRun &&
        hasSerialAutoLoginCredentials &&
        ctx.terminalBackend.onTelnetAutoLoginComplete,
      );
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
            clearAutoLoginFallbackTimer();
            if (!autoLoginAttached) {
              disposeAutoLoginListener();
              autoLoginCompletedBeforeAttach = true;
              return;
            }
            scheduleStartupAfterAutoLogin();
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
            if (!autoLoginAttached) {
              autoLoginCancelledBeforeAttach = true;
            }
            cleanupSerialStartupWait();
          },
        );
      }

      const id = await ctx.terminalBackend.startSerialSession({
        sessionId: ctx.sessionId,
        path: ctx.serialConfig.path,
        baudRate: ctx.serialConfig.baudRate,
        dataBits: ctx.serialConfig.dataBits,
        stopBits: ctx.serialConfig.stopBits,
        parity: ctx.serialConfig.parity,
        flowControl: ctx.serialConfig.flowControl,
        charset: ctx.host.charset,
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        bootEpoch,
        ...(hasSerialAutoLoginCredentials
          ? { username: serialUsername || undefined, password: serialPassword }
          : {}),
      });
      serialSessionId = id;

      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onExitMessage: (evt) =>
          `\r\n[serial port closed${evt?.exitCode !== undefined ? ` (code ${evt.exitCode})` : ""}]`,
        // Convert lone LF to CRLF to prevent "staircase effect" in serial terminals
        convertLfToCrlf: true,
        onExit: () => cleanupSerialStartupWait(),
      })) {
        // Only the current attempt may clear UI; a stale attach must not
        // disconnect a newer reconnect that already re-armed boot.
        cleanupSerialStartupWait();
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }

      // Serial connection is established once the session is attached to the terminal.
      autoLoginAttached = true;
      ctx.updateStatus("connected");
      ctx.setProgressValue(100);
      writeTerminalLine(ctx, term, isWindowsNamedPipePath(ctx.serialConfig.path)
        ? `[Connected to ${ctx.serialConfig.path}]`
        : `[Connected to ${ctx.serialConfig.path} at ${ctx.serialConfig.baudRate} baud]`);

      if (waitsForAutoLogin) {
        if (autoLoginCompletedBeforeAttach) {
          // Login already completed before the session attached; schedule now
          // that ctx.sessionRef.current points at this session.
          scheduleStartupAfterAutoLogin();
          return;
        }
        if (autoLoginCancelledBeforeAttach) {
          // Auto-login was cancelled before the session attached (stalled
          // exchange at a prompt the detector cannot answer, or the user took
          // over). The quiet-device fallback must not fire: the startup
          // command would be consumed as the answer to the pending prompt.
          cleanupSerialStartupWait();
          return;
        }
        // Arm the fallback only now that the port is open and the session is
        // attached: the main-process 60s auto-login window starts when the
        // port's open callback creates the detector, so a slow/busy port open
        // must not consume the fallback budget.
        autoLoginFallbackTimer = setTimeout(() => {
          autoLoginFallbackTimer = undefined;
          if (!disposeAutoLoginComplete) return;
          if ((ctx.bootEpochRef?.current ?? 0) !== bootEpoch) return;
          scheduleStartupAfterAutoLogin();
        }, SERIAL_AUTO_LOGIN_FALLBACK_MS);
        return;
      }
      scheduleStartupCommand(ctx, term, id, undefined, isSerialConnectionCurrent);
    } catch (err) {
      cleanupSerialStartupWait();
      if (ignoreStaleAttemptUi()) return;
      const message = err instanceof Error ? err.message : String(err);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[Failed to connect to serial port: ${message}]`);
      ctx.updateStatus("disconnected");
    }
  };

  return startSerial;
}
