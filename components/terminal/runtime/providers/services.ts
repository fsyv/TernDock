import type { Terminal as XTerm } from "@xterm/xterm";
import type { Host, Identity, SSHKey } from "../../../../types";
import type { TerminalSessionStartersContext } from "../createTerminalSessionStarters.types";
import { createBootAttemptGuard, writeTerminalLine } from "../terminalSessionAttachment";
import { markPromptLineBreakCommandPending } from "../promptLineBreak";
import { isEncryptedCredentialPlaceholder, needsVaultStoredKeyHydration, sanitizeCredentialValue } from "../../../../domain/credentials";
import { resolveBridgeSshAgentAuth, resolveHostAuth } from "../../../../domain/sshAuth";
import { requiresFidoSshAgentAuth } from "../../../../domain/fidoSsh";
import { findIncompleteProxyIdentityId, findMissingProxyIdentityId, formatIncompleteProxyIdentityMessage, formatMissingProxyIdentityMessage } from "../../../../domain/proxyProfiles";
import { hydrateVaultStoredKeys } from "../../../../infrastructure/persistence/secureFieldAdapter";

const collectConnectKeyIds = (
  host: Host,
  jumpHosts: Host[],
  identities: Identity[] | undefined,
  pendingAuth: { authMethod?: string; keyId?: string } | null,
): Set<string> => {
  const ids = new Set<string>();
  const addHostKeyId = (
    candidate: Host,
    override?: { authMethod?: string; keyId?: string } | null,
  ) => {
    const identity = candidate.identityId
      ? identities?.find((item) => item.id === candidate.identityId)
      : undefined;
    const selectedAuthMethod = override?.authMethod || identity?.authMethod || candidate.authMethod;
    if (selectedAuthMethod === "password") return;
    const keyId = override?.keyId || identity?.keyId || candidate.identityFileId;
    if (keyId) ids.add(keyId);
  };
  addHostKeyId(host, pendingAuth);
  for (const jumpHost of jumpHosts) addHostKeyId(jumpHost);
  return ids;
};

const hydrateConnectKeysIfNeeded = (
  sourceKeys: SSHKey[],
  keyIds: Set<string>,
) => {
  const candidates = sourceKeys.filter((key) => keyIds.has(key.id));
  if (!candidates.some((key) => needsVaultStoredKeyHydration(key))) return null;
  return hydrateVaultStoredKeys(candidates).then(({ keys: hydrated, unreadableKeyIds }) => {
    const byId = new Map(hydrated.map((key) => [key.id, key] as const));
    return {
      keys: sourceKeys.map((key) => byId.get(key.id) ?? key),
      unreadableKeyIds,
    };
  });
};
/**
 * Private key material for the bridge.
 * Soft keys: PEM/OpenSSH private key for ssh2.
 * FIDO2 SK: still send the OpenSSH key *handle* so the main process can
 * ssh-add it into the system agent (signing stays on the hardware).
 * Reference keys: path-only (no inline material).
 */

export const resolveBridgePrivateKeyMaterial = (
  key: SSHKey | undefined | null,
  options?: { forceAgent?: boolean },
): string | undefined => {
  if (!key || key.source === "reference") return undefined;
  // Soft-key agent mode still omits inline privateKey when the agent will sign.
  if (
    options?.forceAgent
    && !requiresFidoSshAgentAuth({
      type: key.type,
      publicKey: key.publicKey,
      privateKey: key.privateKey,
    })
  ) {
    return undefined;
  }
  return sanitizeCredentialValue(key.privateKey) || undefined;
};

export const getMissingChainHostIds = (
  host: Host,
  resolvedChainHosts: Host[],
): string[] => {
  const requestedIds = host.hostChain?.hostIds ?? [];
  if (requestedIds.length === 0) return [];
  const resolvedIds = new Set(resolvedChainHosts.map((chainHost) => chainHost.id));
  return requestedIds.filter((hostId) => !resolvedIds.has(hostId));
};

/**
 * Cancellation handle for one boot attempt. The mount effect owns the
 * controller and aborts it in cleanup, so a start that is still awaiting the
 * bridge stops counting as the current attempt and closes any session it wins.
 */
export type TerminalSessionStartOptions = {
  signal?: AbortSignal;
};

