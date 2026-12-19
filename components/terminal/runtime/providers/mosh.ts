import type { Terminal as XTerm } from "@xterm/xterm";
import { buildTermEnv, tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { registerConnectionToken, runDistroDetection } from "../terminalDistroDetection";
import { scheduleStartupCommand } from "../terminalStartupCommands";
import { sanitizeCredentialValue } from "../../../../domain/credentials";
import { hasUsableProxyConfig } from "../../../../domain/proxyProfiles";
import { type TerminalServices, type TerminalSessionStartOptions, resolveBridgePrivateKeyMaterial } from "./services";

export function createMoshStarter(services: TerminalServices) {
  const {
    ctx,
    globalTerminalSettings,
    abortSessionStartAfterUnmount,
    failSessionStart,
    validateHostProxyConfig,
    validateJumpHostsProxyConfig,
    hydrateAndResolveConnectAuth,
    resolvePrimaryTransportKeyAuth,
    createAttemptGuards,
    resolveSavedSudoAutofillPassword,
    resolveSudoAutofillCandidates,
  } = services;
  const startMosh = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.terminalBackend.moshAvailable()) {
      failSessionStart(term, "Mosh bridge unavailable. Please run the desktop build.");
      return;
    }

    // Hoisted so the catch path can dispose a ready subscription registered
    // before startMoshSession resolves.
    let disposeMoshReady: (() => void) | undefined;
    let cancelPendingStartupCommand: (() => void) | undefined;

    try {
      if (!validateHostProxyConfig(term)) return;

      const hasConfiguredJumpHostChain =
        (ctx.host.hostChain?.hostIds?.length || 0) > 0 ||
        ctx.resolvedChainHosts.length > 0;
      if (hasConfiguredJumpHostChain) {
        failSessionStart(
          term,
          "Mosh does not support jump host chains. Use SSH for this host or remove the jump hosts from this connection.",
        );
        return;
      }

      if (!validateJumpHostsProxyConfig(term)) return;

      const hasConfiguredProxy =
        hasUsableProxyConfig(ctx.host.proxyConfig) ||
        ctx.resolvedChainHosts.some((jumpHost) => hasUsableProxyConfig(jumpHost.proxyConfig));
      if (hasConfiguredProxy) {
        failSessionStart(
          term,
          "Mosh does not support proxy connections. Use SSH for this host or remove the proxy from this connection.",
        );
        return;
      }

      const hydratedAuth = await hydrateAndResolveConnectAuth(isCurrentAttempt, {
        clearKeyForPasswordAuth: true,
      });
      if (!hydratedAuth) return;
      const {
        resolvedAuth,
        authMethod,
        key,
        effectivePassword,
        effectivePassphrase,
      } = hydratedAuth;
      const {
        identityFilePaths: moshIdentityFilePaths,
        agentAuth: moshAgentAuth,
        usesSystemAgent,
        needsCredentialReentry,
      } = resolvePrimaryTransportKeyAuth(hydratedAuth);
      if (needsCredentialReentry) return;

      const moshEnv = buildTermEnv(ctx.host, ctx.terminalSettings);

      // Defer startup commands until mosh-client is ready. The backend
      // handshake uses an ephemeral SSH PTY first; writing too early lands
      // input on that PTY and is lost on the swap (issue #2199).
      //
      // Keep the progress overlay until mosh-client is ready. The attachment
      // path still dismisses it early for an interactive password/OTP prompt
      // so the user can type into the terminal.
      //
      // Subscribe BEFORE startMoshSession: a fast passwordless handshake can
      // emit ready before the await returns, and the event is not replayed.
      let sessionAttached = false;
      let moshReadyFired = false;
      let attachedSessionId = ctx.sessionId;
      const cleanupMoshStartupWait = () => {
        disposeMoshReady?.();
        disposeMoshReady = undefined;
        cancelPendingStartupCommand?.();
        cancelPendingStartupCommand = undefined;
      };
      const detectMoshSystem = () => {
        if (!isCurrentAttempt()) return;
        const token = registerConnectionToken(attachedSessionId);
        void runDistroDetection(ctx, attachedSessionId, token);
      };
      const runMoshStartup = () => {
        detectMoshSystem();
        disposeMoshReady?.();
        disposeMoshReady = undefined;
        ctx.setIsConnectionAwaitingUserInput?.(false);
        if (!ctx.hasConnectedRef.current) ctx.updateStatus("connected");
        cancelPendingStartupCommand = scheduleStartupCommand(ctx, term, attachedSessionId, () => {
          cancelPendingStartupCommand = undefined;
        });
      };
      const onMoshReady = (evt?: { sessionId: string; bootEpoch?: number }) => {
        if (
          Number.isFinite(bootEpoch)
          && Number.isFinite(evt?.bootEpoch)
          && evt.bootEpoch !== bootEpoch
        ) {
          return;
        }
        moshReadyFired = true;
        if (sessionAttached) {
          runMoshStartup();
        }
      };

      if (ctx.terminalBackend.onMoshSessionReady) {
        disposeMoshReady = ctx.terminalBackend.onMoshSessionReady(ctx.sessionId, onMoshReady);
      }

      const id = await ctx.terminalBackend.startMoshSession({
        sessionId: ctx.sessionId,
        hostname: ctx.host.hostname,
        username: resolvedAuth.username || "root",
        authMethod,
        requiresMfa: !!ctx.host.requiresMfa,
        password: effectivePassword,
        privateKey: resolveBridgePrivateKeyMaterial(key, {
          forceAgent: usesSystemAgent && !key?.certificate,
        }),
        certificate: key?.certificate,
        keyId: key?.id,
        passphrase: key && (!usesSystemAgent || Boolean(key.certificate))
          ? (effectivePassphrase || sanitizeCredentialValue(key.passphrase))
          : undefined,
        identityFilePaths: moshIdentityFilePaths,
        ...moshAgentAuth,
        port: ctx.host.port || 22,
        moshServerPath: ctx.host.moshServerPath,
        agentForwarding: ctx.host.agentForwarding,
        // Forwarded for the host-info stats companion SSH connection (#1198):
        // Mosh's own handshake uses the system ssh (which reads ~/.ssh/config),
        // but Netcatty's ssh2 companion needs these to match the host's
        // negotiation on legacy / ECDSA-restricted servers.
        legacyAlgorithms: ctx.host.legacyAlgorithms,
        skipEcdsaHostKey: ctx.host.skipEcdsaHostKey,
        algorithmOverrides: ctx.host.algorithms,
        // Lets the stats companion verify the host key before sending a saved
        // password (#1198), so it never discloses it to an unvetted host.
        knownHosts: ctx.knownHosts,
        verifyHostKeys: globalTerminalSettings.verifyHostKeys,
        sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
        cols: term.cols,
        rows: term.rows,
        charset: ctx.host.charset,
        env: moshEnv,
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        bootEpoch,
      });
      attachedSessionId = id;

      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onExitMessage: (evt) =>
          `\r\n[Mosh session closed${evt?.exitCode !== undefined ? ` (code ${evt.exitCode})` : ""}]`,
        // Real backend exit only — do not chain onto disposeExitRef, because
        // hibernate detaches exit listeners without closing the session and
        // would otherwise cancel a still-pending startup command.
        onExit: cleanupMoshStartupWait,
        deferConnectionDuringMoshHandshake: Boolean(ctx.terminalBackend.onMoshSessionReady),
        sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
        sudoAutofillCandidates: resolveSudoAutofillCandidates(),
      })) {
        cleanupMoshStartupWait();
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }
      sessionAttached = true;

      if (ctx.terminalBackend.onMoshSessionReady) {
        if (moshReadyFired) {
          runMoshStartup();
        }
      } else {
        // Older bridges without the ready event: the start call completed the handshake.
        detectMoshSystem();
        scheduleStartupCommand(ctx, term, id);
      }
    } catch (err) {
      // Drop any pre-start ready subscription if handshake never attached.
      disposeMoshReady?.();
      disposeMoshReady = undefined;
      cancelPendingStartupCommand?.();
      cancelPendingStartupCommand = undefined;
      if (ignoreStaleAttemptUi()) return;
      const message = err instanceof Error ? err.message : String(err);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[Failed to start Mosh: ${message}]`);
      ctx.updateStatus("disconnected");
    }
  };

  return startMosh;
}
