import type { TerminalSession, Workspace } from '../../domain/models';
import { isDesktopProtocol } from '../../domain/protocols/builtins';
import { canUseDirectSessionWriteFallback } from '../../domain/terminalBroadcast';

type Executor = (text: string, noAutoRun: boolean, options: {
  broadcast: boolean;
  sensitive?: boolean;
  preferBracketedPaste: boolean;
  onBroadcastDelivered?: (ids: readonly string[]) => void;
}) => boolean | Promise<boolean>;

interface WorkspaceSend {
  activeWorkspace: Pick<Workspace, 'id' | 'focusedSessionId'> | null | undefined;
  sessions: readonly Pick<TerminalSession, 'id' | 'workspaceId' | 'status' | 'protocol' | 'restoreState'>[];
  executors: ReadonlyMap<string, Executor>;
  isBroadcastEnabled?: (workspace: string) => boolean;
  isComposeSendToAll?: (workspace: string) => boolean;
  isTerminalSensitiveInputActive: (id: string) => boolean;
  broadcastPasswordBypass: boolean;
  write: (id: string, text: string, options: { sensitive: boolean }) => void;
}

/** Return whether the delivered text may enter history. */
export async function sendWorkspaceText(text: string, {
  activeWorkspace, sessions, executors, isBroadcastEnabled, isComposeSendToAll,
  isTerminalSensitiveInputActive, broadcastPasswordBypass, write,
}: WorkspaceSend): Promise<boolean> {
  if (!activeWorkspace) return false;
  let recordHistory = false;
  // Any recipient at a sensitive prompt turns the fan-out into a secret
  // delivery: the payload is that peer's password/MFA input and must not be
  // recallable from compose history, even if the focused session itself is
  // non-sensitive.
  let anyRecipientSensitive = false;
  const pendingSends: Promise<boolean>[] = [];
  const payload = text + '\r';
  // Compose Enter follows the compose-bar target. Toolbar broadcast stays
  // the keystroke switch and is only the fallback when no compose target
  // has been published (older callers).
  const composeSendToAll = isComposeSendToAll
    ? isComposeSendToAll(activeWorkspace.id) === true
    : Boolean(isBroadcastEnabled?.(activeWorkspace.id));
  const focusedSessionId = activeWorkspace.focusedSessionId;
  const focusedSensitive = focusedSessionId
    ? isTerminalSensitiveInputActive(focusedSessionId)
    : false;

  if (composeSendToAll && (broadcastPasswordBypass || !focusedSensitive)) {
    const allSessionIds = sessions
      .filter((session) => session.workspaceId === activeWorkspace.id && !isDesktopProtocol(session.protocol))
      .map((session) => session.id);
    for (const sid of allSessionIds) {
      const recipientSensitive = isTerminalSensitiveInputActive(sid);
      if (!broadcastPasswordBypass && recipientSensitive) continue;
      const executor = executors.get(sid);
      if (executor) {
        pendingSends.push(Promise.resolve(executor(text, false, {
          broadcast: false,
          preferBracketedPaste: true,
          // Preserve both prompt snapshots across an asynchronous wake: the
          // peer may clear its prompt classification before the actual write.
          ...(focusedSensitive || recipientSensitive ? { sensitive: true } : {}),
        })).then(
          (sent) => {
            // A lagging peer can reach its password prompt by delivery time;
            // anything it receives there is its secret input, so mark the
            // whole fan-out as history-ineligible.
            if (sent && (recipientSensitive || isTerminalSensitiveInputActive(sid))) anyRecipientSensitive = true;
            return sent && (broadcastPasswordBypass || !isTerminalSensitiveInputActive(sid));
          },
        ));
      } else {
        const session = sessions.find((candidate) => candidate.id === sid);
        if (!session || !canUseDirectSessionWriteFallback(session)) continue;
        // Keep the source-sensitive marker when the #3488 bypass let a
        // password-prompt payload through, so interceptors stay skipped.
        // A non-sensitive focused pane can still fan into a sensitive peer
        // (its password/MFA input): mark the peer's write sensitive too,
        // like the broadcast dispatcher does for its executor writes.
        write(sid, payload, {
          sensitive: focusedSensitive || recipientSensitive,
        });
        if (recipientSensitive) anyRecipientSensitive = true;
        recordHistory = recordHistory || session.status === 'connected';
      }
    }
  } else {
    const workspaceSessions = sessions.filter(
      (session) => session.workspaceId === activeWorkspace.id && !isDesktopProtocol(session.protocol),
    );
    const validFocusedId = focusedSessionId && workspaceSessions.some((session) => session.id === focusedSessionId)
      ? focusedSessionId
      : undefined;
    const targetId = validFocusedId ?? workspaceSessions[0]?.id;
    if (targetId) {
      const executor = executors.get(targetId);
      if (executor) {
        const sensitive = isTerminalSensitiveInputActive(targetId);
        // Explicitly local: an omitted broadcast option falls back to the
        // toolbar switch, which can still be on while compose is active-only.
        pendingSends.push(Promise.resolve(executor(text, false, {
          broadcast: false,
          preferBracketedPaste: true,
        })).then(
          (sent) => sent && !sensitive && !isTerminalSensitiveInputActive(targetId),
        ));
      } else {
        const session = sessions.find((candidate) => candidate.id === targetId);
        if (!session || !canUseDirectSessionWriteFallback(session)) return false;
        recordHistory = session.status === 'connected' && !isTerminalSensitiveInputActive(targetId);
        write(targetId, payload, {
          sensitive: isTerminalSensitiveInputActive(targetId),
        });
      }
    }
  }
  const results = await Promise.allSettled(pendingSends);
  const delivered = recordHistory || results.some((result) => result.status === 'fulfilled' && result.value);
  // A bypassed send typed at a sensitive prompt (#3488), or delivered into
  // any recipient's sensitive prompt, was delivered but must not be
  // recallable from compose history via ArrowUp, so report no history
  // eligibility for it.
  if (focusedSensitive || anyRecipientSensitive) return false;
  return delivered;
}