export const createTerminalServices = (ctx: TerminalSessionStartersContext) => {
  const globalTerminalSettings = {
    verifyHostKeys: true,
    keepaliveInterval: 30,
    keepaliveCountMax: 10,
    ...(ctx.terminalSettings ?? {}),
  };

  const tr = (key: string, fallback: string): string => {
    const translated = ctx.t?.(key);
    if (!translated || translated === key) return fallback;
    return translated;
  };

  const abortSessionStartAfterUnmount = () => {
    ctx.updateStatus("disconnected");
    ctx.setProgressValue(0);
    ctx.setChainProgress(null);
  };

  const failSessionStart = (term: XTerm, message: string) => {
    ctx.setError(message);
    writeTerminalLine(ctx, term, `\r\n[${message}]`);
    ctx.updateStatus("disconnected");
  };

  const validateHostProxyConfig = (term: XTerm): boolean => {
    if (ctx.host.proxyProfileId && !ctx.host.proxyConfig) {
      failSessionStart(
        term,
        `Saved proxy for host "${ctx.host.label || ctx.host.hostname}" is missing. Open host settings and select a valid proxy.`,
      );
      return false;
    }
    if (findMissingProxyIdentityId(ctx.host.proxyConfig, ctx.identities)) {
      failSessionStart(term, formatMissingProxyIdentityMessage(ctx.host.label || ctx.host.hostname));
      return false;
    }
    if (findIncompleteProxyIdentityId(ctx.host.proxyConfig, ctx.identities)) {
      failSessionStart(term, formatIncompleteProxyIdentityMessage(ctx.host.label || ctx.host.hostname));
      return false;
    }
    return true;
  };

  const validateJumpHostsProxyConfig = (term: XTerm): boolean => {
    const unresolvedJumpProxyHost = ctx.resolvedChainHosts.find(
      (jumpHost) => jumpHost.proxyProfileId && !jumpHost.proxyConfig,
    );
    if (unresolvedJumpProxyHost) {
      failSessionStart(
        term,
        `Saved proxy for jump host "${unresolvedJumpProxyHost.label || unresolvedJumpProxyHost.hostname}" is missing. Open host settings and select a valid proxy.`,
      );
      return false;
    }
    const unresolvedJumpProxyIdentityHost = ctx.resolvedChainHosts.find((jumpHost) =>
      findMissingProxyIdentityId(jumpHost.proxyConfig, ctx.identities),
    );
    if (unresolvedJumpProxyIdentityHost) {
      failSessionStart(
        term,
        formatMissingProxyIdentityMessage(
          unresolvedJumpProxyIdentityHost.label || unresolvedJumpProxyIdentityHost.hostname,
        ),
      );
      return false;
    }
    const incompleteJumpProxyIdentityHost = ctx.resolvedChainHosts.find((jumpHost) =>
      findIncompleteProxyIdentityId(jumpHost.proxyConfig, ctx.identities),
    );
    if (incompleteJumpProxyIdentityHost) {
      failSessionStart(
        term,
        formatIncompleteProxyIdentityMessage(
          incompleteJumpProxyIdentityHost.label || incompleteJumpProxyIdentityHost.hostname,
        ),
      );
      return false;
    }
    return true;
  };

  const hydrateAndResolveConnectAuth = async (
    isCurrentAttempt: () => boolean,
    options?: { clearKeyForPasswordAuth?: boolean },
  ) => {
    const pendingAuth = ctx.pendingAuthRef.current;
    const pendingKeyHydration = hydrateConnectKeysIfNeeded(
      ctx.keys,
      collectConnectKeyIds(ctx.host, ctx.resolvedChainHosts, ctx.identities, pendingAuth),
    );
    const { keys, unreadableKeyIds } = pendingKeyHydration
      ? await pendingKeyHydration
      : { keys: ctx.keys, unreadableKeyIds: new Set<string>() };
    if (pendingKeyHydration && !isCurrentAttempt()) return null;
    const resolvedAuth = resolveHostAuth({
      host: ctx.host,
      keys,
      identities: ctx.identities,
      override: pendingAuth
        ? {
          authMethod: pendingAuth.authMethod,
          username: pendingAuth.username,
          password: pendingAuth.password,
          keyId: pendingAuth.keyId,
          passphrase: pendingAuth.passphrase,
        }
        : null,
    });
    const authMethod = resolvedAuth.authMethod;
    const key = options?.clearKeyForPasswordAuth && authMethod === "password"
      ? undefined
      : resolvedAuth.key;
    const effectivePassword = sanitizeCredentialValue(resolvedAuth.password);
    const effectivePassphrase = sanitizeCredentialValue(resolvedAuth.passphrase);
    const hasEncryptedPrimaryPassword = isEncryptedCredentialPlaceholder(resolvedAuth.password);
    const hasEncryptedPrimaryKey = Boolean(
      key && (unreadableKeyIds.has(key.id) || isEncryptedCredentialPlaceholder(key.privateKey)),
    );
    return {
      pendingAuth,
      keys,
      unreadableKeyIds,
      resolvedAuth,
      authMethod,
      key,
      effectivePassword,
      effectivePassphrase,
      hasEncryptedPrimaryPassword,
      hasEncryptedPrimaryKey,
    };
  };

  const resolvePrimaryTransportKeyAuth = (
    hydrated: NonNullable<Awaited<ReturnType<typeof hydrateAndResolveConnectAuth>>>,
  ) => {
    const {
      resolvedAuth,
      authMethod,
      key,
      effectivePassword,
      hasEncryptedPrimaryPassword,
      hasEncryptedPrimaryKey,
    } = hydrated;
    const allowsLocalIdentityFallback = !resolvedAuth.keyId;
    const referenceKeyPath = key?.source === 'reference' ? key.filePath : undefined;
    const identityFilePaths = authMethod === "password"
      ? undefined
      : referenceKeyPath
        ? [referenceKeyPath]
        : allowsLocalIdentityFallback
          ? ctx.host.identityFilePaths
          : undefined;
    const agentAuth = resolveBridgeSshAgentAuth(ctx.host, key, authMethod);
    const usesSystemAgent = agentAuth.useSshAgent === true;
    const hasKeyMaterial = usesSystemAgent || (
      (!!sanitizeCredentialValue(key?.privateKey) || !!identityFilePaths?.length)
      && (authMethod !== "password" || ctx.host.useSshAgent === true)
    );
    const hasPassword = !!effectivePassword;
    const needsCredentialReentry =
      (authMethod === "password" && hasEncryptedPrimaryPassword && !hasPassword) ||
      (authMethod !== "password" && authMethod !== "auto" && hasEncryptedPrimaryKey && !hasKeyMaterial && !hasPassword);
    if (needsCredentialReentry) {
      ctx.setError(null);
      ctx.setNeedsAuth(true);
      ctx.setAuthRetryMessage(
        tr(
          "terminal.auth.credentialsUnavailable",
          "Saved credentials cannot be decrypted on this device. Please re-enter and save them again.",
        ),
      );
      ctx.setAuthPassword("");
      ctx.setStatus("connecting");
    }
    return {
      identityFilePaths,
      agentAuth,
      usesSystemAgent,
      needsCredentialReentry,
    };
  };

  const createAttemptGuards = (options?: TerminalSessionStartOptions) => {
    const bootEpoch = ctx.bootEpochRef?.current ?? 0;
    const isBootEpochCurrent = createBootAttemptGuard(ctx);
    // An aborted boot is never the current attempt, so every existing guard
    // (orphan close, attach refusal, UI suppression) also covers cancellation.
    const isCurrentAttempt = () => options?.signal?.aborted !== true && isBootEpochCurrent();
    return {
      bootEpoch,
      isCurrentAttempt,
      ignoreStaleAttemptUi: () => !isCurrentAttempt(),
    };
  };

  const consumeRestoreCwdIntent = (term: XTerm, id: string): void => {
    const intent = ctx.restoreCwdIntentRef?.current;
    if (!intent) return;
    ctx.restoreCwdIntentRef.current = null;
    ctx.setProgressLogs((prev) => [...prev, tr("terminal.restore.cwdLog", `Restoring working directory: ${intent.cwd}`)
      .replace("{cwd}", intent.cwd)]);
    ctx.terminalBackend.writeToSession(id, `${intent.command}\r`, { automated: true });
    ctx.onRestoreCwdIntentConsumed?.(intent.cwd);
    markPromptLineBreakCommandPending(ctx.promptLineBreakStateRef, term, intent.command);
  };

  const resolveSavedSudoAutofillPassword = (): string | undefined => {
    const pendingAuth = ctx.pendingAuthRef.current;
    if (pendingAuth?.savedToHost && pendingAuth.password) {
      return sanitizeCredentialValue(pendingAuth.password);
    }
    if (ctx.sudoAutofillPasswordRef) {
      return sanitizeCredentialValue(ctx.sudoAutofillPasswordRef.current);
    }
    return sanitizeCredentialValue(ctx.sudoAutofillPassword);
  };

  const resolveSudoAutofillCandidates = () =>
    ctx.sudoAutofillCandidatesRef?.current ?? ctx.sudoAutofillCandidates ?? [];

  return {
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
    consumeRestoreCwdIntent,
    resolveSavedSudoAutofillPassword,
    resolveSudoAutofillCandidates,
  };
};

export type TerminalServices = ReturnType<typeof createTerminalServices>;
