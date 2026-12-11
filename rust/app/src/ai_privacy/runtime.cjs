"use strict";

// The original privacy service runs in a Rust-owned JavaScript context. It has
// access only to byte counts, IP address checks and operating-system randomness.
globalThis.Buffer = Object.freeze({ byteLength: __privacyByteLength });
const { createAiPrivacyService } = require('../../../../electron/shared/aiPrivacyService.cjs');
const { createRedactionSession, normalizeRedactionConfig } = require('../../../../electron/mcp/externalMcpRedaction.cjs');
const { evaluatePermissionWithGrants } = require('../../../../electron/capabilities/policy.cjs');
const { sanitizePermissionGrants } = require('../../../../electron/shared/permissionGrants.cjs');
const privacy = createAiPrivacyService({ initialized: false });
let externalPolicy;
let noteGrants = [];
let noteGrantRevision = 0;
const noteWrites = new Set(['vault/notes/create', 'vault/notes/update', 'vault/notes/delete', 'vault/notes/import']);

module.exports = function request(operation, payloadJson) {
  try {
    const payload = JSON.parse(payloadJson);
    let result;
    switch (operation) {
      case 'configure':
        if (payload === null) {
          privacy.invalidateConfiguration();
          throw new Error('Invalid AI privacy configuration');
        }
        // Invalid drafts leave the currently committed policy in use.
        privacy.configure(normalizeRedactionConfig(payload));
        result = { ok: true };
        break;
      case 'status':
        result = { ok: true, enabled: privacy.isEnabled() };
        break;
      case 'checkSession':
        result = { ok: true, enabled: privacy.checkSession(payload) };
        break;
      case 'syncNoteGrants': {
        const next = sanitizePermissionGrants(payload);
        if (JSON.stringify(next) !== JSON.stringify(noteGrants)) {
          noteGrants = next;
          noteGrantRevision++;
        }
        result = { ok: true, count: next.length };
        break;
      }
      case 'vaultNoteGrant': {
        if (!noteWrites.has(payload?.rpcMethod) || typeof payload.chatSessionId !== 'string') {
          throw new Error('Unknown Vault note permission');
        }
        const decision = evaluatePermissionWithGrants({
          rpcMethod: payload.rpcMethod,
          surface: 'global',
          permissionMode: 'confirm',
          params: { ...payload.args, chatSessionId: payload.chatSessionId },
        }, noteGrants);
        result = { ok: true, granted: Boolean(decision.matchedGrantId), revision: noteGrantRevision };
        break;
      }
      case 'normalizeExternal':
        result = { ok: true, value: normalizeRedactionConfig(payload) };
        break;
      case 'redactExternal':
      case 'restoreExternal': {
        const config = normalizeRedactionConfig(payload.config);
        const fingerprint = JSON.stringify([payload.session, payload.revision, config]);
        if (externalPolicy?.fingerprint !== fingerprint) {
          externalPolicy = { fingerprint, session: createRedactionSession(config) };
        }
        const value = operation === 'redactExternal'
          ? externalPolicy.session.redact(payload.value, { preserveRootKeys: true })
          : externalPolicy.session.restore(payload.value, { strict: true });
        result = { ok: true, value };
        break;
      }
      case 'transform': {
        const action = payload?.operation;
        if (!['redact', 'restore', 'restoreStrict'].includes(action)) throw new Error('Invalid AI privacy operation.');
        result = { ok: true, value: privacy[action](payload.chatSessionId, payload.value) };
        break;
      }
      case 'clear':
        privacy.clearSession(payload);
        result = { ok: true };
        break;
      default:
        throw new Error('Invalid AI privacy operation.');
    }
    return JSON.stringify(result);
  } catch (error) {
    return JSON.stringify({ ok: false, error: error.message });
  }
};
