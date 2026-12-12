import { useEffect, useState } from 'react';
import type { Host } from '../../domain/models';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { setupVaultAgentBridge } from '../../infrastructure/ai/vaultAgentBridgeClient';
import SunshinePane from './SunshinePane';

export default function SunshineWindow() {
  const [state, setState] = useState<{ host: Host; sessionId: string }>();
  const [error, setError] = useState('');
  const sessionId = state?.sessionId;
  useEffect(() => {
    if (sessionId) return setupVaultAgentBridge({ desktopSessionId: sessionId });
  }, [sessionId]);
  useEffect(() => {
    document.getElementById('splash')?.remove();
    void sunshine.popup().then(({ sessionId, hostId, label, address, port, preferences }) => {
      setState({
        sessionId,
        host: {
          id: hostId, label, hostname: address, username: '', protocol: 'sunshine', os: 'windows',
          port, sunshineConfig: preferences, tags: [],
        },
      });
    }).catch(reason => setError(String(reason)));
  }, []);

  return (
    <div className="fixed inset-0 bg-black text-white">
      {state ? (
        <SunshinePane {...state} detached isVisible isFocused
          onCloseSession={id => void sunshine.command(id, 'stop').catch(console.error)} />
      ) : error}
    </div>
  );
}
