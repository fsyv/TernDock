import { useEffect, useState } from 'react';
import type { Host } from '../../domain/models';
import { withNativeDesktop } from '../../domain/nativeDesktop';
import { validSurfaceTarget, type NativeSurfaceTarget } from '../../domain/desktopSurfaces';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { setupVaultAgentBridge } from '../../infrastructure/ai/vaultAgentBridgeClient';
import SunshinePane from './SunshinePane';
import { SunshineWaitingBar } from './SunshineWindowControls';
import { useWindowControls } from '../../application/state/useWindowControls';

export default function SunshineWindow() {
  const { close } = useWindowControls();
  const [state, setState] = useState<{ host: Host; sessionId: string; nativeTarget?: NativeSurfaceTarget }>();
  const [error, setError] = useState('');
  const sessionId = state?.sessionId;
  useEffect(() => {
    if (sessionId) return setupVaultAgentBridge({ desktopSessionId: sessionId });
  }, [sessionId]);
  useEffect(() => {
    document.getElementById('splash')?.remove();
    void sunshine.popup().then(({ sessionId, hostId, label, address, port, preferences, appId, appName,
      nativePluginId, nativeParentSessionId, nativeSurfaceId, nativeExpectedPeer, nativeExpectedTitle, nativeNewInstance }) => {
      let nativeTarget: NativeSurfaceTarget | undefined;
      if (nativeParentSessionId !== undefined || nativeSurfaceId !== undefined) {
        const target = { nativeParentSessionId, nativeSurfaceId, nativeExpectedPeer, nativeExpectedTitle, nativeNewInstance };
        if (!nativePluginId || !validSurfaceTarget(target)) throw new Error('Invalid remote view');
        nativeTarget = target;
      }
      const host: Host = {
        id: hostId, label, hostname: address, username: '', protocol: 'sunshine', os: 'windows',
        port, sunshineApp: !nativePluginId && appId && appName ? {id:appId,name:appName} : undefined, sunshineConfig: preferences, tags: [],
      };
      setState({ sessionId, nativeTarget, host: nativePluginId
        ? { ...withNativeDesktop(host, nativePluginId, port), sunshineConfig: preferences }
        : host });
    }).catch(reason => setError(String(reason)));
  }, []);

  return (
    <div className="fixed inset-0 flex flex-col bg-background text-foreground">
      {state ? (
        <SunshinePane {...state} detached isVisible isFocused
          onCloseSession={() => void close()} />
      ) : <>
        <SunshineWaitingBar title="TernDock" onClose={() => void close()} />
        {error && <div role="alert" className="m-auto max-w-md p-5 text-sm">{error}</div>}
      </>}
    </div>
  );
}
