import { useCallback, useEffect, useRef, useState } from 'react';
import { netcattyBridge } from '../../infrastructure/services/netcattyBridge';

export function usePluginManager() {
  const [plugins, setPlugins] = useState<NetcattyInstalledPlugin[]>([]);
  const [available, setAvailable] = useState(false);
  const [nativeDesktopOnly, setNativeDesktopOnly] = useState(false);
  const [statusKnown, setStatusKnown] = useState(false);
  const [credentialStorageAvailable, setCredentialStorageAvailable] = useState<boolean | undefined>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [review, setReview] = useState<{ path: string; preview: NetcattyPluginReview }>();
  const [desktopImport, setDesktopImport] = useState<{ id: string; hash: string; unchanged: boolean } | null>(null);
  const generation = useRef(0);
  const mutation = useRef(false);
  const refresh = useCallback(async (options?: { clearError?: boolean }) => {
    if (options?.clearError) setError(null);
    const current = ++generation.current;
    try {
      const bridge = netcattyBridge.get();
      const status = await bridge?.getPluginRuntimeStatus?.();
      const list = status?.available ? await bridge?.listPlugins?.() ?? [] : [];
      if (current !== generation.current) return;
      setAvailable(status?.available === true);
      setNativeDesktopOnly(status?.nativeDesktopOnly === true);
      setStatusKnown(true);
      setCredentialStorageAvailable(status?.credentialStorageAvailable);
      setPlugins(list);
    } catch (cause) {
      if (current === generation.current) {
        setStatusKnown(false);
        setError(cause instanceof Error ? cause.message : String(cause));
      }
      throw cause;
    }
  }, []);
  useEffect(() => {
    const update = () => { void refresh().catch((cause) => setError(String(cause))); };
    update();
    const unsubscribe = netcattyBridge.get()?.onPluginContributionsChanged?.(update);
    window.addEventListener('netcatty:plugin-packages-changed', update);
    const refreshGeneration = generation;
    return () => { refreshGeneration.current++; unsubscribe?.(); window.removeEventListener('netcatty:plugin-packages-changed', update); };
  }, [refresh]);
  const run = useCallback(async (action: (bridge: NetcattyBridge) => Promise<unknown>, throwOnError = false) => {
    if (mutation.current) return;
    mutation.current = true;
    setBusy(true);
    setError(null);
    setDesktopImport(null);
    let failure: Error | null = null;
    try { await action(netcattyBridge.require()); }
    catch (cause) { failure = cause instanceof Error ? cause : new Error(String(cause)); setError(failure.message); }
    finally {
      try { await refresh(); } catch (cause) { failure ??= cause instanceof Error ? cause : new Error(String(cause)); setError(failure.message); }
      mutation.current = false;
      setBusy(false);
    }
    if (throwOnError && failure) throw failure;
  }, [refresh]);
  const install = async (bridge: NetcattyBridge, path: string, reviewed?: NetcattyPluginReview) => {
    if (!bridge.installPluginPackage) throw new Error('Plugin import unavailable');
    const installed = await bridge.installPluginPackage(path, { enable: false, ...(reviewed && { reviewed }) });
    if (installed?.manifest?.main?.native && installed.archiveSha256) {
      const { id, archiveSha256: hash } = installed;
      setDesktopImport({ id, hash, unchanged: plugins.some(p => p.id === id && p.archiveSha256 === hash) });
    }
  };
  return {
    ...(review ? { reviewPackage: {
      preview: review.preview,
      cancel: () => setReview(undefined),
      confirm: () => run(async bridge => {
        setReview(undefined);
        await install(bridge, review.path, review.preview);
      }),
    } } : {}),
    plugins, available, statusKnown, busy, error, credentialStorageAvailable, refresh,
    ...(nativeDesktopOnly ? { nativeDesktopOnly: true } : {}),
    ...(desktopImport ? { desktopImport } : {}),
    desktopAction: (plugin: NetcattyInstalledPlugin, action: 'enable' | 'installer' | 'rollback' | 'probe' | 'stop' | 'connect' | 'clear' | 'remove',
      options?: { version?: string; address?: string; port?: number; removeStandby?: boolean }) => run(async (bridge) => {
      if (!bridge.nativeDesktop || !bridge.uninstallPlugin) throw new Error('Desktop extensions unavailable');
      const { removeStandby, ...nativeOptions } = options ?? {};
      if (action === 'remove' || action === 'clear') {
        if (!removeStandby) return bridge.uninstallPlugin(plugin.id, action === 'clear');
        if (!plugin.archiveSha256) throw new Error('Extension identity unavailable');
        return bridge.uninstallPlugin(plugin.id, action === 'clear', plugin.archiveSha256);
      }
      return bridge.nativeDesktop(plugin.id, action, { ...nativeOptions, archiveSha256: plugin.archiveSha256 });
    }, true),
    importPackage: () => run(async (bridge) => {
      if (!bridge.selectFile || !bridge.installPluginPackage) throw new Error('Plugin import unavailable');
      const path = await bridge.selectFile('TernDock', undefined, [{ name: 'TernDock extension', extensions: ['ncpkg'] }]);
      if (!path) return;
      const preview = await bridge.previewLocalPlugin?.(path);
      if (preview?.manifest.main.native) {
        setReview({ path, preview });
        return;
      }
      await install(bridge, path, preview);
    }),
    setEnabled: (id: string, enabled: boolean, throwOnError = false) => run(async (bridge) => {
      if (!bridge.setPluginEnabled) throw new Error('Plugin management unavailable');
      return bridge.setPluginEnabled(id, enabled);
    }, throwOnError),
    uninstall: (id: string, clearSource = false) => run(async (bridge) => {
      if (!bridge.uninstallPlugin) throw new Error('Plugin management unavailable');
      const source = clearSource ? await bridge.getPluginSourceBinding?.(id) : null;
      await bridge.uninstallPlugin(id);
      try {
        if (clearSource && source) {
          if (!bridge.resetPluginSource) throw new Error('Private source reset unavailable');
          await bridge.resetPluginSource(id, source.id);
        }
      } finally {
        if (typeof window !== 'undefined' && typeof window.dispatchEvent === 'function') {
          window.dispatchEvent(new Event('netcatty:plugin-packages-changed'));
        }
      }
    }, true),
  };
}
