"use strict";

// The original privacy service runs in a Rust-owned JavaScript context. It has
// access only to byte counts, IP address checks and operating-system randomness.
globalThis.Buffer = Object.freeze({ byteLength: __privacyByteLength });
const { createAiPrivacyService } = require('../../../../electron/shared/aiPrivacyService.cjs');
const { createRedactionSession, normalizeRedactionConfig } = require('../../../../electron/mcp/externalMcpRedaction.cjs');
const privacy = createAiPrivacyService({ initialized: false });
let externalPolicy;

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
