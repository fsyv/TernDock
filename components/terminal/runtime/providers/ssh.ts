import type { Terminal as XTerm } from "@xterm/xterm";
import type { SSHKey } from "../../../../types";
import { formatSessionClosedExitMessage } from "../../../../application/state/resolveTerminalSessionExitIntent";
import { setTerminalBootEpoch } from "../../../../domain/terminalBootEpoch";
import { buildTermEnv, closeOrphanBackendSession, tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { isConnectionTokenCurrent, registerConnectionToken, runDistroDetection } from "../terminalDistroDetection";
import { scheduleStartupCommand } from "../terminalStartupCommands";
import { isEncryptedCredentialPlaceholder, sanitizeCredentialValue } from "../../../../domain/credentials";
import { resolveBridgeSshAgentAuth, resolveHostAuth } from "../../../../domain/sshAuth";
import { connectionTotpFields } from "../../../../domain/totpConfig";
import { formatHostPort, hostRestrictsExtraSshChannels, resolveHostKeepalive } from "../../../../domain/host";
import { hasUnreadableProxyCredential, hasUsableProxyConfig, resolveProxyConfigAuth } from "../../../../domain/proxyProfiles";
import { advanceMonotonicConnectionProgress, resolveHopConnectionProgress } from "../../connectionProgress";
import { hasConnectionPassedTcpDial } from "../../connectionTimeouts";
import { resolveHostSshConnectionTimeouts } from "../../../../domain/sshConnectionTimeouts";
import { buildSftpHostCredentials } from "../../../../application/state/sftp/useSftpHostCredentials";
import { type TerminalServices, type TerminalSessionStartOptions, resolveBridgePrivateKeyMaterial, getMissingChainHostIds } from "./services";

const JUMP_HOST_AUTH_FAILED_PREFIX = "Jump host authentication failed";

export const isAuthFailureMessage = (message: string): boolean => {
  const normalized = message.toLowerCase();
  return normalized.includes("all configured authentication methods failed") ||
    normalized.includes("authentication failed") ||
    normalized.includes("too many authentication failures") ||
    /permission denied\s*\(/.test(normalized) ||
    normalized.includes("no authentication methods available");
};

const isJumpHostAuthError = (err: unknown, message: string): boolean =>
  Boolean(
    err instanceof Error &&
    (err as Error & { isJumpHostAuthError?: boolean }).isJumpHostAuthError,
  ) || message.includes(JUMP_HOST_AUTH_FAILED_PREFIX);
export function createSSHStarter(services: TerminalServices) {
  const {
    ctx,
    globalTerminalSettings,
    tr,
    abortSessionStartAfterUnmount,
    failSessionStart,
    validateHostProxyConfig,
    validateJumpHostsProxyConfig,
    hydrateAndResolveConnectAuth,
    createAttemptGuards,
    consumeRestoreCwdIntent,
    resolveSavedSudoAutofillPassword,
    resolveSudoAutofillCandidates,
  } = services;
  const startSSH = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    // Correlate host-key prompts with this boot so a superseded start cannot
    // reopen approval UI after disconnect → reconnect.
    setTerminalBootEpoch(ctx.sessionId, bootEpoch);
    if (!ctx.terminalBackend.backendAvailable()) {
      ctx.setError("Native SSH bridge unavailable. Launch via Electron app.");
      writeTerminalLine(
        ctx,
        term,
        "\r\n[TernDock SSH bridge unavailable. Please run the desktop build to connect.]",
      );
      ctx.updateStatus("disconnected");
      return;
    }
    ctx.setIsConnectionAwaitingUserInput?.(false);

    const missingChainHostIds = getMissingChainHostIds(ctx.host, ctx.resolvedChainHosts);
    if (missingChainHostIds.length > 0) {
      const base = tr(
        "terminal.auth.jumpHostMissing",
        "A configured jump host is missing. Open host settings and repair the jump host chain.",
      );
      const suffix = missingChainHostIds.length > 2
        ? ` +${missingChainHostIds.length - 2}`
        : "";
      const message = `${base} (${missingChainHostIds.slice(0, 2).join(", ")}${suffix})`;
      ctx.setNeedsAuth(false);
      ctx.setAuthRetryMessage(null);
      failSessionStart(term, message);
      return;
    }

    const hydratedAuth = await hydrateAndResolveConnectAuth(isCurrentAttempt);
    if (!hydratedAuth) return;
    const {
      pendingAuth,
      keys,
      unreadableKeyIds,
      resolvedAuth,
      key,
      effectivePassword,
      effectivePassphrase,
      hasEncryptedPrimaryPassword,
      hasEncryptedPrimaryKey,
    } = hydratedAuth;
    const effectiveUsername = resolvedAuth.username || "root";

    const isAuthError = (err: unknown): boolean => {
      if (!(err instanceof Error)) return false;
      return isAuthFailureMessage(err.message);
    };

    if (!validateHostProxyConfig(term)) return;
    const proxyConfig = ctx.host.proxyConfig
      ? resolveProxyConfigAuth(ctx.host.proxyConfig, ctx.identities)
      : undefined;

    const jumpHostsWithUnavailableCredentials: string[] = [];
    if (!validateJumpHostsProxyConfig(term)) return;
    const jumpHosts = ctx.resolvedChainHosts.map<NetcattyJumpHost>((jumpHost, index) => {
      const jumpAuth = resolveHostAuth({
        host: jumpHost,
        keys,
        identities: ctx.identities,
      });
      const jumpKey = jumpAuth.key;
      const rawJumpPassword = jumpAuth.password;
      const rawJumpPrivateKey = jumpKey?.privateKey;
      const rawJumpPassphrase = jumpAuth.passphrase || jumpKey?.passphrase;
      const jumpPassword = sanitizeCredentialValue(rawJumpPassword);
      const jumpPrivateKey = sanitizeCredentialValue(rawJumpPrivateKey);
      const jumpPassphrase = sanitizeCredentialValue(rawJumpPassphrase);
      const jumpAllowsLocalIdentityFallback = !jumpAuth.keyId;
      const jumpReferenceKeyPath = jumpAuth.authMethod === "password"
        ? undefined
        : jumpKey?.source === 'reference' ? jumpKey.filePath : undefined;
      const jumpIdentityFilePaths = jumpAuth.authMethod === "password"
        ? undefined
        : jumpReferenceKeyPath
          ? [jumpReferenceKeyPath]
          : jumpAllowsLocalIdentityFallback
            ? jumpHost.identityFilePaths
            : undefined;
      const jumpAgentAuth = resolveBridgeSshAgentAuth(jumpHost, jumpKey, jumpAuth.authMethod);
      const hasJumpKeyMaterial = Boolean(
        jumpAgentAuth.useSshAgent || jumpPrivateKey || jumpIdentityFilePaths?.length,
      );
      const hasConfiguredJumpProxyEndpoint =
        index === 0 &&
        hasUsableProxyConfig(jumpHost.proxyConfig);
      const hasEncryptedJumpProxyCredential =
        hasConfiguredJumpProxyEndpoint &&
        hasUnreadableProxyCredential(jumpHost.proxyConfig, ctx.identities);

      const hasEncryptedJumpCredential =
        isEncryptedCredentialPlaceholder(rawJumpPassword) ||
        isEncryptedCredentialPlaceholder(rawJumpPrivateKey) ||
        Boolean(jumpKey && unreadableKeyIds.has(jumpKey.id)) ||
        isEncryptedCredentialPlaceholder(rawJumpPassphrase);

      if (hasEncryptedJumpProxyCredential || (
        jumpAuth.authMethod !== "auto"
        && hasEncryptedJumpCredential
        && !jumpPassword
        && !hasJumpKeyMaterial
      )) {
        jumpHostsWithUnavailableCredentials.push(jumpHost.label || jumpHost.hostname);
      }

      // Resolve keepalive for THIS hop. Each jump host carries its own
      // override toggle, so a bastion that is a router (interval=0) can
      // coexist with a cloud target host (interval=30) in the same chain.
      const hopKeepalive = resolveHostKeepalive(jumpHost, globalTerminalSettings);
      const hopConnectionTimeouts = resolveHostSshConnectionTimeouts(jumpHost);

      return {
        hostname: jumpHost.hostname,
        hostId: jumpHost.id,
        port: jumpHost.port || 22,
        username: jumpAuth.username || "root",
        authMethod: jumpAuth.authMethod,
        requiresMfa: !!jumpHost.requiresMfa,
        password: jumpPassword,
        ...connectionTotpFields(jumpHost),
        privateKey: resolveBridgePrivateKeyMaterial(jumpKey, {
          forceAgent: jumpAgentAuth.useSshAgent === true && !jumpKey?.certificate,
        }),
        certificate: jumpKey?.certificate,
        passphrase: jumpPassphrase,
        publicKey: jumpKey?.publicKey,
        keyId: jumpAuth.keyId,
        keySource: jumpKey?.source,
        label: jumpHost.label,
        proxy: hasUsableProxyConfig(jumpHost.proxyConfig)
          ? resolveProxyConfigAuth(jumpHost.proxyConfig, ctx.identities)
          : undefined,
        identityFilePaths: jumpIdentityFilePaths,
        ...jumpAgentAuth,
        keepaliveInterval: hopKeepalive.interval,
        keepaliveCountMax: hopKeepalive.countMax,
        sshTcpConnectTimeoutMs: hopConnectionTimeouts.tcpConnectTimeoutSeconds * 1000,
        sshAuthReadyTimeoutMs: hopConnectionTimeouts.authReadyTimeoutSeconds * 1000,
        verifyHostKeys: globalTerminalSettings.verifyHostKeys,
        legacyAlgorithms: jumpHost.legacyAlgorithms,
        skipEcdsaHostKey: jumpHost.skipEcdsaHostKey,
        algorithmOverrides: jumpHost.algorithms,
      };
    });

    const usesTargetProxyForFirstHop = !!proxyConfig && !jumpHosts[0]?.proxy;
    if (usesTargetProxyForFirstHop && hasUnreadableProxyCredential(ctx.host.proxyConfig, ctx.identities)) {
      const message = tr(
        "terminal.auth.proxyCredentialsUnavailable",
        "Proxy credentials cannot be decrypted on this device. Open host settings and re-enter the proxy password.",
      );
      ctx.setNeedsAuth(false);
      ctx.setAuthRetryMessage(null);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[${message}]`);
      ctx.updateStatus("disconnected");
      return;
    }

    if (jumpHostsWithUnavailableCredentials.length > 0) {
      const jumpList = jumpHostsWithUnavailableCredentials.slice(0, 2).join(", ");
      const suffix =
        jumpHostsWithUnavailableCredentials.length > 2
          ? ` +${jumpHostsWithUnavailableCredentials.length - 2}`
          : "";
      const base = tr(
        "terminal.auth.jumpCredentialsUnavailable",
        "A jump host has saved credentials that cannot be decrypted on this device. Open host settings and re-enter them.",
      );
      const message = `${base} (${jumpList}${suffix})`;
      ctx.setNeedsAuth(false);
      ctx.setAuthRetryMessage(null);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[${message}]`);
      ctx.updateStatus("disconnected");
      return;
    }

    const totalHops = jumpHosts.length + 1;
    let unsubscribeChainProgress: (() => void) | undefined;

    ctx.setIsConnectionPastTcpDial?.(false);
    if (jumpHosts.length > 0) {
      ctx.setChainProgress({
        currentHop: 1,
        totalHops,
        currentHostLabel:
          jumpHosts[0]?.label || jumpHosts[0]?.hostname || ctx.host.hostname,
        currentHostAddress: jumpHosts[0]?.hostname
          ? formatHostPort(jumpHosts[0].hostname, jumpHosts[0].port || 22)
          : undefined,
        connectionPhase: 'connecting',
      });
    }

    {
      const unsub = ctx.terminalBackend.onChainProgress((sid, hop, total, label, status, error, address) => {
        // P1: Only process events for this session
        if (sid !== ctx.sessionId) return;
        // Disconnect/reconnect can leave two SSH starts sharing this UI
        // sessionId; ignore progress from the superseded boot attempt.
        if (!isCurrentAttempt()) return;

        // P3: Only show chain progress UI for multi-hop connections
        if (total > 1) {
          ctx.setChainProgress({
            currentHop: hop,
            totalHops: total,
            currentHostLabel: label,
            currentHostAddress: address,
            connectionPhase: status,
          });
        }

        // Build human-readable log line
        let logLine: string;
        const prefix = total > 1 ? `[${hop}/${total}] ` : '';

        switch (status) {
          case 'connecting':
            logLine = `${prefix}${tr("terminal.progress.connecting", "Connecting to")} ${label}...`;
            break;
          case 'tcp-connected':
            logLine = `${prefix}${label} - ${tr("terminal.progress.tcpConnected", "TCP connected")}`;
            break;
          case 'authenticating':
            logLine = `${prefix}${label} - ${tr("terminal.progress.keyExchangeComplete", "Key exchange complete")}`;
            break;
          case 'auth-attempt':
            if (error?.endsWith('rejected')) {
              logLine = `${prefix}${label} - ✗ ${error}`;
            } else if (error === 'all methods exhausted') {
              logLine = `${prefix}${label} - ✗ All authentication methods exhausted`;
            } else if (error === 'waiting for user input...' || error === 'user responded') {
              logLine = `${prefix}${label} - ${error}`;
            } else {
              logLine = `${prefix}${label} - ${tr("terminal.progress.trying", "Trying")} ${error}...`;
            }
            break;
          case 'authenticated':
            logLine = `${prefix}${label} - ${tr("terminal.progress.authenticated", "Authenticated")}`;
            break;
          case 'connected':
            logLine = `${prefix}${label} - ${tr("terminal.progress.connected", "Connected")}`;
            break;
          case 'forwarding':
            logLine = `${prefix}${label} - ${tr("terminal.progress.forwarding", "Forwarding")}...`;
            break;
          case 'shell':
            logLine = `${prefix}${tr("terminal.progress.openingShell", "Opening shell")}...`;
            break;
          case 'error':
            logLine = `${prefix}${label} - ${tr("terminal.progress.error", "Error")}${error ? `: ${error}` : ''}`;
            break;
          default:
            logLine = `${prefix}${label} - ${status}${error ? `: ${error}` : ''}`;
        }

        if (status === 'connecting' || status === 'forwarding') {
          ctx.setIsConnectionPastTcpDial?.(false);
        }
        if (status === 'auth-attempt' && error === 'waiting for user input...') {
          ctx.setIsConnectionAwaitingUserInput?.(true);
        } else if (status === 'auth-attempt' && error === 'user responded') {
          ctx.setIsConnectionAwaitingUserInput?.(false);
        } else if (status === 'authenticated' || status === 'connected' || status === 'shell' || status === 'error') {
          ctx.setIsConnectionAwaitingUserInput?.(false);
        }
        if (hasConnectionPassedTcpDial(status)) {
          ctx.setIsConnectionPastTcpDial?.(true);
        }

        ctx.setProgressLogs((prev) => [...prev, logLine]);
        const hopProgress = resolveHopConnectionProgress(hop, total);
        ctx.setProgressValue((prev) => advanceMonotonicConnectionProgress(prev, hopProgress));
      });
      if (unsub) unsubscribeChainProgress = unsub;
    }

    try {
      const termEnv = buildTermEnv(ctx.host, ctx.terminalSettings);

      const authMethod = resolvedAuth.authMethod;
      const allowsLocalIdentityFallback = !resolvedAuth.keyId;
      const targetReferenceKeyPath = key?.source === 'reference' ? key.filePath : undefined;
      const targetIdentityFilePaths = authMethod === "password"
        ? undefined
        : targetReferenceKeyPath
          ? [targetReferenceKeyPath]
          : allowsLocalIdentityFallback
            ? ctx.host.identityFilePaths
            : undefined;

      const startAttempt = async (attempt: {
        password?: string;
        key?: SSHKey;
        useIdentityFiles?: boolean;
        useSshAgent?: boolean;
      }): Promise<string> => {
        // Reconnect supersedes a Copy/Split intent that was still waiting for credentials.
        const sourceSessionId = ctx.requireFreshConnectionOnReconnectRef?.current
          ? undefined
          : ctx.reuseConnectionFromSessionIdRef?.current;
        if (ctx.reuseConnectionFromSessionIdRef) {
          ctx.reuseConnectionFromSessionIdRef.current = undefined;
        }
        if (sourceSessionId) {
          if (ctx.reuseConnectionSourceAttemptedRef) {
            ctx.reuseConnectionSourceAttemptedRef.current = true;
          }
        }
        ctx.setConnectionReuseAttemptSourceId?.(sourceSessionId);
        ctx.setIsConnectionAwaitingUserInput?.(false);
        ctx.setIsConnectionPastTcpDial?.(false);
        // Resolve keepalive per-host: a host can opt into its own values
        // (e.g. set interval=0 on an embedded device whose SSH stack
        // doesn't reply to keepalive@openssh.com) while everything else
        // inherits the cloud-friendly global setting.
        const keepalive = resolveHostKeepalive(
          ctx.host,
          globalTerminalSettings,
        );
        const connectionTimeouts = resolveHostSshConnectionTimeouts(ctx.host);
        const requiresFreshSshConnection = ctx.shouldUseFreshSshConnection?.() === true;
        // Keep the original profile identity for SFTP borrowing when the user
        // supplies a password for this terminal only. Never persist that password.
        let sftpReuseOptions: NetcattySSHOptions | undefined;
        if (pendingAuth?.authMethod === "password" && !pendingAuth.savedToHost) {
          try {
            sftpReuseOptions = buildSftpHostCredentials({
              host: ctx.host,
              hosts: ctx.resolvedChainHosts,
              keys,
              identities: ctx.identities ?? [],
              knownHosts: ctx.knownHosts,
              terminalSettings: globalTerminalSettings,
            });
          } catch {
            // A broken saved credential must not prevent a manual SSH login.
          }
        }
        const startedSessionId = await ctx.terminalBackend.startSSHSession({
          sessionId: ctx.sessionId,
          hostLabel: ctx.host.label,
          hostname: ctx.host.hostname,
          hostId: ctx.host.id,
          username: effectiveUsername,
          authMethod,
          requiresMfa: !!ctx.host.requiresMfa,
          port: ctx.host.port || 22,
          password: attempt.password,
          ...connectionTotpFields(ctx.host),
          sftpReuseOptions: sftpReuseOptions?.password || sftpReuseOptions?.username !== effectiveUsername
            ? undefined
            : sftpReuseOptions,
          privateKey: resolveBridgePrivateKeyMaterial(attempt.key),
          certificate: attempt.key?.certificate,
          publicKey: attempt.key?.publicKey,
          keyId: attempt.key?.id,
          keyLabel: attempt.key?.label,
          keySource: attempt.key?.source,
          passphrase: attempt.key
            ? (effectivePassphrase || sanitizeCredentialValue(attempt.key.passphrase))
            : undefined,
          agentForwarding: ctx.host.agentForwarding,
          x11Forwarding: ctx.host.x11Forwarding,
          x11Display: ctx.terminalSettings?.x11Display,
          legacyAlgorithms: ctx.host.legacyAlgorithms,
          skipEcdsaHostKey: ctx.host.skipEcdsaHostKey,
          algorithmOverrides: ctx.host.algorithms,
          cols: term.cols,
          rows: term.rows,
          charset: ctx.host.charset,
          // Persist for session-backed SFTP opens (AI tools / clipboard paste).
          fileProtocol: ctx.host.sftpFileProtocol || "auto",
          env: termEnv,
          proxy: proxyConfig,
          jumpHosts: jumpHosts.length > 0 ? jumpHosts : undefined,
          keepaliveInterval: keepalive.interval,
          keepaliveCountMax: keepalive.countMax,
          sshTcpConnectTimeoutMs: connectionTimeouts.tcpConnectTimeoutSeconds * 1000,
          sshAuthReadyTimeoutMs: connectionTimeouts.authReadyTimeoutSeconds * 1000,
          verifyHostKeys: globalTerminalSettings.verifyHostKeys,
          bootEpoch,
          sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
          sshDebugLogEnabled: ctx.sshDebugLogEnabled,
          identityFilePaths: attempt.useIdentityFiles ? targetIdentityFilePaths : undefined,
          ...resolveBridgeSshAgentAuth(
            attempt.useSshAgent === false
              ? { ...ctx.host, useSshAgent: false }
              : ctx.host,
            attempt.key,
            authMethod,
          ),
          knownHosts: ctx.knownHosts,
          sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
          // Ask the bridge to reuse the source tab's authenticated connection
          // (issue #1204). Only honored on the very first connect attempt; the
          // bridge silently falls back to a fresh connection if the source is
          // gone, so reconnect/retry after the source closed still works.
          sourceSessionId,
          // Only an explicit Copy/Split may share an existing login. Ordinary
          // opens and reconnects must authenticate again to refresh remote groups.
          reuseTransport: sourceSessionId ? undefined : false,
          skipShellPidDiscovery: ctx.isNetworkDevice === true || hostRestrictsExtraSshChannels(ctx.host),
        });
        if (!requiresFreshSshConnection) {
          ctx.onConnectAutomationSnapshotCommitted?.();
        }
        if (ctx.reuseConnectionSourceAttemptedRef) {
          ctx.reuseConnectionSourceAttemptedRef.current = false;
        }
        return startedSessionId;
      };

      let id: string;
      // Respect explicit auth method selection - don't use key if password auth was explicitly selected
      const usesSystemAgent = resolveBridgeSshAgentAuth(ctx.host, key, authMethod).useSshAgent === true;
      const hasKeyMaterial = usesSystemAgent || (
        (!!sanitizeCredentialValue(key?.privateKey) || !!targetIdentityFilePaths?.length)
        && (authMethod !== 'password' || ctx.host.useSshAgent === true)
      );
      const hasPassword = !!effectivePassword;

      const needsCredentialReentry =
        (authMethod === "password" && hasEncryptedPrimaryPassword && !hasPassword) ||
        (authMethod !== "password" && authMethod !== "auto" && hasEncryptedPrimaryKey && !hasKeyMaterial && !hasPassword);

      if (needsCredentialReentry) {
        if (unsubscribeChainProgress) unsubscribeChainProgress();
        ctx.setError(null);
        ctx.setNeedsAuth(true);
        ctx.setAuthRetryMessage(
          tr(
            "terminal.auth.credentialsUnavailable",
            "Saved credentials cannot be decrypted on this device. Please re-enter and save them again.",
          ),
        );
        ctx.setAuthPassword("");
        ctx.setProgressLogs((prev) => [
          ...prev,
          tr(
            "terminal.auth.credentialsUnavailable",
            "Saved credentials cannot be decrypted on this device. Please re-enter and save them again.",
          ),
        ]);
        ctx.setStatus("connecting");
        ctx.setChainProgress(null);
        return;
      }

      if (!hasKeyMaterial && authMethod !== "password" && hasEncryptedPrimaryKey && hasPassword) {
        ctx.setProgressLogs((prev) => [
          ...prev,
          tr(
            "terminal.auth.keyUnavailableFallbackPassword",
            "Saved SSH key is unavailable on this device. Falling back to password authentication.",
          ),
        ]);
      }


      if (hasKeyMaterial) {
        try {
          id = await startAttempt({ key, password: hasPassword ? effectivePassword : undefined, useIdentityFiles: true });
        } catch (err) {
          if (isAuthError(err) && hasPassword) {
            // Disconnect/reconnect may have invalidated this boot; do not
            // launch a password fallback that cannot be cleaned up yet.
            if (!isCurrentAttempt()) throw err;
            ctx.setProgressLogs((prev) => [
              ...prev,
              "Key auth failed. Trying password...",
            ]);
            id = await startAttempt({ password: effectivePassword, useSshAgent: false });
          } else {
            throw err;
          }
        }
      } else {
        id = await startAttempt({ password: effectivePassword });
      }

      if (unsubscribeChainProgress) unsubscribeChainProgress();
      // A superseded start may still resolve after reconnect; do not clear the
      // replacement's MFA wait / connection-timeout state, and do not close the
      // shared sessionId while the newer boot is active.
      if (!isCurrentAttempt()) {
        closeOrphanBackendSession(ctx, id, { bootEpoch });
        return;
      }
      ctx.setIsConnectionAwaitingUserInput?.(false);

      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onConnected: () => ctx.setChainProgress(null),
        onExitMessage: formatSessionClosedExitMessage,
        sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
        sudoAutofillCandidates: resolveSudoAutofillCandidates(),
      })) {
        // Only the current attempt may clear UI; a stale attach must not
        // disconnect a newer reconnect that already re-armed boot.
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }

      consumeRestoreCwdIntent(term, id);
      scheduleStartupCommand(ctx, term, id);

      // Run OS detection only after successful connection. Mint a fresh
      // token for this specific connection attempt and register it as
      // the current one for this sessionId slot; any previous timer
      // scheduled against an earlier token will see the replacement
      // and bail out. The detection function re-checks the token after
      // every async await so a reconnect mid-probe is also caught.
      {
        const connectionToken = registerConnectionToken(id);
        setTimeout(() => {
          if (!isConnectionTokenCurrent(id, connectionToken)) return;
          void runDistroDetection(ctx, id, connectionToken);
        }, 600);
      }
    } catch (err) {
      // Always drop this attempt's progress listener; only the current
      // boot may reset shared reconnect/UI state that a replacement owns.
      if (unsubscribeChainProgress) unsubscribeChainProgress();
      if (ignoreStaleAttemptUi()) return;
      ctx.setChainProgress(null);
      ctx.setIsConnectionAwaitingUserInput?.(false);
      ctx.setIsConnectionPastTcpDial?.(false);

      const rawMessage = err instanceof Error ? err.message : String(err);
      const message = rawMessage.includes("Security key authentication cancelled")
        ? tr("fido.prompt.cancelled", "Security key authentication cancelled.")
        : rawMessage;
      const authError = isAuthError(err);

      if (isJumpHostAuthError(err, message)) {
        ctx.setNeedsAuth(false);
        ctx.setAuthRetryMessage(null);
        ctx.setAuthPassword("");
        ctx.setError(message);
        writeTerminalLine(ctx, term, `\r\n[Failed to start SSH: ${message}]`);
        ctx.updateStatus("disconnected");
      } else if (authError) {
        ctx.setError(null);
        ctx.setNeedsAuth(true);
        ctx.setAuthRetryMessage(
          tr(
            "terminal.auth.retryMessage",
            "Authentication failed. Please check your credentials and try again.",
          ),
        );
        ctx.setAuthPassword(
          ctx.host.savePassword !== false
            ? (sanitizeCredentialValue(ctx.host.password) ?? "")
            : "",
        );
        ctx.setProgressLogs((prev) => [
          ...prev,
          tr("terminal.auth.retryLog", "Authentication failed. Please try again."),
        ]);
        ctx.setStatus("connecting");
      } else {
        ctx.setNeedsAuth(false);
        ctx.setAuthRetryMessage(null);
        ctx.setAuthPassword("");
        ctx.setError(message);
        writeTerminalLine(ctx, term, `\r\n[Failed to start SSH: ${message}]`);
        ctx.updateStatus("disconnected");
      }
    }
  };

  return startSSH;
}
