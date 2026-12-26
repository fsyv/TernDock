import React, { lazy, Suspense, useMemo } from 'react';
import { providerCatalog } from '../../packages/plugin-sdk/src/providers';
import type { DesktopProtocol } from '../../domain/protocols/builtins';
import type { TerminalSession } from '../../domain/models';
import { selectedHost } from '../../infrastructure/sunshine/applications';
import type { RemoteDesktopPaneProps } from '../remoteDesktop/RemoteDesktopPane';
import { LazyLoadBoundary } from '../ui/lazy-load-boundary';

const Canvas = lazy(() => import('../remoteDesktop/RemoteDesktopPane'));
const Stream = lazy(() => import('../sunshine/SunshinePane'));

type Props = Omit<RemoteDesktopPaneProps, 'protocol' | 'sessionId' | 'workspaceId' | 'restoredDisconnected' | 'onCloseSession'> & {
  session: TerminalSession;
  onFocus: () => void;
  onCloseSession: (id: string) => void;
};

function StreamPane({ session, host: savedHost, isVisible, isFocused, onFocus, onStatusChange, onCloseSession }: Props) {
  const host = useMemo(() => session.sunshineApp
    ? selectedHost(savedHost, session.sunshineApp) : savedHost, [savedHost, session.sunshineApp]);
  return <Stream
    sessionId={session.id}
    nativeTarget={session.desktopView}
    nativeCatalog={session.nativeCatalog}
    host={host}
    isVisible={isVisible}
    isFocused={isFocused}
    resumeExisting={session.status === 'connected'}
    restoredDisconnected={session.restoreState === 'restored-disconnected'}
    onStatusChange={status => onStatusChange?.(session.id, status)}
    onCloseSession={onCloseSession}
    onFocus={onFocus}
  />;
}

function canvasPane(protocol: RemoteDesktopPaneProps['protocol']) {
  return function CanvasPane({ session, onFocus: _focus, ...props }: Props) {
    return <Canvas {...props}
      sessionId={session.id}
      workspaceId={session.workspaceId}
      restoredDisconnected={session.restoreState === 'restored-disconnected'}
      protocol={protocol}
    />;
  };
}

const providers = providerCatalog({
  rdp: canvasPane('rdp'),
  vnc: canvasPane('vnc'),
  sunshine: StreamPane,
} satisfies Record<DesktopProtocol, React.ComponentType<Props>>);

export function DesktopSessionPane({ protocol, ...props }: Props & { protocol: DesktopProtocol | 'native' }) {
  const Pane = protocol === 'native' ? StreamPane : providers[protocol];
  return (
    <LazyLoadBoundary name="Remote desktop" resetKey={props.session.id}>
      <Suspense fallback={<div className="h-full w-full bg-black" aria-hidden="true" />}>
        <Pane {...props} />
      </Suspense>
    </LazyLoadBoundary>
  );
}
