import { rdpTextFitsDeadline } from '../../domain/rdpText';
import {
  findHighRiskRemoteDesktopActions,
  summarizeRemoteDesktopActions,
  validateAndNormalizeRemoteDesktopActions,
} from '../../domain/remoteDesktopActionCodec';
import { appendRemoteDesktopAuditEntry } from '../remoteDesktop/remoteDesktopAuditLog';
import {
  executeRemoteDesktopActions,
  getRemoteDesktopControllerState,
  isRemoteDesktopAiControlling,
} from '../remoteDesktop/remoteDesktopControlRegistry';
import { getCapturedRemoteDesktopFrame, isRemoteDesktopAiReadBlocked } from '../remoteDesktop/remoteDesktopSnapshotRegistry';

const EXTERNAL_MCP_CHAT = '__external_mcp__';
const running = new Map<string, { runId: string; abort: AbortController }>();

type Operation = 'remoteDesktop.prepareActions' | 'remoteDesktop.act' | 'remoteDesktop.cancelActions';

export function isRemoteDesktopActionOperation(op: string): op is Operation {
  return op === 'remoteDesktop.prepareActions' || op === 'remoteDesktop.act' || op === 'remoteDesktop.cancelActions';
}

// The native host owns approval and scope. Both before and after approval the
// owning renderer must check its live controller, lock and normalized actions.
export async function handleRemoteDesktopActionRequest(
  op: Operation,
  params: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const { sessionId, actions, runId, expiresAt } = params;
  if (typeof sessionId !== 'string' || !sessionId.trim()) {
    return { ok: false, code: 'UNAVAILABLE', error: 'sessionId is required.' };
  }
  if (op === 'remoteDesktop.cancelActions') {
    const current = running.get(sessionId);
    if (!current || current.runId !== runId) return { ok: true, cancelled: false };
    current.abort.abort();
    return { ok: true, cancelled: true };
  }
  const failure = (code: string, error: string) => ({ ok: false, code, error, sessionId, completedActions: 0 });
  if (isRemoteDesktopAiReadBlocked(sessionId)) {
    return failure('AI_READ_BLOCKED', 'The session privacy lock blocks AI control.');
  }
  const state = getRemoteDesktopControllerState(sessionId);
  if (!state) return failure('UNAVAILABLE', 'Remote desktop controller unavailable.');
  if (!state.connected) return failure('SESSION_DISCONNECTED', 'The remote desktop is disconnected.');
  if (state.viewOnly) return failure('SESSION_VIEW_ONLY', 'The remote desktop is view-only.');
  // The desktop stdio client binds each batch to the actual frame it read.
  // Validate again after approval. A monitor switch need not change sessionId.
  if (params.observedCaptureId != null) {
    const frame = typeof params.observedCaptureId === 'string'
      ? getCapturedRemoteDesktopFrame(params.observedCaptureId) : undefined;
    if (!frame || frame.sessionId !== sessionId || frame.source !== 'ai-tool') {
      return failure('SCREEN_CHANGED', 'The observed frame is no longer valid. Read the current screen before continuing.');
    }
  }
  if (state.localInputHeld) return failure('USER_PREEMPTED', 'The user is holding a mouse button or key.');
  if (isRemoteDesktopAiControlling(sessionId) || running.has(sessionId)) {
    return failure('SESSION_BUSY', 'An action sequence is already running on this desktop.');
  }
  if (typeof actions !== 'string') return failure('INVALID_ACTIONS', 'Expected a JSON string of desktop actions.');
  const parsed = validateAndNormalizeRemoteDesktopActions(actions);
  if (parsed.ok === false) {
    // JSON.parse and the codec can quote raw, potentially sensitive input.
    const index = parsed.error.match(/^Action #\d+/)?.[0];
    return failure('INVALID_ACTIONS', index ? `${index} is invalid.` : 'Expected a JSON array of 1-12 valid desktop actions.');
  }
  const availableMs = op === 'remoteDesktop.act' && typeof expiresAt === 'number'
    ? expiresAt - Date.now() : undefined;
  if (state.protocol === 'rdp' && (availableMs === undefined || availableMs > 0)
      && !rdpTextFitsDeadline(parsed.actions, availableMs)) {
    return failure('INVALID_ACTIONS', 'This RDP batch would exceed the input time budget. Split it into smaller batches.');
  }
  const highRiskChords = findHighRiskRemoteDesktopActions(parsed.actions).map(({ chord }) => chord);
  const highRisk = highRiskChords.length > 0;
  const auditActions = parsed.actions.map(action => action.type === 'type'
    ? { ...action, text: `[${action.text.length} characters]` }
    : action);
  const summary = summarizeRemoteDesktopActions(auditActions);
  if (op === 'remoteDesktop.prepareActions') return { ok: true, highRisk, summary };
  if (highRisk && params.highRiskApproved !== true) {
    return failure('APPROVAL_REQUIRED', 'This system shortcut requires fresh approval.');
  }
  if (typeof runId !== 'string' || !runId.trim() || typeof expiresAt !== 'number'
      || !Number.isSafeInteger(expiresAt) || expiresAt <= Date.now()) {
    return failure('ABORTED', 'The desktop action request is missing or expired.');
  }

  const abort = new AbortController();
  const deadline = setTimeout(() => abort.abort(), expiresAt - Date.now());
  running.set(sessionId, { runId, abort });
  try {
    const result = await executeRemoteDesktopActions(sessionId, parsed.actions, {
      chatSessionId: EXTERNAL_MCP_CHAT,
      abortSignal: abort.signal,
    });
    const { ok, protocol, completedActions, totalActions, durationMs } = result;
    const code = result.ok === false ? result.code : undefined;
    // A key-down can dismiss a dialog before the corresponding key-up is
    // acknowledged. Never include controller exceptions (they can quote typed text)
    // or imply that an unconfirmed action is safe to replay.
    const error = result.ok === false
      ? code === 'ACTION_FAILED' ? 'The action may have taken effect. Read the screen again before deciding whether to retry.' : result.error
      : undefined;
    appendRemoteDesktopAuditEntry({
      sessionId, chatSessionId: EXTERNAL_MCP_CHAT, protocol, completedActions,
      summary, actions: auditActions, highRiskChords, actionCount: totalActions,
      outcome: ok ? 'ok' : code === 'USER_PREEMPTED' ? 'preempted'
        : code === 'AI_READ_BLOCKED' || code === 'SESSION_VIEW_ONLY' ? 'blocked' : 'error',
      errorCode: code, error, durationMs,
    });
    return { ok, sessionId, protocol, completedActions, totalActions, durationMs, ...(code ? { code, error } : {}) };
  } catch {
    return { ok: false, sessionId, code: 'ACTION_FAILED', error: 'Unknown action outcome. Inspect the screen before retrying.' };
  } finally {
    clearTimeout(deadline);
    running.delete(sessionId);
  }
}