export async function sendTerminalText(text: string, {
  sessionRef, sessionId, isTerminalSensitiveInputActive, executeSnippetCommand,
  composeSendToAll, isBroadcastEnabled,
}: {
  sessionRef: { readonly current: unknown };
  sessionId: string;
  isTerminalSensitiveInputActive: (id: string) => boolean;
  executeSnippetCommand: Executor;
  composeSendToAll?: boolean;
  isBroadcastEnabled?: boolean;
}): Promise<boolean> {
  if (sessionRef.current) {
    const sensitive = isTerminalSensitiveInputActive(sessionId);
    // A bypassed fan-out (#3488) can deliver the payload into a
    // peer's sensitive prompt even when this source session is
    // non-sensitive (#3491): that payload is the peer's
    // password/MFA input, so the send must stay history-
    // ineligible, like the workspace compose path does.
    let anyRecipientSensitive = false;
    let broadcastRecipientIds: readonly string[] = [];
    const sent = await executeSnippetCommand(text, false, {
      preferBracketedPaste: true,
      // Explicit target: active-only stays local while toolbar
      // broadcast (keystrokes) can remain on, and send-to-all
      // still fans out when the toolbar switch is off.
      broadcast: composeSendToAll ?? Boolean(isBroadcastEnabled),
      onBroadcastDelivered: (sessionIds) => {
        broadcastRecipientIds = sessionIds;
        if (sessionIds.some((id) => isTerminalSensitiveInputActive(id))) {
          anyRecipientSensitive = true;
        }
      },
    });
    // A lagging peer can reach its password prompt by delivery
    // time; re-check the recorded recipients after the send.
    if (broadcastRecipientIds.some((id) => isTerminalSensitiveInputActive(id))) {
      anyRecipientSensitive = true;
    }
    return sent && !sensitive && !anyRecipientSensitive
      && !isTerminalSensitiveInputActive(sessionId);
  }
  return false;
}
