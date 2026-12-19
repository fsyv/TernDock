import { definePlugin, DisposableStore, ProviderRegistry } from "@netcatty/plugin-sdk";

// A local byte loop. No process, server, credential or private host imports.
export default definePlugin({
  activate({ providers, settings, subscriptions }) {
    const sessions = new ProviderRegistry();
    const live = subscriptions.add(new DisposableStore());

    function close({ payload }) {
      sessions.get(payload.connectionId)?.dispose();
      return null;
    }

    subscriptions.add(providers.register("org.terndock.loopback.terminal", "connection", {
      validateConfiguration: () => ({ valid: true, issues: [] }),
      probe: () => ({ available: true }),
      async open({ input, output, payload }) {
        const connectionId = payload.operationId;
        const greeting = await settings.get("org.terndock.loopback.greeting");
        const reader = await input;
        const scope = new DisposableStore();
        scope.add(sessions.register(connectionId, scope));
        scope.add(reader);
        scope.add(output);
        scope.add({ dispose: () => live.delete(scope) });
        live.add(scope);
        try {
          const line = String(greeting ?? "TernDock").replace(/\p{Cc}/gu, " ").slice(0, 120);
          await output.write(new globalThis.TextEncoder().encode(line + "\r\n"));
        } catch (error) {
          scope.dispose();
          throw error;
        }
        async function echo() {
          while (!scope.isDisposed) {
            const bytes = await reader.read();
            if (bytes === null) return output.end();
            await output.write(bytes);
          }
        }
        void echo().catch(() => {
          if (!scope.isDisposed) output.fail({ message: "Echo stream interrupted" });
        }).finally(() => scope.dispose());
        return { connectionId, status: "connected" };
      },
      resize: () => null,
      signal: request => request.payload.signal === "interrupt" ? null : close(request),
      reconnect: () => null,
      close,
      getStatus: ({ payload }) => ({ status: sessions.has(payload.connectionId) ? "connected" : "closed" }),
    }));
  },
});
