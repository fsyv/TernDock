import type { Terminal as XTerm } from "@xterm/xterm";
import { buildTermEnv, tryAttachSessionToTerminal, writeTerminalLine } from "../terminalSessionAttachment";
import { isConnectionTokenCurrent, registerConnectionToken, runDistroDetection } from "../terminalDistroDetection";
import { scheduleStartupCommand } from "../terminalStartupCommands";
import { isEncryptedCredentialPlaceholder, sanitizeCredentialValue } from "../../../../domain/credentials";
import { resolveBridgeSshAgentAuth, resolveHostAuth } from "../../../../domain/sshAuth";
import { hasUsableProxyConfig } from "../../../../domain/proxyProfiles";
import { type TerminalServices, type TerminalSessionStartOptions, resolveBridgePrivateKeyMaterial, getMissingChainHostIds } from "./services";

export function createEtStarter(services: TerminalServices) {
  const {
    ctx,
    globalTerminalSettings,
    tr,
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
  const startEt = async (term: XTerm, options?: TerminalSessionStartOptions) => {
    if (options?.signal?.aborted) return;
    const { isCurrentAttempt, ignoreStaleAttemptUi, bootEpoch } = createAttemptGuards(options);
    if (!ctx.terminalBackend.etAvailable()) {
      ctx.setError("EternalTerminal bridge unavailable. Please run the desktop build.");
      writeTerminalLine(ctx, term, "\r\n[EternalTerminal bridge unavailable. Please run the desktop build.]");
      ctx.updateStatus("disconnected");
      return;
    }

    try {
      if (!validateHostProxyConfig(term)) return;

      if (hasUsableProxyConfig(ctx.host.proxyConfig)) {
        failSessionStart(
          term,
          tr(
            "terminal.et.proxyUnsupported",
            "EternalTerminal does not currently support TernDock proxy settings. Use SSH or remove the proxy for this host.",
          ),
        );
        return;
      }

      // Enforce the "at most one jump host" rule on the *configured* chain, not
      // just the resolved list. A second hop whose host ID fails to resolve
      // would otherwise slip past a resolved-length check and silently drop to
      // a single (or zero) hop.
      const configuredChainHostCount = ctx.host.hostChain?.hostIds?.length ?? 0;
      if (configuredChainHostCount > 1 || ctx.resolvedChainHosts.length > 1) {
        failSessionStart(
          term,
          tr(
            "terminal.et.multiJumpUnsupported",
            "EternalTerminal currently supports at most one jump host in TernDock.",
          ),
        );
        return;
      }

      // Mirror startSSH: if a configured jump host could not be resolved (its
      // host ID is missing/invalid), fail loudly instead of silently falling
      // back to a direct connection that may reach the wrong target.
      const missingChainHostIds = getMissingChainHostIds(ctx.host, ctx.resolvedChainHosts);
      if (missingChainHostIds.length > 0) {
        const base = tr(
          "terminal.auth.jumpHostMissing",
          "A configured jump host is missing. Open host settings and repair the jump host chain.",
        );
        const suffix = missingChainHostIds.length > 2
          ? ` +${missingChainHostIds.length - 2}`
          : "";
        failSessionStart(term, `${base} (${missingChainHostIds.slice(0, 2).join(", ")}${suffix})`);
        return;
      }

      if (!validateJumpHostsProxyConfig(term)) return;

      const hydratedAuth = await hydrateAndResolveConnectAuth(isCurrentAttempt, {
        clearKeyForPasswordAuth: true,
      });
      if (!hydratedAuth) return;
      const {
        keys,
        unreadableKeyIds,
        resolvedAuth,
        authMethod,
        key,
        effectivePassword,
        effectivePassphrase,
      } = hydratedAuth;
      const {
        identityFilePaths: etIdentityFilePaths,
        agentAuth: etAgentAuth,
        usesSystemAgent,
        needsCredentialReentry,
      } = resolvePrimaryTransportKeyAuth(hydratedAuth);
      if (needsCredentialReentry) return;

      const jumpHostsWithUnavailableCredentials: string[] = [];
      const unsupportedJumpProxies: string[] = [];
      const jumpHosts = ctx.resolvedChainHosts.map<NetcattyJumpHost>((jumpHost) => {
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

        if (hasUsableProxyConfig(jumpHost.proxyConfig)) {
          unsupportedJumpProxies.push(jumpHost.label || jumpHost.hostname);
        }

        const hasEncryptedJumpCredential =
          isEncryptedCredentialPlaceholder(rawJumpPassword) ||
          isEncryptedCredentialPlaceholder(rawJumpPrivateKey) ||
          Boolean(jumpKey && unreadableKeyIds.has(jumpKey.id)) ||
          isEncryptedCredentialPlaceholder(rawJumpPassphrase);
        const jumpAgentAuth = resolveBridgeSshAgentAuth(jumpHost, jumpKey, jumpAuth.authMethod);
        if (
          jumpAuth.authMethod !== "auto"
          && hasEncryptedJumpCredential
          && !jumpPassword
          && !jumpPrivateKey
          && !jumpPassphrase
          && !jumpAgentAuth.useSshAgent
        ) {
          jumpHostsWithUnavailableCredentials.push(jumpHost.label || jumpHost.hostname);
        }

        // Mirror startSSH: a reference key lives on disk, so forward its path as
        // an IdentityFile instead of dropping it (privateKey is undefined for
        // reference keys). Without this, ET jump-host key auth silently falls
        // back to defaults even when a valid key is selected.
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

        return {
          hostname: jumpHost.hostname,
          hostId: jumpHost.id,
          port: jumpHost.port || 22,
          // ET server port on this bastion: the bridge tunnels the ET socket to
          // the jumphost's etserver, so a custom etPort must be forwarded or it
          // defaults to 2022 and the connection fails.
          etPort: jumpHost.etPort,
          username: jumpAuth.username || "root",
          authMethod: jumpAuth.authMethod,
          password: jumpPassword,
          privateKey: resolveBridgePrivateKeyMaterial(jumpKey, {
            forceAgent: jumpAgentAuth.useSshAgent === true && !jumpKey?.certificate,
          }),
          certificate: jumpKey?.certificate,
          passphrase: jumpAgentAuth.useSshAgent && !jumpKey?.certificate ? undefined : jumpPassphrase,
          keyId: jumpAuth.keyId,
          keySource: jumpKey?.source,
          label: jumpHost.label,
          identityFilePaths: jumpIdentityFilePaths,
          ...jumpAgentAuth,
        };
      });

      if (unsupportedJumpProxies.length > 0) {
        failSessionStart(
          term,
          tr(
            "terminal.et.proxyUnsupported",
            "EternalTerminal does not currently support TernDock proxy settings. Use SSH or remove the proxy for this host.",
          ),
        );
        return;
      }

      if (jumpHostsWithUnavailableCredentials.length > 0) {
        const jumpList = jumpHostsWithUnavailableCredentials.slice(0, 2).join(", ");
        const suffix = jumpHostsWithUnavailableCredentials.length > 2
          ? ` +${jumpHostsWithUnavailableCredentials.length - 2}`
          : "";
        const base = tr(
          "terminal.auth.jumpCredentialsUnavailable",
          "A jump host has saved credentials that cannot be decrypted on this device. Open host settings and re-enter them.",
        );
        failSessionStart(term, `${base} (${jumpList}${suffix})`);
        return;
      }

      const etEnv = buildTermEnv(ctx.host, ctx.terminalSettings);
      const id = await ctx.terminalBackend.startEtSession({
        sessionId: ctx.sessionId,
        hostname: ctx.host.hostname,
        hostId: ctx.host.id,
        username: resolvedAuth.username || "root",
        password: effectivePassword,
        privateKey: resolveBridgePrivateKeyMaterial(key, {
          forceAgent: usesSystemAgent && !key?.certificate,
        }),
        certificate: key?.certificate,
        keyId: key?.id,
        passphrase: key && (!usesSystemAgent || Boolean(key.certificate))
          ? (effectivePassphrase || sanitizeCredentialValue(key.passphrase))
          : undefined,
        authMethod,
        identityFilePaths: etIdentityFilePaths,
        ...etAgentAuth,
        port: ctx.host.port || 22,
        etPort: ctx.host.etPort,
        legacyAlgorithms: ctx.host.legacyAlgorithms,
        skipEcdsaHostKey: ctx.host.skipEcdsaHostKey,
        algorithmOverrides: ctx.host.algorithms,
        knownHosts: ctx.knownHosts,
        verifyHostKeys: globalTerminalSettings.verifyHostKeys,
        jumpHosts: jumpHosts.length > 0 ? jumpHosts : undefined,
        agentForwarding: ctx.host.agentForwarding,
        sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
        cols: term.cols,
        rows: term.rows,
        charset: ctx.host.charset,
        env: etEnv,
        sessionLog: ctx.sessionLog?.enabled ? ctx.sessionLog : undefined,
        bootEpoch,
      });

      if (!tryAttachSessionToTerminal(ctx, term, id, {
        isCurrentAttempt,
        bootEpoch,
        onExitMessage: (evt) =>
          `\r\n[EternalTerminal session closed${evt?.exitCode !== undefined ? ` (code ${evt.exitCode})` : ""}]`,
        sudoAutofillPassword: resolveSavedSudoAutofillPassword(),
        sudoAutofillCandidates: resolveSudoAutofillCandidates(),
      })) {
        // Only the current attempt may clear UI; a stale attach must not
        // disconnect a newer reconnect that already re-armed boot.
        if (isCurrentAttempt()) abortSessionStartAfterUnmount();
        return;
      }

      scheduleStartupCommand(ctx, term, id);

      // ET sessions are full remote shells, so run OS detection like SSH for
      // server stats / distro icons.
      {
        const connectionToken = registerConnectionToken(id);
        setTimeout(() => {
          if (!isConnectionTokenCurrent(id, connectionToken)) return;
          void runDistroDetection(ctx, id, connectionToken);
        }, 600);
      }
    } catch (err) {
      if (ignoreStaleAttemptUi()) return;
      const message = err instanceof Error ? err.message : String(err);
      ctx.setError(message);
      writeTerminalLine(ctx, term, `\r\n[Failed to start EternalTerminal: ${message}]`);
      ctx.updateStatus("disconnected");
    }
  };

  return startEt;
}
