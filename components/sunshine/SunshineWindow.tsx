import { useEffect, useState } from 'react';
import type { Host } from '../../domain/models';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { setupVaultAgentBridge } from '../../infrastructure/ai/vaultAgentBridgeClient';
import SunshinePane from './SunshinePane';
import { SunshineWaitingBar } from './SunshineWindowControls';
import { useWindowControls } from '../../application/state/useWindowControls';

export default function SunshineWindow() {
  const { close } = useWindowControls();
  const [state, setState] = useState<{ host: Host; sessionId: string }>();
  const [error, setError] = useState('');
  const sessionId = state?.sessionId;
  useEffect(() => {
    if (sessionId) return setupVaultAgentBridge({ desktopSessionId: sessionId });
  }, [sessionId]);
  useEffect(() => {
    document.getElementById('splash')?.remove();
    void sunshine.popup().then(({ sessionId, hostId, label, address, port, preferences, appId, appName }) => {
      setState({
        sessionId,
        host: {
          id: hostId, label, hostname: address, username: '', protocol: 'sunshine', os: 'windows',
          port, sunshineApp: appId && appName ? {id:appId,name:appName} : undefined, sunshineConfig: preferences, tags: [],
        },
      });
    }).catch(reason => setError(String(reason)));
  }, []);

  return (
    <div className="fixed inset-0 flex flex-col bg-background text-foreground">
      {state ? (
        <SunshinePane {...state} detached isVisible isFocused
          onCloseSession={() => void close()} />
      ) : <>
        <SunshineWaitingBar title="TernDock · Sunshine" onClose={() => void close()} />
        {error && <div role="alert" className="m-auto max-w-md p-5 text-sm">{error}</div>}
      </>}
    </div>
  );
}
