"use strict";

// In-memory IPC fixture for the renderer integration tests. No native window,
// preload or filesystem access is installed by this adapter.
function createRendererFixture({ ipcRenderer }) {
  return {
    getPluginRuntimeStatus: () => ipcRenderer.invoke("netcatty:plugins:status"),
    getPluginSourceBinding: (pluginId) => ipcRenderer.invoke("netcatty:plugins:source-binding", { pluginId }),
    resetPluginSource: (pluginId, expectedSourceId) => ipcRenderer.invoke("netcatty:plugins:reset-source", { pluginId, expectedSourceId }),
    listPluginSources: () => ipcRenderer.invoke("netcatty:plugins:sources"),
    addPluginSource: (source) => ipcRenderer.invoke("netcatty:plugins:add-source", source),
    updatePluginSource: (source) => ipcRenderer.invoke("netcatty:plugins:update-source", source),
    removePluginSource: (id, disablePlugins) => ipcRenderer.invoke("netcatty:plugins:remove-source", { id, disablePlugins }),
    listPluginCatalog: (sourceId) => ipcRenderer.invoke("netcatty:plugins:catalog", { sourceId }),
    getPluginAuthorPresentation: (request) => ipcRenderer.invoke("netcatty:plugins:author", request),
    onPluginCatalogChanged: (callback) => {
      const listener = (_event, payload) => callback(payload);
      ipcRenderer.on("netcatty:plugins:catalog-changed", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:catalog-changed", listener);
    },
    getPluginCatalogReadme: (id, selectionToken, sourceId) => ipcRenderer.invoke("netcatty:plugins:catalog-readme", { id, selectionToken, sourceId }),
    getPluginCatalogReadmeImages: (id, selectionToken, sourceId) => ipcRenderer.invoke("netcatty:plugins:catalog-readme-images", { id, selectionToken, sourceId }),
    getPluginCatalogBrandIcon: (id, selectionToken, sourceId) => ipcRenderer.invoke("netcatty:plugins:catalog-brand-icon", { id, selectionToken, sourceId }),
    installCatalogPlugin: (id, selectionToken, sourceId, acceptedSourceId) => ipcRenderer.invoke("netcatty:plugins:catalog-install", { id, selectionToken, sourceId, acceptedSourceId }),
    setPluginAIHostReady: (ready) => ipcRenderer.invoke("netcatty:plugins:ai-host-ready", ready),
    setPluginAgentHostReady: (ready) => ipcRenderer.invoke("netcatty:plugins:agent-host-ready", ready),
    respondPluginAgentHost: (response) => ipcRenderer.invoke("netcatty:plugins:agent-host-response", response),
    onPluginAgentHostRequest: (callback) => {
      const listener = (_event, payload) => callback(payload);
      ipcRenderer.on("netcatty:plugins:agent-host-request", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:agent-host-request", listener);
    },
    respondPluginAIHost: (response) => ipcRenderer.invoke("netcatty:plugins:ai-host-response", response),
    onPluginAIHostRequest: (callback) => {
      const listener = (_event, payload) => callback(payload);
      ipcRenderer.on("netcatty:plugins:ai-host-request", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:ai-host-request", listener);
    },
    setPluginInteractionReady: (ready) => ipcRenderer.invoke("netcatty:plugins:interaction-ready", { ready }),
    openPluginHostStream: (payload) => ipcRenderer.invoke("netcatty:plugins:host-stream-open", payload),
    respondPluginInteraction: (response) => ipcRenderer.invoke("netcatty:plugins:interaction-response", response),
    onPluginInteraction: (callback) => {
      const listener = (_event, payload) => callback(payload);
      ipcRenderer.on("netcatty:plugins:host-interaction", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:host-interaction", listener);
    },
    setPluginVaultDataReady: (ready) => ipcRenderer.invoke("netcatty:plugins:vault-data-ready", { ready }),
    respondPluginVaultData: (response) => ipcRenderer.invoke("netcatty:plugins:vault-data-response", response),
    onPluginVaultDataRequest: (callback) => {
      const listener = (_event, payload) => callback(payload);
      ipcRenderer.on("netcatty:plugins:vault-data-request", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:vault-data-request", listener);
    },
    listPlugins: () => ipcRenderer.invoke("netcatty:plugins:list"),
    setPluginPermissionMode: (pluginId, permission, mode, policyRevision) => ipcRenderer.invoke("netcatty:plugins:set-permission-mode", { pluginId, permission, mode, policyRevision }),
    setPluginPermissionReady: (ready) => ipcRenderer.invoke("netcatty:plugins:permission-ready", { ready }),
    respondPluginPermission: (response) => ipcRenderer.invoke("netcatty:plugins:permission-response", response),
    onPluginPermission: (callback) => {
      const listener = (_event, prompt) => callback(prompt);
      ipcRenderer.on("netcatty:plugins:permission-prompt", listener);
      return () => ipcRenderer.removeListener("netcatty:plugins:permission-prompt", listener);
    },
    getPluginPermissions: (pluginId) => ipcRenderer.invoke("netcatty:plugins:permissions", { pluginId }),
    revokePluginPermissions: (pluginId) => ipcRenderer.invoke("netcatty:plugins:revoke-permissions", { pluginId }),
    getPluginContributions: (options) => ipcRenderer.invoke("netcatty:plugins:contributions", options ?? {}),
    getPluginBrandIcon: (pluginId) => ipcRenderer.invoke("netcatty:plugins:brand-icon", { pluginId }),
    getPluginContributionIcon: (pluginId, icon) => ipcRenderer.invoke("netcatty:plugins:contribution-icon", { pluginId, icon }),
    executePluginCommand: (command, args, context) => ipcRenderer.invoke("netcatty:plugins:execute-command", {
      command,
      ...(args === undefined ? {} : { args }),
      ...(context === undefined ? {} : { context }),
    }),
    aiSyncProviders: async (providers) => {
      return ipcRenderer.invoke("netcatty:ai:sync-providers", { providers });
    },
    aiSyncWebSearch: async (apiHost, apiKey) => {
      return ipcRenderer.invoke("netcatty:ai:sync-web-search", { apiHost, apiKey });
    },
    aiChatStream: async (requestId, url, headers, body, providerId, idleTimeoutMs) => {
      return ipcRenderer.invoke("netcatty:ai:chat:stream", {
        requestId,
        url,
        headers,
        body,
        providerId,
        idleTimeoutMs,
      });
    },
    aiChatCancel: async (requestId) => {
      return ipcRenderer.invoke("netcatty:ai:chat:cancel", { requestId });
    },
    aiFetch: async (url, method, headers, body, providerId, skipHostCheck, followRedirects, skipTLSVerify, requestId) => {
      return ipcRenderer.invoke("netcatty:ai:fetch", { url, method, headers, body, providerId, skipHostCheck, followRedirects, skipTLSVerify, ...(requestId ? { requestId } : {}) });
    },
    aiAllowlistAddHost: async (baseURL) => {
      return ipcRenderer.invoke("netcatty:ai:allowlist:add-host", { baseURL });
    },
    aiExec: async (sessionId, command, chatSessionId, delegationTag) => {
      return ipcRenderer.invoke("netcatty:ai:exec", { sessionId, command, chatSessionId, ...(delegationTag ? { delegationTag } : {}) });
    },
    aiCattyCancelExec: async (chatSessionId, delegationTag) => {
      return ipcRenderer.invoke("netcatty:ai:catty:cancel", { chatSessionId, ...(delegationTag ? { delegationTag } : {}) });
    },
    aiSetChatSessionCancelled: async (chatSessionId, cancelled = true, delegationTag) => {
      return ipcRenderer.invoke("netcatty:ai:chat-session:set-cancelled", { chatSessionId, cancelled, ...(delegationTag ? { delegationTag } : {}) });
    },
    aiCapability: async (rpcMethod, params, chatSessionId, delegationTag) => {
      return ipcRenderer.invoke("netcatty:ai:capability", { rpcMethod, params, chatSessionId, ...(delegationTag ? { delegationTag } : {}) });
    },
    aiPrivacyStatus: async () => ipcRenderer.invoke("netcatty:ai:privacy:status"),
    aiPrivacyTransform: async (request) => ipcRenderer.invoke("netcatty:ai:privacy:transform", request),
    aiPrivacyClearSession: async (chatSessionId) => ipcRenderer.invoke("netcatty:ai:privacy:clear", chatSessionId),
    aiMcpUpdateSessions: async (sessions, chatSessionId, delegationTag) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:update-sessions", { sessions, chatSessionId, ...(delegationTag ? { delegationTag } : {}) });
    },
    aiMcpUpdateLiveSessions: async (sessions) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:update-live-sessions", { sessions });
    },
    aiMcpMergeSessions: async (sessions, chatSessionId) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:merge-sessions", { sessions, chatSessionId });
    },
    aiMcpUpdateAttachments: async (attachments, chatSessionId) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:update-attachments", { attachments, chatSessionId });
    },
    aiMcpSetCommandBlocklist: async (blocklist) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:set-command-blocklist", { blocklist });
    },
    aiMcpSetCommandTimeout: async (timeout) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:set-command-timeout", { timeout });
    },
    aiMcpSetMaxIterations: async (maxIterations) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:set-max-iterations", { maxIterations });
    },
    aiMcpSetPermissionMode: async (mode) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:set-permission-mode", { mode });
    },
    aiMcpSetToolIntegrationMode: async (mode) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:set-tool-integration-mode", { mode });
    },
    aiMcpSyncPermissionGrants: async (grants) => {
      return ipcRenderer.invoke("netcatty:ai:mcp:sync-permission-grants", { grants });
    },
    onAiStreamData: (requestId, cb) => {
      const handler = (_event, payload) => {
        if (payload.requestId === requestId) cb(payload.data);
      };
      ipcRenderer.on("netcatty:ai:stream:data", handler);
      return () => ipcRenderer.removeListener("netcatty:ai:stream:data", handler);
    },
    onAiStreamEnd: (requestId, cb) => {
      const handler = (_event, payload) => {
        if (payload.requestId === requestId) cb();
      };
      ipcRenderer.on("netcatty:ai:stream:end", handler);
      return () => ipcRenderer.removeListener("netcatty:ai:stream:end", handler);
    },
    onAiStreamError: (requestId, cb) => {
      const handler = (_event, payload) => {
        if (payload.requestId === requestId) cb(payload.error);
      };
      ipcRenderer.on("netcatty:ai:stream:error", handler);
      return () => ipcRenderer.removeListener("netcatty:ai:stream:error", handler);
    },
  };
}

module.exports = { createRendererFixture };
