import { useCallback, useEffect, useState, type RefObject } from 'react';
import { windowPlacement, type DesktopSurface, type RemoteWindowState } from '../../domain/desktopSurfaces';
import type { DisplayLayout } from '../../domain/nativeWorkspace';
import { sunshine } from '../../infrastructure/sunshine/bridge';
import { Switch } from '../ui/switch';
import { SunshineSelect } from './SunshineSelect';
import { useSunshineText } from './useSunshineText';

interface Options {
  sessionId: string;
  state?: RemoteWindowState;
  surfaces?: readonly DesktopSurface[];
  layout?: DisplayLayout;
  enabled: boolean;
  detached?: boolean;
  active: boolean;
  surface: RefObject<HTMLElement | null>;
  notify: (message: string) => void;
  afterDismiss: (callback: () => void) => void;
}

function fraction(pos: number, origin: number | undefined, available: number, size: number) {
  if (size >= available) return 0.5;
  if (origin === undefined && (pos < 0 || pos >= available)) return 0.5;
  return (pos - (origin ?? 0)) / (available - size);
}

// Remote window control is always opt-in for this connection. Geometry changes
// never follow modal popups or a minimized, hidden or unfocused local window.
export function useRemoteWindow({ sessionId, state, surfaces, layout, enabled, detached,
  active, surface, notify, afterDismiss }: Options) {
  const text = useSunshineText();
  const [follow, setFollow] = useState(false);
  const dpi = state?.dpi;
  const displayId = state?.display;
  const current = surfaces?.find(s => s.kind === 'display' && s.id === displayId);
  const movable = enabled && !!state && !state.popup && !state.maximized && !state.minimized;
  const place = useCallback((to: DesktopSurface) => {
    const rect = surface.current?.getBoundingClientRect();
    if (!rect || !dpi || !movable) return;
    const screen = window.screen as Screen & { availLeft?: number; availTop?: number };
    const targetDpi = layout?.screens.find(row => row.id === to.id)?.dpi;
    const scale = to.id === displayId || !targetDpi ? dpi / 96 : targetDpi / 100;
    return windowPlacement(to, scale, {
      width: rect.width, height: rect.height,
      leftRatio: fraction(window.screenX, screen.availLeft, screen.availWidth, window.outerWidth),
      topRatio: fraction(window.screenY, screen.availTop, screen.availHeight, window.outerHeight),
    });
  }, [displayId, dpi, layout, movable, surface]);
  const apply = useCallback((placement: NonNullable<ReturnType<typeof windowPlacement>>) => {
    void sunshine.nativeWindow(sessionId, placement).catch(error => {
      setFollow(false);
      notify(String(error));
    });
  }, [sessionId, notify]);

  useEffect(() => { setFollow(false); }, [sessionId, enabled, detached]);
  const width = current?.width, height = current?.height;
  useEffect(() => {
    if (!follow || !movable || !active || !detached || !width || !height || !displayId) return;
    let last = '', pending = '';
    // Moving a native window between monitors does not reliably fire resize.
    // Wait for two stable samples before changing the remote application's bounds.
    const timer = window.setInterval(() => {
      if (document.hidden || !document.hasFocus() || document.querySelector('[aria-modal="true"],[data-app-lock-overlay]')) {
        pending = '';
        return;
      }
      const placement = place({ kind: 'display', id: displayId, title: '', width, height });
      if (!placement) return;
      const key = JSON.stringify(placement);
      if (pending === key && last !== key) {
        apply(placement);
        last = key;
      }
      pending = key;
    }, 250);
    return () => window.clearInterval(timer);
  }, [active, apply, detached, displayId, follow, height, movable, place, width]);

  if (!enabled || !state) return null;
  const screens = surfaces?.filter(s => s.kind === 'display' && s.width && s.height) ?? [];
  return <div className="space-y-2 border-b p-2 text-xs">
    <div className="text-muted-foreground">
      {state.minimized ? text('远端已最小化', 'Remote window minimized')
        : state.maximized ? text('远端已最大化', 'Remote window maximized')
        : state.popup ? text('远端正在显示对话框', 'Remote dialog is open')
        : state.foreground ? text('远端前台窗口', 'Active remote window') : text('远端后台窗口', 'Background window')}
      {' · '}{state.width} × {state.height} · {Math.round(state.dpi / 96 * 100)}%
    </div>
    {screens.length > 1 && <div className="flex items-center justify-between gap-2">
      {text('移动到屏幕', 'Move to display')}
      <SunshineSelect label={text('移动远端窗口到屏幕', 'Move remote window to display')}
        value={displayId ?? null} disabled={!movable} className="max-w-[60%]"
        options={screens.map(item => [item.id, item.title] as const)}
        onChange={id => {
          const destination = screens.find(screen => screen.id === id);
          if (destination) afterDismiss(() => {
            const command = place(destination);
            if (command) apply(command);
          });
        }} />
    </div>}
    {detached && current && <label className="flex items-center justify-between gap-2">
      {text('跟随本机窗口位置和大小', 'Follow local position and size')}
      <Switch checked={follow} disabled={!movable && !follow} onCheckedChange={setFollow} />
    </label>}
  </div>;
}
